//! Performance helpers on the audio thread: pad latch and arpeggiator. Allocation-free.
use crate::router::PAD_BUTTONS;
use pulsepad_core::{ArpParams, ArpPattern, PadRole, Preset, PAD_COUNT};

/// Latch for synth pads: a press toggles the pad on, the next press toggles it off.
#[derive(Clone, Debug, Default)]
pub struct PadLatch {
    /// Bit per pad that is latched on.
    latched: u8,
    /// Raw buttons of the previous call (edge detection).
    prev: u32,
}

impl PadLatch {
    /// `buttons` with the pad bits of latchable pads (role Synth or Both) replaced by their
    /// latch state. With `preset.latch` off, latched pads are dropped and `buttons` pass through.
    pub fn apply(&mut self, buttons: u32, preset: &Preset) -> u32 {
        let prev = std::mem::replace(&mut self.prev, buttons);
        if !preset.latch {
            self.latched = 0;
            return buttons;
        }
        let mut out = buttons;
        for (i, b) in PAD_BUTTONS.iter().enumerate() {
            let Some(bit) = b.button_bit() else { continue };
            let mask = 1u32 << bit;
            let latchable = preset
                .pads
                .get(i)
                .is_some_and(|p| p.role != PadRole::Sampler);
            if !latchable {
                self.latched &= !(1 << i);
                continue;
            }
            if buttons & mask != 0 && prev & mask == 0 {
                self.latched ^= 1 << i;
            }
            if self.latched & (1 << i) != 0 {
                out |= mask;
            } else {
                out &= !mask;
            }
        }
        out
    }

    /// Drop every latched pad. Buttons still held must be pressed again to latch.
    pub fn clear(&mut self) {
        self.latched = 0;
    }

    pub fn latched(&self) -> u8 {
        self.latched
    }
}

/// What the arpeggiator did in one step: `off` is always handled before `on`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ArpFrame {
    pub off: Option<u8>,
    pub on: Option<u8>,
}

/// Largest pool: 8 pads x 4 chord notes.
pub const ARP_POOL: usize = 32;

#[derive(Clone, Debug, Default)]
pub struct Arp {
    running: bool,
    /// Position in the pattern cycle.
    pos: usize,
    /// Seconds until the next step (may be negative: leftover carried to the next step).
    until_next: f32,
    /// Seconds since the current note started.
    since_on: f32,
    current: Option<u8>,
}

impl Arp {
    /// Advance by `dt` seconds over `pool` (sorted, unique). At most one step per call; the first
    /// note starts at once. `bpm` is the tempo to use (host or preset).
    pub fn step(&mut self, pool: &[u8], p: &ArpParams, bpm: f32, dt: f32) -> ArpFrame {
        let mut f = ArpFrame::default();
        if pool.is_empty() {
            f.off = self.clear();
            return f;
        }
        let p = p.normalized();
        let bpm = if bpm.is_finite() {
            bpm.clamp(20.0, 999.0)
        } else {
            p.bpm
        };
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let step_s = 60.0 / bpm * p.division.beats();
        if !self.running {
            self.running = true;
            self.pos = 0;
            self.until_next = 0.0;
        }
        if self.current.is_some() && self.since_on >= p.gate * step_s {
            f.off = self.current.take();
        }
        if self.until_next <= 0.0 {
            if let Some(n) = self.current.take() {
                f.off = Some(n);
            }
            let note = pattern_note(pool, p.octaves, p.pattern, self.pos);
            self.pos = self.pos.wrapping_add(1);
            self.current = note;
            f.on = note;
            self.since_on = 0.0;
            // Carry leftover time, but never fall more than one step behind.
            self.until_next = (self.until_next + step_s).max(0.0);
        }
        self.until_next -= dt;
        self.since_on += dt;
        f
    }

    /// Stop; returns the note that was sounding, if any.
    pub fn clear(&mut self) -> Option<u8> {
        let cur = self.current.take();
        *self = Self::default();
        cur
    }

    pub fn current(&self) -> Option<u8> {
        self.current
    }
}

/// Note at cycle position `pos` (wraps) over `pool` repeated across `octaves`.
fn pattern_note(pool: &[u8], octaves: u8, pattern: ArpPattern, pos: usize) -> Option<u8> {
    let n = pool.len().min(ARP_POOL);
    let len = n * octaves.clamp(1, 3) as usize;
    if len == 0 {
        return None;
    }
    let k = match pattern {
        ArpPattern::Up => pos % len,
        ArpPattern::Down => len - 1 - pos % len,
        ArpPattern::UpDown => {
            if len == 1 {
                0
            } else {
                let cyc = 2 * len - 2;
                let i = pos % cyc;
                if i < len {
                    i
                } else {
                    cyc - i
                }
            }
        }
    };
    let mut note = pool[k % n] as u32 + 12 * (k / n) as u32;
    // Notes above 127 fold down an octave at a time.
    while note > 127 {
        note -= 12;
    }
    Some(note as u8)
}

/// Sorted, de-duplicated note pool (fixed capacity).
#[derive(Copy, Clone, Debug)]
pub struct NotePool {
    notes: [u8; ARP_POOL],
    len: usize,
}

impl Default for NotePool {
    fn default() -> Self {
        Self {
            notes: [0; ARP_POOL],
            len: 0,
        }
    }
}

impl NotePool {
    pub fn insert(&mut self, n: u8) {
        let s = &self.notes[..self.len];
        if let Err(at) = s.binary_search(&n) {
            if self.len < ARP_POOL {
                self.notes.copy_within(at..self.len, at + 1);
                self.notes[at] = n;
                self.len += 1;
            }
        }
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.notes[..self.len]
    }
}

const _: () = assert!(ARP_POOL >= PAD_COUNT * 4);

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::{ArpDivision, ControlId};

    fn run(arp: &mut Arp, pool: &[u8], p: &ArpParams, secs: f32, bs: usize) -> Vec<ArpFrame> {
        let dt = bs as f32 / 48_000.0;
        (0..(secs / dt) as usize)
            .map(|_| arp.step(pool, p, p.bpm, dt))
            .collect()
    }

    #[test]
    fn arp_up_order() {
        let p = ArpParams {
            enabled: true,
            octaves: 2,
            ..Default::default()
        };
        let mut a = Arp::default();
        let ons: Vec<u8> = run(&mut a, &[60, 64, 67], &p, 1.0, 256)
            .iter()
            .filter_map(|f| f.on)
            .take(7)
            .collect();
        assert_eq!(ons, vec![60, 64, 67, 72, 76, 79, 60]);
    }

    #[test]
    fn arp_down_and_updown() {
        let seq = |pat| {
            (0..6)
                .map(|i| pattern_note(&[60, 64, 67], 1, pat, i).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(seq(ArpPattern::Down), vec![67, 64, 60, 67, 64, 60]);
        assert_eq!(seq(ArpPattern::UpDown), vec![60, 64, 67, 64, 60, 64]);
        assert_eq!(pattern_note(&[127], 3, ArpPattern::Up, 2), Some(127));
    }

    #[test]
    fn arp_rate() {
        let p = ArpParams {
            enabled: true,
            bpm: 120.0,
            division: ArpDivision::Sixteenth,
            ..Default::default()
        };
        for bs in [64, 1024] {
            let mut a = Arp::default();
            let frames = run(&mut a, &[60], &p, 10.0, bs);
            let ons = frames.iter().filter(|f| f.on.is_some()).count();
            assert!(
                (ons as f32 / 10.0 - 8.0).abs() <= 1.0,
                "block {bs}: {ons} notes"
            );
            let offs = frames.iter().filter(|f| f.off.is_some()).count();
            assert!(ons - offs <= 1, "block {bs}: {ons} on, {offs} off");
        }
    }

    #[test]
    fn arp_empty_pool_releases() {
        let p = ArpParams::default();
        let mut a = Arp::default();
        assert_eq!(a.step(&[60], &p, 120.0, 0.001).on, Some(60));
        assert_eq!(a.step(&[], &p, 120.0, 0.001).off, Some(60));
        assert_eq!(a.current(), None);
    }

    #[test]
    fn note_pool_sorts_and_dedups() {
        let mut p = NotePool::default();
        for n in [67, 60, 64, 60, 72] {
            p.insert(n);
        }
        assert_eq!(p.as_slice(), &[60, 64, 67, 72]);
    }

    #[test]
    fn latch_toggles_synth_pads_only() {
        let mut preset = Preset::default();
        preset.latch = true;
        preset.pads[1].role = PadRole::Sampler;
        let cross = 1u32 << ControlId::Cross.button_bit().unwrap();
        let circle = 1u32 << ControlId::Circle.button_bit().unwrap();
        let mut l = PadLatch::default();
        assert_eq!(l.apply(cross, &preset), cross);
        assert_eq!(l.apply(0, &preset), cross, "stays on after release");
        assert_eq!(l.apply(cross, &preset), 0, "second press ends it");
        assert_eq!(l.apply(0, &preset), 0);
        assert_eq!(l.apply(circle, &preset), circle);
        assert_eq!(l.apply(0, &preset), 0, "sampler pads never latch");
        l.apply(cross, &preset);
        preset.latch = false;
        assert_eq!(l.apply(0, &preset), 0, "latch off drops latched pads");
        assert_eq!(l.latched(), 0);
    }
}
