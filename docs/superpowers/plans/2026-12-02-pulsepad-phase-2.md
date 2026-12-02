# PulsePad Phase 2 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every visible control work, add the missing sound features, remember the user's choices, and prepare a release.

**Architecture:** New settings live in `Preset`, so they reach the engine through the existing `EngineCommand::UpdateParams` path. Pad changes (mouse, latch) edit a copy of the controller snapshot before it reaches the router. App settings and sample files are handled only by the standalone app, never on the audio thread.

**Tech Stack:** Rust 2021, egui 0.34, cpal 0.17, midir 0.10, nice-plug 0.1, RON. One new dependency: `sha2 = "0.10"` (Task 10).

**Spec:** `docs/superpowers/specs/2026-12-02-gamepad-audio-controller-design.md`

## Global Constraints

- Work on branch `pulsepad`, starting at `da80e67` or later. Do not push, merge or publish.
- Before each cargo command: `export PATH="$HOME/.cargo/bin:$PATH"`.
- Audio thread (`process_block` and everything it calls): no allocation, locks, or file access.
- Old preset files and old plugin projects must still load. Every new saved field needs a serde default that keeps today's sound.
- Add new `ModTarget` variants only at the end. Plugin projects store their index.
- Clean up every value read from a file: reject NaN, clamp ranges, limit list lengths.
- Master limit stays at -0.3 dBFS (`LIMIT = 0.966`).
- Amber is only for active or live things.
- **Done-line:** `cargo fmt --all --check && cargo test --workspace --no-default-features && cargo check --workspace`
- In each task, write the named tests and see them fail before implementing. "Verify and commit" means: run the done-line, then commit with the given message plus a `Co-Authored-By` line for the executing model.

## Review Focus

1. **A pad click shorter than one audio block** must still make a sound (Task 1).
2. **Unplugging the controller with Latch on** must not leave notes stuck (Task 5).
3. **A saved audio or MIDI device that is gone** must fall back without losing the saved choice (Task 9).
4. **A damaged or hostile preset file** (NaN, huge lists, a path in place of a hash) must not crash or read other files (Tasks 4, 10).
5. **Panic during arpeggio or stutter** must silence both and send balanced MIDI (Tasks 5, 6).

## Not in this plan

14-bit MIDI CC, MPE, CLAP note expressions, arpeggio from sticks, macOS signing, and sample files in presets saved from the plugin.

## File map

| File | Change |
|---|---|
| `crates/pulsepad-core/src/preset.rs`, `mapping.rs` | New saved fields and targets |
| `crates/pulsepad-dsp/src/performance.rs` (new) | `PadLatch`, `Arp` |
| `crates/pulsepad-dsp/src/stutter.rs` (new) | `Stutter` |
| `crates/pulsepad-dsp/src/{engine,router,fx,sampler,presets}.rs` | Use the new parts |
| `crates/pulsepad-ui/src/{state,bridge,panels,blueprint}.rs` | Controls and drawing |
| `crates/pulsepad-standalone/src/settings.rs`, `sample_library.rs` (new) | Saved settings and samples |
| `crates/pulsepad-plugin/src/{params,actions,shared,worker,lib}.rs` | Plugin wiring |

Paths below leave out the leading `crates/`.

---

# Phase A: Quick fixes

### Task 1: Clicking a pad plays it

**Files:** Modify `pulsepad-dsp/src/{engine,router}.rs`; `pulsepad-ui/src/{state,panels}.rs` and the `UiLocal` definition; `pulsepad-standalone/src/app.rs`; `pulsepad-plugin/src/{actions,shared,worker}.rs`. Tests go beside the code.

**Interfaces:**
- Produces: `EngineCommand::Audition { pad: usize, down: bool }`, `UiAction::AuditionPad { pad: usize, down: bool }` (replaces `AuditionPad(usize)`), `Msg::Audition { pad: usize, down: bool }`, and `AudioEngine::effective_snapshot(&mut self, snap: &ControllerSnapshot, frames: usize) -> ControllerSnapshot`.

- [ ] **Step 1: Write failing engine tests**
  - `audition_plays_without_a_controller`: disconnected snapshot, `Audition{pad:4,down:true}` on preset 01. Assert peak > 0.01 and a NoteOn within 10 blocks; after `down:false`, a matching NoteOff.
  - `audition_down_and_up_in_one_block_still_sounds`: send both before one block. Assert one NoteOn, then one NoteOff within 100 ms.
  - `audition_ends_on_panic_and_preset_change`: `pad_mask == 0` afterwards and it does not retrigger.
  - `audition_ignores_bad_pad`: pad 99 does nothing.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features audition`. Expect a compile failure.
- [ ] **Step 3: Implement in the engine.** Store `audition: u8` and `audition_hold: [u32; 8]` (samples). Down sets the bit and a hold of `0.05 * sr`. Up takes effect once the hold reaches 0. If `audition != 0`, start from the real snapshot (or `default()` if disconnected), turn on the matching `PAD_BUTTONS` bits (make that constant visible to the engine), and set `connected = true`. Use the effective snapshot for the router and for `last_buttons`. Both kinds of panic, and preset change, clear it.
- [ ] **Step 4: Implement in the UI.** Add `UiLocal::audition: Option<usize>`. Send down when a pad first has `is_pointer_button_down_on()`. Send up when that stops or the window loses focus. Add a UI test in the style of the existing PANIC click test: press then release gives exactly one down and one up.
- [ ] **Step 5: Wire both hosts.** Standalone queues the command. Plugin sends `Msg::Audition`, and its worker queues it. Add one test for each.
- [ ] **Step 6: Verify and commit** `feat: play pads by clicking them`

### Task 2: Make quiet presets louder

**Files:** Modify `pulsepad-core/src/preset.rs`, `pulsepad-dsp/src/{engine,presets}.rs`.

**Interfaces:** Produces `Preset::output_gain: f32` (default 1.0, clamped 0.0..=8.0 in `normalized()` and the engine; NaN becomes 1.0).

- [ ] **Step 1: Write failing tests**
  - `factory_presets_are_audible`: presets 01-06, Cross held (03 also has its drone), render 6 s, measure peak over the last 2 s. For presets where Cross is a sampler pad, retrigger it every 0.5 s. Assert peak in 0.15..=0.97.
  - `old_preset_without_output_gain_loads_as_1`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features audible`. Expect failure.
- [ ] **Step 3: Implement.** Multiply `(l, r)` by the gain just before `fx.process_stereo`. Start with 03 = 6.0 and 06 = 2.0. Change only the gains of presets that fail.
- [ ] **Step 4: Verify and commit** `fix: raise quiet factory presets`

### Task 3: Prove every knob changes the sound

**Files:** Create `pulsepad-standalone/tests/knobs.rs`. Modify only code that a failing knob points to.

- [ ] **Step 1: Write test** `every_rack_control_changes_audio`. Use one table row per control in `panels::rack`: a base preset that makes it audible, and a `ParamChange`. Use Cross as a Synth pad, or a Sampler pad for Start and Pitch. Render 2 s before and after `apply_param`; assert RMS of the difference > 1e-4. Delay rows set `delay_wet = 0.5`; Decay sets `sustain = 0.2`; Release lets go of Cross after 1 s. Haptics has no sound, so assert that `EngineTelemetry::output` rumble changes.
- [ ] **Step 2: Run** `cargo test -p pulsepad-standalone --no-default-features --test knobs`. Fix each failing control at its cause. If all pass at once, that is a valid result: say so in the report.
- [ ] **Step 3: Verify and commit** `test: check that every knob changes the sound`

---

# Phase B: Controls that do nothing

### Task 4: Response curve, deadzone and smoothing

**Files:** Modify `pulsepad-core/src/{mapping,preset,lib}.rs`, `pulsepad-dsp/src/router.rs`, `pulsepad-ui/src/{bridge,panels}.rs` and the `UiLocal` definition.

**Interfaces:**
- Produces in `mapping.rs`: `ControlShape { curve: CurveKind, deadzone: f32, smoothing_ms: f32 }` (defaults Linear, 0, 0), `ControlShape::shape(&self, x: f32) -> f32` (no smoothing), `ModSource::control(self) -> Option<ControlId>` (same names; `None` for `None`).
- Produces `Preset::control_shapes: Vec<(ControlId, ControlShape)>` and `Preset::shape_for(&self, ControlId) -> ControlShape`.

- [ ] **Step 1: Write failing tests**
  - Core: deadzone 0.2 gives `shape(0.2)==0`, `shape(1.0)==1`, `shape(0.6)==0.5` (within 1e-5); Exp keeps the sign (`shape(-0.5)==-0.25`); NaN gives 0.
  - Core: `normalized()` clamps deadzone 0..=0.5 and smoothing 0..=200, replaces NaN by 0, keeps the last entry per control, and keeps at most 31.
  - Router: L2 = 0.1 with deadzone 0.2 gives Volume modulation 0.
  - Router: a 0-to-1 step with 100 ms smoothing is 0.55..=0.70 after 100 ms.
  - Bridge: the three `Control*` changes update the preset and return true.
- [ ] **Step 2: Implement.** Order: deadzone, curve, then one-pole smoothing (`alpha = 1 - exp(-dt / tau)`) stored per `ModSource` in `[f32; 15]` on the router. 0 ms means no smoothing. Reset it on preset change, but not on `UpdateParams`. Update the existing test `unbacked_params_do_not_touch_the_preset`.
- [ ] **Step 3: UI.** Read values from `st.preset`; delete `UiLocal::{curves, deadzone, smoothing_ms}`. Editing a stick changes both axes. Editing the touchpad changes all four touch axes. Hide deadzone and smoothing for buttons, and hide curve for buttons that are not pads.
- [ ] **Step 4: Verify and commit** `feat: make response curves, deadzone and smoothing work`

### Task 5: Latch and arpeggiator

**Files:** Create `pulsepad-dsp/src/performance.rs`. Modify `pulsepad-core/src/{preset,lib}.rs`, `pulsepad-dsp/src/{engine,router,presets,lib}.rs`, `pulsepad-ui/src/{state,bridge,panels}.rs`, `pulsepad-standalone/src/app.rs`, `pulsepad-plugin/src/{params,actions,worker,lib,shared,editor}.rs`.

**Interfaces:**
- Consumes: `effective_snapshot` (Task 1).
- Produces in `preset.rs`: `Preset::latch: bool` (default false) and `Preset::arp: ArpParams { enabled: bool, bpm: f32, division: ArpDivision, pattern: ArpPattern, gate: f32, octaves: u8 }`. Defaults: false, 120, Sixteenth, Up, 0.5, 1. Ranges: bpm 40..=300, gate 0.1..=0.95, octaves 1..=3. `ArpDivision`: Quarter, Eighth, Sixteenth. `ArpPattern`: Up, Down, UpDown (end notes are not repeated).
- Produces `PadLatch::apply(&mut self, buttons: u32, preset: &Preset) -> u32`, `PadLatch::clear(&mut self)`.
- Produces `Arp::step(&mut self, pool: &[u8], p: &ArpParams, bpm: f32, dt: f32) -> ArpFrame { off: Option<u8>, on: Option<u8> }`, `Arp::clear(&mut self) -> Option<u8>`.
- Produces `RouterFrame::{arp_on: Option<u8>, arp_off: Option<u8>}`, `AudioEngine::set_host_tempo(&mut self, bpm: Option<f32>)`.
- Produces `ParamChange::{ArpEnabled(bool), ArpBpm(f32), ArpDivision(ArpDivision), ArpPattern(ArpPattern), ArpGate(f32), ArpOctaves(u8)}`. In the plugin these and Latch edit the saved preset; they are not automation parameters.

- [ ] **Step 1: Write failing tests**
  - Latch: press and release keeps the note; pressing again ends it. Sampler pads never latch. Turning Latch off, Panic, preset change, and controller disconnect each end all latched notes, with NoteOn count equal to NoteOff count.
  - `arp_up_order`: pool 60, 64, 67 and octaves 2 plays 60, 64, 67, 72, 76, 79, 60.
  - `arp_rate`: 120 bpm Sixteenth gives 8 +/- 1 notes per second over 10 s, with block sizes 64 and 1024.
  - `arp_midi_balanced`: each NoteOn has one NoteOff after letting go, after Panic mid-note, after turning ARP off, and when a `Both` pad holds the same note. A full MIDI buffer delays a NoteOff; it is never lost.
  - `host_tempo_overrides_preset_bpm`; NaN tempo is ignored.
- [ ] **Step 2: Implement Latch** inside `effective_snapshot`, after audition. It toggles on a rising edge, for pads with role Synth or Both. Clear it when the controller goes from connected to disconnected.
- [ ] **Step 3: Implement Arp in the router.** When on, only `Synth` pads feed the pool (fixed array of 32, sorted, no duplicates) and skip `start_pad`. Both and Sampler pads act as before. Do one step per block at most and carry leftover time so tempo does not drift. The first note starts at once. Send Off before On. Do not send NoteOn if the note is already active; then Arp does not own it and must not send its NoteOff. `release_pad` keeps a note that Arp owns. Velocity 0.8. The engine uses `acquire_note` and `release_note`. `pad_mask` also shows pads feeding Arp. `flush_all` clears Arp.
- [ ] **Step 4: Presets and hosts.** Preset 05: enabled, 125 bpm, Sixteenth, Up, gate 0.5, octaves 1. `QuantizeLatch` now sets `Preset::latch` in both hosts; delete every separate `quantize_latch` field (UI state, standalone, plugin) and change the header label to `LATCH`. The plugin passes `context.transport().tempo` each block.
- [ ] **Step 5: UI.** Bay 01 gets an ARP chip, division chips, pattern chips, and sliders BPM, Gate, Octaves. Show all but the chip only when ARP is on. Run the existing layout tests at 960x600.
- [ ] **Step 6: Verify and commit** `feat: add latch and arpeggiator`

---

# Phase C: Missing sound features

### Task 6: Real stutter

**Files:** Create `pulsepad-dsp/src/stutter.rs`. Modify `pulsepad-core/src/mapping.rs`, `pulsepad-dsp/src/{engine,router,presets,lib}.rs`, the plugin's `MOD_TARGETS` and its coverage test, the UI target list, and the README MIDI table.

**Interfaces:**
- Consumes: the arp tempo and `set_host_tempo` (Task 5).
- Produces `ModTarget::Stutter` (after `Pan`, CC 22) and `Stutter::{new(sr: f32), tick(&mut self, l: f32, r: f32, amount: f32, loop_s: f32) -> (f32, f32), reset(&mut self)}`.

- [ ] **Step 1: Write failing tests**
  - Amount 0 returns the input exactly.
  - Amount 1 repeats: output at `t` and `t + loop` differ by < 1e-3, away from the 3 ms joins.
  - Largest sample-to-sample jump on a 100 Hz sine stays < 0.1 when entering, looping and leaving.
  - NaN amount acts as 0. Panic and preset change stop it.
- [ ] **Step 2: Implement.** Keep 1.5 s of stereo history, allocated in `new`. Start above 0.5, stop below 0.3, stay on at least 0.25 s. While on, loop the latest `loop_s = 60 / bpm / 4` seconds (clamped 0.02..=1.4) and stop recording. Use 3 ms crossfades. Run it just before `fx.process_stereo`, after `output_gain`. `bpm` is the host tempo, else `preset.arp.bpm`.
- [ ] **Step 3: Update tables:** `mod_target_index`, `MIDI_TARGETS` (14), CC docs, unique-CC count 13. Preset 04: change `Shake -> DelayWet 0.8` to `Shake -> Stutter 1.0`.
- [ ] **Step 4: Verify and commit** `feat: add stutter effect`

### Task 7: Reverb size, punch and balance

**Files:** Modify `pulsepad-core/src/{mapping,preset}.rs`, `pulsepad-dsp/src/{fx,sampler,engine,router,presets}.rs`, `pulsepad-ui/src/{state,bridge,panels}.rs`, `pulsepad-plugin/src/params.rs`, `pulsepad-standalone/tests/knobs.rs`, README MIDI table.

**Interfaces:** Produces `FxParams::reverb_size` (0..=1, default 0.5), `SamplerParams::{punch (0..=1, default 0), balance (-1..=1, default 0)}`, `ModTarget::ReverbSize` (after Stutter, CC 23), `ParamChange::{ReverbSize, SamplerPunch, SamplerBalance}(f32)`, and plugin `FloatParam`s with ids `rev_size`, `smp_punch`, `smp_bal` (checked: not in use).

- [ ] **Step 1: Write failing tests**
  - Reverb tail energy 1-2 s after a click rises across size 0, 0.5, 1, and stays finite for 30 s at size 1.
  - Size 0.5 equals today's output: feedback is `0.70 + 0.28 * size`, which is 0.84. Compare within 1e-4.
  - Punch 1 makes the first 10 ms at least 1.8 times louder (RMS) than punch 0; after 150 ms they match within 1%.
  - Balance -1 silences the sampler, +1 silences the synth, 0 changes nothing.
  - An old `SamplerParams` without the new fields loads.
  - Add the three knobs to the Task 3 table. Plugin params round-trip.
- [ ] **Step 2: Implement.** Punch gain is `1 + 2 * punch * exp(-t / 0.015)` with `t` since the voice started. Raise the sampler output clamp from +/-1 to +/-4; the limiter still protects the output. Synth gain is `min(1, 1 - balance)` and sampler gain is `min(1, 1 + balance)`. Smooth reverb size like `reverb_wet`. Modulated size is `base + 0.5 * mod`, clamped 0..=1. Add `#[serde(default)]` to `SamplerParams`. Add ReverbSize to the same tables as in Task 6 (15 targets, 14 CCs).
- [ ] **Step 3: UI and presets.** Bay 03 holds Start, Punch, Pitch, Balance. Move Decay and Sustain to Bay 01. Bay 04 gets Reverb size. Preset 03: `GyroRoll` targets ReverbSize 0.6 in place of ReverbWet.
- [ ] **Step 4: Verify and commit** `feat: add reverb size, sample punch and balance`

---

# Phase D: Looks

### Task 8: Cleaner DualSense drawing

**Files:** Modify `pulsepad-ui/src/blueprint.rs`.

**Interfaces:** Produces `triangulate(poly: &[Pos2]) -> Vec<[u32; 3]>` (ear clipping; fewer than 3 points gives an empty list) and `Layout::faceplate: Vec<Pos2>` (empty for other controllers).

- [ ] **Step 1: Write failing tests**
  - `triangulate`: triangle area sum equals polygon area within 1% for a concave L and for the DualSense shell. Repeated points do not loop forever.
  - DualSense: L/R, Create/Options, sticks, and face cluster/D-pad are mirrored within 0.005.
  - No two control shapes overlap. All but L1, R1, L2, R2 lie inside the shell.
  - Create and Options are 4-point `Poly` shapes, tilted 15-25 degrees in opposite directions.
  - Existing hit tests still pass.
- [ ] **Step 2: Implement** per spec section 5.1: shell filled `MODULE_A`; inner faceplate filled `MODULE_B` with a seam; rounded grips; trapezoid touchpad with rounded corners and two light slits; tilted pills with labels outside; 4 separate D-pad wedges; double-ring knurled sticks. Cache triangles per controller kind, so they are not rebuilt each frame.
- [ ] **Step 3: Check by eye.** Run `cargo run --release -p pulsepad-standalone`, take screenshots at 1120x700 and 960x600, and save them in `docs/images/`. If no display is available, say so and ask the user for screenshots.
- [ ] **Step 4: Verify and commit** `feat(ui): redraw the DualSense`. **The user must approve the look.**

---

# Phase E: Saving

### Task 9: Remember audio, MIDI and preset choices

**Files:** Create `pulsepad-standalone/src/settings.rs`. Modify `pulsepad-standalone/{Cargo.toml,src/app.rs,src/main.rs,src/lib.rs}`.

**Interfaces:** Produces `AppSettings { output_device: Option<String>, buffer_size: u32, midi_out: Option<String>, preset_name: Option<String> }` with `load(path: &Path) -> AppSettings`, `save(&self, path: &Path) -> Result<(), String>`. Default buffer is `PREFERRED_BUFFER`. `HostApp::new` gains a last argument `settings_path: PathBuf`. File: `dirs::config_dir()/pulsepad/settings.ron`. For `midi_out`, `None` means choose automatically and `Some("none")` means off.

- [ ] **Step 1: Write failing tests**
  - Round trip. A missing, empty or damaged file gives defaults and does not crash. `buffer_size` is clamped 16..=4096.
  - Choosing a device, buffer, MIDI "none" or a preset survives making a new `HostApp`.
  - A saved device or port that is gone: the app uses the default, shows `saved device "X" not found, using default`, and leaves that saved choice in the file until the user picks a new one. An unavailable MIDI port uses `select_midi_port`, so it never picks the Windows synth.
- [ ] **Step 2: Implement.** Load before opening audio. Save only after a user choice. Write to `settings.ron.tmp`, then rename. A failed save only shows a status message.
- [ ] **Step 3: Verify and commit** `feat(standalone): remember settings`

### Task 10: Keep dropped samples

**Files:** Create `pulsepad-standalone/src/sample_library.rs`. Modify `pulsepad-core/src/{preset,lib}.rs`, `pulsepad-dsp/src/wav_loader.rs`, `pulsepad-standalone/{Cargo.toml,src/app.rs,src/main.rs,src/lib.rs}`.

**Interfaces:**
- Produces `Preset::pad_samples: Vec<PadSampleRef { pad: u8, name: String, sha256: String }>`.
- Produces `SampleLibrary::{new(dir: PathBuf), import(&self, src: &Path) -> Result<String, String>, path(&self, sha256: &str) -> Option<PathBuf>}` and `WavLoader::cancel(&mut self, pad: usize)`.
- `HostApp::new` gains `library: SampleLibrary` as the new last argument. Folder: `dirs::data_dir()/pulsepad/samples`.

- [ ] **Step 1: Write failing tests**
  - Importing the same file twice leaves one file named `<sha256>.wav`. Files over `MAX_WAV_BYTES` are refused.
  - `path("../../x")`, wrong length and non-hex return `None`.
  - Drop, save, restart, select: the pad plays the same sample, even if the original file was deleted.
  - Selecting a preset without samples restores the factory kit. A slow load from the previous preset cannot overwrite it.
  - A missing file shows `missing sample <name> on pad <n>: drop the WAV again`; that pad uses its factory sound.
  - `normalized()` drops pads >= 8 and bad hashes, keeps the last entry per pad, and limits names to 64 characters.
  - Audio restart keeps the samples.
- [ ] **Step 2: Implement.** Import when saving a preset, on a worker thread, and write the preset only once imports finish. Save the preset as it was when the user pressed Save. If an import fails, do not save, and show why. Hash and file work never runs on the audio thread. Write to a temporary name, then rename. Dropped samples that were never saved are lost when the preset changes.
- [ ] **Step 3: Verify and commit** `feat(standalone): save dropped samples with presets`

---

# Phase F: Real-world testing (needs the user)

### Task 11: Plugin and Bluetooth

**Files:** Create `docs/testing/manual-checklist.md`. Modify only what a found bug needs, with a regression test where possible.

- [ ] **Step 1: Write the checklist** with columns: step, expected, result. Cover:
  - Standalone: sound on presets 01-06 (07 is silent on purpose and only sends MIDI), L2 pulled 20 times on 06, 30 minutes of play, changing the audio device, unplugging the controller while holding a pad.
  - DAW (Reaper on Windows): scan CLAP and VST3, open the window, hear sound, automate Cutoff, record MIDI, tempo-synced arp, save and reopen a project with a dropped WAV, two copies at once, export.
  - Bluetooth: buttons, gyro, touchpad, lightbar, rumble, triggers, disconnect and reconnect.
- [ ] **Step 2: Build on Windows:** `cargo xtask bundle pulsepad-plugin --release`. Expect `target/bundled/pulsepad.clap` and `.vst3`.
- [ ] **Step 3: Run validators on Windows:** `clap-validator validate target/bundled/pulsepad.clap` and `pluginval --strictness-level 5 --validate target/bundled/pulsepad.vst3`. The user installs both tools. Expect no failures.
- [ ] **Step 4: The user runs the checklist.** Fix each failure in its own commit. Do not mark untested rows as passed.
- [ ] **Step 5: Commit** `docs: add manual test checklist and results`

---

# Phase G: Release

### Task 12: Builds, installer and README

**Files:** Create `.gitattributes`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `contrib/windows/pulsepad.iss`. Modify `README.md`.

- [ ] **Step 1: `.gitattributes`:** `* text=auto eol=lf` and `*.png binary`. This keeps line endings the same on every system. Run `git add --renormalize .`.
- [ ] **Step 2: `ci.yml`** on push and pull request, for `windows-latest`, `ubuntu-latest`, `macos-latest`: run the done-line's three commands as separate steps. Ubuntu first installs `libasound2-dev libudev-dev libgtk-3-dev libxkbcommon-dev libwayland-dev libx11-xcb-dev libxcb-icccm4-dev libgl1-mesa-dev pkg-config`.
- [ ] **Step 3: `release.yml`** on tag `v*`: build the standalone and bundle the plugin on all three systems, upload zips, and create a **draft** release.
- [ ] **Step 4: Inno Setup script:** installs `pulsepad-standalone.exe` per user, `.clap` to `{commoncf}\CLAP`, `.vst3` to `{commoncf}\VST3` (both optional and needing admin rights), Start menu entry, uninstaller. The Windows release job builds it.
- [ ] **Step 5: README:** replace the outdated limitations with what is now true. State what was tested on real hardware, using Task 11's results. Explain that the installer is unsigned, so Windows may show a warning.
- [ ] **Step 6: Check.** Parse both workflow files as YAML and run the done-line. Commit `build: add CI, release builds and Windows installer`.
- [ ] **Step 7: Stop and ask the user.** There is no Git remote. Creating a repository, pushing, tagging and publishing are the user's decisions.
