//! Docked audio visualizer: GUI-thread FFT analysis + three renderers.
//!
//! The FFT runs ONLY here (GUI thread), fed from the engine's `rtrb::Consumer<f32>` tap.
//! **Mono limitation:** that tap carries a single mono channel, so the "stereo" vectorscope
//! is a pseudo-stereo Lissajous: X = `s[n]`, Y = `s[n + SCOPE_DELAY]` (a short-delay phase
//! pairing of the same mono signal). It shows waveform/phase character but not true L/R width.
use crate::theme::*;
use egui::{
    epaint::{CubicBezierShape, Mesh, StrokeKind},
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2,
};
use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use std::{collections::VecDeque, sync::Arc};

pub const BANDS: usize = 64;
pub const FFT_SIZE: usize = 2048;
pub const HOP: usize = 512;
pub const FLOOR_DB: f32 = -60.0;
pub const MIN_HZ: f32 = 20.0;
pub const MAX_HZ: f32 = 20_000.0;
/// Peak-hold fall per hop (~11 dB/s at 48 kHz).
const PEAK_FALL_DB: f32 = 0.12;
/// Band release per hop (~75 dB/s at 48 kHz).
const BAND_FALL_DB: f32 = 0.8;
pub const SCOPE_DELAY: usize = 6;
pub const WAVE_LEN: usize = 1024;
const MAX_DRAIN_PER_FRAME: usize = 32_768;

/// Lower edge of band `i` (`i == BANDS` gives the top edge, 20 kHz).
pub fn band_edge_hz(i: usize) -> f32 {
    MIN_HZ * (MAX_HZ / MIN_HZ).powf(i as f32 / BANDS as f32)
}

/// Normalized log-frequency position `0..1` of `hz`.
pub fn freq_to_unit(hz: f32) -> f32 {
    ((hz.max(MIN_HZ) / MIN_HZ).log10() / (MAX_HZ / MIN_HZ).log10()).clamp(0.0, 1.0)
}

pub fn db_to_unit(db: f32) -> f32 {
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

pub struct FftAnalyzer {
    sample_rate: f32,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    window_sum: f32,
    ring: Vec<f32>,
    write: usize,
    filled: usize,
    since_hop: usize,
    spectrum: Vec<Complex<f32>>,
    frame: Vec<f32>,
    bands: [f32; BANDS],
    peaks: [f32; BANDS],
}

impl FftAnalyzer {
    pub fn new(sample_rate: f32) -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        let window_sum = window.iter().sum();
        Self {
            sample_rate: if sample_rate.is_finite() && sample_rate > 1000.0 {
                sample_rate
            } else {
                48_000.0
            },
            spectrum: fft.make_output_vec(),
            fft,
            window,
            window_sum,
            ring: vec![0.0; FFT_SIZE],
            write: 0,
            filled: 0,
            since_hop: 0,
            frame: vec![0.0; FFT_SIZE],
            bands: [FLOOR_DB; BANDS],
            peaks: [FLOOR_DB; BANDS],
        }
    }

    pub fn set_sample_rate(&mut self, sr: f32) {
        if sr.is_finite() && sr > 1000.0 {
            self.sample_rate = sr;
        }
    }

    /// Feed mono samples; runs one FFT per full hop. Non-finite samples are treated as silence.
    pub fn push_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            self.ring[self.write] = if s.is_finite() { s } else { 0.0 };
            self.write = (self.write + 1) % FFT_SIZE;
            self.filled = (self.filled + 1).min(FFT_SIZE);
            self.since_hop += 1;
            if self.since_hop >= HOP && self.filled >= FFT_SIZE {
                self.since_hop = 0;
                self.analyze();
            }
        }
    }

    fn analyze(&mut self) {
        for i in 0..FFT_SIZE {
            self.frame[i] = self.ring[(self.write + i) % FFT_SIZE] * self.window[i];
        }
        if self
            .fft
            .process(&mut self.frame, &mut self.spectrum)
            .is_err()
        {
            return;
        }
        let df = self.sample_rate / FFT_SIZE as f32;
        let norm = 2.0 / self.window_sum;
        let mag_db = |k: usize| -> f32 {
            let m = self.spectrum[k.min(self.spectrum.len() - 1)].norm() * norm;
            (20.0 * m.max(1e-6).log10()).clamp(FLOOR_DB, 0.0)
        };
        for b in 0..BANDS {
            let (lo, hi) = (band_edge_hz(b), band_edge_hz(b + 1));
            let k0 = (lo / df).ceil() as usize;
            let k1 = (hi / df).ceil() as usize; // exclusive
            let db = if k1 > k0 {
                (k0..k1).map(mag_db).fold(FLOOR_DB, f32::max)
            } else {
                // band narrower than a bin: interpolate at the band centre
                let fc = (lo * hi).sqrt() / df;
                let (i0, fr) = (fc.floor() as usize, fc.fract());
                mag_db(i0) * (1.0 - fr) + mag_db(i0 + 1) * fr
            };
            let cur = self.bands[b];
            self.bands[b] = if db >= cur {
                db
            } else {
                (cur - BAND_FALL_DB).max(db)
            };
            let p = self.peaks[b];
            self.peaks[b] = if self.bands[b] >= p {
                self.bands[b]
            } else {
                (p - PEAK_FALL_DB).max(FLOOR_DB)
            };
        }
    }

    pub fn bands_db(&self) -> &[f32; BANDS] {
        &self.bands
    }

    pub fn peaks_db(&self) -> &[f32; BANDS] {
        &self.peaks
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum VizMode {
    #[default]
    LogFft,
    LedRta,
    Scope,
}

impl VizMode {
    pub fn next(self) -> Self {
        match self {
            VizMode::LogFft => VizMode::LedRta,
            VizMode::LedRta => VizMode::Scope,
            VizMode::Scope => VizMode::LogFft,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            VizMode::LogFft => "LOG-FFT SPECTRUM  20Hz-20kHz",
            VizMode::LedRta => "64-BAND LED RTA",
            VizMode::Scope => "VECTORSCOPE + WAVEFORM (mono-derived)",
        }
    }
}

/// Pseudo-stereo Lissajous points `(x, y)` from mono samples (see module docs).
pub fn scope_points(samples: &[f32], delay: usize) -> Vec<(f32, f32)> {
    if samples.len() <= delay {
        return Vec::new();
    }
    (0..samples.len() - delay)
        .map(|i| (samples[i], samples[i + delay]))
        .collect()
}

pub struct Visualizer {
    pub analyzer: FftAnalyzer,
    pub mode: VizMode,
    wave: VecDeque<f32>,
    scratch: Vec<f32>,
}

impl Visualizer {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            analyzer: FftAnalyzer::new(sample_rate),
            mode: VizMode::default(),
            wave: VecDeque::with_capacity(WAVE_LEN),
            scratch: Vec::new(),
        }
    }

    /// Drain the audio tap (non-blocking) and feed the analyzer + waveform history.
    pub fn ingest(&mut self, rx: &mut rtrb::Consumer<f32>) {
        self.scratch.clear();
        while self.scratch.len() < MAX_DRAIN_PER_FRAME {
            match rx.pop() {
                Ok(s) => self.scratch.push(s),
                Err(_) => break,
            }
        }
        if self.scratch.is_empty() {
            return;
        }
        self.analyzer.push_samples(&self.scratch);
        for &s in &self.scratch {
            if self.wave.len() == WAVE_LEN {
                self.wave.pop_front();
            }
            self.wave.push_back(if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            });
        }
    }

    pub fn recent(&self) -> Vec<f32> {
        self.wave.iter().copied().collect()
    }
}

/// Catmull-Rom control points -> cubic Bezier segments as `[p0, c1, c2, p1]`.
pub fn catmull_rom_beziers(pts: &[Pos2]) -> Vec<[Pos2; 4]> {
    let mut out = Vec::new();
    for i in 0..pts.len().saturating_sub(1) {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        out.push([p1, p1 + (p2 - p0) / 6.0, p2 - (p3 - p1) / 6.0, p2]);
    }
    out
}

fn curve_points(plot: Rect, db: &[f32; BANDS]) -> Vec<Pos2> {
    (0..BANDS)
        .map(|b| {
            let fc = (band_edge_hz(b) * band_edge_hz(b + 1)).sqrt();
            Pos2::new(
                plot.left() + freq_to_unit(fc) * plot.width(),
                plot.bottom() - db_to_unit(db[b]) * plot.height(),
            )
        })
        .collect()
}

fn sample_beziers(segs: &[[Pos2; 4]], steps: usize) -> Vec<Pos2> {
    let mut v = Vec::new();
    for s in segs {
        for k in 0..steps {
            let t = k as f32 / steps as f32;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            v.push(Pos2::new(
                a * s[0].x + b * s[1].x + c * s[2].x + d * s[3].x,
                a * s[0].y + b * s[1].y + c * s[2].y + d * s[3].y,
            ));
        }
    }
    if let Some(l) = segs.last() {
        v.push(l[3]);
    }
    v
}

fn paint_log_fft(ui: &Ui, plot: Rect, a: &FftAnalyzer) {
    let p = ui.painter();
    for db in [-48.0, -36.0, -24.0, -12.0, 0.0] {
        let y = plot.bottom() - db_to_unit(db) * plot.height();
        p.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0, BORDER),
        );
        p.text(
            Pos2::new(plot.left() + 2.0, y - 1.0),
            Align2::LEFT_BOTTOM,
            format!("{db:.0}"),
            FontId::monospace(8.0),
            TEXT_DIM,
        );
    }
    for (hz, name) in [
        (50.0, "50"),
        (100.0, "100"),
        (500.0, "500"),
        (1000.0, "1k"),
        (5000.0, "5k"),
        (10_000.0, "10k"),
    ] {
        let x = plot.left() + freq_to_unit(hz) * plot.width();
        p.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            Stroke::new(1.0, BORDER),
        );
        p.text(
            Pos2::new(x + 2.0, plot.bottom() - 1.0),
            Align2::LEFT_BOTTOM,
            name,
            FontId::monospace(8.0),
            TEXT_DIM,
        );
    }
    // ghost peak-hold contour
    let peak_pts = curve_points(plot, a.peaks_db());
    for seg in catmull_rom_beziers(&peak_pts) {
        p.add(CubicBezierShape::from_points_stroke(
            seg,
            false,
            Color32::TRANSPARENT,
            Stroke::new(1.0, amber_alpha(0.35)),
        ));
    }
    let pts = curve_points(plot, a.bands_db());
    let segs = catmull_rom_beziers(&pts);
    // vertical amber gradient fill under the curve
    let poly = sample_beziers(&segs, 6);
    let mut mesh = Mesh::default();
    for q in &poly {
        let top = amber_alpha(0.30 * db_to_unit_y(plot, q.y));
        mesh.colored_vertex(*q, top);
        mesh.colored_vertex(Pos2::new(q.x, plot.bottom()), amber_alpha(0.0));
    }
    for i in 0..poly.len().saturating_sub(1) as u32 {
        let k = i * 2;
        mesh.add_triangle(k, k + 1, k + 2);
        mesh.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(Shape::mesh(mesh));
    // Amber only while there is sound; silence is a quiet graphite floor with a hint.
    let live = poly.iter().any(|q| db_to_unit_y(plot, q.y) > 0.03);
    for seg in segs {
        p.add(CubicBezierShape::from_points_stroke(
            seg,
            false,
            Color32::TRANSPARENT,
            Stroke::new(1.6, if live { AMBER_BRIGHT } else { GRAPHITE }),
        ));
    }
    if !live {
        p.text(
            plot.center(),
            Align2::CENTER_CENTER,
            "Play a pad to see the spectrum",
            FontId::monospace(10.0),
            TEXT_DIM,
        );
    }
}

fn db_to_unit_y(plot: Rect, y: f32) -> f32 {
    ((plot.bottom() - y) / plot.height().max(1.0)).clamp(0.0, 1.0)
}

fn paint_led_rta(ui: &Ui, plot: Rect, a: &FftAnalyzer) {
    let p = ui.painter();
    let segs = 20usize;
    let bw = plot.width() / BANDS as f32;
    let sh = plot.height() / segs as f32;
    for b in 0..BANDS {
        let lit = (db_to_unit(a.bands_db()[b]) * segs as f32).round() as usize;
        let peak = (db_to_unit(a.peaks_db()[b]) * segs as f32).round() as usize;
        for s in 0..segs {
            let r = Rect::from_min_size(
                Pos2::new(
                    plot.left() + b as f32 * bw + 0.5,
                    plot.bottom() - (s as f32 + 1.0) * sh + 1.0,
                ),
                Vec2::new((bw - 1.0).max(1.0), (sh - 1.5).max(1.0)),
            );
            let col = if s + 1 == peak && peak > lit {
                AMBER_BRIGHT
            } else if s < lit {
                if s + 3 >= segs {
                    AMBER_BRIGHT
                } else {
                    AMBER
                }
            } else {
                Color32::from_rgb(0x12, 0x14, 0x1a)
            };
            p.rect_filled(r, CornerRadius::ZERO, col);
        }
    }
}

fn paint_scope(ui: &Ui, plot: Rect, wave: &[f32]) {
    let p = ui.painter();
    let half = plot.width() * 0.4;
    let scope = Rect::from_center_size(
        Pos2::new(plot.left() + half * 0.5, plot.center().y),
        Vec2::splat(half.min(plot.height()) - 4.0),
    );
    p.rect_stroke(scope, CornerRadius::ZERO, hairline(), StrokeKind::Inside);
    p.line_segment([scope.center_top(), scope.center_bottom()], hairline());
    p.line_segment([scope.left_center(), scope.right_center()], hairline());
    let c = scope.center();
    let k = scope.width() * 0.5;
    let pts: Vec<Pos2> = scope_points(wave, SCOPE_DELAY)
        .iter()
        .map(|&(x, y)| Pos2::new(c.x + x * k, c.y - y * k))
        .collect();
    if pts.len() > 1 {
        p.add(Shape::line(pts, Stroke::new(1.0, amber_alpha(0.7))));
    }
    let wr = Rect::from_min_max(Pos2::new(plot.left() + half + 8.0, plot.top()), plot.max);
    p.rect_stroke(wr, CornerRadius::ZERO, hairline(), StrokeKind::Inside);
    p.line_segment([wr.left_center(), wr.right_center()], hairline());
    if wave.len() > 1 {
        let pts: Vec<Pos2> = wave
            .iter()
            .enumerate()
            .map(|(i, s)| {
                Pos2::new(
                    wr.left() + wr.width() * i as f32 / (wave.len() - 1) as f32,
                    wr.center().y - s * wr.height() * 0.5,
                )
            })
            .collect();
        p.add(Shape::line(pts, Stroke::new(1.2, AMBER_BRIGHT)));
    }
}

/// Paint the visualizer in `rect`; returns `true` when the header was clicked (cycle mode).
pub fn paint_visualizer(ui: &mut Ui, rect: Rect, viz: &Visualizer) -> bool {
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, CornerRadius::same(2), MODULE_A);
    paint_dotted_grid(&p, rect, GRID_SPACING);
    let header = Rect::from_min_size(rect.min, Vec2::new(rect.width(), 18.0));
    let resp = ui.interact(header, ui.id().with("viz_header"), Sense::click());
    p.rect_filled(
        header,
        CornerRadius::ZERO,
        if resp.hovered() { MODULE_B } else { MODULE_A },
    );
    p.text(
        header.left_center() + Vec2::new(8.0, 0.0),
        Align2::LEFT_CENTER,
        viz.mode.title(),
        FontId::monospace(10.0),
        HEADER_TEXT,
    );
    p.text(
        header.right_center() - Vec2::new(8.0, 0.0),
        Align2::RIGHT_CENTER,
        "click to cycle >",
        FontId::monospace(9.0),
        TEXT_DIM,
    );
    p.hline(rect.x_range(), header.bottom(), hairline());
    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + 6.0, header.bottom() + 6.0),
        Pos2::new(rect.right() - 6.0, rect.bottom() - 6.0),
    );
    if plot.width() > 20.0 && plot.height() > 20.0 {
        let child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        match viz.mode {
            VizMode::LogFft => paint_log_fft(&child, plot, &viz.analyzer),
            VizMode::LedRta => paint_led_rta(&child, plot, &viz.analyzer),
            VizMode::Scope => paint_scope(&child, plot, &viz.recent()),
        }
    }
    paint_border(&p, rect);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn fft_analyzer_detects_1khz_sine_peak_in_expected_log_band() {
        let mut fft = FftAnalyzer::new(48_000.0);
        let sine = sine(1000.0, 4096);
        fft.push_samples(&sine);
        let bands = fft.bands_db();
        let max_idx = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        // log10(1000/20) / log10(20000/20) = 1.699 / 3.0 ~ 0.566 -> band ~36
        assert!(
            (32..=40).contains(&max_idx),
            "1kHz peaked at band {max_idx}"
        );
        assert!(
            bands[max_idx] > -6.0,
            "unity sine should read near 0 dB, got {}",
            bands[max_idx]
        );
    }

    #[test]
    fn silence_stays_at_floor() {
        let mut fft = FftAnalyzer::new(48_000.0);
        fft.push_samples(&vec![0.0; 8192]);
        assert!(fft.bands_db().iter().all(|&d| d == FLOOR_DB));
        assert!(fft.peaks_db().iter().all(|&d| d == FLOOR_DB));
    }

    #[test]
    fn peak_hold_decays_slowly_after_signal_stops() {
        let mut fft = FftAnalyzer::new(48_000.0);
        fft.push_samples(&sine(1000.0, 4096));
        let before = *fft.peaks_db().iter().max_by(|a, b| a.total_cmp(b)).unwrap();
        fft.push_samples(&vec![0.0; 16_384]);
        let after = *fft.peaks_db().iter().max_by(|a, b| a.total_cmp(b)).unwrap();
        assert!(after < before, "peak should fall: {before} -> {after}");
        assert!(
            after > before - 12.0,
            "falloff must be slow: {before} -> {after}"
        );
        let band_max = fft.bands_db().iter().cloned().fold(FLOOR_DB, f32::max);
        assert!(band_max <= after, "peak-hold never below live band");
    }

    #[test]
    fn nan_and_inf_input_is_safe() {
        let mut fft = FftAnalyzer::new(48_000.0);
        let mut junk = vec![f32::NAN; 1024];
        junk.extend(vec![f32::INFINITY; 1024]);
        junk.extend(vec![f32::NEG_INFINITY; 2048]);
        fft.push_samples(&junk);
        assert!(fft
            .bands_db()
            .iter()
            .chain(fft.peaks_db())
            .all(|d| d.is_finite() && (FLOOR_DB..=0.0).contains(d)));
    }

    #[test]
    fn invalid_sample_rate_falls_back() {
        let mut fft = FftAnalyzer::new(f32::NAN);
        fft.push_samples(&sine(1000.0, 4096));
        assert!(fft.bands_db().iter().any(|&d| d > FLOOR_DB));
    }

    #[test]
    fn band_edges_span_20hz_to_20khz() {
        assert!((band_edge_hz(0) - 20.0).abs() < 1e-3);
        assert!((band_edge_hz(BANDS) - 20_000.0).abs() < 1.0);
        assert!((freq_to_unit(1000.0) - 0.566).abs() < 0.01);
    }

    #[test]
    fn viz_mode_cycles_fft_rta_scope() {
        assert_eq!(VizMode::LogFft.next(), VizMode::LedRta);
        assert_eq!(VizMode::LedRta.next(), VizMode::Scope);
        assert_eq!(VizMode::Scope.next(), VizMode::LogFft);
    }

    #[test]
    fn scope_points_pair_delayed_samples() {
        let pts = scope_points(&[1.0, 2.0, 3.0, 4.0], 2);
        assert_eq!(pts, vec![(1.0, 3.0), (2.0, 4.0)]);
        assert!(scope_points(&[1.0], 2).is_empty());
    }

    #[test]
    fn ingest_drains_ring_buffer() {
        let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(8192);
        for s in sine(1000.0, 4096) {
            tx.push(s).unwrap();
        }
        let mut v = Visualizer::new(48_000.0);
        v.ingest(&mut rx);
        assert!(rx.is_empty());
        assert!(v.analyzer.bands_db().iter().any(|&d| d > -20.0));
        assert_eq!(v.recent().len(), WAVE_LEN);
    }
}
