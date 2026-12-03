# PulsePad Playable Instrument Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make PulsePad an instrument you can build a lo-fi track on: fix the UI problems, make every control audible in every preset, add Tape, vibrato and five presets, and add a four-layer looper with WAV export to the standalone app.

**Architecture:** Three stages, each committed and usable alone. Stage 1 touches only `pulsepad-ui` and the standalone settings. Stage 2 adds two mod targets, three preset fields and their DSP to `pulsepad-core` / `pulsepad-dsp`, then reworks presets as data. Stage 3 adds a pure `Looper` and `SumLimiter` to `pulsepad-dsp`; the standalone `AudioCore::render` runs engine, then looper, then limiter. The plugin gets no looper.

**Tech Stack:** Rust workspace, egui 0.34, cpal, rtrb, RON, hound, dirs.

**Spec:** `docs/superpowers/specs/2026-12-03-pulsepad-playable-instrument-design.md` — read it first; this plan argues from it.

## Global Constraints

- Branch `pulsepad`. Do not push, merge or publish.
- Run `export PATH="$HOME/.cargo/bin:$PATH"` before cargo.
- Audio thread: no allocation, locks or file access.
- Every new saved field needs a serde default that keeps today's sound.
- Add new `ModTarget` variants only at the end: `Tape`, then `Vibrato`.
- Clean every value read from a file.
- Master limit stays at -0.3 dBFS (`pulsepad_dsp::fx::LIMIT` = 0.966).
- Amber is only for active or live things.
- Write the failing test first, and run it to see it fail, in every task.
- "Verify and commit" = `cargo fmt --all --check && cargo test --workspace --no-default-features && cargo check --workspace`, then commit with the given message plus the trailer `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- Snapshots: `cargo test -p pulsepad-ui --no-default-features snapshot -- --ignored` writes PNGs to `target/snapshots`. Look at them (Read tool) before claiming a visual task done.
- UI tests drive egui headlessly with `ctx.run(RawInput { .. }, |c| ui.show(c, &st, &mut actions))`; copy the pattern of `panic_button_click_emits_panic_action` in `crates/pulsepad-ui/src/lib.rs`.

## Review Focus

Each line is pinned by a test in the named task.

1. Create pressed twice within one bar of the count-in, or Create and Options pressed together: no stuck recording, panic still fires, no loop action. (Task 18)
2. Audio stream restarted (device or buffer change) while a loop plays: the loop is lost cleanly, the UI shows empty layers and a status line, nothing crashes. (Task 18)
3. Export pressed with no layers, all layers muted, or an unwritable folder: a status message, no file, no panic. (Task 20)
4. A preset file with `tape: NaN`, `tape: 9`, an unknown `delay_sync` or `kit`: loads with cleaned values, never fails the whole file. (Task 6)
5. Four full-level layers plus live playing at master volume 1.0: output never exceeds 0.966 and has no hard clipping. (Tasks 16, 17)

---

# Stage 1 — UI fixes

### Task 1: Audio and MIDI dropdowns open inside the popover

**Files:**
- Modify: `crates/pulsepad-ui/src/panels.rs` (`audio_midi_popover`, about line 456)
- Test: `crates/pulsepad-ui/src/lib.rs` (tests module)

- [ ] **Step 1: Write the failing test** `audio_popover_dropdown_picks_a_device`. State: `audio_output_devices = ["Speakers", "Headphones"]`, `current_output_device = Some("Speakers")`, standalone UI. Click the "⚙ Audio/MIDI" button, run a frame, click the device combo box, run a frame, click the "Headphones" row. Find click positions the way the existing pad tests do (rects recorded on `UiLocal` under `#[cfg(test)]`, or `LayoutReport`). Assert the actions contain `UiAction::OpenAudioSettings(AudioSettingsChange { output_device: Some("Headphones".into()), ..Default::default() })`. Add the same test for MIDI: `audio_popover_dropdown_picks_a_midi_port`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-ui --no-default-features audio_popover` — expected: FAIL (list never opens or the click is lost).
- [ ] **Step 3: If the tests PASS without a fix, stop.** The fault is then platform-side. Report to the owner with what was tried; do not guess a fix. Keep the tests, commit them, go to Task 2.
- [ ] **Step 4: Fix.** The combo boxes are nested popups inside `egui::Popup::menu`, which closes on any click. Give the outer popup `.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)`; if nested popups still fail in egui 0.34, replace the two `ComboBox`es with inline selectable rows inside the popover. Choose the first that makes both tests pass.
- [ ] **Step 5: Run** the two tests — expected: PASS.
- [ ] **Step 6: Verify and commit** — `fix(ui): audio and MIDI dropdowns open inside the settings popover`

### Task 2: Preset name box and preset list

**Files:**
- Modify: `crates/pulsepad-ui/src/panels.rs` (`header`, `display_box`)
- Test: `crates/pulsepad-ui/src/lib.rs`, `crates/pulsepad-ui/src/panels.rs`

**Interfaces:**
- Produces: `pub(crate) fn elide(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> String` in `panels.rs`.

- [ ] **Step 1: Write failing tests.**
  - `elide_keeps_short_names_and_cuts_long_ones`: with `measure = |s| s.chars().count() as f32 * 7.0`, `elide("Lead", 100.0, m) == "Lead"`; `elide("01 · Obsidian Reese + Foley", 100.0, m)` ends with `"…"` and measures `<= 100.0`; `elide("", 100.0, m) == ""`.
  - `preset_list_selects_a_preset`: three preset names; click the name box, run a frame, click the third row; assert `UiAction::SelectPreset(2)`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-ui --no-default-features preset_list` and `... elide` — expected: FAIL.
- [ ] **Step 3: Implement.** Name box width = text width + 12, clamped to 140..=320; text through `elide`, one line, never wraps. The box is clickable and opens a popup listing `st.preset_names`, current one marked; reuse whatever popup approach passed Task 1. Keep the ◀ ▶ buttons.
- [ ] **Step 4: Run** the tests — expected: PASS. Update `layout_fits_at_min_and_default_window` if its header numbers change; the header must still fit at 960×600.
- [ ] **Step 5: Verify and commit** — `feat(ui): preset name fits its box and opens a preset list`

### Task 3: Triggers drawn like a DualSense

**Files:**
- Modify: `crates/pulsepad-ui/src/blueprint.rs` (`dualsense_layout` about lines 370-380, the `Shape::Rect` paint branch about line 877)
- Test: `crates/pulsepad-ui/src/blueprint.rs` tests

- [ ] **Step 1: Write the failing test** `dualsense_shoulders_are_curved_and_attached`: in `layout(ControllerKind::DualSense)`, the shapes for `L1`, `R1`, `L2`, `R2` are `Shape::Poly` with at least 8 points; R shapes mirror L shapes about the centre line (within 1e-3); the L1 polygon's lowest point is within 1.5 mm of the shell outline; L2's top is above L1's top.
- [ ] **Step 2: Run** `cargo test -p pulsepad-ui --no-default-features dualsense_shoulders` — expected: FAIL (they are `Shape::Rect`).
- [ ] **Step 3: Implement.** Replace the four `band(..)` rects with polygons built from `bez_mm`: L1/R1 a slim bumper following the shoulder curve of the shell top, touching it; L2/R2 a rounded trigger rising behind the bumper, narrower at the top. In the paint code, L2/R2 fill from the bottom by `control_level` with `amber_alpha(0.14 + 0.45 * lvl)`, clipped to the polygon. The DualShock 4 layout (`ds4 == true`) may share the shapes.
- [ ] **Step 4: Run** all blueprint tests — expected: PASS, including the existing hit tests at `ds(-52.0, -12.0)` → L2 and `ds(52.0, -12.0)` → R2. Move those probe points only if the new shapes genuinely exclude them.
- [ ] **Step 5: Snapshot and look.** Compare `target/snapshots/pulsepad-1120x700@2x.png` against a real DualSense front view. Iterate until the shoulders read as a DualSense.
- [ ] **Step 6: Verify and commit** — `feat(ui): draw DualSense bumpers and triggers in their real shape`

### Task 4: Wide, short windows

**Files:**
- Modify: `crates/pulsepad-ui/src/lib.rs` (`show_ui` panel sizes, `LayoutReport`), `crates/pulsepad-ui/src/blueprint.rs` (`fit_rect`), `crates/pulsepad-ui/src/snapshot.rs` (add a shot)

- [ ] **Step 1: Write the failing test** `wide_window_keeps_spectrum_tall_and_drawing_capped`: `settle(Vec2::new(2000.0, 590.0), ..)` gives a `LayoutReport` where the spectrum rect height `>= 110.0` and the blueprint rect width `<= 760.0`. Add fields to `LayoutReport` if it lacks them.
- [ ] **Step 2: Run** it — expected: FAIL.
- [ ] **Step 3: Implement.** `fit_rect` caps the drawing at 760 px wide (height follows `ASPECT`), centred. The spectrum panel gets a minimum height of 120 px; when the central area is too short for both, the drawing shrinks first. Add `("pulsepad-2000x590.png", Vec2::new(2000.0, 590.0), 1.0, k)` to the snapshot shots.
- [ ] **Step 4: Run** `cargo test -p pulsepad-ui --no-default-features` — expected: PASS, including `layout_fits_at_min_and_default_window`.
- [ ] **Step 5: Snapshot and look** at 960×600, 1120×700, 2000×590.
- [ ] **Step 6: Verify and commit** — `fix(ui): cap the controller drawing and keep the spectrum readable in wide windows`

### Task 5: Master volume

**Files:**
- Modify: `crates/pulsepad-standalone/src/settings.rs`, `crates/pulsepad-standalone/src/audio_host.rs`, `crates/pulsepad-standalone/src/app.rs`, `crates/pulsepad-ui/src/state.rs`, `crates/pulsepad-ui/src/panels.rs`, `crates/pulsepad-plugin/src/editor.rs` (set the new view field to `None`)

**Interfaces:**
- Produces:
  - `AppSettings.master_volume: f32` (default 1.0; `normalized` turns NaN into 1.0 and clamps to 0.0..=1.0).
  - `pub struct OutputGain(AtomicU32)` in `audio_host.rs` with `pub fn set(&self, v: f32)` / `pub fn get(&self) -> f32`; `EngineHandles.gain: Arc<OutputGain>`; `AudioCore` multiplies each output sample by it (read once per block, ramped linearly across the block to avoid zipper noise).
  - `UiViewState.master_volume: Option<f32>` (`None` hides the control; the plugin passes `None`).
  - `UiAction::SetMasterVolume(f32)`.

- [ ] **Step 1: Write failing tests.**
  - settings: `master_volume_defaults_to_one_and_is_cleaned` — missing field → 1.0; `(master_volume: 7)` → 1.0; `(master_volume: -1)` → 0.0; round-trips 0.5.
  - app: `master_volume_scales_output_and_survives_restart` — render blocks with a pad held at volume 1.0 and 0.5; peak ratio within 0.5 ± 0.02; a new `HostApp` on the same settings dir reports `view().master_volume == Some(0.5)`; after an audio restart the gain is still 0.5.
  - ui: `master_volume_slider_emits_action` — dragging the header control emits `UiAction::SetMasterVolume(v)` with `0.0 <= v <= 1.0`; with `master_volume: None` the header emits nothing and still fits.
- [ ] **Step 2: Run** them — expected: FAIL.
- [ ] **Step 3: Implement.** Header row 2, right group, before the meter: caption "Vol" and a compact slider (reuse the rack slider widget). `install()` re-applies the gain to new handles after an audio restart.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(standalone): master volume in the header, remembered between runs`

---

# Stage 2 — controls and sound

### Task 6: New saved fields and mod targets

**Files:**
- Modify: `crates/pulsepad-core/src/mapping.rs` (`ModTarget`), `crates/pulsepad-core/src/preset.rs` (`FxParams`, `Preset`, `normalized`), `crates/pulsepad-dsp/src/router.rs` (`mod_target_cc`, the target list about line 169), `crates/pulsepad-plugin/src/params.rs` (`MOD_TARGETS`, target `IntParam` range, new `tape` param), `crates/pulsepad-ui/src/panels.rs` and `state.rs` (target names, `ParamChange::Tape(f32)`, a Tape rack slider), `crates/pulsepad-plugin/src/actions.rs` / `lib.rs` (map `ParamChange::Tape`)

**Interfaces:**
- Produces:
  - `ModTarget::Tape`, `ModTarget::Vibrato` (in that order, last).
  - `FxParams.tape: f32` — default 0.0, cleaned to 0.0..=1.0, NaN → 0.0.
  - `pub enum DelaySync { #[default] Off, Quarter, Eighth, DottedEighth }` with `pub fn beats(self) -> Option<f32>` (`None`, 1.0, 0.5, 0.75); `FxParams.delay_sync: DelaySync`.
  - `pub enum KitKind { #[default] Classic, LoFi }`; `Preset.kit: KitKind`.
  - Unknown enum text in a file must not fail the preset: deserialize leniently so it becomes the default.
  - `mod_target_cc(ModTarget::Tape) == Some(85)`, `mod_target_cc(ModTarget::Vibrato) == Some(1)`, unless either CC is already used in that function; then pick the next free undefined CC and say so in the commit.
  - Plugin: `MOD_TARGETS: [ModTarget; 18]`; target `IntParam` max 17; `#[id = "tape"] pub tape: FloatParam` 0..=1 default 0.

- [ ] **Step 1: Write failing tests.**
  - core: `old_preset_files_load_with_new_fields_off` — a RON preset without `tape`, `delay_sync`, `kit` loads with 0.0 / `Off` / `Classic`. `new_fields_are_cleaned` — `tape: 9` → 1.0, `tape: NaN` → 0.0; `delay_sync: Bogus` and `kit: Bogus` load as defaults and the rest of the preset (name, slots) survives. `mod_target_order_is_stable` — `ModTarget::ReverbSize as usize == 15`, `Tape == 16`, `Vibrato == 17`.
  - plugin: extend the param round-trip tests: a slot with target `Vibrato` survives preset → params → preset; state with target index 15 still reads `ReverbSize`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-core -p pulsepad-plugin --no-default-features` — expected: FAIL.
- [ ] **Step 3: Implement.** No DSP yet: the engine ignores the new fields in this task.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(core): tape, vibrato, delay sync and kit fields with safe defaults`

### Task 7: Tape effect

**Files:**
- Create: `crates/pulsepad-dsp/src/tape.rs`
- Modify: `crates/pulsepad-dsp/src/lib.rs`, `crates/pulsepad-dsp/src/fx.rs` (call it after the reverb, before `soft_limit`), `crates/pulsepad-dsp/src/engine.rs` (`fx_p.tape = clamp(p.fx.tape + mv(ModTarget::Tape), 0, 1)`)

**Interfaces:**
- Produces: `pub struct Tape` with `pub fn new(sample_rate: f32) -> Self`, `pub fn reset(&mut self)`, `pub fn process(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32)`. Preallocates its delay line in `new`.

- [ ] **Step 1: Write failing tests** in `tape.rs`.
  - `zero_amount_is_bit_identical`: 48 000 samples of a 440 Hz sine and of noise come out `==` the input.
  - `full_amount_wobbles_pitch_adds_hiss_and_dulls_the_top`: with amount 1.0 — a 1 kHz sine's zero-crossing intervals vary by more than 0.2 %; silence in gives output RMS between -70 and -40 dBFS; a 10 kHz sine comes out at least 6 dB quieter than at amount 0.
  - `output_is_finite_for_non_finite_input`.
  - engine: `engine_output_unchanged_when_tape_is_zero` — two engines, one whose preset has a `Tape` slot at depth 0, render bit-identical audio.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features tape` — expected: FAIL.
- [ ] **Step 3: Implement.** Modulated delay line (wow about 0.6 Hz, flutter about 6 Hz, depth scaled by amount), a one-pole low-pass whose cutoff falls from 20 kHz to about 4 kHz with amount, and hiss from an xorshift generator scaled by amount. `amount <= 0.0` returns the input untouched.
- [ ] **Step 4: Run** the tests and the engine no-allocation test — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): tape effect with wobble, hiss and a dulled top end`

### Task 8: Vibrato

**Files:**
- Modify: `crates/pulsepad-dsp/src/engine.rs` (LFO into `set_pitch_ratio`)

**Interfaces:**
- Consumes: `ModTarget::Vibrato`, `PolySynth::set_pitch_ratio(ratio: f32)`.

- [ ] **Step 1: Write failing tests** in `engine.rs`.
  - `vibrato_wobbles_synth_pitch_at_about_5_5_hz`: a slot `RightStickY → Vibrato` depth 1.0, stick at 1.0, one synth note held for 2 s; the per-cycle period of the output oscillates 10..=12 times in 2 s, and the peak deviation is 40..=60 cents.
  - `zero_vibrato_is_bit_identical`: an engine with a Vibrato slot at depth 0 renders the same samples as one without the slot.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features vibrato` — expected: FAIL.
- [ ] **Step 3: Implement.** Engine keeps `vib_phase: f32`. `depth = mv(ModTarget::Vibrato).abs().min(1.0)`; if `depth > 0` then `cents = 50.0 * depth * sin(vib_phase)`, phase advances at 5.5 Hz; pitch ratio = `2^(mv(Pitch)) * 2^(cents / 1200)`. Update the ratio at least every 64 samples inside the block so the wobble is smooth. Depth 0 leaves the existing `set_pitch_ratio` call exactly as it is.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): vibrato mod target for the synth`

### Task 9: Tempo-synced delay

**Files:**
- Modify: `crates/pulsepad-dsp/src/engine.rs` (where `fx_p.delay_time_s` is built; `bpm` is computed about line 563 — move it above)

- [ ] **Step 1: Write failing tests** in `engine.rs`.
  - `synced_delay_follows_tempo`: preset `delay_sync: Eighth`, `delay_wet 1.0`, feedback 0, `set_host_tempo(Some(120.0))`; an impulse from a sampler pad echoes 0.25 s later (± 2 ms). At 80 BPM with `DottedEighth` the echo is at 0.5625 s.
  - `unsynced_delay_is_unchanged`: `delay_sync: Off` renders bit-identically to a preset without the field.
  - `synced_delay_time_is_clamped`: at 20 BPM with `Quarter` the delay time is capped at `fx::MAX_DELAY_S`, no panic.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features synced_delay` — expected: FAIL.
- [ ] **Step 3: Implement.** When `p.fx.delay_sync.beats()` is `Some(b)`, `delay_time_s = 60.0 / bpm * b` and `ModTarget::DelayTime` is ignored; otherwise today's formula.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): delay time can follow the tempo`

### Task 10: Lo-fi drum kit

**Files:**
- Modify: `crates/pulsepad-dsp/src/sampler.rs`, `crates/pulsepad-dsp/src/engine.rs`
- Check: `crates/pulsepad-plugin/src/lib.rs` and `worker.rs` for how user samples are re-sent after a preset change

**Interfaces:**
- Produces: `pub fn generate_lofi_kit(sample_rate: u32) -> [SampleBuffer; PAD_COUNT]` with names, in pad order: "Dusty Kick", "Soft Snare", "Closed Hat", "Open Hat", "Rim", "Shaker", "Low Tom", "Vinyl Tick". `SampleBank::swap_kit(&mut self, other: &mut [SampleBuffer; PAD_COUNT])` — swaps all eight pads, stops their voices, no allocation.

- [ ] **Step 1: Write failing tests.**
  - sampler: `lofi_kit_is_eight_finite_soft_sounds` — eight buffers with the names above, each non-empty, all samples finite, peak `<= 1.0`, each at most 1.5 s; the lo-fi "Closed Hat" has a lower spectral centroid than the classic "Metallic Hat".
  - engine: `loading_a_lofi_preset_switches_the_kit_and_back` — load a preset with `kit: LoFi`, hit pad 0, capture; load a `Classic` preset, hit pad 0, capture; the two differ, and the Classic capture equals a fresh engine's pad 0. Extend `process_block_and_preset_commands_never_allocate_or_free` with a kit-changing `LoadPreset`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features lofi` — expected: FAIL.
- [ ] **Step 3: Implement.** Synthesize the kit like `generate_factory_kit` (softer transients, low-passed noise, slight pitch droop). The engine builds both kits in `new`, keeps the unused one in `spare_kit`, tracks `active_kit: KitKind`, and calls `swap_kit` when a loaded preset asks for the other. User-dropped samples: confirm the app (`load_preset_samples`) and the plugin re-send them after every preset load; if the plugin does not, keep its current behaviour and note it in the commit.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): lo-fi drum kit selectable per preset`

### Task 11: Audibility test and the seven presets remapped

**Files:**
- Modify: `crates/pulsepad-dsp/src/presets.rs` (`factory_presets`, tests)
- Possibly modify: `crates/pulsepad-dsp/src/engine.rs` (only if `Volume` must reach the sampler; then at-rest output must stay bit-identical)

**Interfaces:**
- Produces, in the presets test module, reused by Task 12: `enum Probe { L2, R2, LeftStick, RightStick, GyroPitch, GyroRoll, Shake, Touchpad }` and `fn audible_score(preset: &Preset, control: Probe) -> f32`.

- [ ] **Step 1: Write the failing test** `every_analog_control_is_audible_in_every_factory_preset`. For each preset and each `Probe`: render 1.5 s with pads 0 and 4 held and the control at rest, then again with the control at full travel (sticks: both axes at +1; touchpad: finger at (0.9, 0.1); gyro: 0.8 of range; shake: 1.0). Score = the largest of: level change in dB / 3.0; spectral-centroid change in % / 20.0; pitch change in cents / 30.0; left-right balance change in dB / 3.0; drop in waveform-envelope correlation / 0.2. Pass when score `>= 1.0`. For presets with `mute_internal_audio`, instead require that the control changes at least one outgoing CC or pitch-bend value by `>= 16` (7-bit). Exemptions go in `const EXEMPT: &[(&str, Probe, &str)]` (preset name, control, reason); start it empty.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features every_analog_control` — expected: FAIL, listing each dead (preset, control).
- [ ] **Step 3: Remap presets 01-06** to the shared layout in spec section 6.1: R2 → `Volume` + `FilterCutoff`; L2 → the preset's signature; `GyroPitch` → brightness, `GyroRoll` → `Pan`, each with a `control_shapes` deadzone of 0.15; `Shake` → `Stutter` or `Vibrato`; `RightStickX` → `Pitch` (about 0.17 = 2 semitones), `RightStickY` → `Vibrato`; left stick → delay and reverb amounts; touchpad X/Y → a delay pair. Set `octave_shift: true` on every preset with synth pads. Keep each preset's character (Acid keeps its stick filter; Glitch keeps shake stutter and uses drum targets). Preset 07 keeps its one-control-per-CC mapping; add `Tape` and `Vibrato` slots if sources are free.
- [ ] **Step 4: Run** the test — expected: PASS with `EXEMPT` empty, or with entries each justified in one line. Run the other preset tests and fix expectations that encode old mappings.
- [ ] **Step 5: Verify and commit** — `feat(presets): every control is audible in the seven factory presets`

### Task 12: Five new presets

**Files:**
- Modify: `crates/pulsepad-dsp/src/presets.rs`, `README.md` (preset list)

- [ ] **Step 1: Write failing tests.**
  - `factory_has_twelve_presets_with_these_names`: the last five names are `"08 · Lo-Fi Kit"`, `"09 · Lo-Fi Keys"`, `"10 · Lo-Fi Bass"`, `"11 · Lo-Fi Lead"`, `"12 · Right Place Keys"`.
  - `lofi_presets_share_a_key`: presets 09, 10, 11 have the same `root_note % 12`, and 10's root is at least 12 below 11's.
  - `lofi_kit_uses_the_lofi_kit_on_all_pads`: preset 08 has `kit == KitKind::LoFi`, eight `PadRole::Sampler` pads, `fx.tape > 0.0`.
  - `right_place_keys_plays_c_phrygian`: preset 12's eight pads resolve (through `ScaleQuantizer`) to the MIDI note set `{60, 61, 63, 65, 67, 68, 70, 72}`; `synth.wave_morph >= 2.5` (FM); `octave_shift == true`.
  - The Task 11 audibility test now covers twelve presets.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features presets` — expected: FAIL.
- [ ] **Step 3: Write the presets.** 08: all sampler pads, tape 0.35, L2 → `Tape`, R2 → `Bitcrush`, shake → `Stutter`, touchpad → `SamplerPitch` / `SamplerStart`. 09: `Chord9th`, soft attack, tape 0.3, `delay_sync: DottedEighth`, L2 → `Tape`. 10: sine with sub, short release, low root, L2 → `FilterCutoff`. 11: mellow pulse/sine, `RightStickY → Vibrato` 1.0, L2 → `ReverbWet`. 12: root C4, Phrygian, FM electric piano (`wave_morph` about 2.8, short attack, medium decay), light tape, `delay_sync: Eighth` with low wet. All follow section 6.1. Pad order for 12: cross, circle, square, triangle = C, D♭, E♭, F; d-pad up, down, left, right = G, A♭, B♭, C — unless the existing pad-index convention makes another order more playable; keep the eight notes.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(presets): four lo-fi presets and Right Place Keys`

### Task 13: Labels on the drawing

**Files:**
- Create: `crates/pulsepad-ui/src/labels.rs`
- Modify: `crates/pulsepad-ui/src/lib.rs` (`LayoutReport.labels: Vec<Rect>`), `crates/pulsepad-ui/src/blueprint.rs` (`paint_blueprint` draws them), `crates/pulsepad-ui/src/snapshot.rs` (`live_state` uses a preset with slots)

**Interfaces:**
- Produces:
  - `pub fn target_label(t: ModTarget) -> &'static str` — `FilterCutoff` "Filter", `FilterResonance` "Resonance", `FilterDrive` "Drive", `Pitch` "Bend", `Volume` "Loudness", `Bitcrush` "Crush", `DelayFeedback` "Echo repeats", `DelayWet` "Echo", `DelayTime` "Echo time", `ReverbWet` "Reverb", `ReverbSize` "Room", `SamplerStart` "Sample start", `SamplerPitch` "Sample pitch", `Pan` "Pan", `Stutter` "Stutter", `Tape` "Tape", `Vibrato` "Vibrato", `None` "".
  - `pub enum LabelGroup { L2, R2, LeftStick, RightStick, Tilt, Shake, Touchpad, Bumpers }`
  - `pub fn control_labels(p: &Preset) -> Vec<(LabelGroup, String)>` — one entry per group that has a role, in the enum's order. Targets joined with `" · "`, at most two, then `" +N"`.

- [ ] **Step 1: Write failing tests** in `labels.rs`.
  - `labels_come_from_enabled_slots`: slots `L2→FilterCutoff`, `L2→ReverbWet`, `L2→Pan`, a disabled `R2→Volume`, `GyroRoll→Pan`: result has `(L2, "Filter · Reverb +1")`, `(Tilt, "Pan")`, no `R2` entry.
  - `stick_axes_merge_into_one_label`: `RightStickX→Pitch`, `RightStickY→Vibrato` → `(RightStick, "Bend · Vibrato")`.
  - `fixed_roles_are_labelled`: `octave_shift: true` → `(Bumpers, "Octave − / +")`; every preset has a `Touchpad` entry containing `"press: Stutter"`.
  - ui (`lib.rs`): `labels_do_not_overlap_at_min_window` — at `MIN_WINDOW` with factory preset 01, the label rects in `LayoutReport.labels` do not intersect each other or the shell's bounding box, and lie inside the central panel.
- [ ] **Step 2: Run** `cargo test -p pulsepad-ui --no-default-features labels` — expected: FAIL.
- [ ] **Step 3: Implement.** Draw each label at a fixed anchor beside its control (left column for L2 / left stick / tilt, right column for R2 / right stick / shake, touchpad above the drawing), with a hairline leader to the control. Text is `LABEL` grey; it turns `AMBER` while `control_level` for any control in its group exceeds 0.05. When the central panel is too narrow, shrink the drawing before dropping labels.
- [ ] **Step 4: Run** the tests; **snapshot and look** at 960×600 and 1120×700.
- [ ] **Step 5: Verify and commit** — `feat(ui): the drawing says what each control does in the current preset`

### Task 14: L1 + PS steps back

**Files:**
- Modify: `crates/pulsepad-standalone/src/app.rs` (`controller_buttons`), `crates/pulsepad-ui/src/panels.rs` (`button_role`, `inspector_empty`), `README.md` (Controller buttons table)

- [ ] **Step 1: Extend the test** `l3_r3_and_ps_toggle_latch_arp_and_step_presets`: from preset 0, PS pressed while L1 is held selects the last preset; PS alone then selects preset 0. Run — expected: FAIL.
- [ ] **Step 2: Implement.** In `controller_buttons`: on a PS press, previous when `snap.button(ControlId::L1)`, else next. Inspector row: `PS` "Next preset · L1+PS: previous".
- [ ] **Step 3: Run** the test — expected: PASS.
- [ ] **Step 4: Verify and commit** — `feat(standalone): L1 + PS selects the previous preset`

---

# Stage 3 — looper (standalone only)

### Task 15: Looper core

**Files:**
- Create: `crates/pulsepad-dsp/src/looper.rs`
- Modify: `crates/pulsepad-dsp/src/lib.rs` (export)

**Interfaces:**
- Produces:

```rust
pub const LOOP_LAYERS: usize = 4;
pub const MAX_LOOP_SECONDS: f32 = 32.0;

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LooperCommand {
    /// Create button: count-in / start / stop recording, or arm an overdub.
    Record,
    /// Options button: start or stop playback.
    PlayStop,
    Undo,
    Clear,
    SetBpm(f32),          // cleaned to 60.0..=180.0; ignored while any layer exists
    SetBeatsPerBar(u8),   // cleaned to 2..=12; ignored while any layer exists
    SetMetronome(bool),
    SetLayerMuted { layer: u8, muted: bool },
    SetOffsetMs(f32),     // cleaned to -100.0..=100.0
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum LayerState { #[default] Empty, Armed, Recording, Playing, Muted }

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum Transport { #[default] Idle, CountIn, Recording, Playing, Stopped }

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct LooperTelemetry {
    pub transport: Transport,
    pub layers: [LayerState; LOOP_LAYERS],
    pub bpm: f32,
    pub beats_per_bar: u8,
    pub metronome: bool,
    /// Loop length in bars; 0 until the first layer is closed.
    pub bars: u16,
    /// Position inside the loop (or the count-in) in beats.
    pub beat_pos: f32,
    /// True while the clock should drive arp, stutter and synced delay.
    pub clock_on: bool,
}

pub struct Looper { /* private */ }
impl Looper {
    /// Allocates LOOP_LAYERS stereo buffers of MAX_LOOP_SECONDS. Call off the audio thread.
    pub fn new(sample_rate: f32) -> Self;
    pub fn command(&mut self, c: LooperCommand);
    /// Frames to shift recordings earlier (output latency reported by the stream).
    pub fn set_latency_frames(&mut self, frames: u32);
    /// `live_*`: engine output for this block (recorded when recording).
    /// `out_*`: receives unmuted layer playback plus the metronome click; live is NOT added.
    pub fn process(&mut self, live_l: &[f32], live_r: &[f32],
                   out_l: &mut [f32], out_r: &mut [f32]) -> LooperTelemetry;
    /// Clock tempo while `clock_on`, else None.
    pub fn tempo(&self) -> Option<f32>;
    /// Loop length in frames; 0 with no closed layer.
    pub fn loop_frames(&self) -> usize;
    /// Copy up to `max_frames` frames of the unmuted-layer mix (no metronome), starting at
    /// loop frame `from`, into `dst` as interleaved stereo. Returns frames copied.
    /// Allocation-free: `dst.len()` must be at least `2 * max_frames`.
    pub fn copy_mix(&self, from: usize, max_frames: usize, dst: &mut [f32]) -> usize;
}
```

Defaults: 80 BPM, 4 beats per bar, metronome on once the clock is on, offset 0 ms.

- [ ] **Step 1: Write failing tests** in `looper.rs` (48 kHz, 256-frame blocks, 120 BPM and 4 beats so one bar = 96 000 frames, unless stated).
  - `count_in_lasts_one_bar_then_records`: `Record` → `Transport::CountIn` for 96 000 frames with four clicks in `out`, then `Recording`; nothing from the count-in is recorded.
  - `first_layer_ends_on_the_nearest_bar`: stop 0.2 bar after bar 2 → `bars == 2`, the extra is trimmed. Stop 0.2 bar before bar 2 → still `Recording` until the bar line, then `Playing` with `bars == 2`. Stop after 0.1 bar → `bars == 1`.
  - `playback_repeats_the_recording`: record a ramp for one bar; the next two passes of `out` equal the ramp except within 10 ms of the seam, where no sample-to-sample step exceeds the ramp's own step by more than 0.01.
  - `overdub_starts_at_loop_start_and_stops_after_one_pass`: `Record` mid-loop → layer 2 `Armed`; at the loop start → `Recording`; one loop later → `Playing`. The overdub holds only the live input of that pass, not layer 1.
  - `mute_undo_clear`: muting layer 1 removes it from `out` and keeps position; `Undo` empties the newest layer; `Undo` with one layer behaves as `Clear`; `Clear` → `Idle`, `bars == 0`, tempo unlocked.
  - `fifth_record_is_ignored`: with four layers, `Record` changes nothing.
  - `record_during_count_in_cancels`: `Record` again during the count-in returns to `Idle` (or to the prior `Playing` / `Stopped` if layers exist).
  - `recording_stops_at_32_seconds`: at 60 BPM the first layer auto-closes at 8 bars.
  - `tempo_and_meter_lock_while_layers_exist`: `SetBpm` / `SetBeatsPerBar` are ignored with a layer present; values clean to 60..=180 and 2..=12; NaN keeps the old value.
  - `clock_follows_spec`: `tempo()` is `None` at start; `Some(bpm)` after `Record` or `SetMetronome(true)`; `None` again after `Clear` with the metronome off.
  - `latency_shifts_recording_earlier_and_wraps`: latency 480 frames + offset +10 ms (480 frames): an impulse fed at loop frame 960 plays back at frame 0; an impulse fed at frame 100 plays back at `loop_frames() - 860`.
  - `metronome_is_never_recorded_or_exported`: with silent live input, `copy_mix` of the whole loop is all zeros while `out` has clicks.
  - `copy_mix_mixes_unmuted_layers`: two layers of constant 0.25 and 0.5, second muted → every copied sample is 0.25; no layers → returns 0.
  - `process_never_allocates`: a command storm plus 2 000 blocks inside the allocation guard the engine test uses (`engine.rs`, `process_block_and_preset_commands_never_allocate_or_free`); move that guard to a shared `#[cfg(test)]` module if it is private.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features looper` — expected: FAIL (module missing).
- [ ] **Step 3: Implement `Looper`.** Layers are `Box<[f32]>` interleaved stereo sized `ceil(32 s * sr) * 2`. Metronome: a 20 ms decaying sine, higher pitch on beat 1. `PlayStop` from `Stopped` restarts at frame 0; during `Recording` it closes the layer like `Record`. Blocks may straddle the bar line and the seam: handle the split inside `process`.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): four-layer audio looper with count-in, bar snapping and latency shift`

### Task 16: Sum limiter

**Files:**
- Create: `crates/pulsepad-dsp/src/sum_limiter.rs`
- Modify: `crates/pulsepad-dsp/src/lib.rs`

**Interfaces:**
- Produces: `pub struct SumLimiter` with `pub fn new(sample_rate: f32) -> Self`, `pub fn reset(&mut self)`, `pub fn process(&mut self, l: f32, r: f32) -> (f32, f32)`. Output magnitude never exceeds `fx::LIMIT`.

- [ ] **Step 1: Write failing tests.**
  - `transparent_up_to_the_ceiling`: any input with peak `<= 0.966` comes out `==` the input. The engine's own output never exceeds 0.966, so live playing alone is bit-identical to today.
  - `five_full_level_sources_stay_clean`: input = one sine at amplitude 4.5 for 2 s: output peak `<= 0.966`; after the first 50 ms its total harmonic distortion is below 1 %.
  - `gain_recovers`: after loud input stops, a 0.5-peak sine is back within 0.1 dB of unity inside 500 ms.
  - `non_finite_input_gives_zero`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-dsp --no-default-features sum_limiter` — expected: FAIL.
- [ ] **Step 3: Implement.** Stereo-linked peak follower (attack about 1 ms, release about 150 ms), gain = `min(1, fx::LIMIT / env)`, then a hard clamp to `±fx::LIMIT` as the ceiling (not `soft_limit`: the engine has already applied it, and a second pass would colour live playing). Return the input untouched while the gain is exactly 1.0.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(dsp): gain-riding limiter for the looper sum`

### Task 17: Looper in the standalone audio path

**Files:**
- Modify: `crates/pulsepad-standalone/src/audio_host.rs` (`AudioCore`, `EngineHandles`, `build_engine`, `render`, the cpal callback)

**Interfaces:**
- Consumes: `Looper`, `LooperCommand`, `LooperTelemetry`, `SumLimiter`, `OutputGain` (Task 5).
- Produces:
  - `EngineHandles.loop_tx: rtrb::Producer<LooperCommand>` (capacity 64).
  - `EngineHandles.loop_state: Arc<LoopShared>`; `pub struct LoopShared` holds the latest `LooperTelemetry` in atomics, with `pub fn get(&self) -> LooperTelemetry`.
  - `AudioCore::set_latency_frames(&mut self, frames: u32)`; the cpal callback calls it from `OutputCallbackInfo::timestamp()` (`playback - callback`, in frames), falling back to one buffer length.
  - Export hand-off: `pub struct ExportBuf { pub data: Vec<f32>, pub frames: usize }`; `EngineHandles.export_tx: Producer<ExportBuf>` and `EngineHandles.export_rx: Consumer<ExportBuf>` (capacity 1 each). The app sends a `data` already sized (`len`, not just capacity) to `2 * ceil(MAX_LOOP_SECONDS * sr)`. The audio thread fills it with `Looper::copy_mix`, at most `4 * MAX_BLOCK` frames per callback, sets `frames` and sends it back. It never resizes `data`; with nothing to export it returns `frames == 0` at once.

Render order per block: engine → `looper.process(live, loop_out)` → `live + loop_out` → × master gain → `SumLimiter` → output. While engine telemetry reports `output.mute_led` (the Mute button), the summed output ramps to zero and the loop keeps running. Each block: `engine.set_host_tempo(looper.tempo())`.

- [ ] **Step 1: Write failing tests** in `audio_host.rs` (use `build_engine` + `AudioCore::render` directly, as existing tests do).
  - `loop_plays_back_through_render`: hold a pad, send `Record`, render the count-in plus one bar, send `Record`, release the pad; later renders contain audio (RMS above -40 dBFS) with no pad held.
  - `render_without_a_loop_is_unchanged`: looper idle, master gain 1.0: `render` output is bit-identical to a bare `AudioEngine` fed the same snapshot.
  - `loop_clock_drives_engine_tempo`: with preset 05 (arp), arp note spacing matches 125 BPM before `Record` and 80 BPM after.
  - `mute_silences_loop_but_keeps_position`: with a loop playing and Mute toggled, output is zero and `beat_pos` keeps advancing.
  - `four_layers_plus_live_never_exceed_the_limit`: four loud layers and a held pad: every output sample `<= 0.966`.
  - `export_fills_the_buffer_across_callbacks`: after recording one bar, an `ExportBuf` comes back with `frames` = one bar and non-zero data; with no layers it comes back with `frames == 0`.
  - `a_new_core_starts_with_an_empty_loop`: `build_engine` again → `Idle` and four `Empty` layers.
  - No-allocation: commands, an export and 1 000 rendered blocks inside the allocation guard.
- [ ] **Step 2: Run** `cargo test -p pulsepad-standalone --no-default-features loop` — expected: FAIL.
- [ ] **Step 3: Implement** as described. `loop_out` buffers are preallocated at `MAX_BLOCK`.
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(standalone): looper, sum limiter and loop clock in the audio path`

### Task 18: Looper controls in the app

**Files:**
- Modify: `crates/pulsepad-standalone/src/app.rs` (`controller_buttons`, `handle_action`, `install`, `publish`), `crates/pulsepad-standalone/src/settings.rs`, `crates/pulsepad-ui/src/state.rs`, `crates/pulsepad-plugin/src/editor.rs` (`looper: None`)

**Interfaces:**
- Produces:
  - `UiAction::Loop(LoopAction)` with `pub enum LoopAction { Record, PlayStop, Undo, Clear, SetBpm(f32), SetBeatsPerBar(u8), SetMetronome(bool), SetLayerMuted { layer: usize, muted: bool }, SetOffsetMs(f32), Export }`.
  - `UiViewState.looper: Option<LoopView>`; `pub struct LoopView { pub transport: LoopTransport, pub layers: [LoopLayer; 4], pub bpm: f32, pub beats_per_bar: u8, pub metronome: bool, pub bars: u16, pub beat_pos: f32, pub offset_ms: f32, pub exporting: bool }`. `LoopTransport` and `LoopLayer` are the dsp enums re-exported if `pulsepad-ui` already depends on `pulsepad-dsp` (check its `Cargo.toml`); otherwise mirror them in `state.rs` with the same variants and convert in `app.rs`.
  - `AppSettings.loop_offset_ms: f32` (default 0.0, cleaned to -100.0..=100.0, NaN → 0.0), `AppSettings.loop_bpm: f32` (default 80.0, 60..=180), `AppSettings.loop_beats: u8` (default 4, 2..=12).

Button rules (edges from `prev_buttons`; hold = 600 ms; the clock is injectable in tests):
- Create released before 600 ms → `Record`. Create held 600 ms → `Clear` (fires once, at 600 ms; the release then does nothing).
- Options released before 600 ms → `PlayStop`. Options held 600 ms → `Undo`.
- If Create and Options are down together at any moment of a press, neither produces a loop action for that press (panic owns the chord).

- [ ] **Step 1: Write failing tests** in `app.rs`.
  - `create_and_options_drive_the_looper`: tap Create → view `looper.transport == CountIn`; tap Options with a loop → `Stopped`; hold Options 600 ms → newest layer `Empty`; hold Create 600 ms → `Idle`.
  - `panic_chord_never_reaches_the_looper`: Create + Options together, pressed in either order and released in either order, sends no looper command, and panic behaves as today.
  - `two_quick_create_taps_cancel_the_count_in`: transport returns to `Idle`.
  - `loop_settings_survive_restart`: `SetBpm(92.0)`, `SetBeatsPerBar(10)`, `SetOffsetMs(25.0)` are saved and re-applied to the looper by a new `HostApp`; out-of-range values in the file are cleaned.
  - `audio_restart_clears_the_loop_and_says_so`: record a layer, change the buffer size → view shows four `Empty` layers and `status()` contains `"loop cleared"`; tempo, beats, offset and metronome are re-sent to the new looper. With no layers, a restart shows no such status.
- [ ] **Step 2: Run** `cargo test -p pulsepad-standalone --no-default-features looper` — expected: FAIL.
- [ ] **Step 3: Implement.** `LoopAction` → `LooperCommand` over `loop_tx`; a full ring sets a status line instead of blocking. `publish` copies `LoopShared::get()` into `LoopView`. `Export` is handled in Task 20; until then it sets the status "export not available yet".
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(standalone): Create and Options drive the looper; loop settings are remembered`

### Task 19: Loop strip and loop offset in the UI

**Files:**
- Create: `crates/pulsepad-ui/src/loop_strip.rs`
- Modify: `crates/pulsepad-ui/src/lib.rs` (a `Panel::top("loop")` under the header when `state.looper.is_some()`; `LayoutReport.loop_strip: Option<Rect>`), `crates/pulsepad-ui/src/panels.rs` (`audio_midi_popover` gains a "Loop offset" row; `button_role` and `inspector_empty` rows for Create / Options), `crates/pulsepad-ui/src/snapshot.rs` (`live_state` gets a `LoopView` with two playing layers and one recording)

**Interfaces:**
- Consumes: `LoopView`, `UiAction::Loop`, `LoopAction`.
- Produces: `pub fn loop_strip(ui: &mut Ui, v: &LoopView, out: &mut Vec<UiAction>)`.

Layout, left to right: caption "LOOP"; buttons record (●), play/stop (▶ / ■), "Undo", "Clear"; BPM drag value; beats-per-bar drag value shown as `N/4`; "click" chip; four layer slots; `bar B.b / N` readout; "Export" button (disabled and labelled "Exporting…" while `v.exporting`; disabled with no layers).

Colours: playing layers and the position readout amber; the recording slot and the lit record button use the same red as PANIC; muted layers grey; empty slots graphite. BPM and beats controls are disabled while any layer is not `Empty`.

- [ ] **Step 1: Write failing tests** in `lib.rs`.
  - `loop_strip_buttons_emit_actions`: clicking record, play, Undo, Clear, the click chip (metronome on), slot 1 (playing) and Export emits `Loop(Record)`, `Loop(PlayStop)`, `Loop(Undo)`, `Loop(Clear)`, `Loop(SetMetronome(false))`, `Loop(SetLayerMuted { layer: 0, muted: true })`, `Loop(Export)` in turn.
  - `loop_strip_is_absent_without_a_looper`: `looper: None` → `LayoutReport.loop_strip == None`, and the other rects equal today's.
  - `tempo_is_locked_while_layers_exist`: dragging BPM with a playing layer emits nothing.
  - `layout_fits_with_the_loop_strip`: at `MIN_WINDOW` the strip fits on one row and the pad bank's last row is fully visible.
  - `loop_offset_row_emits_action`: dragging the row in the popover emits `Loop(SetOffsetMs(v))`, `-100.0 <= v <= 100.0`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-ui --no-default-features loop` — expected: FAIL.
- [ ] **Step 3: Implement.** Inspector rows: `CREATE` "Loop: record · hold: clear", `OPTIONS` "Loop: play / stop · hold: undo" (standalone); "No action in the plugin" otherwise.
- [ ] **Step 4: Run** the tests; **snapshot and look** at 960×600 and 1120×700.
- [ ] **Step 5: Verify and commit** — `feat(ui): loop strip with layers, tempo, metronome and export`

### Task 20: Export to WAV

**Files:**
- Create: `crates/pulsepad-standalone/src/export.rs`
- Modify: `crates/pulsepad-standalone/src/lib.rs`, `crates/pulsepad-standalone/src/app.rs`, `crates/pulsepad-standalone/src/main.rs` (pass `default_export_dir()`)

**Interfaces:**
- Consumes: `ExportBuf`, `export_tx`, `export_rx` (Task 17), `SumLimiter`.
- Produces:
  - `pub fn default_export_dir() -> PathBuf` — `dirs::audio_dir()`, else `dirs::document_dir()`, else `"."`, joined with `PulsePad`.
  - `pub fn export_name(unix_secs: u64) -> String` — `loop-YYYYMMDD-HHMMSS.wav` in UTC, computed from the Unix time (no new dependency).
  - `pub fn write_loop_wav(dir: &Path, name: &str, sample_rate: u32, interleaved: &[f32]) -> Result<PathBuf, String>` — creates `dir`; 24-bit stereo via `hound`; every frame through one fresh `SumLimiter`; written to `<name>.tmp` then renamed; if `<name>` exists, append `-2`, `-3`, … before `.wav`.
  - `HostApp::new` gains a last argument `export_dir: PathBuf`.

- [ ] **Step 1: Write failing tests.**
  - `export.rs`: `export_name_formats_utc_time` — `export_name(1_796_173_261) == "loop-20261202-010101.wav"`; `export_name(0) == "loop-19700101-000000.wav"`; `export_name(951_782_400) == "loop-20000229-000000.wav"`. `written_wav_reads_back` — 0.5 s of a 0.25-amplitude stereo signal reads back through `hound` as 24-bit, 2 channels, the right rate and length, samples within 1e-4. `loud_input_is_limited` — samples of 3.0 read back `<= 0.966`. `existing_name_gets_a_suffix`. `unwritable_dir_is_an_error_and_leaves_no_tmp` (a file where the directory should be).
  - `app.rs`: `export_writes_one_pass_and_reports_the_path` — record one bar, `Loop(Export)`, tick until done: exactly one `.wav` in the export dir, `status()` contains its full path, `view().looper.exporting` goes true then false. `export_with_nothing_to_write_only_shows_a_status` — no layers, and separately all layers muted: no file, status contains `"nothing to export"`. `export_to_an_unwritable_folder_shows_the_error`. `a_second_export_while_one_runs_is_ignored`.
- [ ] **Step 2: Run** `cargo test -p pulsepad-standalone --no-default-features export` — expected: FAIL.
- [ ] **Step 3: Implement.** On `Loop(Export)`: the app builds the sized `ExportBuf` and sends it; `tick` polls `export_rx`; on a reply with `frames > 0` it spawns a thread running `write_loop_wav` and reports back over an `mpsc` channel as `save_job` does. All layers muted counts as nothing to export (the mix is silent: treat an all-zero buffer as nothing to export).
- [ ] **Step 4: Run** the tests — expected: PASS.
- [ ] **Step 5: Verify and commit** — `feat(standalone): export the loop as a 24-bit WAV`

### Task 21: README, screenshots, final check

**Files:**
- Modify: `README.md`, `docs/images/*.png`

- [ ] **Step 1: README.** Add a "Looper" section (the five steps of spec 7.1, the loop strip, the loop-offset setting and how to tune it by ear, where exports go). Update the Controller buttons table (Create, Options, L1+PS), the preset list (twelve), and mention Tape, vibrato and master volume. State plainly that the looper is standalone-only.
- [ ] **Step 2: Refresh screenshots** from `target/snapshots` into `docs/images`.
- [ ] **Step 3: Mutation spot-checks.** Temporarily break each of these and confirm a test fails, then restore: the bar rounding in `Looper`; the metronome exclusion from recording; the panic-chord guard in `controller_buttons`; the `tape == 0` bypass; the `SumLimiter` unity bypass.
- [ ] **Step 4: Run** the full done line three times (the suite has one known timing-sensitive MIDI test under load) — expected: PASS each time.
- [ ] **Step 5: Commit** — `docs: looper, new presets and controls in the README`
- [ ] **Step 6: Report to the owner** what needs their hands (spec section 10): the trigger drawing, labels and loop strip look; the Right Place Keys notes; preset feel; the loop offset on the real device; the Windows build; and whether Task 1's dropdown fix works on Windows.
