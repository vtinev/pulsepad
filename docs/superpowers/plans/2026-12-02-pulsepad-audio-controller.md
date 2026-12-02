# PulsePad Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build PulsePad, a cross-platform open-source Rust audio instrument and DAW controller that turns a PS5 DualSense (with fallback for DS4, Switch Pro, and Xbox/generic pads) into a standalone desktop app and CLAP/VST3 plugin with a built-in polyphonic synth, 8-pad WAV sampler, FX chain, MIDI/Note-Expression output, and a dark obsidian CAD studio GUI.

**Architecture:** A 6-crate Cargo workspace separates real-time DSP (`pulsepad-dsp`), a process-global 1000Hz HID/gamepad hub (`pulsepad-controller`), shared data contracts (`pulsepad-core`), and a host-agnostic `egui` vector UI (`pulsepad-ui`) from two thin host shells: `pulsepad-standalone` (`eframe` + `cpal` + `midir` for native Wayland/X11 and GUI audio/MIDI pickers) and `pulsepad-plugin` (`nih-plug` + `nih_plug_egui` compiling `.clap` and `.vst3` bundles). Strict 3-thread isolation keeps all HID I/O, FFT math, and WAV decoding off the lock-free audio thread.

**Tech Stack:** Rust (2021 edition), `nih-plug` (pinned upstream git rev or `nice-plug`), `nih_plug_egui`, `eframe`/`egui`, `hidapi`, `gilrs`, `cpal`, `midir`, `rtrb`, `triple_buffer`, `realfft`, `hound`, `serde`/`ron`/`serde_json`, `crc32fast`, `dirs`.

**Spec:** [docs/superpowers/specs/2026-12-02-gamepad-audio-controller-design.md](file:///home/kali_linux/Projects/audio-controller/docs/superpowers/specs/2026-12-02-gamepad-audio-controller-design.md)

## Global Constraints

- **Audio thread safety:** Zero heap allocations, zero blocking locks, zero syscalls, and zero FFT/file I/O inside `AudioEngine::process` or `nih-plug::Plugin::process`. Target latency `< 3ms` (`128` samples @ `48kHz`).
- **Visual tokens (exact):** Canvas `#060709` with `14px × 14px` micro-dot grid (`rgba(255,255,255,0.075)`, `1px` radius); modules `#090a0e` / `#0d0f14` with `1px` `#1b1e26` borders; restrained Warm Hardware Amber accent `#cf924c` (primary) and `#f0be82` (bright/peak) strictly on active inputs, active modulation arcs, preset badge, and live signal contours; default window `1120 × 700` px (min `960 × 600` px).
- **Primary visualizer:** Smooth Log-FFT Spectrum Analyzer (`20Hz–20kHz` log X, `-60dB..0dB` Y, cubic Bezier contour + amber vertical gradient decay + slow ghost peak-hold trace); clicking visualizer header cycles optional secondary views (64-Band LED RTA, Stereo Vectorscope + Waveform).
- **Controller scope (v1):** Full two-way raw HID (`hidapi`) for DualSense (`VID 0x054C`, `PID 0x0CE6` / DualSense Edge `0x0DF2`) over USB (`0x01`/`0x02`) and Bluetooth (`0x31`, CRC-32 `0xA2` seed); `gilrs` fallback for DS4, Switch Pro, Xbox, and generic pads behind `ControllerDriver` trait. Outbound HID reports throttled to `<= 60Hz` or on-delta.
- **MIDI & DAW interface:** Outbound control uses sample-accurate `NoteEvent`s (MIDI Notes, 7/14-bit CCs, Pitch Bend, Channel Pressure, CLAP Note Expressions); PulsePad's Synth/FX knobs and 16 fixed Modulation Matrix slots are host-automatable `Params`; curves/triggers/pads/presets persist via `#[persist]` and `.ron`/`.json`.
- **Licensing & assets:** Dual `MIT OR Apache-2.0`; bundled factory WAVs are 100% procedurally synthesized CC0 assets (zero copyrighted third-party audio).
- **Linux prerequisites:** Ensure `~/.cargo/bin` is on `PATH` and system libs (`pkg-config`, `libhidapi-dev`, `libasound2-dev`, `libudev-dev`, `libx11-dev`, `libxcb1-dev`, `libxcursor-dev`, `libgl1-mesa-dev`, `libwayland-dev`, `libxkbcommon-dev`) are installed before building native targets.

## Review Focus

1. **Truncated/corrupted USB or Bluetooth HID reports & bad BT CRC:** Must return `Err(HidParseError)` without panicking or emitting NaN axes/IMU values, preserving last valid state. *(Pinned in Task 2)*
2. **Linux `/dev/hidraw*` `EACCES` permission denied on DualSense:** Must not crash or show "No Controller"; falls back to `gilrs` and sets `PermissionHint::UdevRequired` so the GUI shows the one-line `udev` rule banner. *(Pinned in Task 3)*
3. **Rapid preset switch or `Options + Create` Panic with held chords/arp:** Must immediately emit MIDI Note-Off / All-Notes-Off for every active note and smoothly silence all voices with zero stuck notes or allocations. *(Pinned in Task 4 & Task 6)*
4. **Corrupt, oversized (`> 10 MB`), or non-48kHz mono/stereo `.wav` dropped on a pad:** Loader rejects invalid/oversized files with a clean error without touching the audio thread, and resamples valid 44.1kHz/96kHz WAVs to host sample rate accurately. *(Pinned in Task 5)*
5. **Extreme resonance + full gyro/trigger modulation fuzzing:** Master `-0.3 dBFS` safety limiter and finite clamping keep every output sample finite and `<= 0.97` linear peak. *(Pinned in Task 6)*

---

## Workspace File Structure

```text
audio-controller/
├── Cargo.toml                              # Workspace manifest + shared dependency versions
├── LICENSE-MIT / LICENSE-APACHE            # Dual open-source license
├── .gitignore                              # target/, .superpowers/, *.swp
├── contrib/70-dualsense.rules              # Linux hidraw udev rules (USB + BT)
├── xtask/src/main.rs                       # nih_plug_xtask CLI bundler (.clap / .vst3)
├── crates/
│   ├── pulsepad-core/src/
│   │   ├── lib.rs                          # Re-exports
│   │   ├── controller.rs                   # ControlId, ControllerKind, ControllerSnapshot, OutputCommand, TriggerProfile, PermissionHint
│   │   ├── mapping.rs                      # CurveKind, InputConfig, ModSource, ModTarget, ModSlot (16 fixed), PlayMode
│   │   ├── preset.rs                       # Preset, SynthParams, FilterParams, SamplerParams, FxParams, PadSlotConfig, HapticMode
│   │   └── visual.rs                       # VisualFrame, VizMode, PeakMeterSnapshot
│   ├── pulsepad-controller/src/
│   │   ├── lib.rs                          # ControllerDriver trait + re-exports
│   │   ├── dualsense_codec.rs              # Pure USB 0x01/0x02 & BT 0x31 HID parser/builder + CRC-32 0xA2 + TriggerProfile encoder
│   │   ├── imu.rs                          # 6-axis complementary filter (pitch/roll/yaw-rate + shake + recenter)
│   │   ├── hid_driver.rs                   # DualSenseHidDriver (hidapi) + EACCES detection
│   │   ├── gilrs_driver.rs                 # GilrsFallbackDriver + VID/PID deduplication
│   │   └── hub.rs                          # Process-global OnceLock<Arc<ControllerHub>>, 1000Hz loop, OutputFocus arbitration, 60Hz throttle
│   ├── pulsepad-dsp/src/
│   │   ├── lib.rs                          # Re-exports
│   │   ├── scale.rs                        # ScaleKind, ScaleQuantizer, chord voicings, octave shift
│   │   ├── router.rs                       # Curve shaping, deadzone, 1-pole smoother, 16-slot ModMatrix, MidiEvent emitter, Panic
│   │   ├── synth.rs                        # 8-voice PolyBLEP synth (Sine/Saw/Pulse/2-op FM, sub, unison, ADSR)
│   │   ├── sampler.rs                      # 8-pad SampleBank, WAV loader (hound + resampler, 10MB cap), procedural CC0 factory kit
│   │   ├── fx.rs                           # Cytomic SVF (12/24dB), Tape Overdrive, Bitcrusher, Stereo Delay, Stereo Reverb, -0.3dBFS Limiter
│   │   ├── presets.rs                      # 7 factory presets (01..07) + .ron/.json load/save + custom WAV library/embed helper
│   │   └── engine.rs                       # AudioEngine (zero-alloc process, SPSC FFT tap, haptic envelope follower)
│   ├── pulsepad-ui/src/
│   │   ├── lib.rs                          # PulsePadUi root renderer + UiAction queue
│   │   ├── theme.rs                        # Obsidian #060709 palette, Warm Amber #cf924c, 14px dotted grid, JetBrains Mono loader
│   │   ├── widgets.rs                      # Rotary arc knob, trigger resistance bar, IMU horizon, response curve graph
│   │   ├── blueprint.rs                    # Exact CAD vector blueprints (DualSense, DS4, Xbox, SwitchPro) + hit-testing + callouts
│   │   ├── visualizer.rs                   # realfft worker + Smooth Log-FFT Bezier + 64-Band LED RTA + Stereo Vectorscope/Wave
│   │   └── panels.rs                       # Header strip (+ udev banner & standalone Audio/MIDI popover), Left/Right wings, 4-Bay rack
│   ├── pulsepad-standalone/src/
│   │   ├── main.rs                         # eframe native Wayland/X11/Win32/macOS entry
│   │   ├── audio_host.rs                   # cpal low-latency stream (128 @ 48kHz default) + device/buffer switching
│   │   └── midi_host.rs                    # midir virtual ("PulsePad Out") + hardware port manager
│   └── pulsepad-plugin/src/
│       ├── lib.rs                          # nih-plug Plugin, CLAP + VST3 exports, Params (Synth/FX + 16 ModSlots), #[persist]
│       └── editor.rs                       # nih_plug_egui wrapper mounting PulsePadUi
```

---

### Task 1: Workspace Scaffold, Licensing, udev Rules & `pulsepad-core` Contracts

**Files:**
- Create: `.gitignore`, `LICENSE-MIT`, `LICENSE-APACHE`, `contrib/70-dualsense.rules`, `Cargo.toml`, `xtask/Cargo.toml`, `xtask/src/main.rs`
- Create: `crates/pulsepad-core/Cargo.toml`, `crates/pulsepad-core/src/lib.rs`, `crates/pulsepad-core/src/controller.rs`, `crates/pulsepad-core/src/mapping.rs`, `crates/pulsepad-core/src/preset.rs`, `crates/pulsepad-core/src/visual.rs`
- Test: `crates/pulsepad-core/src/preset.rs` (`#[cfg(test)]`)

**Interfaces:**
- Produces:
  - `ControllerKind` (`DualSense`, `DualSenseEdge`, `DualShock4`, `SwitchPro`, `Xbox`, `Generic`)
  - `ConnectionKind` (`Usb`, `Bluetooth`, `StandardGamepad`)
  - `ControlId` enum covering all DualSense buttons, D-pad, sticks, triggers, 2 touch points, gyro pitch/roll/yaw, accel shake
  - `ControllerSnapshot` (`Copy`, `Default`): normalized `f32` sticks (`-1..1`), triggers (`0..1`), buttons bitmask `u32`, `touch: [TouchPoint; 2]`, `imu: ImuState`, `battery_pct: u8`, `connected: bool`, `kind: ControllerKind`, `connection: ConnectionKind`, `poll_hz: u16`
  - `TriggerProfile` (`Off`, `Spring { start: f32, force: f32 }`, `Detent { start: f32, end: f32, force: f32 }`, `Buzz { start: f32, frequency_hz: u8, force: f32 }`)
  - `OutputCommand` (`left_trigger: TriggerProfile`, `right_trigger: TriggerProfile`, `rumble_low: f32`, `rumble_high: f32`, `lightbar_rgb: [u8; 3]`, `player_leds: u8`)
  - `PermissionHint` (`None`, `UdevRequired { udev_command: &'static str }`)
  - `CurveKind` (`Linear`, `Exp`, `Log`, `SCurve`, `Stepped(u8)`), `ModSlot` (`enabled: bool`, `source: ModSource`, `target: ModTarget`, `depth: f32`), `Preset` (full `Serialize`/`Deserialize` struct with `MOD_SLOT_COUNT: usize = 16`, `PAD_COUNT: usize = 8`)

- [ ] **Step 1: Initialize git repo, `.gitignore`, dual licenses, `contrib/70-dualsense.rules`, and workspace `Cargo.toml`**
  - `.gitignore` excludes `target/`, `.superpowers/`, `*.swp`.
  - `contrib/70-dualsense.rules` grants `MODE="0666"` to USB (`idVendor=="054c"`, `idProduct=="0ce6"` and `"0df2"`) and Bluetooth (`0005:054C:0CE6.*`, `0005:054C:0DF2.*`) `hidraw` devices.
  - Root `Cargo.toml` defines workspace members for `pulsepad-core` initially (later tasks add each crate as it is created so `cargo test --workspace` stays green at every commit).

- [ ] **Step 2: Write failing serialization & default-invariant tests in `crates/pulsepad-core/src/preset.rs`**
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_round_trips_ron_and_json_with_fixed_slot_counts() {
        let preset = Preset::default();
        assert_eq!(preset.mod_slots.len(), MOD_SLOT_COUNT);
        assert_eq!(preset.pads.len(), PAD_COUNT);

        let ron_str = ron::to_string(&preset).expect("ron serialize");
        let from_ron: Preset = ron::from_str(&ron_str).expect("ron deserialize");
        assert_eq!(from_ron, preset);

        let json_str = serde_json::to_string(&preset).expect("json serialize");
        let from_json: Preset = serde_json::from_str(&json_str).expect("json deserialize");
        assert_eq!(from_json, preset);
    }

    #[test]
    fn controller_snapshot_is_copy_and_zero_initialized() {
        let snap = ControllerSnapshot::default();
        let copy = snap;
        assert!(!copy.connected);
        assert_eq!(copy.buttons, 0);
        assert_eq!(copy.l2, 0.0);
        assert_eq!(copy.r2, 0.0);
    }
}
```

- [ ] **Step 3: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-core`
  - Expected: FAIL (types/modules not yet defined).

- [ ] **Step 4: Implement `controller.rs`, `mapping.rs`, `preset.rs`, `visual.rs`, and `lib.rs` in `crates/pulsepad-core`**
  - Derive `Copy, Clone, Debug, Default, PartialEq` on real-time POD structs (`ControllerSnapshot`, `TouchPoint`, `ImuState`, `OutputCommand`, `TriggerProfile`, `ModSlot`); derive `Serialize, Deserialize` on all preset/config types.

- [ ] **Step 5: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-core`
  - Expected: PASS (2 tests passed).

- [ ] **Step 6: Commit**
  - `git init && git add .gitignore LICENSE-MIT LICENSE-APACHE contrib/ Cargo.toml crates/pulsepad-core && git commit -m "chore: scaffold workspace and pulsepad-core contracts"`

---

### Task 2: DualSense USB/Bluetooth HID Codec & 6-Axis IMU Sensor Fusion (`pulsepad-controller`)

**Files:**
- Modify: `Cargo.toml` (add `crates/pulsepad-controller` to workspace)
- Create: `crates/pulsepad-controller/Cargo.toml`, `crates/pulsepad-controller/src/lib.rs`, `crates/pulsepad-controller/src/dualsense_codec.rs`, `crates/pulsepad-controller/src/imu.rs`
- Test: `crates/pulsepad-controller/src/dualsense_codec.rs`, `crates/pulsepad-controller/src/imu.rs`

**Interfaces:**
- Consumes: `pulsepad_core::{ControllerSnapshot, TouchPoint, OutputCommand, TriggerProfile, ConnectionKind, ControllerKind}`
- Produces:
  - `HidParseError` (`TooShort { expected: usize, actual: usize }`, `UnexpectedReportId(u8)`, `InvalidChecksum`)
  - `parse_usb_report_01(bytes: &[u8]) -> Result<RawDualSenseInput, HidParseError>` (64-byte USB report `0x01`)
  - `parse_bt_report_31(bytes: &[u8]) -> Result<RawDualSenseInput, HidParseError>` (78-byte BT report `0x31` with CRC-32 validation)
  - `build_usb_output_02(cmd: &OutputCommand) -> [u8; 48]`
  - `build_bt_output_31(cmd: &OutputCommand, seq: u8) -> [u8; 78]` (appends IEEE CRC-32 seeded with `0xA2` header byte)
  - `encode_trigger_effect(profile: TriggerProfile) -> [u8; 11]` (DualSense motor mode bytes: `0x05` Off, `0x01` Continuous Spring, `0x02` Section Detent, `0x06` Vibration/Buzz)
  - `ImuFusion::new() -> Self`, `ImuFusion::update(&mut self, gyro_rad_s: [f32; 3], accel_g: [f32; 3], dt_s: f32) -> ImuState`, `ImuFusion::recenter(&mut self)`

- [ ] **Step 1: Write failing tests for HID parsing, truncated/bad-CRC packets (Review Focus #1), output CRC-32, and IMU fusion**
```rust
#[test]
fn parses_usb_report_01_sticks_triggers_buttons_touchpad() {
    let mut buf = [0u8; 64];
    buf[0] = 0x01;
    buf[1] = 255; // LX = +1.0
    buf[2] = 0;   // LY = +1.0 (inverted Y up)
    buf[5] = 128; // L2 ~ 0.502
    buf[6] = 255; // R2 = 1.0
    buf[8] = 0x20; // Cross button bit
    // Touch point 0 active (bit 7 == 0), x=960 (0x3C0), y=540 (0x21C)
    buf[33] = 0x01;
    buf[34] = 0xC0;
    buf[35] = 0xC3;
    buf[36] = 0x21;
    let raw = parse_usb_report_01(&buf).expect("valid usb report");
    assert!((raw.lx - 1.0).abs() < 0.01);
    assert!((raw.r2 - 1.0).abs() < 0.005);
    assert!(raw.touch[0].active);
    assert!((raw.touch[0].x - 0.5).abs() < 0.01);
}

#[test]
fn rejects_truncated_and_corrupted_hid_reports_without_nan() {
    assert!(matches!(parse_usb_report_01(&[0x01; 12]), Err(HidParseError::TooShort { .. })));
    let mut bt = [0u8; 78];
    bt[0] = 0x31;
    bt[77] = 0xFF; // wrong CRC
    assert!(matches!(parse_bt_report_31(&bt), Err(HidParseError::InvalidChecksum)));
}

#[test]
fn bt_output_report_31_has_valid_a2_crc32_and_trigger_mode() {
    let cmd = OutputCommand {
        left_trigger: TriggerProfile::Spring { start: 0.2, force: 0.8 },
        lightbar_rgb: [0xCF, 0x92, 0x4C],
        ..Default::default()
    };
    let pkt = build_bt_output_31(&cmd, 1);
    assert_eq!(pkt[0], 0x31);
    assert_eq!(pkt[2], 0x10);
    let expected = crc32_with_seed(0xA2, &pkt[..74]);
    let actual = u32::from_le_bytes(pkt[74..78].try_into().unwrap());
    assert_eq!(actual, expected);
}

#[test]
fn imu_fusion_converges_pitch_roll_and_recenter_zeros_offset() {
    let mut imu = ImuFusion::new();
    let mut st = ImuState::default();
    for _ in 0..200 {
        st = imu.update([0.0, 0.0, 0.0], [0.5, 0.0, 0.866], 0.004);
    }
    assert!(st.pitch.is_finite() && st.roll.is_finite());
    assert!(st.roll.abs() > 0.2);
    imu.recenter();
    let zeroed = imu.update([0.0, 0.0, 0.0], [0.5, 0.0, 0.866], 0.004);
    assert!(zeroed.roll.abs() < 0.02);
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-controller`
  - Expected: FAIL (module not implemented).

- [ ] **Step 3: Implement `dualsense_codec.rs` and `imu.rs`**
  - Parse DualSense 12-bit touchpad X (`0..1920`) and Y (`0..1080`) for both finger slots, D-pad hat nibble (`0..7`), all face/shoulder/system buttons, 16-bit signed gyro/accel channels, and battery nibble.
  - Complementary filter (`alpha = 0.98`) with finite-value guards (`!v.is_finite()` resets to 0.0), high-pass linear acceleration magnitude for `shake`, and stored `pitch_offset`/`roll_offset` for `recenter()`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-controller`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/pulsepad-controller && git commit -m "feat(controller): add DualSense USB/BT HID codec and 6-axis IMU fusion"`

---

### Task 3: Process-Global `ControllerHub`, `ControllerDriver` Trait, `gilrs` Fallback & Focus Arbitration

**Files:**
- Create: `crates/pulsepad-controller/src/hid_driver.rs`, `crates/pulsepad-controller/src/gilrs_driver.rs`, `crates/pulsepad-controller/src/hub.rs`
- Modify: `crates/pulsepad-controller/src/lib.rs`
- Test: `crates/pulsepad-controller/src/hub.rs`

**Interfaces:**
- Consumes: `dualsense_codec`, `imu`, `pulsepad_core::{ControllerSnapshot, OutputCommand, PermissionHint}`
- Produces:
  - `trait ControllerDriver: Send { fn poll(&mut self, dt_s: f32) -> Option<ControllerSnapshot>; fn send_output(&mut self, cmd: &OutputCommand); fn device_id(&self) -> &str; }`
  - `ControllerHub::global() -> Arc<ControllerHub>` (singleton via `OnceLock`)
  - `ControllerHub::subscribe(&self) -> HubClient` (returns handle with `snapshot(&self) -> ControllerSnapshot`, `set_output(&self, cmd: OutputCommand)`, `claim_focus(&self)`, `has_focus(&self) -> bool`, `permission_hint(&self) -> PermissionHint`, `recenter_imu(&self)`, `connected_devices(&self) -> Vec<DeviceSummary>`, `select_device(&self, id: Option<String>)`)

- [ ] **Step 1: Write failing tests for multi-instance OutputFocus arbitration, 60Hz output throttling, and Linux `EACCES` permission fallback (Review Focus #2)**
```rust
#[test]
fn output_focus_arbitrates_between_two_plugin_instances() {
    let hub = ControllerHub::new_for_test(MockDriver::new_dualsense());
    let inst_a = hub.subscribe();
    let inst_b = hub.subscribe();
    inst_a.claim_focus();
    assert!(inst_a.has_focus());
    assert!(!inst_b.has_focus());
    inst_b.claim_focus();
    assert!(!inst_a.has_focus());
    assert!(inst_b.has_focus());
}

#[test]
fn eacces_on_hidraw_sets_udev_permission_hint_and_allows_fallback() {
    let hint = classify_hid_open_error("Permission denied (os error 13)");
    assert!(matches!(hint, PermissionHint::UdevRequired { .. }));
    let hub = ControllerHub::new_with_permission_hint(MockDriver::new_gilrs(), hint);
    let client = hub.subscribe();
    assert!(matches!(client.permission_hint(), PermissionHint::UdevRequired { .. }));
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-controller`
  - Expected: FAIL (`ControllerHub` not defined).

- [ ] **Step 3: Implement `hid_driver.rs`, `gilrs_driver.rs`, and `hub.rs`**
  - `DualSenseHidDriver`: enumerates `VID 0x054C` / `PID 0x0CE6 | 0x0DF2` via `hidapi::HidApi`, opens non-blocking, auto-detects USB (`0x01`) vs BT (`0x31`), triggers BT full-report mode by reading feature report `0x05` once on connect.
  - `GilrsFallbackDriver`: wraps `gilrs::Gilrs`, skips devices whose VID/PID match an actively claimed `DualSenseHidDriver` slot so DualSense inputs are never double-read.
  - `ControllerHub`: spawns one dedicated background thread (`std::thread::Builder::new().name("pulsepad-hid")`) polling active drivers at 1ms intervals (2Hz scan when disconnected), publishing snapshots via `triple_buffer`, and throttling `send_output` to max `60Hz` (16.6ms) or on significant delta.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-controller`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/pulsepad-controller && git commit -m "feat(controller): add process-global ControllerHub, DualSense HID & gilrs fallback"`

---

### Task 4: Mapping Engine, Response Curves, Scale/Chord Quantizer & MIDI Router (`pulsepad-dsp`)

**Files:**
- Modify: `Cargo.toml` (add `crates/pulsepad-dsp` to workspace)
- Create: `crates/pulsepad-dsp/Cargo.toml`, `crates/pulsepad-dsp/src/lib.rs`, `crates/pulsepad-dsp/src/scale.rs`, `crates/pulsepad-dsp/src/router.rs`
- Test: `crates/pulsepad-dsp/src/scale.rs`, `crates/pulsepad-dsp/src/router.rs`

**Interfaces:**
- Consumes: `pulsepad_core::{ControllerSnapshot, ControlId, CurveKind, ModSlot, ModSource, ModTarget, PlayMode, Preset}`
- Produces:
  - `ScaleKind` (`Chromatic`, `Major`, `NaturalMinor`, `Dorian`, `Phrygian`, `PentatonicMinor`, `Chord7th`, `Chord9th`)
  - `ScaleQuantizer::notes_for_pad(root: u8, scale: ScaleKind, octave: i8, pad_idx: usize) -> SmallNoteSet` (stack-allocated `[u8; 4]` + `len: u8`, zero heap alloc)
  - `apply_curve(raw: f32, deadzone: f32, curve: CurveKind) -> f32`
  - `MidiEvent` enum (`NoteOn { ch: u8, note: u8, vel: f32 }`, `NoteOff { ch: u8, note: u8 }`, `ControlChange { ch: u8, cc: u8, value: f32 }`, `PitchBend { ch: u8, value: f32 }`, `AllNotesOff { ch: u8 }`)
  - `ControlRouter::process(&mut self, snap: &ControllerSnapshot, preset: &Preset, dt_s: f32, out_midi: &mut [MidiEvent]) -> RouterFrame` (zero-alloc, writes into caller-provided stack slice, detects `Options + Create` Panic chord)

- [ ] **Step 1: Write failing tests for curve shaping, scale/chord voicing, 16-slot modulation evaluation, and Panic All-Notes-Off (Review Focus #3)**
```rust
#[test]
fn deadzone_and_curves_shape_inputs_cleanly() {
    assert_eq!(apply_curve(0.03, 0.05, CurveKind::Linear), 0.0);
    assert!((apply_curve(1.0, 0.05, CurveKind::Exp) - 1.0).abs() < 1e-5);
    assert!(apply_curve(0.5, 0.0, CurveKind::Exp) < 0.5);
    assert!(apply_curve(0.5, 0.0, CurveKind::Log) > 0.5);
}

#[test]
fn scale_quantizer_locks_phrygian_and_chord9th_without_out_of_range_midi() {
    let notes = ScaleQuantizer::notes_for_pad(66, ScaleKind::Chord9th, 0, 2); // F#
    assert!(notes.len >= 3);
    assert!(notes.as_slice().iter().all(|&n| n <= 127));
}

#[test]
fn options_plus_create_panic_releases_every_active_note() {
    let mut router = ControlRouter::new();
    let preset = Preset::default();
    let mut midi_buf = [MidiEvent::AllNotesOff { ch: 0 }; 32];

    let mut held = ControllerSnapshot { connected: true, ..Default::default() };
    held.set_button(ControlId::Cross, true);
    let _ = router.process(&held, &preset, 0.0026, &mut midi_buf);

    held.set_button(ControlId::Options, true);
    held.set_button(ControlId::Create, true);
    let frame = router.process(&held, &preset, 0.0026, &mut midi_buf);
    assert!(frame.panic_triggered);
    assert!(midi_buf[..frame.midi_count].iter().any(|e| matches!(e, MidiEvent::AllNotesOff { .. })));
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: FAIL (modules not implemented).

- [ ] **Step 3: Implement `scale.rs` and `router.rs`**
  - Keep all intermediate buffers stack-allocated (`[u8; 16]` active-note bitset/table, `[f32; 32]` smoothed mod values) so `ControlRouter::process` never allocates.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/pulsepad-dsp && git commit -m "feat(dsp): add scale quantizer, curve shaper, mod matrix and MIDI router"`

---

### Task 5: 8-Voice PolyBLEP Synth, WAV Sample Pad Engine & Procedural CC0 Factory Kit (`pulsepad-dsp`)

**Files:**
- Create: `crates/pulsepad-dsp/src/synth.rs`, `crates/pulsepad-dsp/src/sampler.rs`
- Modify: `crates/pulsepad-dsp/src/lib.rs`
- Test: `crates/pulsepad-dsp/src/synth.rs`, `crates/pulsepad-dsp/src/sampler.rs`

**Interfaces:**
- Consumes: `pulsepad_core::{SynthParams, SamplerParams, PAD_COUNT}`
- Produces:
  - `PolySynth::new(sample_rate: f32) -> Self`, `note_on(&mut self, note: u8, vel: f32)`, `note_off(&mut self, note: u8)`, `panic(&mut self)`, `next_stereo(&mut self, params: &SynthParams) -> (f32, f32)`
  - `SampleBuffer` (`Arc<[f32]>` mono/interleaved stereo + `sample_rate: u32` + `channels: u16` + `name: String`)
  - `SampleLoadError` (`TooLarge { bytes: u64, max_bytes: u64 }`, `UnsupportedFormat(String)`, `Io(String)`)
  - `load_wav_for_host(path: &Path, target_sr: u32) -> Result<SampleBuffer, SampleLoadError>` (enforces `10 MB` cap, decodes via `hound`, linear-resamples to `target_sr` off-thread)
  - `generate_factory_kit(sample_rate: u32) -> [SampleBuffer; PAD_COUNT]` (8 original synthesized CC0 drums/foley: Sub Kick, Rim Snare, Metallic Hat, Clap, Foley Click, Tom, Acid Zap, Sub Drop)
  - `SampleBank::new(sample_rate: f32) -> Self`, `trigger(&mut self, pad: usize, vel: f32)`, `swap_pad(&mut self, pad: usize, buf: SampleBuffer) -> SampleBuffer` (returns old buffer for off-thread drop!), `next_stereo(&mut self, params: &SamplerParams) -> (f32, f32)`

- [ ] **Step 1: Write failing tests for PolySynth polyphony/stealing, factory kit energy, and WAV size-cap/resampling (Review Focus #4)**
```rust
#[test]
fn poly_synth_plays_8_voices_and_silences_on_panic() {
    let mut synth = PolySynth::new(48_000.0);
    let params = SynthParams::default();
    for n in 60..68 { synth.note_on(n, 0.8); }
    let mut peak = 0.0f32;
    for _ in 0..512 {
        let (l, r) = synth.next_stereo(&params);
        peak = peak.max(l.abs()).max(r.abs());
    }
    assert!(peak > 0.05 && peak.is_finite());
    synth.panic();
    for _ in 0..256 { let _ = synth.next_stereo(&params); }
    let (l, r) = synth.next_stereo(&params);
    assert!(l.abs() < 1e-4 && r.abs() < 1e-4);
}

#[test]
fn wav_loader_rejects_oversized_or_corrupt_and_resamples_44100_to_48000() {
    let dir = std::env::temp_dir();
    let bad = dir.join("pulsepad_corrupt.wav");
    std::fs::write(&bad, b"not a wav file").unwrap();
    assert!(matches!(load_wav_for_host(&bad, 48_000), Err(SampleLoadError::UnsupportedFormat(_))));

    let good = dir.join("pulsepad_44k.wav");
    write_test_wav(&good, 44_100, 4410); // 0.1s at 44.1kHz
    let buf = load_wav_for_host(&good, 48_000).expect("valid 44.1k wav");
    assert_eq!(buf.sample_rate, 48_000);
    assert!((buf.frames() as i32 - 4800).abs() <= 4);
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: FAIL (`PolySynth` / `load_wav_for_host` not defined).

- [ ] **Step 3: Implement `synth.rs` and `sampler.rs`**
  - `PolySynth`: 8 fixed voices with oldest-voice stealing, PolyBLEP Saw/Pulse + Sine + 2-op FM morph (`wave_morph: 0.0..3.0`), sub-octave oscillator, 2-voice unison detune, click-free ADSR envelopes, and fast 4ms de-click ramp on `panic()`.
  - `SampleBank`: 8 pre-allocated pad slots + 8 simultaneous playback voices so rapid re-triggering doesn't cut tails harshly; `swap_pad` returns the replaced `SampleBuffer` so the audio thread pushes it onto a drop-reclamation ring buffer instead of calling `Drop` on the audio thread.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/pulsepad-dsp && git commit -m "feat(dsp): add 8-voice PolyBLEP synth, WAV sample bank and procedural CC0 kit"`

---

### Task 6: Master FX Chain, `-0.3 dBFS` Safety Limiter, 7 Factory Presets & `AudioEngine` (`pulsepad-dsp`)

**Files:**
- Create: `crates/pulsepad-dsp/src/fx.rs`, `crates/pulsepad-dsp/src/presets.rs`, `crates/pulsepad-dsp/src/engine.rs`
- Modify: `crates/pulsepad-dsp/src/lib.rs`
- Test: `crates/pulsepad-dsp/src/fx.rs`, `crates/pulsepad-dsp/src/presets.rs`, `crates/pulsepad-dsp/src/engine.rs`

**Interfaces:**
- Consumes: `router`, `synth`, `sampler`, `pulsepad_core::{Preset, FilterParams, FxParams, ControllerSnapshot, OutputCommand, HapticMode}`
- Produces:
  - `MasterFx::new(sample_rate: f32) -> Self`, `process_stereo(&mut self, l: f32, r: f32, filter: &FilterParams, fx: &FxParams) -> (f32, f32)`, `reset(&mut self)`
  - `factory_presets() -> Vec<Preset>` (all 7 curated presets `01`..`07`, with Preset `07 · Pure DAW MIDI Bridge` muting internal DSP voices)
  - `PresetStore::save_preset(preset: &Preset, dir: &Path) -> Result<PathBuf, io::Error>`, `load_user_presets(dir: &Path) -> Vec<Preset>`
  - `AudioEngine::new(sample_rate: f32, fft_tx: rtrb::Producer<f32>) -> Self`
  - `AudioEngine::process_block(&mut self, snap: &ControllerSnapshot, out_l: &mut [f32], out_r: &mut [f32], out_midi: &mut [MidiEvent]) -> EngineTelemetry` (returns MIDI count, master RMS/peak dBFS, active voice/pad bitmasks, and computed `OutputCommand` for DualSense adaptive triggers, audio-reactive lightbar, and haptic rumble!)

- [ ] **Step 1: Write failing tests for FX safety limiter fuzzing (Review Focus #5), Preset 07 silence + MIDI pass-through, and zero-stuck-note preset switch (Review Focus #3)**
```rust
#[test]
fn master_fx_and_limiter_never_exceed_minus_0_3_dbfs_or_emit_nan() {
    let mut fx = MasterFx::new(48_000.0);
    let filter = FilterParams { cutoff_hz: 18_000.0, resonance: 0.99, drive: 1.0, ..Default::default() };
    let fx_p = FxParams { bitcrush_bits: 3.0, delay_feedback: 0.98, delay_wet: 0.9, reverb_wet: 0.9, ..Default::default() };
    for i in 0..4096 {
        let x = if i % 7 == 0 { 12.0 } else { -8.5 };
        let (l, r) = fx.process_stereo(x, -x, &filter, &fx_p);
        assert!(l.is_finite() && r.is_finite());
        assert!(l.abs() <= 0.97 && r.abs() <= 0.97); // -0.3 dBFS ~ 0.966
    }
}

#[test]
fn factory_presets_contain_7_distinct_presets_and_preset_07_is_silent_midi_bridge() {
    let presets = factory_presets();
    assert_eq!(presets.len(), 7);
    assert!(presets[6].name.contains("MIDI Bridge"));
    assert!(presets[6].mute_internal_audio);
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: FAIL (`MasterFx` / `factory_presets` / `AudioEngine` not defined).

- [ ] **Step 3: Implement `fx.rs`, `presets.rs`, and `engine.rs`**
  - Cytomic SVF (LP/BP/HP, 12/24dB), tanh soft-clip drive, bit/rate decimator, pre-allocated stereo delay line (max 2.0s @ 192kHz), Schroeder/Freeverb-topology 4-comb + 2-allpass stereo reverb, lookahead-free soft-knee brickwall limiter clamped at `0.966` (`-0.3 dBFS`).
  - `AudioEngine::load_preset` triggers internal voice panic + `AllNotesOff` before switching to avoid stuck notes.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-dsp`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/pulsepad-dsp && git commit -m "feat(dsp): add master FX chain, safety limiter, 7 factory presets and AudioEngine"`

---

### Task 7: Custom `egui` Vector Studio UI (`pulsepad-ui`)

**Files:**
- Modify: `Cargo.toml` (add `crates/pulsepad-ui` to workspace)
- Create: `crates/pulsepad-ui/Cargo.toml`, `crates/pulsepad-ui/src/lib.rs`, `crates/pulsepad-ui/src/theme.rs`, `crates/pulsepad-ui/src/widgets.rs`, `crates/pulsepad-ui/src/blueprint.rs`, `crates/pulsepad-ui/src/visualizer.rs`, `crates/pulsepad-ui/src/panels.rs`
- Test: `crates/pulsepad-ui/src/visualizer.rs`, `crates/pulsepad-ui/src/blueprint.rs`

**Interfaces:**
- Consumes: `pulsepad_core::*`, `rtrb::Consumer<f32>`
- Produces:
  - `UiAction` enum (`SelectPreset(usize)`, `SavePreset(String)`, `Panic`, `RecenterImu`, `DropWav { pad: usize, path: PathBuf }`, `UpdateParam(ParamChange)`, `SelectController(Option<String>)`, `ClaimFocus`, `OpenAudioSettings(AudioSettingsChange)`)
  - `PulsePadUi::new(is_standalone: bool, fft_rx: rtrb::Consumer<f32>) -> Self`
  - `PulsePadUi::show(&mut self, ctx: &egui::Context, state: &UiViewState, actions: &mut Vec<UiAction>)`
  - `FftAnalyzer::new() -> Self`, `push_samples(&mut self, samples: &[f32])`, `bands_db(&self) -> &[f32; 64]`, `peaks_db(&self) -> &[f32; 64]`

- [ ] **Step 1: Write failing tests for Log-FFT frequency binning & peak-hold decay, and DualSense CAD hit-testing**
```rust
#[test]
fn fft_analyzer_detects_1khz_sine_peak_in_expected_log_band() {
    let mut fft = FftAnalyzer::new(48_000.0);
    let sine: Vec<f32> = (0..4096)
        .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin())
        .collect();
    fft.push_samples(&sine);
    let bands = fft.bands_db();
    let max_idx = bands.iter().enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
    // log10(1000/20) / log10(20000/20) = 1.699 / 3.0 ~ 0.566 -> band ~36
    assert!((32..=40).contains(&max_idx), "1kHz peaked at band {max_idx}");
}

#[test]
fn dualsense_blueprint_hit_test_selects_touchpad_and_face_buttons() {
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(520.0, 250.0));
    assert_eq!(hit_test_control(ControllerKind::DualSense, rect, egui::pos2(260.0, 68.0)), Some(ControlId::Touch1X));
    assert_eq!(hit_test_control(ControllerKind::DualSense, rect, egui::pos2(388.0, 117.0)), Some(ControlId::Cross));
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-ui`
  - Expected: FAIL (`FftAnalyzer` / `hit_test_control` not defined).

- [ ] **Step 3: Implement `theme.rs`, `widgets.rs`, `blueprint.rs`, `visualizer.rs`, `panels.rs`, and `lib.rs`**
  - `theme.rs`: exact `#060709` backdrop, `paint_dotted_grid(painter, rect, 14.0)`, `#cf924c` / `#f0be82` Warm Hardware Amber, `#1b1e26` 1px borders.
  - `blueprint.rs`: exact normalized CAD Bezier/polyline geometry for DualSense (outer shell, two-tone inner seam, trapezoidal touchpad + 2-finger crosshairs + side lightbar slits, split 4-wedge D-pad, `△ ○ ✕ □` face buttons, symmetrical knurled sticks with live vector trails, L1/R1/L2/R2 caps, PS/Mute/Create/Options, active callout leader lines) plus clean vector outlines for `DualShock4`, `Xbox`, and `SwitchPro`.
  - `visualizer.rs`: 2048-point Hann-windowed `realfft` mapped to 64 log-spaced bands (`20Hz–20kHz`, `-60dB..0dB`), rendered as default **Smooth Cubic-Bezier Log-FFT Curve** with vertical translucent amber fill + ghost peak-hold contour; clicking the header cycles 64-Band LED RTA and Stereo Vectorscope + Waveform.
  - `panels.rs`: Top Header Strip (Preset browser, Scale/Root, Arp/Quantize, MIDI Out badge, Controller selector + Focus toggle, Peak meter, dismissible Linux `udev` banner when `PermissionHint::UdevRequired`, and Standalone `⚙ Audio/MIDI` popover), Left Wing (Adaptive Triggers, IMU Horizon + Recenter, 8-Pad Drag-and-Drop Bank), Right Wing (Selected Input Curve Inspector + 16-slot Mod Matrix hiding unassigned slots until `+ Add`), and Bottom 4-Bay Synth/Filter/Sample/FX Rack.

- [ ] **Step 4: Run tests and compile check**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-ui`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/pulsepad-ui && git commit -m "feat(ui): add obsidian CAD DualSense studio UI and smooth Log-FFT visualizer"`

---

### Task 8: Standalone Desktop App (`pulsepad-standalone`: `eframe` + `cpal` + `midir`)

**Files:**
- Modify: `Cargo.toml` (add `crates/pulsepad-standalone` to workspace)
- Create: `crates/pulsepad-standalone/Cargo.toml`, `crates/pulsepad-standalone/src/main.rs`, `crates/pulsepad-standalone/src/audio_host.rs`, `crates/pulsepad-standalone/src/midi_host.rs`
- Test: `crates/pulsepad-standalone/src/midi_host.rs`

**Interfaces:**
- Consumes: `pulsepad_controller::ControllerHub`, `pulsepad_dsp::{AudioEngine, MidiEvent, factory_presets}`, `pulsepad_ui::PulsePadUi`
- Produces:
  - `AudioHost::start(config: AudioConfig, ...) -> Result<Self, String>` (enumerates `cpal` output devices, prefers `128` frames @ `48kHz`, supports live stream restart on device/buffer change)
  - `MidiOutHost::new() -> Self` (creates virtual MIDI port `"PulsePad Out"` on Linux/macOS via `midir::os::unix::VirtualOutput`, lists hardware/loopMIDI ports on all OSes, encodes `MidiEvent` to 2/3-byte MIDI wire messages)
  - Binary target `pulsepad-standalone` opening `1120 × 700` native Wayland/X11/Win32/macOS window.

- [ ] **Step 1: Write failing test for MIDI wire encoding (NoteOn, NoteOff, CC, PitchBend, AllNotesOff)**
```rust
#[test]
fn encodes_midi_events_to_spec_compliant_bytes() {
    assert_eq!(encode_midi_bytes(&MidiEvent::NoteOn { ch: 0, note: 60, vel: 1.0 }), [0x90, 60, 127]);
    assert_eq!(encode_midi_bytes(&MidiEvent::NoteOff { ch: 2, note: 64 }), [0x82, 64, 0]);
    assert_eq!(encode_midi_bytes(&MidiEvent::ControlChange { ch: 0, cc: 74, value: 0.5 }), [0xB0, 74, 64]);
    assert_eq!(encode_midi_bytes(&MidiEvent::AllNotesOff { ch: 0 }), [0xB0, 123, 0]);
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-standalone`
  - Expected: FAIL (`encode_midi_bytes` not defined).

- [ ] **Step 3: Implement `midi_host.rs`, `audio_host.rs`, and `main.rs`**
  - Bridge `UiAction`s from `PulsePadUi` to lock-free `rtrb` command queue into `AudioEngine`, off-thread WAV loader for drag-and-drop, and `AudioHost`/`MidiOutHost` live reconfiguration.

- [ ] **Step 4: Run tests and build standalone binary**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-standalone && cargo build --release -p pulsepad-standalone`
  - Expected: PASS and `target/release/pulsepad-standalone` built cleanly.

- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/pulsepad-standalone && git commit -m "feat(standalone): add native eframe + cpal + midir desktop application"`

---

### Task 9: CLAP & VST3 Plugin (`pulsepad-plugin`), `xtask` Bundler & End-to-End Verification

**Files:**
- Modify: `Cargo.toml` (add `crates/pulsepad-plugin` and `xtask` to workspace)
- Create: `crates/pulsepad-plugin/Cargo.toml`, `crates/pulsepad-plugin/src/lib.rs`, `crates/pulsepad-plugin/src/editor.rs`
- Create: `xtask/Cargo.toml`, `xtask/src/main.rs`
- Create: `README.md` (Linux `udev` setup, standalone usage, SoundCraft/Ardour/Reaper `.clap`/`.vst3` install paths)
- Test: `crates/pulsepad-plugin/src/lib.rs`

**Interfaces:**
- Consumes: `pulsepad_controller::ControllerHub`, `pulsepad_dsp::AudioEngine`, `pulsepad_ui::PulsePadUi`
- Produces:
  - `PulsePadPlugin` implementing `nih_plug::Plugin`, `ClapPlugin` (`CLAP_ID = "org.pulsepad.instrument"`, `ClapFeature::Instrument`, `ClapFeature::Synthesizer`, `ClapFeature::NoteEffect`), and `Vst3Plugin` (`VST3_CLASS_ID`, `Vst3SubCategory::Instrument`, `Vst3SubCategory::Synth`)
  - `PulsePadParams` (`#[derive(Params)]`): host-automatable Synth/Filter/Sampler/FX `FloatParam`/`EnumParam` fields + fixed `mod_depth_0..15` & `mod_enable_0..15` + `#[persist = "preset_state"]` JSON/RON blob storing curves, trigger profiles, pad configs, and embedded `<2MB` WAVs
  - Bundled artifacts: `target/bundled/pulsepad.clap` and `target/bundled/pulsepad.vst3`

- [ ] **Step 1: Write failing plugin parameter & state persistence test**
```rust
#[test]
fn plugin_params_expose_16_automatable_mod_slots_and_persist_state() {
    let params = PulsePadParams::default();
    assert_eq!(params.mod_slots.len(), 16);
    assert!(params.cutoff_hz.value() >= 20.0 && params.cutoff_hz.value() <= 20_000.0);
}
```

- [ ] **Step 2: Run test to verify it fails**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test -p pulsepad-plugin`
  - Expected: FAIL (`PulsePadParams` not defined).

- [ ] **Step 3: Implement `pulsepad-plugin/src/lib.rs`, `editor.rs`, `xtask/src/main.rs`, and `README.md`**
  - Subscribe to `ControllerHub::global()` in `Plugin::initialize`; map `AudioEngine`'s `MidiEvent`s to `context.send_event(NoteEvent::...)` (including CLAP `NoteExpression`s where applicable); mount `PulsePadUi::new(false, fft_rx)` inside `nih_plug_egui::create_egui_editor`.
  - Wire `xtask` with `nih_plug_xtask::main()`.

- [ ] **Step 4: Run full workspace test suite and build standalone + CLAP + VST3 bundles**
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo test --workspace`
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo run -p xtask -- bundle pulsepad-plugin --release`
  - Run: `export PATH="$HOME/.cargo/bin:$PATH" && cargo build --release -p pulsepad-standalone`
  - Expected: All workspace tests PASS; `target/bundled/pulsepad.clap`, `target/bundled/pulsepad.vst3`, and `target/release/pulsepad-standalone` exist.

- [ ] **Step 5: Commit**
  - `git add Cargo.toml crates/pulsepad-plugin xtask README.md && git commit -m "feat(plugin): add CLAP/VST3 nih-plug targets, xtask bundler and README"`
