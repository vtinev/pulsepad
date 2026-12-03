//! PulsePad standalone host: eframe window + cpal audio + midir MIDI around the shared engine.
//!
//! Everything OS-facing sits behind cargo features (`gui`, `audio`, `midi`, `hid`, `gilrs`);
//! the whole wiring also builds and is tested with `--no-default-features` using fake backends.
pub mod app;
pub mod audio_host;
pub mod bridge;
pub mod export;
#[cfg(feature = "gui")]
pub mod gui;
pub mod midi_host;
pub mod sample_library;
pub mod settings;
pub mod wav_loader;
pub mod worker;

/// Test-only allocation counter shared by the real-time tests (audio core).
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
