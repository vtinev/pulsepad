# PulsePad

PulsePad turns a game controller (primarily the Sony DualSense) into a MIDI-generating
instrument with a built-in synth, sampler and FX. It runs as a standalone desktop app and as a
CLAP / VST3 plugin. Pads, sticks, triggers, gyro and touchpad are mapped to notes, CCs, pitch
bend and a 16-slot modulation matrix (every mod target has a fixed MIDI CC, see "MIDI output");
the DualSense lightbar, rumble and adaptive triggers answer back.

![PulsePad standalone app: header, loop strip, controller drawing, pad bank, spectrum, inspector and the synth / filter / sampler / FX rack](docs/images/pulsepad.png)

The window, top to bottom: the header (preset, scale, controller, MIDI out, level meter, panic,
audio settings), the loop strip, then the live controller in the middle. On the left are the
trigger meters, the gyro horizon and the pad bank; on the right, the input inspector and the
mod matrix; below, the spectrum and the four-module rack. Every control on the drawing is
labelled with what it does in the current preset, and turns amber while you use it.

Workspace layout:

| Crate | Purpose |
| --- | --- |
| `pulsepad-core` | Shared data types: presets, mappings, controller snapshot |
| `pulsepad-controller` | Controller hub: raw HID (DualSense) and `gilrs` (everything else) |
| `pulsepad-dsp` | Real-time engine: router, mod matrix, synth, sampler, FX, limiter |
| `pulsepad-ui` | egui UI shared by the standalone app and the plugin |
| `pulsepad-standalone` | Desktop app (eframe + cpal audio + midir MIDI out) |
| `pulsepad-plugin` | CLAP / VST3 plugin (`nice-plug` + `nice-plug-egui`) |
| `xtask` | Plugin bundler (`cargo xtask bundle ...`) |

## Build prerequisites

Rust (stable, 1.88 or newer for the plugin stack) with `~/.cargo/bin` on `PATH`.

Linux system packages (Debian/Ubuntu names):

```
pkg-config libhidapi-dev libasound2-dev libudev-dev libx11-dev libxcb1-dev \
libxcursor-dev libgl1-mesa-dev libwayland-dev libxkbcommon-dev
```

Windows and macOS need no extra system packages. macOS has not been built by the author.

Cargo features: every OS-facing piece is optional so the logic can be built and tested without
system libraries. `pulsepad-standalone` has `gui`, `audio`, `midi`, `hid`, `gilrs`;
`pulsepad-plugin` has `gui`, `hid`, `gilrs`. All are on by default.
`cargo test --workspace --no-default-features` runs the whole test suite with fake backends.

## Linux: controller access (udev)

DualSense raw HID needs read/write access to `/dev/hidraw*`. Install the shipped rule and reload:

```
sudo cp contrib/70-dualsense.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Re-plug the controller afterwards. Without the rule PulsePad falls back to `gilrs` and the UI
shows a banner with the same hint. The rule grants `0666` on the DualSense / DualSense Edge
hidraw nodes (USB and Bluetooth); tighten it (for example `TAG+="uaccess"`) if that is too
permissive for your machine.

## Standalone

```
cargo build --release -p pulsepad-standalone
./target/release/pulsepad-standalone
```

Pick the audio output and buffer size in the audio-settings popover, and a MIDI output port
to send the generated MIDI to other software. Drop a `.wav` onto a pad to replace its sample
(files larger than 10 MB are rejected). User presets are stored under
`<data dir>/pulsepad/presets` (`~/.local/share/pulsepad/presets` on Linux); dropped WAVs are
copied to `<data dir>/pulsepad/samples`, so a saved preset keeps its samples even if the
original file is moved. The master volume slider in the header sets the app's output level;
it is remembered between runs.

The layout fits windows down to 960 x 600:

<img src="docs/images/pulsepad-960x600.png" alt="PulsePad at 960 x 600" width="640">

## Looper (standalone app)

The standalone app records what you play into a four-layer loop. The plugin has no looper:
record in your DAW instead.

![Loop strip: record, play / stop, Undo, Clear, tempo, beats per bar, metronome, four layers, bar position, Export](docs/images/loop-strip.png)

Layer squares: amber is playing, red is recording (or armed for the next pass), grey is muted,
dark is empty.

1. Set the tempo (default 80 BPM, 60–180) and beats per bar (default 4, 2–12) in the loop
   strip under the header. Everything In Its Right Place is in 10.
2. Press **Create**. One bar of metronome clicks counts in, then recording starts.
3. Press **Create** again. The layer ends on the nearest bar line: just past it, the extra is
   trimmed; just before it, recording runs on to it (at least one bar, at most 32 seconds).
   The loop starts playing at once.
4. Switch preset (PS) and press **Create** to add a layer. It starts recording at the next loop
   start and stops by itself after one pass. Up to four layers.
5. **Options** starts and stops playback. Hold **Options** to undo the newest layer (undoing
   the first clears the loop); hold **Create** to clear everything. Options + Create together
   is still panic and never touches the loop.

The loop strip has a button for every action, so the looper also works with the mouse: record,
play / stop, Undo, Clear, tempo, beats per bar, the metronome (**click**; never recorded),
the four layers (click a playing layer to mute it), the bar position and **Export**. Tempo and
beats per bar are locked while the loop has layers. While the loop clock runs, the
arpeggiator, stutter and synced echo follow the loop tempo. Mute silences the loop too; it
keeps its place.

**Loop offset.** Recordings are shifted earlier by the output latency the audio driver
reports. If layers still sound late or early against the click, open Audio/MIDI and adjust
**Loop offset** (-100 to +100 ms; + moves new recordings earlier): record a few hits on the
click, listen, and nudge until they land on it. It applies to layers recorded afterwards and
is remembered with tempo and beats per bar. Changing audio settings clears the loop (the
status line says so).

**Export** writes one pass of the unmuted layers (no metronome) as a 24-bit stereo WAV,
`loop-YYYYMMDD-HHMMSS.wav` (UTC), to `<Music>/PulsePad` (Documents if there is no Music
folder). The status line shows the full path.

## Plugin (CLAP / VST3)

Build and bundle:

```
cargo xtask bundle pulsepad-plugin --release
# equivalent: cargo run -p xtask -- bundle pulsepad-plugin --release
```

Output: `target/bundled/pulsepad.clap` and `target/bundled/pulsepad.vst3`. Extra `cargo build`
flags are passed through (for example `--no-default-features --features gui` to build without
the HID / gilrs controller backends).

Install (copy or symlink the bundle):

| Format | Linux | macOS | Windows |
| --- | --- | --- | --- |
| CLAP | `~/.clap/` | `~/Library/Audio/Plug-Ins/CLAP/` | `%COMMONPROGRAMFILES%\CLAP\` |
| VST3 | `~/.vst3/` | `~/Library/Audio/Plug-Ins/VST3/` | `%COMMONPROGRAMFILES%\VST3\` |

Host notes:

* **Reaper**: loads both formats; point Preferences > Plug-ins > VST / CLAP at the folders
  above if needed, then rescan. Insert as an instrument and route its MIDI output to the
  tracks that should receive it.
* **Ardour**: VST3 and CLAP are discovered from the paths above (Window > Plugin Manager to
  rescan). The plugin emits MIDI; use a MIDI-output / instrument-with-MIDI-out routing.
* **SoundCraft**: place the bundle in the host's CLAP or VST3 folder and rescan.
  The author has not tested it there; report issues.

Plugin behaviour:

* Audio: stereo output, no inputs. MIDI out: notes, the CCs / pitch bend listed under "MIDI
  output", and CC123 on panic. No MIDI input; the controller is the input.
* Synth / filter / sampler / FX knobs and the 16 modulation slots (enable, depth, source,
  target) are host-automatable parameters. Curves, trigger profiles, pad configuration and
  pad samples are saved in the host project (`preset_state`). A pad WAV smaller than 2 MB is
  embedded in the project (up to 2 MB of embedded WAV in total per plugin instance), so it
  restores without the original file. Larger WAVs (or ones over the total) are stored as path
  plus content hash; if the file moved or changed, the editor shows a "missing WAV" status and
  that pad keeps the factory sample.
* Several instances share one controller. The instance whose editor you last clicked holds
  "output focus" and is the only one that drives the controller's lightbar / rumble / triggers.
* The editor window defaults to 1120 x 700.

## MIDI output

All MIDI is on channel 1. Every modulation-matrix target has a fixed message, sent only when
the (smoothed) value changes by at least one 7-bit step (pitch bend: 0.002):

| Target | Message | Target | Message |
| --- | --- | --- | --- |
| Pitch | Pitch bend | Reverb wet | CC 91 |
| Volume | CC 7 | Delay wet | CC 94 |
| Pan (centred) | CC 10 | Filter drive | CC 16 |
| Filter resonance | CC 71 | Bitcrush | CC 17 |
| Filter cutoff | CC 74 | Delay feedback | CC 18 |
| Delay time | CC 19 | Sampler start / pitch | CC 20 / CC 21 |
| Stutter | CC 22 | Reverb size | CC 23 |
| Tape (wow, flutter, dulling) | CC 85 | Vibrato | CC 1 (mod wheel) |

CC values are the modulation value clamped to 0..1, with these exceptions. Pan, filter cutoff
and filter resonance map -1..1 to 0..127 and rest at 64. Volume rests at 100, so letting go of a
control never mutes the receiving synth. After a panic or preset change, every CC sent so far is
sent again. The Windows built-in synth is never selected automatically, because it would play
its own notes on top of PulsePad. Choose "none" under Audio/MIDI to turn MIDI off. Pads send
note on / off; the Options + Create chord and the UI Panic button send note-offs and CC123.
Not produced: 14-bit CCs, channel pressure, CLAP note expressions.

## Factory presets

| Preset | Sound |
| --- | --- |
| 01 · Obsidian Reese + Foley | Dark minor bass on the D-pad, foley / kit samples on the face buttons |
| 02 · Warm Lo-Fi Chords + Kit | FM electric-piano 9th chords and a drum kit |
| 03 · Gyro Theremin & Drone | Held drone; touchpad and tilt play pitch and filter |
| 04 · Glitch Breakbeat Mangler | Eight drum pads; shake stutters, touch crushes |
| 05 · Acid Mono + 909 | Arpeggiated squelchy bass; left stick sweeps the filter |
| 06 · Astral Poly Pad | Slow 7th-chord pad; L2 swells the reverb |
| 07 · Pure DAW MIDI Bridge | No internal sound: every control sends MIDI |
| 08 · Lo-Fi Kit | Dusty lo-fi drums with tape; L2 warps the tape |
| 09 · Lo-Fi Keys | Electric-piano 9th chords in D with a dotted-eighth echo |
| 10 · Lo-Fi Bass | Round sine bass with sub, D Dorian |
| 11 · Lo-Fi Lead | Mellow pulse lead, D Dorian; right stick up adds vibrato |
| 12 · Right Place Keys | FM electric piano, C Phrygian across the eight pads |

Presets 09, 10 and 11 share a key, so they fit together with the 08 kit in one lo-fi track.
Melodic presets share one layout: R2 = louder and brighter, L2 = the
preset's signature move, tilt = brightness and pan (with a dead zone around level), shake =
stutter, right stick = pitch bend / vibrato, left stick = delay / reverb amount, touchpad = a
delay pair, L1 / R1 = octave down / up.
The FX bay's **Tape** slider (and the L2 move in the lo-fi presets) adds wow, flutter, hiss
and a darker top end; **Vibrato** is a pitch wobble of up to half a semitone, on the right stick
in the melodic presets.

## Controller buttons

![Controller drawing with preset 01's labels: triggers, sticks, touchpad, tilt and shake, with the pressed controls in amber](docs/images/controller.png)

| Button | Action |
| --- | --- |
| ✕ ○ □ △, D-pad | The eight pads (click or hold them on the drawing to play them too) |
| L1 / R1 (hold) | Pads one octave down / up, when the preset turns octave shift on |
| L2 / R2, sticks, gyro, shake, touchpad position | Sound changes through the preset's mod matrix |
| Touchpad press (hold) | Stutter at full depth |
| Mute | App audio off / on; MIDI keeps playing and the button lights while off |
| Options + Create (hold) | Panic: all notes off |
| Create | Looper: count in and record, close the layer, add a layer; hold: clear (standalone app) |
| Options | Looper: play / stop; hold: undo the newest layer (standalone app) |
| L3 | Latch on / off (standalone app) |
| R3 | Arpeggiator on / off (standalone app) |
| PS | Next preset; L1 + PS: previous preset (standalone app) |

## Controller support

| Controller | Support |
| --- | --- |
| DualSense, DualSense Edge (USB, Bluetooth) | Full: all inputs, gyro, touchpad, lightbar, rumble, adaptive triggers (raw HID) |
| DualShock 4, Switch Pro, Xbox, generic gamepads | Buttons / sticks / triggers via `gilrs`; no haptic output, no gyro |

## Known limitations

* The standalone app has been played on Windows with a DualSense. The plugin has not been
  tested in any DAW.
* On the Linux development machine (no system dev headers) the `hid` feature could not be
  compiled, and the plugin bundle was produced with `--no-default-features --features gui`.
* Bundling and loading on macOS and Windows is untested; macOS bundles are unsigned.
* Not produced: 14-bit CCs, channel pressure and CLAP note expressions (the output encoders
  support the last two, but nothing generates them).
* Dropping a WAV into the plugin editor on Linux / X11 is unverified (it depends on baseview /
  nice-plug-egui forwarding the dropped files).
* If hidapi cannot initialise, DualSense raw HID is disabled (message on stderr) and only the
  `gilrs` fallback is used.
* Plugin parameter changes reach the engine through a worker thread that polls every ~4 ms, so
  automation is applied with a few milliseconds of jitter and offline bounces with automation
  are not sample-repeatable.
* WAVs of 2 MB or more are not embedded in plugin state; moving them breaks restore (see above).
* The looper is standalone-only, holds at most 32 seconds, and is cleared by any audio restart.

## License

Dual-licensed under MIT OR Apache-2.0 (see `LICENSE-MIT` and `LICENSE-APACHE`).

The plugin links `nice-plug` and `nice-plug-egui`, which are licensed under ISC
(Copyright the nice-plug / NIH-plug authors). The ISC notice is kept in those crates'
sources and must be preserved when redistributing plugin binaries.
