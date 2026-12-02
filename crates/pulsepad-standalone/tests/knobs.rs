//! Every rack control (`panels::rack`) must change what the engine outputs.
use pulsepad_core::{ControlId, ControllerSnapshot, HapticMode, PadRole, Preset};
use pulsepad_dsp::{AudioEngine, MidiEvent};
use pulsepad_ui::{bridge::apply_param, ParamChange};

const SR: f32 = 48_000.0;
const BLOCK: usize = 256;

/// Render `secs` with Cross held (released after `release_at` seconds if given).
/// Returns the interleaved audio and the rumble per block.
fn render(p: &Preset, secs: f32, release_at: Option<f32>) -> (Vec<f32>, Vec<(f32, f32)>) {
    let (tx, mut rx) = rtrb::RingBuffer::new(1 << 16);
    let mut e = AudioEngine::new(SR, tx);
    e.load_preset(p.clone());
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let mut midi = vec![MidiEvent::AllNotesOff { ch: 0 }; 256];
    let (mut audio, mut rumble) = (Vec::new(), Vec::new());
    let blocks = (secs * SR) as usize / BLOCK;
    for b in 0..blocks {
        let t = (b * BLOCK) as f32 / SR;
        let mut s = ControllerSnapshot {
            connected: true,
            ..Default::default()
        };
        s.set_button(ControlId::Cross, release_at.is_none_or(|ra| t < ra));
        let tel = e.process_block(&s, &mut l, &mut r, &mut midi);
        while rx.pop().is_ok() {}
        for i in 0..BLOCK {
            audio.push(l[i]);
            audio.push(r[i]);
        }
        rumble.push((tel.output.rumble_low, tel.output.rumble_high));
    }
    (audio, rumble)
}

fn diff_rms(a: &[f32], b: &[f32]) -> f32 {
    let s: f32 = a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum();
    (s / a.len() as f32).sqrt()
}

struct Row {
    name: &'static str,
    base: Preset,
    change: ParamChange,
    release_at: Option<f32>,
}

fn rows() -> Vec<Row> {
    let synth = Preset::default(); // every pad is a synth pad
    let mut sampler = Preset::default();
    sampler.pads[0].role = PadRole::Sampler;
    let mut delay = Preset::default();
    delay.fx.delay_wet = 0.5;
    let mut reverb = Preset::default();
    reverb.fx.reverb_wet = 0.5;
    let mut both = Preset::default();
    both.pads[0].role = PadRole::Both;
    let mut decay = Preset::default();
    decay.synth.sustain = 0.2;
    let row = |name, base: &Preset, change| Row {
        name,
        base: base.clone(),
        change,
        release_at: None,
    };
    vec![
        row("Morph", &synth, ParamChange::WaveMorph(2.0)),
        row("Detune", &synth, ParamChange::UnisonDetune(40.0)),
        row("Attack", &synth, ParamChange::Attack(1.0)),
        Row {
            release_at: Some(1.0),
            ..row("Release", &synth, ParamChange::Release(2.0))
        },
        row("Sub", &synth, ParamChange::SubLevel(1.0)),
        row("Slope 24", &synth, ParamChange::FilterSlope24(true)),
        row("Cutoff", &synth, ParamChange::FilterCutoff(500.0)),
        row("Reson", &synth, ParamChange::FilterResonance(0.9)),
        row("Drive", &synth, ParamChange::FilterDrive(0.9)),
        row("Start", &sampler, ParamChange::SamplerStart(0.5)),
        row("Pitch", &sampler, ParamChange::SamplerPitch(7.0)),
        row("Decay", &decay, ParamChange::Decay(1.0)),
        row("Sustain", &synth, ParamChange::Sustain(0.2)),
        row("Crush bits", &synth, ParamChange::BitcrushBits(4.0)),
        row("Crush rate", &synth, ParamChange::BitcrushRate(0.2)),
        row("Delay time", &delay, ParamChange::DelayTime(1.0)),
        row("Delay wet", &delay, ParamChange::DelayWet(1.0)),
        row("Reverb wet", &synth, ParamChange::ReverbWet(0.8)),
        row("Reverb size", &reverb, ParamChange::ReverbSize(1.0)),
        row("Punch", &sampler, ParamChange::SamplerPunch(1.0)),
        row("Balance", &both, ParamChange::SamplerBalance(1.0)),
    ]
}

#[test]
fn every_rack_control_changes_audio() {
    // Rendering is deterministic: the same preset twice must give identical audio.
    let (a, _) = render(&Preset::default(), 0.5, None);
    let (b, _) = render(&Preset::default(), 0.5, None);
    assert_eq!(diff_rms(&a, &b), 0.0, "engine output is not deterministic");

    let mut dead = Vec::new();
    for r in rows() {
        let mut after = r.base.clone();
        assert!(
            apply_param(&mut after, &r.change),
            "{}: no-op change",
            r.name
        );
        let (a, _) = render(&r.base, 2.0, r.release_at);
        let (b, _) = render(&after, 2.0, r.release_at);
        let d = diff_rms(&a, &b);
        if d <= 1e-4 {
            dead.push(format!("{} ({d:e})", r.name));
        }
    }
    assert!(dead.is_empty(), "controls with no audible effect: {dead:?}");
}

#[test]
fn haptics_control_changes_rumble() {
    let base = Preset::default();
    let mut after = base.clone();
    assert!(apply_param(
        &mut after,
        &ParamChange::Haptics(HapticMode::PadHits)
    ));
    let (_, a) = render(&base, 1.0, None);
    let (_, b) = render(&after, 1.0, None);
    assert_ne!(a, b, "haptics mode did not change rumble");
}
