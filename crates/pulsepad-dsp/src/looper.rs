//! Four-layer audio looper: count-in, bar-snapped first layer, one-pass overdubs, metronome,
//! latency-shifted playback. `process` is allocation-free; all buffers are made in `new`.
use std::f32::consts::TAU;

pub const LOOP_LAYERS: usize = 4;
pub const MAX_LOOP_SECONDS: f32 = 32.0;

/// Seam smoothing at the end of every closed layer (3 ms).
const SEAM_S: f32 = 0.003;
/// Metronome click: length, level and pitch (beat 1 higher).
const CLICK_S: f32 = 0.02;
const CLICK_LEVEL: f32 = 0.3;
const CLICK_HZ: f32 = 1_000.0;
const CLICK_DOWNBEAT_HZ: f32 = 1_500.0;

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum LooperCommand {
    /// Create button: count-in / start / stop recording, or arm an overdub.
    Record,
    /// Options button: start or stop playback.
    PlayStop,
    Undo,
    Clear,
    /// Cleaned to 60.0..=180.0; ignored while any layer exists.
    SetBpm(f32),
    /// Cleaned to 2..=12; ignored while any layer exists.
    SetBeatsPerBar(u8),
    SetMetronome(bool),
    SetLayerMuted {
        layer: u8,
        muted: bool,
    },
    /// Cleaned to -100.0..=100.0.
    SetOffsetMs(f32),
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum LayerState {
    #[default]
    Empty,
    Armed,
    Recording,
    Playing,
    Muted,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum Transport {
    #[default]
    Idle,
    CountIn,
    Recording,
    Playing,
    Stopped,
}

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

pub struct Looper {
    sr: f32,
    /// Frames each layer can hold.
    cap: usize,
    /// Interleaved stereo, `cap` frames each.
    layers: [Box<[f32]>; LOOP_LAYERS],
    state: [LayerState; LOOP_LAYERS],
    /// Playback read offset per layer (frames): recordings play this much earlier.
    shift: [i64; LOOP_LAYERS],
    /// Frames of each layer written by its take; the rest plays silent (a stopped-early
    /// overdub must not replay an older take still in the buffer).
    written: [usize; LOOP_LAYERS],
    transport: Transport,
    /// Where a cancelled count-in returns to.
    prior: Transport,
    bpm: f32,
    beats_per_bar: u8,
    metronome: bool,
    /// The clock was asked for explicitly (metronome switched on).
    clock_req: bool,
    offset_ms: f32,
    latency: u32,
    loop_len: usize,
    /// Loop position while playing.
    pos: usize,
    /// Count-in frames elapsed.
    count: usize,
    /// First-layer frames recorded.
    rec_len: usize,
    /// First layer closes when `rec_len` reaches this.
    stop_at: Option<usize>,
    /// Clock position while idle with the clock on.
    free_pos: usize,
    last_beat: i64,
    click_left: usize,
    click_phase: f32,
    click_hz: f32,
}

impl Looper {
    /// Allocates LOOP_LAYERS stereo buffers of MAX_LOOP_SECONDS. Call off the audio thread.
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate.min(384_000.0)
        } else {
            48_000.0
        };
        let cap = (MAX_LOOP_SECONDS * sr).ceil() as usize;
        Self {
            sr,
            cap,
            layers: std::array::from_fn(|_| vec![0.0; 2 * cap].into_boxed_slice()),
            state: [LayerState::Empty; LOOP_LAYERS],
            shift: [0; LOOP_LAYERS],
            written: [0; LOOP_LAYERS],
            transport: Transport::Idle,
            prior: Transport::Idle,
            bpm: 80.0,
            beats_per_bar: 4,
            metronome: true,
            clock_req: false,
            offset_ms: 0.0,
            latency: 0,
            loop_len: 0,
            pos: 0,
            count: 0,
            rec_len: 0,
            stop_at: None,
            free_pos: 0,
            last_beat: -1,
            click_left: 0,
            click_phase: 0.0,
            click_hz: CLICK_HZ,
        }
    }

    fn beat_frames(&self) -> f64 {
        60.0 / self.bpm as f64 * self.sr as f64
    }

    fn bar_frames(&self) -> usize {
        ((self.beat_frames() * self.beats_per_bar as f64).round() as usize).max(1)
    }

    /// Longest first layer: whole bars that fit in a layer buffer.
    fn max_len(&self) -> usize {
        let bar = self.bar_frames();
        (self.cap / bar).max(1) * bar
    }

    fn current_shift(&self) -> i64 {
        self.latency as i64 + (self.offset_ms * self.sr / 1000.0).round() as i64
    }

    fn free_layer(&self) -> Option<usize> {
        self.state.iter().position(|s| *s == LayerState::Empty)
    }

    fn clock_on(&self) -> bool {
        matches!(
            self.transport,
            Transport::CountIn | Transport::Recording | Transport::Playing
        ) || self.clock_req
    }

    pub fn command(&mut self, c: LooperCommand) {
        use LooperCommand::*;
        match c {
            Record => self.record(),
            PlayStop => self.play_stop(),
            Undo => self.undo(),
            Clear => self.clear(),
            SetBpm(v) => {
                if v.is_finite() && self.transport == Transport::Idle {
                    self.bpm = v.clamp(60.0, 180.0);
                }
            }
            SetBeatsPerBar(v) => {
                if self.transport == Transport::Idle {
                    self.beats_per_bar = v.clamp(2, 12);
                }
            }
            SetMetronome(on) => {
                self.metronome = on;
                self.clock_req = on;
            }
            SetLayerMuted { layer, muted } => {
                if let Some(s) = self.state.get_mut(layer as usize) {
                    *s = match (*s, muted) {
                        (LayerState::Playing, true) => LayerState::Muted,
                        (LayerState::Muted, false) => LayerState::Playing,
                        (other, _) => other,
                    };
                }
            }
            SetOffsetMs(v) => {
                if v.is_finite() {
                    self.offset_ms = v.clamp(-100.0, 100.0);
                }
            }
        }
    }

    /// Frames to shift recordings earlier (output latency reported by the stream).
    pub fn set_latency_frames(&mut self, frames: u32) {
        self.latency = frames;
    }

    fn start_count_in(&mut self) {
        self.prior = self.transport;
        self.transport = Transport::CountIn;
        self.count = 0;
        self.last_beat = -1;
    }

    fn record(&mut self) {
        match self.transport {
            Transport::Idle => self.start_count_in(),
            Transport::Stopped => {
                if self.free_layer().is_some() {
                    self.start_count_in();
                }
            }
            Transport::CountIn => self.transport = self.prior,
            Transport::Recording => self.request_stop(),
            Transport::Playing => {
                if let Some(k) = self.find(LayerState::Recording) {
                    self.close_overdub(k, self.pos);
                } else if let Some(k) = self.find(LayerState::Armed) {
                    self.state[k] = LayerState::Empty;
                } else if let Some(k) = self.free_layer() {
                    self.state[k] = LayerState::Armed;
                }
            }
        }
    }

    fn play_stop(&mut self) {
        match self.transport {
            Transport::Idle => {}
            Transport::CountIn => self.transport = self.prior,
            Transport::Recording => self.request_stop(),
            Transport::Playing => {
                if let Some(k) = self.find(LayerState::Recording) {
                    self.close_overdub(k, self.pos);
                }
                if let Some(k) = self.find(LayerState::Armed) {
                    self.state[k] = LayerState::Empty;
                }
                self.transport = Transport::Stopped;
            }
            Transport::Stopped => {
                self.transport = Transport::Playing;
                self.pos = 0;
                self.last_beat = -1;
            }
        }
    }

    fn find(&self, s: LayerState) -> Option<usize> {
        self.state.iter().position(|x| *x == s)
    }

    fn undo(&mut self) {
        if self.transport == Transport::CountIn {
            self.transport = self.prior;
        }
        if self.transport == Transport::Recording {
            self.clear();
            return;
        }
        if let Some(k) = self.state.iter().rposition(|s| *s != LayerState::Empty) {
            self.state[k] = LayerState::Empty;
        }
        if self.state.iter().all(|s| *s == LayerState::Empty) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.state = [LayerState::Empty; LOOP_LAYERS];
        self.transport = Transport::Idle;
        self.prior = Transport::Idle;
        self.loop_len = 0;
        self.pos = 0;
        self.count = 0;
        self.rec_len = 0;
        self.stop_at = None;
        self.free_pos = 0;
        self.last_beat = -1;
    }

    /// First layer: close on the nearest bar line (at least one bar), now if it has passed.
    fn request_stop(&mut self) {
        let bar = self.bar_frames();
        let bars = ((self.rec_len as f64 / bar as f64).round() as usize).max(1);
        let target = (bars * bar).min(self.max_len());
        if target <= self.rec_len {
            self.close_first(target);
        } else {
            self.stop_at = Some(target);
        }
    }

    fn close_first(&mut self, len: usize) {
        self.loop_len = len;
        self.state[0] = LayerState::Playing;
        self.transport = Transport::Playing;
        self.pos = self.rec_len.saturating_sub(len) % len.max(1);
        self.stop_at = None;
        self.written[0] = len;
        self.smooth_seam(0);
    }

    /// Close overdub `k` after `frames` frames of its pass (a whole pass: `loop_len`).
    fn close_overdub(&mut self, k: usize, frames: usize) {
        self.state[k] = LayerState::Playing;
        let len = self.loop_len;
        self.written[k] = frames.min(len);
        if self.written[k] >= len {
            self.smooth_seam(k);
        } else {
            self.fade_tail(k);
        }
    }

    /// Fade the last few ms of a partial take to silence, so its end does not click.
    fn fade_tail(&mut self, k: usize) {
        let end = self.written[k];
        let f = ((SEAM_S * self.sr) as usize).min(end);
        let buf = &mut self.layers[k];
        for j in 0..f {
            let w = (f - j) as f32 / (f + 1) as f32;
            let i = 2 * (end - f + j);
            buf[i] *= w;
            buf[i + 1] *= w;
        }
    }

    /// Ease the last few ms of layer `k` toward its first frame, so the wrap does not click.
    fn smooth_seam(&mut self, k: usize) {
        let len = self.loop_len;
        let f = ((SEAM_S * self.sr) as usize).min(len / 4);
        let buf = &mut self.layers[k];
        for ch in 0..2 {
            let target = buf[ch];
            for j in 0..f {
                let w = (j + 1) as f32 / f as f32;
                let i = 2 * (len - f + j) + ch;
                buf[i] = buf[i] * (1.0 - w) + target * w;
            }
        }
    }

    /// Sum of the playing layers at loop frame `at`.
    fn layer_mix(&self, at: usize) -> (f32, f32) {
        let len = self.loop_len as i64;
        let (mut l, mut r) = (0.0, 0.0);
        for k in 0..LOOP_LAYERS {
            if self.state[k] == LayerState::Playing {
                let at = (at as i64 + self.shift[k]).rem_euclid(len) as usize;
                if at >= self.written[k] {
                    continue;
                }
                let i = 2 * at;
                l += self.layers[k][i];
                r += self.layers[k][i + 1];
            }
        }
        (l, r)
    }

    /// `live_*`: engine output for this block (recorded when recording).
    /// `out_*`: receives unmuted layer playback plus the metronome click; live is NOT added.
    pub fn process(
        &mut self,
        live_l: &[f32],
        live_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> LooperTelemetry {
        let n = out_l.len().min(out_r.len());
        let clean = |x: Option<&f32>| x.copied().filter(|v| v.is_finite()).unwrap_or(0.0);
        for i in 0..n {
            let (xl, xr) = (clean(live_l.get(i)), clean(live_r.get(i)));
            let (mut yl, mut yr) = (0.0, 0.0);
            let clock_t = match self.transport {
                Transport::CountIn => {
                    let t = self.count;
                    self.count += 1;
                    if self.count >= self.bar_frames() {
                        self.end_count_in();
                    }
                    Some(t)
                }
                Transport::Recording => {
                    let t = self.rec_len;
                    if self.rec_len < self.cap {
                        self.layers[0][2 * self.rec_len] = xl;
                        self.layers[0][2 * self.rec_len + 1] = xr;
                    }
                    self.rec_len += 1;
                    if self.stop_at == Some(self.rec_len) {
                        self.close_first(self.rec_len);
                    } else if self.rec_len >= self.max_len() {
                        self.close_first(self.max_len());
                    }
                    Some(t)
                }
                Transport::Playing => {
                    let t = self.pos;
                    (yl, yr) = self.layer_mix(self.pos);
                    if let Some(k) = self.find(LayerState::Recording) {
                        self.layers[k][2 * self.pos] = xl;
                        self.layers[k][2 * self.pos + 1] = xr;
                    }
                    self.pos += 1;
                    if self.pos >= self.loop_len {
                        self.pos = 0;
                        if let Some(k) = self.find(LayerState::Recording) {
                            self.close_overdub(k, self.loop_len);
                        } else if let Some(k) = self.find(LayerState::Armed) {
                            self.state[k] = LayerState::Recording;
                            self.shift[k] = self.current_shift();
                        }
                    }
                    Some(t)
                }
                Transport::Idle | Transport::Stopped => {
                    if self.clock_req {
                        let t = self.free_pos;
                        self.free_pos += 1;
                        Some(t)
                    } else {
                        None
                    }
                }
            };
            let c = self.click(clock_t);
            out_l[i] = yl + c;
            out_r[i] = yr + c;
        }
        self.telemetry()
    }

    fn end_count_in(&mut self) {
        if self.prior == Transport::Idle {
            self.transport = Transport::Recording;
            self.state[0] = LayerState::Recording;
            self.shift[0] = self.current_shift();
            self.rec_len = 0;
            self.stop_at = None;
        } else if let Some(k) = self.free_layer() {
            self.transport = Transport::Playing;
            self.pos = 0;
            self.state[k] = LayerState::Recording;
            self.shift[k] = self.current_shift();
        } else {
            self.transport = self.prior;
        }
    }

    /// Metronome sample for clock frame `t` (a click starts on every new beat).
    fn click(&mut self, t: Option<usize>) -> f32 {
        if let Some(t) = t.filter(|_| self.metronome) {
            let beat = (t as f64 / self.beat_frames()).floor() as i64;
            if beat != self.last_beat {
                self.last_beat = beat;
                self.click_left = (CLICK_S * self.sr) as usize;
                self.click_phase = 0.0;
                self.click_hz = if beat.rem_euclid(self.beats_per_bar as i64) == 0 {
                    CLICK_DOWNBEAT_HZ
                } else {
                    CLICK_HZ
                };
            }
        }
        if self.click_left == 0 {
            return 0.0;
        }
        let total = (CLICK_S * self.sr) as usize;
        let age = (total - self.click_left) as f32 / self.sr;
        self.click_left -= 1;
        self.click_phase = (self.click_phase + TAU * self.click_hz / self.sr) % TAU;
        CLICK_LEVEL * self.click_phase.sin() * (-age / 0.004).exp()
    }

    fn telemetry(&self) -> LooperTelemetry {
        let t = match self.transport {
            Transport::CountIn => self.count,
            Transport::Recording => self.rec_len,
            Transport::Playing | Transport::Stopped => self.pos,
            Transport::Idle => self.free_pos,
        };
        LooperTelemetry {
            transport: self.transport,
            layers: self.state,
            bpm: self.bpm,
            beats_per_bar: self.beats_per_bar,
            metronome: self.metronome,
            bars: (self.loop_len / self.bar_frames()).min(u16::MAX as usize) as u16,
            beat_pos: (t as f64 / self.beat_frames()) as f32,
            clock_on: self.clock_on(),
        }
    }

    /// Clock tempo while `clock_on`, else None.
    pub fn tempo(&self) -> Option<f32> {
        self.clock_on().then_some(self.bpm)
    }

    /// Loop length in frames; 0 with no closed layer.
    pub fn loop_frames(&self) -> usize {
        self.loop_len
    }

    /// Copy up to `max_frames` frames of the unmuted-layer mix (no metronome), starting at
    /// loop frame `from`, into `dst` as interleaved stereo. Returns frames copied.
    /// Allocation-free: `dst.len()` must be at least `2 * max_frames`.
    pub fn copy_mix(&self, from: usize, max_frames: usize, dst: &mut [f32]) -> usize {
        if self.loop_len == 0 || from >= self.loop_len {
            return 0;
        }
        let n = max_frames.min(self.loop_len - from).min(dst.len() / 2);
        for i in 0..n {
            let (l, r) = self.layer_mix(from + i);
            dst[2 * i] = l;
            dst[2 * i + 1] = r;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_guard::{ALLOCS, COUNTING};

    const SR: f32 = 48_000.0;
    const BLOCK: usize = 256;
    /// One 4/4 bar at 120 BPM.
    const BAR: usize = 96_000;

    fn looper() -> Looper {
        let mut l = Looper::new(SR);
        l.command(LooperCommand::SetBpm(120.0));
        l.command(LooperCommand::SetBeatsPerBar(4));
        l
    }

    /// Run `frames` frames, live input `f(frame index within this run)` on both channels.
    /// Returns the left output and the last telemetry.
    fn run(l: &mut Looper, frames: usize, f: impl Fn(usize) -> f32) -> (Vec<f32>, LooperTelemetry) {
        let mut out = Vec::with_capacity(frames);
        let mut t = LooperTelemetry::default();
        let mut done = 0;
        while done < frames {
            let n = BLOCK.min(frames - done);
            let live: Vec<f32> = (done..done + n).map(&f).collect();
            let (mut ol, mut or) = (vec![0.0; n], vec![0.0; n]);
            t = l.process(&live, &live, &mut ol, &mut or);
            out.extend_from_slice(&ol);
            done += n;
        }
        (out, t)
    }

    fn silent(l: &mut Looper, frames: usize) -> (Vec<f32>, LooperTelemetry) {
        run(l, frames, |_| 0.0)
    }

    /// Count-in, then record `bars` bars of constant `v`, closing on the bar line.
    fn first_layer(l: &mut Looper, bars: usize, v: f32) {
        l.command(LooperCommand::Record);
        silent(l, BAR);
        run(l, bars * BAR - 256, |_| v);
        l.command(LooperCommand::Record);
        let (_, t) = run(l, 256, |_| v);
        assert_eq!(t.transport, Transport::Playing);
    }

    /// Arm an overdub, wait for the seam, record one pass of constant `v`.
    fn overdub(l: &mut Looper, v: f32) {
        let lf = l.loop_frames();
        l.command(LooperCommand::Record);
        let (_, t) = silent(l, 256);
        let pos = (t.beat_pos as f64 * 24_000.0).round() as usize;
        let to_seam = (lf - pos % lf) % lf;
        silent(l, to_seam);
        run(l, lf + 512, |_| v);
    }

    fn mix(l: &Looper) -> Vec<f32> {
        let n = l.loop_frames();
        let mut dst = vec![0.0; 2 * n];
        assert_eq!(l.copy_mix(0, n, &mut dst), n);
        dst
    }

    #[test]
    fn count_in_lasts_one_bar_then_records() {
        let mut l = looper();
        l.command(LooperCommand::Record);
        let (out, t) = run(&mut l, BAR - 256, |_| 0.5);
        assert_eq!(t.transport, Transport::CountIn);
        for beat in 0..4 {
            let at = beat * 24_000;
            let hit = out[at..at + 960].iter().fold(0.0f32, |m, x| m.max(x.abs()));
            let quiet = out[at + 2_000..(at + 23_000).min(out.len())]
                .iter()
                .fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(hit > 0.05 && quiet < 1e-3, "beat {beat}: {hit} {quiet}");
        }
        let (_, t) = run(&mut l, 256, |_| 0.5);
        assert_eq!(t.transport, Transport::Recording);
        run(&mut l, BAR - 512, |_| 0.0);
        l.command(LooperCommand::Record);
        silent(&mut l, 512);
        assert!(mix(&l).iter().all(|&x| x == 0.0), "count-in was recorded");
    }

    #[test]
    fn first_layer_ends_on_the_nearest_bar() {
        // 0.2 bar past bar 2: closes now, trimmed to 2 bars.
        let mut l = looper();
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        silent(&mut l, 2 * BAR + BAR / 5);
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, 256);
        assert_eq!((t.transport, t.bars), (Transport::Playing, 2));
        assert_eq!(l.loop_frames(), 2 * BAR);
        // 0.2 bar before bar 2: keeps recording to the bar line.
        let mut l = looper();
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        silent(&mut l, 2 * BAR - BAR / 5);
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, BAR / 5 - 512);
        assert_eq!(t.transport, Transport::Recording);
        let (_, t) = silent(&mut l, 1024);
        assert_eq!((t.transport, t.bars), (Transport::Playing, 2));
        // After 0.1 bar: one bar.
        let mut l = looper();
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        silent(&mut l, BAR / 10);
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, BAR);
        assert_eq!((t.transport, t.bars), (Transport::Playing, 1));
    }

    #[test]
    fn playback_repeats_the_recording() {
        let mut l = looper();
        l.command(LooperCommand::SetMetronome(false));
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        let ramp = |i: usize| i as f32 / BAR as f32;
        run(&mut l, BAR, ramp);
        l.command(LooperCommand::Record);
        let (out, t) = silent(&mut l, 2 * BAR);
        assert_eq!(t.transport, Transport::Playing);
        let seam = 480; // 10 ms
        for (j, &y) in out.iter().enumerate() {
            let k = j % BAR;
            if k >= seam && k < BAR - seam {
                assert!((y - ramp(k)).abs() < 1e-6, "frame {j}: {y} vs {}", ramp(k));
            }
        }
        let step = 1.0 / BAR as f32;
        for w in out.windows(2) {
            assert!((w[1] - w[0]).abs() <= step + 0.01, "{w:?}");
        }
    }

    #[test]
    fn overdub_starts_at_loop_start_and_stops_after_one_pass() {
        let mut l = looper();
        first_layer(&mut l, 1, 0.25);
        silent(&mut l, BAR / 2 - 256);
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, BAR / 2 - 512);
        assert_eq!(t.layers[1], LayerState::Armed);
        let (_, t) = run(&mut l, 1024, |_| 0.5);
        assert_eq!(t.layers[1], LayerState::Recording);
        let (_, t) = run(&mut l, BAR - 1024, |_| 0.5);
        assert_eq!(t.layers[1], LayerState::Recording);
        let (_, t) = run(&mut l, 1024, |_| 0.5);
        assert_eq!(t.layers[1], LayerState::Playing);
        l.command(LooperCommand::SetLayerMuted {
            layer: 0,
            muted: true,
        });
        let m = mix(&l);
        assert!(
            m[2 * 2_000..2 * (BAR - 2_000)]
                .iter()
                .all(|&x| (x - 0.5).abs() < 1e-6),
            "overdub holds only its own pass"
        );
    }

    #[test]
    fn mute_undo_clear() {
        let mut l = looper();
        l.command(LooperCommand::SetMetronome(false));
        first_layer(&mut l, 1, 0.25);
        overdub(&mut l, 0.5);
        let (_, before) = silent(&mut l, 256);
        l.command(LooperCommand::SetLayerMuted {
            layer: 0,
            muted: true,
        });
        let (out, t) = silent(&mut l, 2_048);
        assert_eq!(t.layers[0], LayerState::Muted);
        assert!(out[1_000..].iter().all(|&x| (x - 0.5).abs() < 1e-6));
        let expect = before.beat_pos + 2_048.0 / 24_000.0;
        assert!((t.beat_pos - expect).abs() < 1e-3, "position kept");
        l.command(LooperCommand::Undo);
        let (out, t) = silent(&mut l, 2_048);
        assert_eq!(t.layers[1], LayerState::Empty);
        assert!(out.iter().all(|&x| x == 0.0), "layer 0 muted, layer 1 gone");
        l.command(LooperCommand::Undo);
        let (_, t) = silent(&mut l, 256);
        assert_eq!((t.transport, t.bars), (Transport::Idle, 0));
        l.command(LooperCommand::SetBpm(100.0));
        assert_eq!(silent(&mut l, 256).1.bpm, 100.0, "tempo unlocked");
        l.command(LooperCommand::SetBpm(120.0));
        first_layer(&mut l, 1, 0.25);
        l.command(LooperCommand::Clear);
        let (_, t) = silent(&mut l, 256);
        assert_eq!((t.transport, t.bars), (Transport::Idle, 0));
        assert_eq!(l.loop_frames(), 0);
    }

    /// Regression: an overdub stopped part-way replayed an undone take after the stop point.
    #[test]
    fn an_overdub_stopped_early_never_replays_an_undone_take() {
        let mut l = looper();
        l.command(LooperCommand::SetMetronome(false));
        first_layer(&mut l, 1, 0.25);
        overdub(&mut l, 0.5);
        l.command(LooperCommand::Undo);
        let lf = l.loop_frames();
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, 256);
        let pos = (t.beat_pos as f64 * 24_000.0).round() as usize;
        silent(&mut l, (lf - pos % lf) % lf);
        silent(&mut l, lf / 2);
        l.command(LooperCommand::Record); // stop the overdub halfway
        let (_, t) = silent(&mut l, 256);
        assert_eq!(t.layers[1], LayerState::Playing);
        let m = mix(&l);
        for i in (lf / 2 + 2_000)..(lf - 2_000) {
            assert!((m[2 * i] - 0.25).abs() < 1e-6, "frame {i}: {}", m[2 * i]);
        }
    }

    #[test]
    fn fifth_record_is_ignored() {
        let mut l = looper();
        first_layer(&mut l, 1, 0.1);
        for _ in 0..3 {
            overdub(&mut l, 0.1);
        }
        let (_, t) = silent(&mut l, 256);
        assert!(t.layers.iter().all(|s| *s == LayerState::Playing));
        l.command(LooperCommand::Record);
        let (_, after) = silent(&mut l, 256);
        assert_eq!(after.layers, t.layers);
        assert_eq!(after.transport, Transport::Playing);
    }

    #[test]
    fn record_during_count_in_cancels() {
        let mut l = looper();
        l.command(LooperCommand::Record);
        assert_eq!(silent(&mut l, 256).1.transport, Transport::CountIn);
        l.command(LooperCommand::Record);
        assert_eq!(silent(&mut l, 256).1.transport, Transport::Idle);
        first_layer(&mut l, 1, 0.1);
        l.command(LooperCommand::PlayStop);
        assert_eq!(silent(&mut l, 256).1.transport, Transport::Stopped);
        l.command(LooperCommand::Record);
        assert_eq!(silent(&mut l, 256).1.transport, Transport::CountIn);
        l.command(LooperCommand::Record);
        let (_, t) = silent(&mut l, 256);
        assert_eq!(t.transport, Transport::Stopped);
        assert_eq!(t.layers[1], LayerState::Empty);
    }

    #[test]
    fn recording_stops_at_32_seconds() {
        let mut l = looper();
        l.command(LooperCommand::SetBpm(60.0));
        l.command(LooperCommand::Record);
        silent(&mut l, 4 * 48_000);
        let (_, t) = silent(&mut l, 32 * 48_000 - 256);
        assert_eq!(t.transport, Transport::Recording);
        let (_, t) = silent(&mut l, 512);
        assert_eq!((t.transport, t.bars), (Transport::Playing, 8));
    }

    #[test]
    fn tempo_and_meter_lock_while_layers_exist() {
        let mut l = Looper::new(SR);
        let t = silent(&mut l, 256).1;
        assert_eq!((t.bpm, t.beats_per_bar), (80.0, 4));
        l.command(LooperCommand::SetBpm(500.0));
        l.command(LooperCommand::SetBeatsPerBar(20));
        let t = silent(&mut l, 256).1;
        assert_eq!((t.bpm, t.beats_per_bar), (180.0, 12));
        l.command(LooperCommand::SetBpm(10.0));
        l.command(LooperCommand::SetBeatsPerBar(1));
        let t = silent(&mut l, 256).1;
        assert_eq!((t.bpm, t.beats_per_bar), (60.0, 2));
        l.command(LooperCommand::SetBpm(f32::NAN));
        assert_eq!(silent(&mut l, 256).1.bpm, 60.0);
        let mut l = looper();
        first_layer(&mut l, 1, 0.1);
        l.command(LooperCommand::SetBpm(100.0));
        l.command(LooperCommand::SetBeatsPerBar(3));
        let t = silent(&mut l, 256).1;
        assert_eq!((t.bpm, t.beats_per_bar), (120.0, 4));
    }

    #[test]
    fn clock_follows_spec() {
        let mut l = looper();
        assert_eq!(l.tempo(), None);
        l.command(LooperCommand::Record);
        silent(&mut l, 256);
        assert_eq!(l.tempo(), Some(120.0));
        l.command(LooperCommand::Clear);
        silent(&mut l, 256);
        l.command(LooperCommand::SetMetronome(false));
        silent(&mut l, 256);
        assert_eq!(l.tempo(), None);
        l.command(LooperCommand::SetMetronome(true));
        let t = silent(&mut l, 256).1;
        assert_eq!(l.tempo(), Some(120.0));
        assert!(t.clock_on && t.metronome);
    }

    #[test]
    fn latency_shifts_recording_earlier_and_wraps() {
        let mut l = looper();
        l.command(LooperCommand::SetMetronome(false));
        l.set_latency_frames(480);
        l.command(LooperCommand::SetOffsetMs(10.0));
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        run(
            &mut l,
            BAR,
            |i| if i == 960 || i == 100 { 1.0 } else { 0.0 },
        );
        l.command(LooperCommand::Record);
        let (out, _) = silent(&mut l, BAR);
        let lf = l.loop_frames();
        assert_eq!(lf, BAR);
        assert!(out[0] > 0.99, "impulse at 960 plays at 0: {}", out[0]);
        let at = lf - 860;
        let peak = out
            .iter()
            .enumerate()
            .skip(1)
            .fold((0, 0.0f32), |m, (i, &x)| if x > m.1 { (i, x) } else { m });
        assert_eq!(peak.0, at, "impulse at 100 wraps to the end");
        assert!(peak.1 > 0.5);
    }

    #[test]
    fn metronome_is_never_recorded_or_exported() {
        let mut l = looper();
        l.command(LooperCommand::Record);
        silent(&mut l, BAR);
        silent(&mut l, BAR - 256);
        l.command(LooperCommand::Record);
        let (out, _) = silent(&mut l, BAR);
        assert!(out.iter().any(|x| x.abs() > 0.05), "clicks in out");
        assert!(mix(&l).iter().all(|&x| x == 0.0));
    }

    #[test]
    fn copy_mix_mixes_unmuted_layers() {
        let l = looper();
        let mut dst = vec![0.0; 64];
        assert_eq!(l.copy_mix(0, 32, &mut dst), 0);
        let mut l = looper();
        first_layer(&mut l, 1, 0.25);
        overdub(&mut l, 0.5);
        l.command(LooperCommand::SetLayerMuted {
            layer: 1,
            muted: true,
        });
        silent(&mut l, 256);
        assert!(mix(&l).iter().all(|&x| (x - 0.25).abs() < 1e-6));
        // A partial copy stops at the loop end.
        let mut dst = vec![0.0; 2 * 1000];
        assert_eq!(l.copy_mix(BAR - 10, 1000, &mut dst), 10);
    }

    #[test]
    fn process_never_allocates() {
        let mut l = looper();
        let live = vec![0.3f32; BLOCK];
        let (mut ol, mut or) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
        let mut dst = vec![0.0; 2 * BLOCK];
        let cmds = [
            LooperCommand::Record,
            LooperCommand::SetMetronome(true),
            LooperCommand::PlayStop,
            LooperCommand::Record,
            LooperCommand::SetLayerMuted {
                layer: 0,
                muted: true,
            },
            LooperCommand::Undo,
            LooperCommand::SetOffsetMs(30.0),
            LooperCommand::Record,
            LooperCommand::Clear,
            LooperCommand::SetBpm(90.0),
        ];
        COUNTING.with(|c| c.set(true));
        for i in 0..2_000 {
            if i % 150 == 0 {
                l.command(cmds[(i / 150) % cmds.len()]);
            }
            l.process(&live, &live, &mut ol, &mut or);
            l.copy_mix(0, BLOCK, &mut dst);
            l.tempo();
        }
        COUNTING.with(|c| c.set(false));
        assert_eq!(ALLOCS.with(|a| a.get()), 0, "looper allocated/freed");
    }
}
