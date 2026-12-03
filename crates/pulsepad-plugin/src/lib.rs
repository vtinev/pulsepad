//! PulsePad as a CLAP / VST3 instrument (`nice-plug`).
//!
//! # Threads
//! * **Audio thread** (`process`): wait-free only. Reads the controller snapshot from its own
//!   [`HubClient`], runs [`AudioEngine::process_block`] into pre-allocated buffers and forwards
//!   the resulting MIDI as host note events. No allocation, locks, FFT or I/O; telemetry goes out
//!   through an `rtrb` ring (dropped if full).
//! * **Worker thread** ([`worker`]): everything that allocates or blocks - building boxed
//!   presets from parameter changes (`UpdateParams`, non-flushing) or preset switches
//!   (`LoadPreset`), dropping reclaimed presets / sample buffers, WAV decoding, FFT forwarding,
//!   haptic output / focus via the hub. The parameters are the single source of truth: the worker
//!   polls them, so no `execute_background` plumbing is needed on the audio path.
//! * **Editor thread**: [`editor`] (feature `gui`) translates `UiAction`s into host-visible
//!   parameter gestures ([`actions`]).
//!
//! Every `process` call may emit MIDI with sample offsets `0..frames` (engine events keep their
//! order, one sample apart, clamped to the last sample of the block; the engine itself produces
//! events once per block).
pub mod actions;
#[cfg(feature = "gui")]
pub mod editor;
pub mod midi_out;
pub mod params;
pub mod shared;
pub mod worker;

use nice_plug::prelude::*;
use params::PulsePadParams;
use pulsepad_controller::{ControllerHub, HubClient};
use pulsepad_dsp::{AudioEngine, EngineTelemetry, MidiEvent};
use rtrb::{Consumer, Producer, RingBuffer};
use shared::{EngineLink, Msg, Shared};
use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

/// nice-plug's CLAP output queue holds 512 events and allocates beyond that, so the engine may
/// fill at most `HOST_EVENT_CAP - 16` slots; the other 16 are reserved for the panic CC123s.
const HOST_EVENT_CAP: usize = 512;
const MIDI_BUF: usize = HOST_EVENT_CAP - 16;
const FFT_RING: usize = 32_768;
const TEL_RING: usize = 256;

/// Audio-thread state: built in `initialize`, only touched by `process` afterwards.
struct Rt {
    engine: AudioEngine,
    client: HubClient,
    midi: Vec<MidiEvent>,
    tel_tx: Producer<EngineTelemetry>,
}

impl Rt {
    /// Build the engine and the non-audio ends of its rings (`initialize`, tests).
    fn build(sr: f32, client: HubClient) -> Option<(Rt, EngineLink)> {
        let (fft_tx, fft_rx) = RingBuffer::<f32>::new(FFT_RING / 2);
        let (tel_tx, tel_rx) = RingBuffer::<EngineTelemetry>::new(TEL_RING);
        let mut engine = AudioEngine::new(sr, fft_tx);
        let cmd_tx = engine.command_producer()?;
        let reclaim_rx = engine.reclaim_consumer()?;
        let rt = Rt {
            engine,
            client,
            midi: vec![MidiEvent::AllNotesOff { ch: 0 }; MIDI_BUF],
            tel_tx,
        };
        let link = EngineLink {
            sample_rate: sr as u32,
            cmd_tx,
            reclaim_rx,
            fft_rx,
            tel_rx,
        };
        Some((rt, link))
    }

    /// One audio block; real-time safe. `emit` receives host events in order.
    fn run_block(
        &mut self,
        panic: bool,
        chans: &mut [&mut [f32]],
        mut emit: impl FnMut(PluginNoteEvent<PulsePadPlugin>),
    ) {
        let frames = chans.first().map_or(0, |c| c.len());
        if panic {
            for ch in 0..16u8 {
                emit(NoteEvent::MidiCC {
                    timing: 0,
                    channel: ch,
                    cc: 123,
                    value: 0.0,
                });
            }
        }
        if chans.len() < 2 || frames == 0 {
            return;
        }
        let snap = self.client.snapshot();
        let (l, r) = chans.split_at_mut(1);
        let tel = self
            .engine
            .process_block(&snap, &mut *l[0], &mut *r[0], &mut self.midi);
        let last = (frames - 1) as u32;
        for (i, ev) in self.midi[..tel.midi_count.min(MIDI_BUF)].iter().enumerate() {
            emit(midi_out::to_note_event(ev, (i as u32).min(last)));
        }
        let _ = self.tel_tx.push(tel);
    }
}

pub struct PulsePadPlugin {
    params: Arc<PulsePadParams>,
    shared: Arc<Shared>,
    rx: Option<Receiver<Msg>>,
    fft_out: Option<Producer<f32>>,
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    fft_in: Option<Consumer<f32>>,
    worker: Option<JoinHandle<()>>,
    rt: Option<Rt>,
}

impl Default for PulsePadPlugin {
    fn default() -> Self {
        let params = Arc::new(PulsePadParams::default());
        let (tx, rx) = mpsc::channel();
        let (fft_out, fft_in) = RingBuffer::<f32>::new(FFT_RING);
        Self {
            shared: Arc::new(Shared::new(params.clone(), tx)),
            params,
            rx: Some(rx),
            fft_out: Some(fft_out),
            fft_in: Some(fft_in),
            worker: None,
            rt: None,
        }
    }
}

impl Drop for PulsePadPlugin {
    fn drop(&mut self) {
        let _ = self.shared.tx.send(Msg::Stop);
        if let Some(j) = self.worker.take() {
            let _ = j.join();
        }
    }
}

impl Plugin for PulsePadPlugin {
    const NAME: &'static str = "PulsePad";
    const VENDOR: &'static str = "PulsePad";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];

    // Notes, CCs, pitch bend and channel pressure go out; the plugin takes no host MIDI input
    // (the controller is its input).
    const MIDI_INPUT: MidiConfig = MidiConfig::None;
    const MIDI_OUTPUT: MidiConfig = MidiConfig::MidiCCs;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    #[cfg(feature = "gui")]
    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        let fft_rx = self.fft_in.take()?;
        editor::create(
            self.shared.clone(),
            fft_rx,
            self.params.editor_state.clone(),
        )
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        cfg: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        let sr = cfg.sample_rate;
        let hub = ControllerHub::global();
        let Some((rt, link)) = Rt::build(sr, hub.subscribe()) else {
            return false;
        };
        let restart = self.rt.is_some();
        self.rt = Some(rt);
        if restart {
            // The old engine's sounding notes vanish with it: tell the host.
            self.shared.panic_flag.store(true, Ordering::Release);
        }
        if let (Some(rx), Some(fft_out)) = (self.rx.take(), self.fft_out.take()) {
            let worker = worker::Worker::new(
                self.shared.clone(),
                hub.subscribe(),
                fft_out,
                worker::default_preset_dir(),
            );
            self.worker = std::thread::Builder::new()
                .name("pulsepad-plugin-worker".into())
                .spawn(move || worker::run(worker, rx))
                .ok();
            if self.worker.is_none() {
                return false;
            }
        }
        self.shared.view().sample_rate = sr;
        let _ = self.shared.tx.send(Msg::Attach(link));
        true
    }

    fn reset(&mut self) {
        self.shared.panic_flag.store(true, Ordering::Release);
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let Some(rt) = self.rt.as_mut() else {
            return ProcessStatus::Normal;
        };
        let panic = self.shared.panic_flag.swap(false, Ordering::AcqRel);
        // The host tempo drives the arpeggiator when the host reports one.
        rt.engine
            .set_host_tempo(context.transport().tempo.map(|t| t as f32));
        rt.run_block(panic, buffer.as_slice(), |ev| context.send_event(ev));
        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for PulsePadPlugin {
    const CLAP_ID: &'static str = "org.pulsepad.instrument";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Gamepad-driven synth, sampler and MIDI controller");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::NoteEffect,
    ];
}

impl Vst3Plugin for PulsePadPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"PulsePadSynth.01";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Instrument, Vst3SubCategory::Synth];
}

nice_export_clap!(PulsePadPlugin);
nice_export_vst3!(PulsePadPlugin);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::ParamWriter;
    use crate::params::{DirectWriter, PersistedState, MOD_SOURCES};
    #[allow(unused_imports)]
    use pulsepad_core::ModTarget;
    use pulsepad_core::{CurveKind, ModSource, TriggerProfile};

    #[test]
    fn plugin_params_expose_16_automatable_mod_slots_and_persist_state() {
        let params = PulsePadParams::default();
        assert_eq!(params.mod_slots.len(), 16);
        assert!(params.cutoff_hz.value() >= 20.0 && params.cutoff_hz.value() <= 20_000.0);
        // every slot exposes enable/depth/source/target as host params (4 x 16, unique ids)
        let map = params.param_map();
        let ids: std::collections::HashSet<_> = map.iter().map(|(id, _, _)| id.clone()).collect();
        assert_eq!(ids.len(), map.len(), "param ids must be unique");
        for i in 1..=16 {
            for k in ["en", "depth", "src", "tgt"] {
                assert!(ids.contains(&format!("{k}_{i}")), "missing {k}_{i}");
            }
        }
        // preset_state is persisted
        assert!(params.serialize_fields().contains_key("preset_state"));
    }

    #[test]
    fn saved_state_round_trips_a_modified_preset() {
        let a = PulsePadParams::default();
        {
            let mut g = a.lock_state();
            g.preset.pads[2].curve = CurveKind::Stepped(5);
            g.preset.r2_trigger = TriggerProfile::Spring {
                start: 0.3,
                force: 0.7,
            };
            g.preset.name = "Round Trip".into();
            g.upsert_sample(4, "/tmp/kick.wav".into(), b"RIFFfake");
        }
        let mut w = DirectWriter;
        a.write_change(&mut w, &pulsepad_ui::ParamChange::FilterCutoff(1234.0));
        a.write_change(
            &mut w,
            &pulsepad_ui::ParamChange::ModSource {
                slot: 5,
                source: ModSource::Shake,
            },
        );
        a.sync_into();
        let saved = a.serialize_fields();

        let b = PulsePadParams::default();
        assert_ne!(*b.lock_state(), *a.lock_state());
        b.deserialize_fields(&saved);
        assert_eq!(*b.lock_state(), *a.lock_state());
        let st: PersistedState = b.lock_state().clone();
        assert_eq!(st.preset.pads[2].curve, CurveKind::Stepped(5));
        assert_eq!(st.preset.name, "Round Trip");
        assert!((st.preset.filter.cutoff_hz - 1234.0).abs() < 0.5);
        assert_eq!(st.preset.mod_slots[5].source, ModSource::Shake);
        assert_eq!(st.pad_samples.len(), 1);
        assert_eq!(st.pad_samples[0].path, "/tmp/kick.wav");
        // plain param values are stored by the host, not in the blob: only the blob round-trips
        assert_eq!(
            MOD_SOURCES[a.mod_slots[5].source.value() as usize],
            ModSource::Shake
        );
    }

    #[test]
    fn tape_is_a_host_param_and_vibrato_a_mod_target() {
        use pulsepad_ui::ParamChange as C;
        let a = PulsePadParams::default();
        assert!(a.param_map().iter().any(|(id, _, _)| id == "tape"));
        let mut w = DirectWriter;
        assert!(a.write_change(&mut w, &C::Tape(0.4)));
        assert!(a.write_change(
            &mut w,
            &C::ModTarget {
                slot: 2,
                target: ModTarget::Vibrato
            }
        ));
        let p = a.effective_preset();
        assert!((p.fx.tape - 0.4).abs() < 1e-3);
        assert_eq!(p.mod_slots[2].target, ModTarget::Vibrato);
    }

    #[test]
    fn reverb_size_punch_and_balance_are_host_params() {
        use pulsepad_ui::ParamChange as C;
        let a = PulsePadParams::default();
        let ids: std::collections::HashSet<_> =
            a.param_map().iter().map(|(id, _, _)| id.clone()).collect();
        for id in ["rev_size", "smp_punch", "smp_bal"] {
            assert!(ids.contains(id), "missing {id}");
        }
        let mut w = DirectWriter;
        assert!(a.write_change(&mut w, &C::ReverbSize(0.9)));
        assert!(a.write_change(&mut w, &C::SamplerPunch(0.7)));
        assert!(a.write_change(&mut w, &C::SamplerBalance(-0.4)));
        let p = a.effective_preset();
        assert!((p.fx.reverb_size - 0.9).abs() < 1e-3);
        assert!((p.sampler.punch - 0.7).abs() < 1e-3);
        assert!((p.sampler.balance + 0.4).abs() < 1e-3);
    }

    #[test]
    fn plugin_metadata_matches_the_spec() {
        assert_eq!(PulsePadPlugin::CLAP_ID, "org.pulsepad.instrument");
        assert_eq!(PulsePadPlugin::VST3_CLASS_ID.len(), 16);
        assert!(PulsePadPlugin::CLAP_FEATURES.contains(&ClapFeature::NoteEffect));
        assert_eq!(PulsePadPlugin::MIDI_OUTPUT, MidiConfig::MidiCCs);
    }

    // ---- worker / actions / audio-block integration (no host needed) ----
    use crate::actions::handle_action;
    use pulsepad_controller::hub::MockDriver;
    use pulsepad_core::{ControlId, ControllerSnapshot};
    use pulsepad_dsp::factory_presets;
    use pulsepad_ui::{ParamChange, UiAction};
    use std::time::{Duration, Instant};

    struct Rig {
        shared: Arc<Shared>,
        worker: worker::Worker,
        rx: Receiver<Msg>,
        rt: Rt,
        _fft_ui: Consumer<f32>,
    }

    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    fn rig(snap: ControllerSnapshot) -> Rig {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense().with_snapshot(snap));
        let probe = hub.subscribe();
        wait_for("controller snapshot", || {
            probe.snapshot().connected == snap.connected
        });
        let params = Arc::new(PulsePadParams::default());
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared::new(params, tx));
        let (fft_out, _fft_ui) = RingBuffer::<f32>::new(1 << 15);
        let dir = std::env::temp_dir().join(format!("pulsepad-plugin-test-{}", std::process::id()));
        let mut worker = worker::Worker::new(shared.clone(), hub.subscribe(), fft_out, dir);
        let (rt, link) = Rt::build(48_000.0, hub.subscribe()).unwrap();
        worker.handle(Msg::Attach(link));
        Rig {
            shared,
            worker,
            rx,
            rt,
            _fft_ui,
        }
    }

    impl Rig {
        fn pump(&mut self) {
            while let Ok(m) = self.rx.try_recv() {
                self.worker.handle(m);
            }
            self.worker.tick();
        }

        /// Audio thread only (no worker activity).
        fn audio(&mut self, blocks: usize) -> (Vec<f32>, Vec<PluginNoteEvent<PulsePadPlugin>>) {
            let (mut audio, mut events) = (Vec::new(), Vec::new());
            for _ in 0..blocks {
                let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
                let panic = self.shared.panic_flag.swap(false, Ordering::AcqRel);
                self.rt
                    .run_block(panic, &mut [&mut l[..], &mut r[..]], |e| events.push(e));
                audio.extend_from_slice(&l);
                std::thread::sleep(Duration::from_millis(1));
            }
            (audio, events)
        }

        /// Worker, audio thread for `blocks` blocks, worker again.
        fn run(&mut self, blocks: usize) -> (Vec<f32>, Vec<PluginNoteEvent<PulsePadPlugin>>) {
            self.pump();
            let out = self.audio(blocks);
            self.worker.tick();
            out
        }
    }

    fn pressed(ids: &[ControlId]) -> ControllerSnapshot {
        let mut s = ControllerSnapshot {
            connected: true,
            ..Default::default()
        };
        for id in ids {
            s.set_button(*id, true);
        }
        s
    }

    #[test]
    fn audio_blocks_turn_controller_input_into_host_note_events() {
        let mut r = rig(pressed(&[ControlId::Cross]));
        let (audio, events) = r.run(40);
        assert!(audio.iter().all(|s| s.is_finite()));
        assert!(audio.iter().any(|s| s.abs() > 1e-4), "held pad is audible");
        let on: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, NoteEvent::NoteOn { .. }))
            .collect();
        assert!(!on.is_empty(), "NoteOn reaches the host: {events:?}");
        assert!(
            events.iter().all(|e| e.timing() < 256),
            "timing inside the block"
        );
        assert!(r.shared.view().peak > 0.0, "telemetry flows to the view");
        assert!(r.shared.view().active_voices > 0);
    }

    #[test]
    fn panic_flag_emits_cc123_on_all_channels() {
        let mut r = rig(ControllerSnapshot::default());
        r.shared.panic_flag.store(true, Ordering::Release);
        let (_, events) = r.run(1);
        for ch in 0..16u8 {
            assert!(
                events.iter().any(|e| matches!(
                    e,
                    NoteEvent::MidiCC { channel, cc: 123, .. } if *channel == ch
                )),
                "CC123 missing on channel {ch}"
            );
        }
    }

    #[test]
    fn header_panic_action_enqueues_engine_panic_not_a_preset_reload() {
        let mut r = rig(ControllerSnapshot::default());
        r.run(1);
        let before = r.worker.sent_counts();
        assert_eq!(r.worker.panics_sent(), 0);
        handle_action(&r.shared, &mut DirectWriter, UiAction::Panic);
        r.run(2);
        assert_eq!(r.worker.panics_sent(), 1);
        assert_eq!(
            r.worker.sent_counts().1,
            before.1,
            "no LoadPreset for Panic"
        );
    }

    #[test]
    fn pad_audition_action_plays_a_note() {
        let mut r = rig(ControllerSnapshot::default());
        r.run(1);
        handle_action(
            &r.shared,
            &mut DirectWriter,
            UiAction::AuditionPad { pad: 4, down: true },
        );
        // The worker hands commands to the engine after each run: collect over two.
        let mut events = r.run(1).1;
        events.extend(r.run(4).1);
        assert!(
            events.iter().any(|e| matches!(e, NoteEvent::NoteOn { .. })),
            "audition down must play a note"
        );
        handle_action(
            &r.shared,
            &mut DirectWriter,
            UiAction::AuditionPad {
                pad: 4,
                down: false,
            },
        );
        let mut events = r.run(1).1;
        events.extend(r.run(20).1);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, NoteEvent::NoteOff { .. })),
            "audition up must end the note"
        );
    }

    #[test]
    fn knob_moves_use_update_params_never_load_preset() {
        let mut r = rig(ControllerSnapshot::default());
        r.run(1);
        let load = r.rt.engine.preset().clone();
        let mut w = DirectWriter;
        assert_eq!(
            r.worker.sent_counts(),
            (0, 1),
            "attach sends exactly one LoadPreset"
        );
        handle_action(
            &r.shared,
            &mut w,
            UiAction::UpdateParam(ParamChange::FilterCutoff(1234.0)),
        );
        // a pad curve is not a parameter: it goes through the persisted preset
        handle_action(
            &r.shared,
            &mut w,
            UiAction::UpdateParam(ParamChange::PadCurve {
                pad: 3,
                curve: CurveKind::Exp,
            }),
        );
        r.run(2);
        let p = r.rt.engine.preset();
        assert!((p.filter.cutoff_hz - 1234.0).abs() < 1.0);
        assert_eq!(p.pads[3].curve, CurveKind::Exp);
        assert_ne!(p.filter.cutoff_hz, load.filter.cutoff_hz);
        assert_eq!(
            r.worker.sent_counts().1,
            1,
            "no further LoadPreset was sent"
        );
        assert!(r.worker.sent_counts().0 >= 1, "an UpdateParams was sent");
    }

    #[test]
    fn host_automation_of_a_param_reaches_the_engine_without_a_note_flush() {
        let mut r = rig(pressed(&[ControlId::Cross]));
        let (_, first) = r.run(30);
        assert!(first.iter().any(|e| matches!(e, NoteEvent::NoteOn { .. })));
        // "automate" the cutoff exactly like a host would (param store, no editor involved)
        DirectWriter.float(&r.shared.params.cutoff_hz, 777.0);
        let (_, later) = r.run(10);
        assert!((r.rt.engine.preset().filter.cutoff_hz - 777.0).abs() < 1.0);
        assert!(
            !later.iter().any(|e| matches!(
                e,
                NoteEvent::NoteOff { .. } | NoteEvent::MidiCC { cc: 123, .. }
            )),
            "UpdateParams must not flush notes: {later:?}"
        );
    }

    #[test]
    fn select_preset_loads_it_into_params_and_engine() {
        let mut r = rig(ControllerSnapshot::default());
        r.run(1);
        let target = factory_presets()[3].clone();
        handle_action(&r.shared, &mut DirectWriter, UiAction::SelectPreset(3));
        r.run(2);
        let p = r.rt.engine.preset();
        assert_eq!(p.name, target.name);
        assert!((r.shared.params.cutoff_hz.value() - target.filter.cutoff_hz).abs() < 1.0);
        assert!((p.filter.cutoff_hz - target.filter.cutoff_hz).abs() < 1.0);
        assert_eq!(r.shared.view().preset_index, 3);
        assert_eq!(
            r.worker.sent_counts().1,
            2,
            "a switch is a second LoadPreset"
        );
    }

    #[test]
    fn reclaimed_objects_are_dropped_by_the_worker() {
        let mut r = rig(ControllerSnapshot::default());
        r.run(1);
        assert_eq!(r.worker.reclaim_pending(), 0);
        handle_action(
            &r.shared,
            &mut DirectWriter,
            UiAction::UpdateParam(ParamChange::Attack(0.5)),
        );
        r.pump(); // worker builds + sends UpdateParams
        r.audio(1); // audio thread swaps the preset and hands the old one back
        assert_eq!(
            r.worker.reclaim_pending(),
            1,
            "old preset waits in the ring"
        );
        r.worker.tick(); // ... and is freed on the worker side
        assert_eq!(r.worker.reclaim_pending(), 0);
    }

    #[test]
    fn bad_wav_drop_is_reported_not_fatal() {
        let mut r = rig(ControllerSnapshot::default());
        handle_action(
            &r.shared,
            &mut DirectWriter,
            UiAction::DropWav {
                pad: 0,
                path: "/definitely/missing.wav".into(),
            },
        );
        wait_for("wav error status", || {
            r.run(1);
            r.shared.view().status.starts_with("wav:")
        });
        assert!(r.shared.params.lock_state().pad_samples.is_empty());
    }

    #[test]
    fn focus_and_controller_actions_reach_the_hub() {
        let mut r = rig(pressed(&[]));
        handle_action(&r.shared, &mut DirectWriter, UiAction::ClaimFocus);
        handle_action(
            &r.shared,
            &mut DirectWriter,
            UiAction::SelectController(Some("mock-dualsense".into())),
        );
        wait_for("focus claim", || {
            r.run(1);
            r.shared.view().focus_claimed
        });
        assert_eq!(
            r.shared.view().selected_controller.as_deref(),
            Some("mock-dualsense")
        );
        wait_for("controller listed", || {
            r.run(1);
            !r.shared.view().controllers.is_empty()
        });
    }

    // ---- embedded WAVs, hostile state, buffer sizing, enum coverage ----
    use crate::params::{fnv1a, PadSample, MAX_EMBED_TOTAL_BYTES};
    use pulsepad_dsp::EngineCommand;

    fn write_wav(path: &std::path::Path, sr: u32, frames: usize) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..frames {
            w.write_sample(((i as f32 * 0.05).sin() * 9000.0) as i16)
                .unwrap();
        }
        w.finalize().unwrap();
    }

    fn tmp_wav(name: &str, sr: u32, frames: usize) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("pp-{}-{name}.wav", std::process::id()));
        write_wav(&p, sr, frames);
        p
    }

    /// A worker over `params` whose engine side is just the command ring we can inspect.
    struct Bare {
        shared: Arc<Shared>,
        worker: worker::Worker,
        cmds: Consumer<EngineCommand>,
        _keep: (Producer<f32>, Producer<EngineTelemetry>, Consumer<f32>),
    }

    fn bare(params: Arc<PulsePadParams>) -> Bare {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense());
        let (tx, _rx) = mpsc::channel();
        let shared = Arc::new(Shared::new(params, tx));
        let (fft_out, fft_ui) = RingBuffer::<f32>::new(64);
        let dir = std::env::temp_dir().join(format!("pp-bare-{}", std::process::id()));
        let mut worker = worker::Worker::new(shared.clone(), hub.subscribe(), fft_out, dir);
        let (cmd_tx, cmds) = RingBuffer::<EngineCommand>::new(64);
        let (rec_tx, reclaim_rx) = RingBuffer::new(8);
        let (fft_tx, fft_rx) = RingBuffer::<f32>::new(8);
        let (tel_tx, tel_rx) = RingBuffer::<EngineTelemetry>::new(8);
        worker.handle(Msg::Attach(EngineLink {
            sample_rate: 48_000,
            cmd_tx,
            reclaim_rx,
            fft_rx,
            tel_rx,
        }));
        drop(rec_tx);
        Bare {
            shared,
            worker,
            cmds,
            _keep: (fft_tx, tel_tx, fft_ui),
        }
    }

    impl Bare {
        /// Tick until `n` SwapPad commands arrived (or the deadline), returns them + other cmds.
        fn collect(
            &mut self,
            swaps: usize,
            ms: u64,
        ) -> (Vec<(usize, usize, u32)>, Vec<EngineCommand>) {
            let (mut got, mut other) = (Vec::new(), Vec::new());
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(ms) {
                self.worker.tick();
                while let Ok(c) = self.cmds.pop() {
                    match c {
                        EngineCommand::SwapPad { pad, buf } => {
                            got.push((pad, buf.frames(), buf.sample_rate))
                        }
                        c => other.push(c),
                    }
                }
                if got.len() >= swaps {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            (got, other)
        }
    }

    #[test]
    fn embedded_wav_restores_the_pad_buffer_without_the_original_file() {
        let f = tmp_wav("embed", 44_100, 4410);
        let mut a = bare(Arc::new(PulsePadParams::default()));
        a.collect(0, 20);
        a.worker.handle(Msg::DropWav {
            pad: 3,
            path: f.clone(),
        });
        let (swap, _) = a.collect(1, 3000);
        assert_eq!(swap.len(), 1, "drop loads");
        let saved = a.shared.params.serialize_fields();
        {
            let st = a.shared.params.lock_state();
            assert_eq!(st.pad_samples.len(), 1);
            assert!(
                st.pad_samples[0].embedded.is_some(),
                "small WAV is embedded"
            );
            assert_eq!(st.pad_samples[0].hash, fnv1a(&std::fs::read(&f).unwrap()));
        }
        std::fs::remove_file(&f).unwrap();

        let params_b = Arc::new(PulsePadParams::default());
        params_b.deserialize_fields(&saved);
        let mut b = bare(params_b);
        let (swap, _) = b.collect(1, 3000);
        assert_eq!(
            swap.len(),
            1,
            "restored from the embedded bytes: {:?}",
            b.shared.view().status
        );
        let (pad, frames, sr) = swap[0];
        assert_eq!((pad, sr), (3, 48_000));
        assert!(
            (frames as i32 - 4800).abs() <= 4,
            "44.1k -> 48k resample, got {frames}"
        );
        assert!(b.shared.view().status.is_empty());
    }

    #[test]
    fn oversize_wav_is_referenced_by_path_and_hash_not_embedded() {
        let f = tmp_wav("big", 48_000, 1_100_000); // ~2.2 MB
        assert!(std::fs::metadata(&f).unwrap().len() > 2 * 1024 * 1024);
        let mut a = bare(Arc::new(PulsePadParams::default()));
        a.worker.handle(Msg::DropWav {
            pad: 1,
            path: f.clone(),
        });
        let (swap, _) = a.collect(1, 5000);
        assert_eq!(swap.len(), 1);
        let st = a.shared.params.lock_state().clone();
        assert_eq!(st.pad_samples[0].embedded, None);
        assert_eq!(st.pad_samples[0].path, f.to_string_lossy());
        assert_ne!(st.pad_samples[0].hash, 0);
        drop(st);
        // restore by path works while the file exists, and reports "missing WAV" once it moved
        let saved = a.shared.params.serialize_fields();
        let p2 = Arc::new(PulsePadParams::default());
        p2.deserialize_fields(&saved);
        let mut b = bare(p2.clone());
        assert_eq!(b.collect(1, 5000).0.len(), 1);
        std::fs::remove_file(&f).unwrap();
        let mut c = bare(p2);
        assert!(c.collect(1, 500).0.is_empty());
        let status = c.shared.view().status.clone();
        assert!(status.starts_with("missing WAV"), "status: {status}");
    }

    #[test]
    fn total_embedded_bytes_are_capped_per_instance() {
        let mut st = PersistedState::default();
        let blob = vec![7u8; 1_500_000];
        st.upsert_sample(0, "a.wav".into(), &blob);
        st.upsert_sample(1, "b.wav".into(), &blob);
        assert!(st
            .pad_samples
            .iter()
            .find(|s| s.pad == 0)
            .unwrap()
            .embedded
            .is_some());
        assert!(st
            .pad_samples
            .iter()
            .find(|s| s.pad == 1)
            .unwrap()
            .embedded
            .is_none());
        let used: usize = st
            .pad_samples
            .iter()
            .filter_map(|s| s.embedded.as_ref())
            .map(|e| e.len() / 4 * 3)
            .sum();
        assert!(used <= MAX_EMBED_TOTAL_BYTES);
        // exactly 2 MB is "not under 2 MB"
        st.upsert_sample(2, "c.wav".into(), &vec![0u8; 2 * 1024 * 1024]);
        assert!(st
            .pad_samples
            .iter()
            .find(|s| s.pad == 2)
            .unwrap()
            .embedded
            .is_none());
    }

    #[test]
    fn corrupt_embedded_blob_never_panics_and_falls_back_to_the_path() {
        let good = tmp_wav("fallback", 48_000, 2400);
        let params = Arc::new(PulsePadParams::default());
        {
            let mut st = params.lock_state();
            st.pad_samples = vec![
                PadSample {
                    pad: 0,
                    path: "/no/such.wav".into(),
                    hash: 1,
                    embedded: Some("!!!not base64!!!".into()),
                },
                PadSample {
                    pad: 1,
                    path: "/no/such2.wav".into(),
                    hash: 1,
                    embedded: Some("QUJDREVGR0hJSktMTU5PUA==".into()), // valid base64, not a WAV
                },
                PadSample {
                    pad: 2,
                    path: good.to_string_lossy().into_owned(),
                    hash: 0,
                    embedded: Some("QUJD".into()),
                },
            ];
        }
        let mut b = bare(params);
        let (swap, _) = b.collect(1, 3000);
        assert_eq!(
            swap.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![2],
            "only pad 2 loads (via path)"
        );
        assert!(b.shared.view().status.contains("missing WAV"));
    }

    #[test]
    fn hostile_state_cannot_spawn_many_loads_and_presets_are_normalised() {
        let good = tmp_wav("hostile", 48_000, 480);
        let params = Arc::new(PulsePadParams::default());
        {
            let mut st = params.lock_state();
            st.pad_samples = (0..1000)
                .map(|i| PadSample {
                    pad: i % 20,
                    path: good.to_string_lossy().into_owned(),
                    ..Default::default()
                })
                .collect();
            st.preset.pads.clear();
            st.preset.mod_slots.truncate(2);
            assert!(st.sanitized_samples().len() <= pulsepad_core::PAD_COUNT);
        }
        let mut b = bare(params.clone());
        let (swap, other) = b.collect(1000, 1500);
        assert!(
            swap.len() <= pulsepad_core::PAD_COUNT,
            "{} loads",
            swap.len()
        );
        let mut pads: Vec<_> = swap.iter().map(|s| s.0).collect();
        pads.sort();
        pads.dedup();
        assert_eq!(pads.len(), swap.len(), "one load per pad");
        let load = other.iter().find_map(|c| match c {
            EngineCommand::LoadPreset(p) => Some(p.clone()),
            _ => None,
        });
        let p = load.expect("attach sends LoadPreset");
        assert_eq!(
            (p.pads.len(), p.mod_slots.len()),
            (pulsepad_core::PAD_COUNT, 16)
        );
    }

    #[test]
    fn panic_plus_engine_events_fit_the_host_output_queue() {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense());
        let (rt, _) = Rt::build(48_000.0, hub.subscribe()).unwrap();
        // nice-plug's CLAP output queue holds 512 events and allocates beyond that
        assert!(
            rt.midi.len() + 16 <= 512,
            "{} engine slots + 16 CC123",
            rt.midi.len()
        );
    }

    #[test]
    fn mod_source_and_target_tables_cover_every_core_variant() {
        use pulsepad_core::ModTarget as T;
        // exhaustive matches (no wildcard): adding a core variant breaks compilation here
        fn src(s: ModSource) -> usize {
            use ModSource::*;
            match s {
                None => 0,
                LeftStickX => 1,
                LeftStickY => 2,
                RightStickX => 3,
                RightStickY => 4,
                L2 => 5,
                R2 => 6,
                GyroPitch => 7,
                GyroRoll => 8,
                GyroYaw => 9,
                Shake => 10,
                Touch1X => 11,
                Touch1Y => 12,
                Touch2X => 13,
                Touch2Y => 14,
            }
        }
        fn tgt(t: T) -> usize {
            match t {
                T::None => 0,
                T::Pitch => 1,
                T::Volume => 2,
                T::FilterCutoff => 3,
                T::FilterResonance => 4,
                T::FilterDrive => 5,
                T::Bitcrush => 6,
                T::DelayFeedback => 7,
                T::DelayWet => 8,
                T::ReverbWet => 9,
                T::SamplerStart => 10,
                T::SamplerPitch => 11,
                T::DelayTime => 12,
                T::Pan => 13,
                T::Stutter => 14,
                T::ReverbSize => 15,
                T::Tape => 16,
                T::Vibrato => 17,
            }
        }
        for (i, s) in params::MOD_SOURCES.iter().enumerate() {
            assert_eq!(src(*s), i);
        }
        for (i, t) in params::MOD_TARGETS.iter().enumerate() {
            assert_eq!(tgt(*t), i);
        }
        assert_eq!(params::MOD_SOURCES.len(), 15);
        assert_eq!(params::MOD_TARGETS.len(), 18);
    }
}
