# PulsePad: Playable Instrument — Design

**Date:** 2026-12-03
**Status:** Awaiting user approval
**Branch:** `pulsepad`
**Builds on:** `2026-12-02-gamepad-audio-controller-design.md`

## 1. Intent and why

The owner played PulsePad on Windows with a real DualSense. It makes sound, but it is not yet
an instrument you can make music on:

- Sticks felt dead in most presets, the gyro and triggers in most, the touchpad in some.
- Only one part can be played at a time, so a track (drums + chords + bass + melody) is
  impossible.
- Several UI problems get in the way (section 5).

Success: one person with one controller can build a short lo-fi track in the standalone app
and save it as a WAV, and can play a recognisable riff such as the main melody of Radiohead's
*Everything In Its Right Place*. Every analog control does something clearly audible in every
preset.

## 2. Goals, non-goals, anti-goals

**Goals**
- A shared control layout across melodic presets, so what the hands learn carries over.
- Every analog control makes an obvious change in every factory preset, enforced by a test.
- A Tape effect (lo-fi character) and five new presets.
- A four-layer audio looper with tempo, metronome and WAV export, in the standalone app.
- The UI fixes and additions in section 5.

**Non-goals**
- Looper in the plugin (a DAW already loops). Create and Options do nothing in the plugin.
- Editing or re-timing a recorded layer. A layer is undone and replayed.
- Saving a loop session between app runs. Export is the way to keep it.
- Sending loop playback as MIDI.
- Song arrangement, more than four layers, per-layer volume.

**Anti-goals**
- Any existing preset or user preset file sounding different after an update, except the seven
  factory presets, whose mappings are deliberately reworked.
- Any allocation, lock or file access on the audio thread.
- Output above -0.3 dBFS, including with four layers plus live playing.

**This reverses one earlier decision.** The first spec listed "loop recording" as a non-goal
and left it to the DAW. The owner now wants it in the standalone app.

## 3. Constraints (unchanged from the Phase 2 plan)

- Audio thread: no allocation, locks or file access. The existing no-allocation test pattern in
  `engine.rs` must cover the looper.
- Every new saved field needs a serde default that keeps today's sound.
- New `ModTarget` variants go at the end of the enum.
- Clean every value read from a file.
- Master limit stays at -0.3 dBFS (`fx::LIMIT`).
- Amber is only for active or live things.
- Failing tests first. Do not push, merge or publish.

## 4. Approaches considered (looper)

1. **Record sound per layer — chosen.** Each layer is a preallocated buffer that captures the
   engine's output. Any preset works on any layer; cheap to run; export is a mix of the
   buffers. A layer cannot be edited, only undone.
2. **Record notes and replay them.** Editable and re-timeable, but the app has one synth and one
   sampler, so all layers would play with the current preset's sound. Drums and keys could not
   coexist. Rejected.
3. **Four engine instances, one per layer, each replaying notes.** Editable with per-layer
   sound, but about four times the CPU and a restructuring of the engine. Rejected as too
   costly for the benefit.

The owner picked 1. The control layout, presets, Tape and UI work have one sensible route each.

## 5. Stage 1 — UI fixes

Each item ships with a UI test that would have caught it.

1. **Audio output dropdown does nothing.** The owner's report: "I click the dropdown and
   nothing appears" — the list never opens (Windows, standalone). In `panels.rs::audio_midi_popover` the device and
   MIDI `ComboBox`es sit inside `egui::Popup::menu`. Suspected cause: the menu closes or blocks
   the nested dropdown. Not yet confirmed. Reproduce it in a test first (open the popover, open
   the dropdown, pick a device, expect `UiAction::OpenAudioSettings`), then fix. The same must
   hold for the MIDI dropdown. If the test passes without a fix, the fault is elsewhere
   (platform or device path): stop and report to the owner rather than guessing.
2. **Preset name does not fit.** The header box grows to fit the name up to a sensible cap;
   longer names end in "…" on one line (never wrap, as "01 · Obsidian Reese + Foley" does
   today). Clicking the name opens a list of all presets to pick from directly. The list must
   not repeat bug 1.
3. **Triggers look wrong.** Today L1/R1 and L2/R2 are plain rectangles floating above the body.
   Redraw them as on a real DualSense seen from the front: L1/R1 as slim curved bumpers that
   follow the shoulder line and touch the body, L2/R2 as the rounded triggers rising behind
   them. L2/R2 fill with amber by press depth. Hit-testing and existing blueprint tests keep
   working. The owner judges the result from a snapshot.
4. **Wide, short windows.** At about 2000×590 the drawing is huge and the spectrum is a sliver.
   Cap the drawing's scale and give the spectrum a minimum height (builder picks; about
   120 px). Check snapshots at 960×600, 1120×700 and 2000×590.
5. **Master volume.** A control in the header of the standalone app. Saved in `settings.ron`
   (default 1.0 = today's level, cleaned to 0..=1). Applied at the final output, before the
   final limiter. Not in the plugin.

## 6. Stage 2 — controls and sound

### 6.1 Shared layout

While playing, both thumbs are on the pads, so sticks are out of reach; index fingers
(triggers) and wrists (gyro) are free. Every melodic preset follows this backbone and may add
its own twist on top:

| Control | Job |
|---|---|
| R2 | Loudness and bite: louder and brighter as it is squeezed (`Volume` + `FilterCutoff`). At rest notes still sound at a medium level. |
| L2 | The preset's signature move (filter sweep, tape wobble, reverb swell…). |
| Gyro tilt | Gentle colour: forward = brighter, roll = pan. A dead zone around level so normal handling changes nothing. |
| Shake | Stutter or vibrato. |
| Right stick | X = pitch bend, Y = vibrato or a second colour. Springs back to no effect. |
| Left stick | Delay and reverb amounts. |
| Touchpad | X/Y = delay time/feedback or another paired effect. |
| L1 / R1 | Octave down / up: `octave_shift` on in every melodic preset. |

Drum-only presets (Glitch, Lo-Fi Kit) use the same controls for drum-appropriate targets
(sampler pitch, start, bitcrush, stutter, tape).

`ModTarget::Volume` scales only the synth today (`engine.rs`: `volume * (1 + mod)`). The builder
decides whether drum presets need it to reach the sampler too; if so it must not change
existing presets' sound at rest.

### 6.2 Audibility rule

A test runs every factory preset and, for each of: L2, R2, left stick, right stick, gyro
pitch, gyro roll, shake, touchpad — renders audio with the control at rest and at full travel,
and fails unless the two differ clearly (level, brightness, pitch, pan or timing; the builder
picks measurable thresholds, for example 3 dB or a 20 % shift in spectral centroid). The muted
MIDI-bridge preset is checked on its MIDI output instead. Any exemption is listed in the test
with a reason.

### 6.3 Tape effect

One new master effect giving lo-fi character: slow pitch wobble (wow and flutter), hiss, and a
dulled top end, all scaled by one amount.

- `FxParams.tape: f32`, 0..=1, serde default 0 = off and bit-identical to today.
- `ModTarget::Tape` appended at the end of the enum.
- A matching plugin parameter with a new id.
- Position in the chain and the DSP are the builder's call; it must sit before the limiter.

### 6.3a Vibrato (design author's call)

The layout uses vibrato, and the engine has none (`ModTarget::Pitch` is a static offset). Add
it: a pitch LFO on the synth at a fixed musical rate (builder picks, about 5.5 Hz), depth set
by a new `ModTarget::Vibrato` appended after `Tape`, up to about ±50 cents at full depth. Zero
depth is bit-identical to today. It needs its MIDI CC row and the plugin's mod-target range
widened like any new target. No rate or depth fields on the preset.

### 6.4 Tempo-synced delay

`FxParams.delay_sync`: off (default), 1/4, 1/8, dotted 1/8. When on, delay time follows the
current tempo (the loop clock when it is on, otherwise the preset's arp bpm, or the host tempo
in the plugin).

### 6.5 Lo-fi drum kit

The built-in kit (`sampler.rs::generate_factory_kit`: kick, snare, hat, clap, click, tom, zap,
sub drop) is too hard-edged for lo-fi. Add a second synthesized kit of eight softer, dustier
sounds (kick, snare, closed hat, open hat, rim, shaker and two more of the builder's choice).
A preset field selects the kit; serde default = the current kit. No audio files are bundled.

### 6.6 Presets

Keep the seven factory presets and remap them to 6.1 so they pass 6.2. Add five:

| Name | Sound |
|---|---|
| 08 · Lo-Fi Kit | The lo-fi kit on all eight pads; tape on by default. |
| 09 · Lo-Fi Keys | Soft chords (chord scale), tape wobble, synced delay. |
| 10 · Lo-Fi Bass | Round sub bass, short release, low octave. |
| 11 · Lo-Fi Lead | Mellow single-note melody voice, vibrato on the right stick. |
| 12 · Right Place Keys | FM electric piano. The eight pads give one octave of the scale that riff uses (C D♭ E♭ F G A♭ B♭ C — C Phrygian, already available). The builder lays out the notes; the owner checks them by ear and may ask for changes. |

The four lo-fi presets share a key and work together at the default loop tempo.

### 6.7 Labels on the drawing

The controller drawing shows a short label next to each analog control saying what it does in
the current preset, for example `L2 — Filter sweep`, and the label turns amber while that
control is moving. Labels are derived from the preset's enabled mod slots (friendly names for
targets; at most two targets per control, then "+N"), so user presets get them too. Fixed
roles (L1/R1 octave, touchpad press stutter) are labelled as well. Labels must not overlap the
drawing or each other at 960×600.

### 6.8 Preset stepping

With twelve presets and a looper, PS = next alone is slow. Keep PS = next and add
L1 + PS = previous (standalone only). Update the inspector button list and the README table.

## 7. Stage 3 — looper (standalone only)

### 7.1 What the player does

1. Set a tempo (default 80 BPM, range 60–180) and beats per bar (default 4, range 2–12; the
   Radiohead riff is in 10).
2. Press **Create**. One bar of metronome clicks counts in, then recording starts.
3. Press **Create** again. The layer ends on the nearest bar line: if that line has just
   passed, the extra is trimmed; if it is just ahead, recording runs on to it. Minimum one bar.
   The loop starts playing at once.
4. Switch preset (PS). Press **Create** to add a layer: recording starts at the next loop start
   and stops by itself after one pass. Up to four layers.
5. **Options** starts and stops playback. Holding **Options** undoes the newest layer (undoing
   layer 1 clears the loop). Holding **Create** clears everything. Options + Create together
   stays panic and must not also trigger loop actions.

Every action is also a button in the loop strip, so the looper works with the mouse alone.

### 7.2 Rules

- A layer records the engine's output only (what the player is playing), never the other
  layers or the metronome.
- The first layer fixes the loop length. Limit: 32 seconds; reaching it ends the recording.
- Tempo and beats per bar lock while any layer exists.
- Each layer can be muted and unmuted from the screen.
- The seam is click-free: a short crossfade at the loop point (builder picks, about 10 ms).
- The metronome is heard but never recorded or exported; it can be switched off.
- **Loop clock.** The clock is off until the player first presses Create or turns the metronome
  on, and turns off again when the loop is cleared and the metronome is off. While it is on,
  its tempo drives the arpeggiator, stutter and synced delay (through the existing
  `AudioEngine::set_host_tempo`). While it is off, presets use their own bpm exactly as today.
- The Mute button silences everything the app outputs, loops included; the loop keeps running.
- Final output = live engine + unmuted layers, × master volume, then limited so the sum never
  exceeds -0.3 dBFS.
- **Clean sum (design author's call).** Layers are recorded after the engine's limiter and can
  each peak near the ceiling, and `fx::soft_limit` is a waveshaper that distorts when pushed.
  So the looper sum goes through a gain-riding limiter (fast attack, smooth release; builder's
  DSP) that turns the level down instead of distorting, with `fx::soft_limit` kept last as the
  hard ceiling. With no layers playing the limiter must be transparent, so live playing sounds
  exactly as today. Export uses the same path.
- **Latency (design author's call).** The player plays to what they hear, which is later than
  what the callback is producing. Each recorded layer is shifted earlier by the stream's
  reported output latency, plus a user "loop offset" in milliseconds (saved in `settings.ron`,
  default 0, cleaned to -100..=100, shown in the Audio/MIDI popover) for what cannot be
  measured, such as Bluetooth controller delay. The shift must wrap correctly at the seam. The
  owner tunes the offset by ear on the real hardware.

### 7.3 Where it lives

- A `Looper` type in `pulsepad-dsp`: pure, no I/O, testable without a device. It owns four
  stereo buffers of 32 seconds each at the stream's sample rate (about 49 MB at 48 kHz),
  allocated when the stream opens, off the audio thread.
- The standalone audio callback (`audio_host.rs::render`) calls the engine, then the looper.
  The engine itself changes only for Tape, vibrato, delay sync and the kit.
- Controller buttons reach the looper the same way L3/R3/PS do today (edges detected in
  `app.rs`), sent to the audio thread as commands over the existing lock-free ring pattern.
- Looper state for the UI (position, bar, per-layer state) comes back as telemetry.

### 7.4 Export

An **Export** button writes one pass of the loop — unmuted layers mixed, limited, no
metronome — as a 24-bit stereo WAV at the stream's sample rate to
`<user audio or documents dir>/PulsePad/loop-YYYYMMDD-HHMMSS.wav`, and shows the full path in
the status line. Writing happens off the audio and UI threads, to a temporary name then
renamed. Export may pause loop playback while it runs. How the buffers reach the writer without
breaking the audio-thread rules is the builder's call.

### 7.5 Loop strip

A row under the header:

```
LOOP  [●] [▶] [Undo] [Clear]   80 BPM  4/4  [click]   1 ■  2 ■  3 ● REC  4 —   bar 3.2 / 4   [Export]
```

- Layer slots show empty, recording, playing or muted; clicking a slot mutes or unmutes it.
- Playing layers and the moving position use amber; recording uses the existing alert red
  (as PANIC does); empty slots are graphite.
- The strip is absent in the plugin.

## 8. Order of work

Three stages, each usable and committed on its own: Stage 1 (UI fixes), Stage 2 (controls and
sound), Stage 3 (looper). Each gets its own implementation plan section and passes the done
line: `cargo fmt --all --check && cargo test --workspace --no-default-features &&
cargo check --workspace`.

## 9. Left to the builder

- All DSP details: tape algorithm, the lo-fi kit's synthesis, crossfade length, metronome
  sound, thresholds in the audibility test.
- Exact depths and targets per preset, within 6.1 and 6.2.
- Widget choices, sizes and wording in the UI, within the existing visual style.
- Data structures and the command and telemetry shapes for the looper.
- The buffer hand-off for export.

## 10. Needs the owner

- Judging the redrawn triggers, labels and loop strip from snapshots.
- Checking the Right Place Keys notes and the feel of all presets on the real controller.
- Windows build and hardware checks carried over from Task 11 (including the mute light).
