//! PulsePad DSP: response curves, scale/chord quantizer, mod matrix and MIDI router.
pub mod engine;
pub mod fx;
pub mod looper;
pub mod performance;
pub mod presets;
pub mod router;
pub mod scale;
pub mod stutter;
pub mod sum_limiter;
pub mod tape;

pub use engine::*;
pub use fx::*;
pub use looper::*;
pub use presets::*;
pub use router::*;
pub use scale::*;
pub use sum_limiter::*;
pub mod sampler;
pub mod synth;
pub mod wav_loader;

pub use sampler::*;
pub use synth::*;

/// Test-only allocation counter shared by the real-time tests (engine, looper).
#[cfg(test)]
pub(crate) mod alloc_guard {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    thread_local! {
        /// While true, every allocation / free on this thread is counted in `ALLOCS`.
        pub(crate) static COUNTING: Cell<bool> = const { Cell::new(false) };
        pub(crate) static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }
    fn bump() {
        COUNTING.with(|c| {
            if c.get() {
                ALLOCS.with(|a| a.set(a.get() + 1))
            }
        });
    }
    struct CountingAlloc;
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            bump();
            System.alloc(l)
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            bump();
            System.dealloc(p, l)
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            bump();
            System.realloc(p, l, n)
        }
    }
    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;
}
