# PulsePad

PulsePad turns a game controller (primarily the Sony DualSense) into a MIDI-generating
instrument with a built-in synth, sampler and FX. It runs as a standalone desktop app and as a
CLAP / VST3 plugin. Pads, sticks, triggers, gyro and touchpad are mapped to notes, CCs, pitch
bend, channel pressure and a 16-slot modulation matrix; the DualSense lightbar, rumble and
adaptive triggers answer back.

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

macOS and Windows need no extra system packages, but have not been built by the author.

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
`<data dir>/pulsepad/presets` (`~/.local/share/pulsepad/presets` on Linux).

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

* Audio: stereo output, no inputs. MIDI: notes, CCs, pitch bend and channel pressure out; CLAP
  hosts additionally get note expressions. No MIDI input; the controller is the input.
* Synth / filter / sampler / FX knobs and the 16 modulation slots (enable, depth, source,
  target) are host-automatable parameters. Curves, trigger profiles, pad configuration and
  pad samples are saved in the host project (`preset_state`). A pad WAV smaller than 2 MB is
  embedded in the project (up to 2 MB of embedded WAV in total per plugin instance), so it
  restores without the original file. Larger WAVs (or ones over the total) are stored as path
  plus content hash; if the file moved or changed, the editor shows a "missing WAV" status and
  that pad keeps the factory sample.
* Output events: notes, CCs, pitch bend and channel pressure are produced today. The output
  mapping also supports CLAP note expressions, but the router does not generate them yet.
* Several instances share one controller. The instance whose editor you last clicked holds
  "output focus" and is the only one that drives the controller's lightbar / rumble / triggers.
* The editor window defaults to 1120 x 700.

## Controller support

| Controller | Support |
| --- | --- |
| DualSense, DualSense Edge (USB, Bluetooth) | Full: all inputs, gyro, touchpad, lightbar, rumble, adaptive triggers (raw HID) |
| DualShock 4, Switch Pro, Xbox, generic gamepads | Buttons / sticks / triggers via `gilrs`; no haptic output, no gyro |

## Known limitations

* The OS-facing backends (`hidapi`, `gilrs`, `cpal`, `midir`) and the plugin editor have only
  been type-checked / unit-tested against fakes on the development machine, not run against
  real hardware or inside a DAW. Expect first-run issues.
* On the development machine (no system dev headers) the `hid` feature could not be compiled
  at all, and the plugin bundle was produced with `--no-default-features --features gui`.
* Bundling and loading on macOS and Windows is untested; macOS bundles are unsigned.
* Per-control curve / deadzone / smoothing edits and the quantize-latch toggle in the UI are
  not backed by preset data yet and have no effect on sound.
* Clicking a pad in the UI (audition) is not wired to the engine.
* Plugin parameter changes reach the engine through a worker thread that polls every ~4 ms, so
  automation is applied with a few milliseconds of jitter and offline bounces with automation
  are not sample-repeatable.
* WAVs of 2 MB or more are not embedded in plugin state; moving them breaks restore (see above).

## License

Dual-licensed under MIT OR Apache-2.0 (see `LICENSE-MIT` and `LICENSE-APACHE`).

The plugin links `nice-plug` and `nice-plug-egui`, which are licensed under ISC
(Copyright the nice-plug / NIH-plug authors). The ISC notice is kept in those crates'
sources and must be preserved when redistributing plugin binaries.
