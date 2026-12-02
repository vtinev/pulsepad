use std::sync::{Arc, Mutex};

/// VID/PID pairs of devices currently owned by the native HID driver.
/// The gilrs fallback consults this so a DualSense is never read twice.
#[derive(Clone, Debug, Default)]
pub struct ClaimedSlots(Arc<Mutex<Vec<(u16, u16)>>>);

impl ClaimedSlots {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn claim(&self, vid: u16, pid: u16) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.push((vid, pid));
    }

    pub fn release(&self, vid: u16, pid: u16) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = g.iter().position(|&c| c == (vid, pid)) {
            g.remove(i);
        }
    }

    pub fn snapshot(&self) -> Vec<(u16, u16)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Pure dedup predicate: should the gilrs driver ignore this device?
pub fn should_skip_gilrs_device(
    vid: Option<u16>,
    pid: Option<u16>,
    claimed: &[(u16, u16)],
) -> bool {
    match (vid, pid) {
        (Some(v), Some(p)) => claimed.contains(&(v, p)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_only_claimed_vid_pid() {
        let claimed = [(0x054C, 0x0CE6)];
        assert!(should_skip_gilrs_device(
            Some(0x054C),
            Some(0x0CE6),
            &claimed
        ));
        assert!(!should_skip_gilrs_device(
            Some(0x054C),
            Some(0x0DF2),
            &claimed
        ));
        assert!(!should_skip_gilrs_device(
            Some(0x045E),
            Some(0x0CE6),
            &claimed
        ));
        assert!(!should_skip_gilrs_device(None, None, &claimed));
        assert!(!should_skip_gilrs_device(Some(0x054C), Some(0x0CE6), &[]));
    }

    #[test]
    fn claim_and_release_roundtrip_for_edge_pid() {
        let s = ClaimedSlots::new();
        s.claim(0x054C, 0x0DF2);
        assert!(should_skip_gilrs_device(
            Some(0x054C),
            Some(0x0DF2),
            &s.snapshot()
        ));
        s.release(0x054C, 0x0DF2);
        assert!(s.snapshot().is_empty());
    }

    #[test]
    fn claim_and_release_roundtrip() {
        let s = ClaimedSlots::new();
        s.claim(1, 2);
        assert_eq!(s.snapshot(), vec![(1, 2)]);
        s.release(1, 2);
        assert!(s.snapshot().is_empty());
    }
}
