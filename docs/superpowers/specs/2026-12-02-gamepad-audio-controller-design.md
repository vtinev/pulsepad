# PulsePad: Gamepad Audio Instrument & DAW Controller — Design Specification

**Date:** 2026-12-02  
**Status:** Pending User Approval (Builder Check Complete)  
**Target Repository:** `/home/kali_linux/Projects/audio-controller`

---

## 1. Intent & Why

**PulsePad** (working project name; builder/owner can rename) is an open-source desktop audio instrument and DAW controller plugin inspired by *Gamepad MaxforLive by User Friendly*, designed without any proprietary Ableton Live or Max for Live dependency.

The goal is two-fold:
1. **Instant Standalone Playability:** Anyone cloning or downloading the project can plug in a Sony PS5 DualSense (or another gamepad), launch a single binary with zero DAW setup, pick a preset, and immediately play expressive synths, drum/foley kits, and motion-controlled effects with tactile adaptive-trigger and haptic feedback.
2. **First-Class Open-Source DAW Plugin:** The exact same codebase compiles into standard **CLAP (`.clap`)** and **VST3 (`.vst3`)** plugins (plus MIDI output) so producers using free/open-source DAWs—specifically **SoundCraft (by ArtCraft)**, Ardour, Cardinal, and Reaper—can load it on an instrument track, record its audio, or route its gamepad/motion signals (via MIDI Notes, 7/14-bit CCs, Pitch Bend, and MPE/CLAP Note Expressions) to external synths.

Because this is an open-source showcase project, **visual craft and tactile polish are first-class requirements**: a dense, matte-obsidian hardware studio interface with restrained warm-amber signal highlights, exact technical CAD line-art controller blueprints, and a silky FabFilter-style logarithmic spectrum analyzer.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Single Codebase, Three Targets:** Compile a native **Standalone Desktop App**, **CLAP plugin**, and **VST3 plugin** from one Rust workspace (sharing pure `dsp`, `controller`, and `egui` UI crates across thin standalone and plugin shells).
- **Complete Two-Way DualSense (PS5) Support:**
  - *Inputs:* Cross/Circle/Square/Triangle, 4-way D-pad, L1/R1, L3/R3, Create/Options/PS/Mute buttons, Left & Right analog sticks, analog L2/R2 triggers, **2-point capacitive touchpad** (X/Y coordinates + physical click), and **6-axis IMU** (3-axis gyroscope + 3-axis accelerometer fused into pitch/roll tilt + shake/transient impulse).
  - *Outputs:* **Adaptive trigger resistance** on L2/R2 (Off, Continuous Spring/Tension, Notched Detent, Buzz/Vibration), **dual haptic/rumble motors**, and **RGB lightbar + player LEDs**.
  - Works over both **USB** and **Bluetooth** HID (`VID 0x054C`, `PID 0x0CE6` DualSense & `0x0DF2` DualSense Edge).
- **Graceful Multi-Controller Fallback (`gilrs` in v1 + Trait Seam):** Support DualShock 4, Nintendo Switch Pro, Xbox, and generic gamepads via `gilrs` (buttons, D-pad, analog sticks, triggers, and standard rumble) in v1, behind a `ControllerDriver` trait so community contributors can add raw HID IMU/touchpad drivers for DS4/Switch Pro later without refactoring. When a connected pad lacks a touchpad, IMU, or adaptive triggers, presets remain playable using sticks/triggers/buttons and the UI swaps to the matching controller blueprint with unsupported modules marked inactive.
- **Built-In Hybrid Sound Engine (v1):** Real-time **8-voice Polyphonic Synthesizer** + **8-slot WAV/Drum Sample Pad Engine** + **Master Effects Chain** (Resonant SVF Filter, Overdrive, Bitcrusher, Delay, Stereo Reverb, Safety Limiter).
- **Simultaneous MIDI & Note-Expression Output:** Emit sample-accurate **MIDI Notes, Pitch Bend, Channel Pressure, 7/14-bit MIDI CCs, and CLAP polyphonic Note Expressions** (to virtual/hardware MIDI ports via `midir` in standalone mode, and via `ProcessContext::send_event` to the host DAW's MIDI/event bus in CLAP/VST3 mode) alongside internal audio synthesis.
- **Curated Presets & Automatable Remapping:** Ship ready-to-play sonic presets spanning distinct musical feels, with musical scale/chord locking, a fixed 16-slot DAW-automatable Modulation Matrix, and click-any-input remapping (target, min/max depth, response curve, deadzone, smoothing, adaptive trigger profile).
- **Polished Dense Studio GUI:** `#060709` matte obsidian palette with subtle dotted engineering grid, restrained Warm Hardware Amber (`#cf924c`) active indicators, precision CAD vector controller sketch, and 60fps smooth Log-FFT spectrum curve with peak-hold contour.

### Non-Goals (v1)
- **Live External Audio / Microphone FX Pass-Through:** Routing external DAW audio tracks or the DualSense's built-in microphone/speaker audio stream through the FX chain is out of scope for v1.
- **Built-In Multi-Track Sequencer / Timeline:** Loop recording, clip launching, and song arrangement belong in host DAWs like SoundCraft.
- **Proprietary Host Integrations:** No Max for Live, Ableton Control Surface Python scripts, or closed-SDK dependencies.

### Anti-Goals (Failure Modes Even If Technically Functional)
- **Gamer / Rainbow Neon Aesthetics or Empty Space:** Garish multi-color gradients, cartoon controller icons, or sparse layouts with dead space violate the hardware-instrument identity.
- **Silent Setup Friction:** Requiring JACK configuration, virtual MIDI wiring, or external synths just to hear sound in standalone mode—or failing silently when Linux `/dev/hidraw*` lacks user permissions instead of falling back and showing the exact `udev` fix.
- **Audio-Thread Glitches:** Any memory allocation, mutex lock, file read, FFT computation, or HID syscall inside the real-time audio callback.

---

## 3. Constraints & System Architecture

- **Primary OS & Windowing Model (Author's Call):**
  - Developed and verified first on **Linux** (PipeWire / ALSA / JACK, `hidraw`), using portable Rust crates for Windows and macOS compatibility.
  - **Shared UI Crate, Dual Shells:** Core DSP (`pulsepad-dsp`), Controller Hub (`pulsepad-controller`), and pure `egui` Vector UI (`pulsepad-ui`) are host-agnostic crates wrapped by two thin targets:
    1. **`pulsepad-standalone` (`eframe` + `cpal` + `midir`):** Runs natively on **Wayland and X11** (plus Win32/Cocoa), defaults to low-latency audio (`128` frames @ `48kHz` where supported), creates a virtual MIDI output port (`"PulsePad Out"` on Linux ALSA / macOS CoreMIDI, plus hardware/loopMIDI port selection on all OSes), and exposes a compact `⚙ Audio / MIDI` settings popover in the Top Header Strip. *(Chosen over `nih_export_standalone` so users can switch audio devices, buffer sizes, and MIDI ports directly in the GUI).*
    2. **`pulsepad-plugin` (`nih-plug` + `nih_plug_egui`):** Compiles `.clap` and `.vst3` bundles. On Linux, plugin child-window embedding uses the industry-standard `CLAP_WINDOW_API_X11` / VST3 X11 embed protocol via `baseview` (working natively on X11 and via XWayland on Wayland compositors, matching SoundCraft, Reaper, Ardour, and Bitwig).
- **Process-Global Controller Hub (Multi-Instance & Multi-Gamepad Safe — Author's Call):**
  - Because a DAW user may load multiple PulsePad plugin instances across tracks (or connect multiple controllers), hardware access is managed by a process-global singleton (`OnceLock<Arc<ControllerHub>>`) rather than per-instance threads.
  - Only **one** background thread opens each physical HID/gamepad device, broadcasting lock-free `ControllerSnapshot` state to all subscribed plugin instances. Each instance can select `Auto (First Active)` or a specific connected controller ID in the Header badge.
  - Physical DualSense outputs (adaptive triggers, lightbar, rumble) are driven exclusively by whichever plugin instance currently holds **Output Focus** (defaulting to the most recently focused/interacted instance, with a manual lock toggle in the header) so multiple tracks never send conflicting motor packets.
- **Strict 3-Thread Real-Time Architecture:**
  1. **Audio DSP Thread (`process()` / `cpal` callback):** Zero heap allocations, zero blocking locks, zero syscalls. Reads latest normalized controller state via lock-free watch/snapshot buffer, reads GUI parameter updates via atomic params and bounded SPSC queues (`rtrb`), mixes poly synth + sample voices through the FX chain, pushes post-master audio samples into an SPSC ring buffer for GUI FFT analysis, and emits sample-accurate MIDI/CLAP `NoteEvent`s (`NoteOn/Off`, `MidiCC`, `MidiPitchBend`, `MidiChannelPressure`, and CLAP polyphonic `NoteExpression`s). Target buffer latency: `< 3ms` (`128` samples @ `48kHz`).
  2. **Controller Hardware Thread (`1000Hz` USB / `250–500Hz` BT):** Dedicated background thread inside `ControllerHub` managing hot-plug discovery (`2Hz` scan when idle) and input polling:
     - **Primary Backend (`hidapi` — DualSense / DualSense Edge only in v1):** Direct HID report parsing over USB (Report `0x01`/`0x02`) and Bluetooth (Report `0x31` with CRC-32 `0xA2` seed signing). Computes complementary/Madgwick 6-axis IMU orientation (pitch, roll, yaw-rate, linear shake magnitude) with one-click "Recenter Gyro" calibration. Throttles outbound HID output reports (adaptive triggers, rumble amplitude, lightbar RGB) to max `60Hz` or on-delta to avoid saturating Bluetooth bandwidth.
     - **Fallback Backend (`gilrs` — Xbox, DS4, Switch Pro, Steam Deck, Generic):** Provides standard buttons, sticks, triggers, and basic rumble out of the box (and serves as automatic degraded fallback if DualSense `hidraw` permissions are missing on Linux). Deduplicates devices by USB/BT identifiers so a DualSense actively claimed via `hidapi` is not double-read via `gilrs`.
  3. **GUI & Asset Thread (`egui`, 60fps):** Renders the custom vector UI, runs windowed `realfft` + logarithmic band smoothing on audio ring-buffer frames, decodes user-loaded `.wav` files off-thread (resampling to host sample rate and swapping immutable `Arc<[f32]>` sample buffers into the audio thread via lock-free SPSC command + reclamation queue), and serializes/loads presets.

---

## 4. Approaches Considered

*(Python was ruled out early: the GIL and absence of native CLAP/VST3 plugin compilation preclude running a low-latency polyphonic synth/sampler inside SoundCraft or other DAWs.)*

| Approach | Stack | Trade-offs | Decision |
|---|---|---|---|
| **1. Pure Rust + `egui` Custom Vector Painter** | `nih-plug` (`nice-plug`), `nih_plug_egui`, `hidapi`, `gilrs`, `realfft` | **Pros:** Zero external WebKit/browser runtime deps; rock-solid X11/Wayland DAW child-window embedding; single lightweight binary + `.clap`/`.vst3`; matches SoundCraft's own Rust/`egui` stack.<br>**Cons:** Custom vector `egui::Painter` code required for CAD blueprints, rotary arcs, dotted grid, and cubic Bezier FFT. | **Selected** |
| **2. Pure Rust + `VIZIA`** | `nih-plug`, `nih_plug_vizia` (CSS + NanoVG) | **Pros:** CSS-like styling and NanoVG vector paths; lower idle CPU.<br>**Cons:** Smaller community and slower maintenance cadence, creating version-pinning risk with modern Rust toolchains. | Rejected |
| **3. Rust Core + Embedded WebView** | `nih-plug-webview`, HTML/CSS/SVG/Canvas | **Pros:** 1:1 reuse of browser CSS/SVG/Canvas.<br>**Cons:** Fragile Linux DAW plugin window embedding (`WebKitGTK` across X11/Wayland), heavy runtime dependencies, and higher 60fps FFT IPC overhead. | Rejected |

---

## 5. Detailed Product & Technical Design

### 5.1 Visual & Layout Specification (User-Decided: V3 Layout + Theme B + Visualizer 2)
Default window dimensions: **`1120 × 700` px** (resizable down to `960 × 600` px for smaller laptop/DAW screens).

- **Color & Surface System:**
  - Primary canvas: `#060709` matte obsidian overlaid with a subtle `14px × 14px` radial micro-dot engineering grid (`rgba(255, 255, 255, 0.075)`, `1px` radius).
  - Module surfaces: `#090a0e` / `#0d0f14` with crisp `1px` `#1b1e26` structural hairlines; monospace technical typography (`JetBrains Mono` / embedded open-source monospace font).
  - Restrained Signal Accent: **Warm Hardware Amber** (`#cf924c` primary, `#f0be82` peak/bright, `rgba(207, 146, 76, 0.14)` active fill) applied *strictly* to currently pressed inputs, active modulation arcs, preset badge, and live signal contours. Inactive elements remain monochrome slate/graphite.
- **Window Regions (Zero Dead Space):**
  1. **Top Header Strip:** Brand + live connection LED, Preset browser (`◀ Preset Name ▶` + Save/Init), Musical Scale & Root Key selector, Quantize/Arp latch toggle, MIDI Out channel/MPE badge, Controller selector & status badge (`DS5 #1 USB/BT · Hz · Battery% · Haptic Focus`), Master dBFS peak meter, and (in Standalone mode) a `⚙ Audio/MIDI` device & buffer settings popover.
  2. **Left Wing (`~225px`):**
     - *Adaptive Triggers Module:* Live L2/R2 pull % bars overlaid with hatched resistance start-zone indicators and mode readouts (`Off`, `Spring`, `Detent`, `Buzz`).
     - *6-Axis IMU Module:* Live pitch/roll horizon line + tilt dot, shake transient indicator, and `Zero/Recenter` button.
     - *8-Slot Button Pad Bank:* 2×4 grid mirroring `✕ ○ △ □` and D-pad `▲ ▼ ◀ ▶`, showing assigned sample name or scale chord, live velocity flash, mouse-click audition, and drag-and-drop `.wav` target support.
  3. **Center Stage (Flexible):**
     - *Precision CAD Controller Blueprint:* Exact top-down technical vector illustration of the Sony DualSense (two-tone inner faceplate seam, L1/R1/L2/R2 shoulder caps, trapezoidal touchpad with side lightbar slits and live 2-finger crosshairs, Create/Options angled pills, 4 split wedge D-pad buttons, `△ ○ ✕ □` geometric face buttons, symmetrical knurled thumbsticks with live displacement vectors, PS/Mute center controls, and dynamic leader-line callouts for active inputs). Swaps automatically to clean Xbox / DualShock 4 / Switch Pro vector outlines when those pads are active. Clicking any physical control selects it in the Right Wing inspector.
     - *Docked Audio Visualizer:* **Smooth Log-FFT Spectrum Analyzer** (`20Hz–20kHz` logarithmic X-axis, `-60dB to 0dB` Y-axis) rendered at 60fps as an anti-aliased cubic Bezier curve with subtle vertical amber gradient decay and a slow-falloff ghost peak-hold contour over a micro-dot grid. *(Author's call: clicking the visualizer header cycles optional secondary views—64-Band LED RTA or Stereo Vectorscope + Waveform—defaulting to Smooth Log-FFT).*
  4. **Right Wing (`~245px`):**
     - *Selected Input Inspector:* Shows the currently clicked/last-moved control, live input/output dot on a visual response curve graph (`Linear`, `Exp`, `Log`, `S-Curve`, `Stepped`), Deadzone slider, Smoothing (`ms`), Adaptive Trigger profile (when L2/R2 selected), and MIDI Note/CC assignment.
     - *Modulation Matrix:* Fixed **16-slot Modulation Matrix** where each slot's `Enable`, `Bipolar Depth (-100%..+100%)`, `Source`, and `Target` are backed by fixed `nih-plug` `Params` (so DAWs can automate modulation depths!) while the UI cleanly hides unassigned slots until `+ Add` activates the next free slot.
  5. **Bottom 4-Bay Hardware Rack:**
     - *Bay 01 — Poly Synth Engine:* Waveform morph (`Sine / Saw / Pulse / 2-Op FM`), Unison Detune, Attack, Release (plus expandable/secondary controls for Sub level & Decay/Sustain).
     - *Bay 02 — Filter + Drive:* 12/24dB SVF Cutoff, Resonance, Tape Overdrive.
     - *Bay 03 — Sample Kit:* Transient Punch/Attack, Global Pitch (`-12..+12 st`), Synth/Sampler Balance Mix.
     - *Bay 04 — FX Chain + Haptics:* Bitcrusher (bits/rate), Stereo Delay (time/wet), Stereo Reverb (size/wet), Haptic Sync (`Off / Sub-Bass Follower / Pad Hits`).

### 5.2 Audio Engine, Mapping & Presets (Author's Engineering Calls)
*(Marked as author calls—sensible defaults chosen to fulfill the agreed scope cleanly.)*

- **Voice & Pad Playing Modes:** Each preset configures buttons (`✕ ○ □ △` + D-pad) as one of three layouts:
  1. *Hybrid Split (Default):* Face buttons `✕ ○ □ △` trigger 4 drum/foley sample pads; D-pad triggers 4 scale-locked poly-synth chords or bass notes (or vice versa).
  2. *Full 8-Pad Kit:* All 8 buttons trigger WAV sample slots while sticks/touchpad/triggers drone or arpeggiate the synth.
  3. *Full Scale Keyboard:* All 8 buttons play scale degrees / diatonic 7th-9th chords in the selected Root + Scale, with L1/R1 shifting octaves.
- **Bundled Factory Presets (7 Out-of-the-Box `.ron`/`.json` Presets + CC0 Micro-Samples):**
  1. `01 · Obsidian Reese + Foley` — Dark detuned bass/pad on synth + crisp foley percussion on face buttons; L2 opens SVF filter against spring resistance; touchpad XY sweeps delay feedback/time; gyro pitch swells hall reverb.
  2. `02 · Warm Lo-Fi Chords + Kit` — FM electric-piano 9th chords + dusty boom-bap kit; R2 adds warm tape drive + subtle bitcrush; gyro roll widens stereo pan.
  3. `03 · Gyro Theremin & Drone` — Continuous lush ambient drone; touchpad finger 1 controls pitch/formant, finger 2 controls shimmer delay; 6-axis tilt sculpts bandpass filter and reverb size.
  4. `04 · Glitch Breakbeat Mangler` — 8-pad electronic percussive kit; shake/accelerometer triggers stutter repeat; touchpad XY controls sample-rate crush and pitch shift; R2 uses mechanical detent click for crush Engage.
  5. `05 · Acid Mono + 909` — Resonant squelchy saw bass arpeggiator + punchy 909 drum samples; sticks bend cutoff/accent/env-mod; haptic rumble tracks sub-bass kick.
  6. `06 · Astral Poly Pad` — 8-voice full-scale chord instrument; L2/R2 act as expressive swell/sustain pedals with soft resistance; lightbar breathes warm amber with audio RMS.
  7. `07 · Pure DAW MIDI Bridge` — Internal synth/sampler muted (0% DSP voice CPU); pre-maps all buttons, sticks, triggers, 2-point touchpad, and gyro axes to clean MIDI Notes, Pitch Bend, Channel Pressure, 7/14-bit MIDI CCs, and CLAP Note Expressions for controlling external synths on downstream tracks in SoundCraft/DAWs.
- **State Persistence & Custom Sample Portability (Author's Call):**
  - Synth/FX knobs and the 16 Modulation Matrix slot parameters are exposed as standard host-automatable `Params`. Per-input response curves, deadzones, smoothing, adaptive trigger profiles, button pad assignments, and preset metadata are stored in serialized state (`#[persist]` in plugin projects; `.ron`/`.json` files in user presets).
  - Factory samples are referenced by built-in asset ID. User-dropped custom `.wav` files (`<= 10 MB` per pad) are copied into PulsePad's user-data sample library (`~/.local/share/pulsepad/samples/<sha256>.wav` on Linux / `dirs::data_dir` cross-platform) when saved into a preset, and additionally base64/FLAC-embedded in DAW chunk state when `< 2 MB` total (falling back to path + hash lookup with a clear "Locate Missing WAV" button if moved).
- **Safety & UX Details:**
  - **Master Safety Limiter:** Soft-knee brickwall limiter at `-0.3 dBFS` + `Panic / Mute All` shortcut (`Options + Create` chord or header button) so wild motion modulation never causes runaway feedback.
  - **Linux `udev` Permission Banner:** Ships `contrib/70-dualsense.rules` and displays a dismissible inline banner with the one-line setup command if Linux `hidraw` denies DualSense raw access.
  - **Open-Source License:** **MIT OR Apache-2.0** (matching Rust ecosystem standards; `nih-plug` is ISC, `egui`/`hidapi`/`gilrs`/`realfft` are MIT/Apache-2.0, and bundled audio samples will be 100% original synthesized WAVs generated by a build/asset script so the repo has zero third-party copyright encumbrances).

---

## 6. Left to the Builder (Implementation Plan Scope)

The following implementation details are intentionally left to the engineering plan and builder:
- Exact crate versions and whether to pin upstream `nih-plug` git rev or `nice-plug` fork based on current stable Rust compilation.
- Workspace module breakdown (e.g., `crates/controller`, `crates/dsp`, `crates/gui`, `crates/plugin` vs. single-crate module tree + `xtask` bundler).
- Band-limited oscillator implementation (`PolyBLEP`), exact SVF / Dattorro reverb DSP equations, and sample-rate conversion filter order.
- Exact `egui::Painter` coordinate tables for DualSense, DualShock 4, Xbox, and Switch Pro vector blueprints.
- Automated unit/integration test harness (HID report byte-parser fixtures, DSP NaN/clipping fuzz tests, preset round-trip serialization tests).
