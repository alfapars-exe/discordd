//! The live heap size, for `heap_alloc_bytes`.
//!
//! Go samples runtime.MemStats.HeapAlloc ("bytes of allocated heap
//! objects"). Rust has no runtime that keeps that number, so the process
//! allocator is wrapped: every allocation and release goes to the system
//! allocator unchanged and adjusts a counter by the requested size. The sum
//! is the number of bytes currently allocated by the server.
//!
//! The counter is spread over cache-line-separated slots, one picked per
//! thread, so the hot allocation path never shares a line between cores. A
//! block freed on another thread makes one slot negative and another too
//! large; only the sum is read.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

const SLOTS: usize = 64;

#[repr(align(128))]
struct Slot(AtomicIsize);

static LIVE: [Slot; SLOTS] = [const { Slot(AtomicIsize::new(0)) }; SLOTS];
static NEXT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    // Const-initialised and without a destructor: reading it never
    // allocates, which an allocator must not do.
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

fn slot() -> &'static AtomicIsize {
    let index = MINE
        .try_with(|mine| {
            let mut index = mine.get();
            if index == usize::MAX {
                index = NEXT.fetch_add(1, Ordering::Relaxed) % SLOTS;
                mine.set(index);
            }
            index
        })
        .unwrap_or(0);
    &LIVE[index].0
}

fn count(by: isize) {
    slot().fetch_add(by, Ordering::Relaxed);
    #[cfg(test)]
    peak::count(by);
}

/// How much one thread has allocated at once, for tests of what an input may
/// cost.
#[cfg(test)]
pub(crate) mod peak {
    use std::cell::Cell;

    thread_local! {
        static LIVE_AND_PEAK: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
    }

    pub(super) fn count(by: isize) {
        let _ = LIVE_AND_PEAK.try_with(|c| {
            let (live, peak) = c.get();
            c.set((live + by, peak.max(live + by)));
        });
    }

    /// Runs `f`: its result, and the most bytes this thread held during it
    /// beyond what it held before.
    pub(crate) fn of<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = LIVE_AND_PEAK.with(|c| {
            let live = c.get().0;
            c.set((live, live));
            live
        });
        let out = f();
        (out, (LIVE_AND_PEAK.with(|c| c.get().1) - before) as usize)
    }
}

/// The system allocator with the live-bytes count.
pub struct Counting;

// SAFETY: every call is forwarded to `System` with the caller's arguments
// unchanged; the counter is the only added state and never affects the
// returned pointers.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds GlobalAlloc::alloc's contract.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            count(layout.size() as isize);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds GlobalAlloc::alloc_zeroed's contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            count(layout.size() as isize);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds GlobalAlloc::dealloc's contract.
        unsafe { System.dealloc(ptr, layout) };
        count(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds GlobalAlloc::realloc's contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            count(new_size as isize - layout.size() as isize);
        }
        p
    }
}

/// Bytes currently allocated.
pub fn live_bytes() -> u64 {
    let sum: isize = LIVE.iter().map(|s| s.0.load(Ordering::Relaxed)).sum();
    sum.max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, so its large blocks are the only large movement while it
    /// measures: the test binary installs the allocator too (main.rs) and
    /// the other tests allocate at the same time, but in far smaller steps
    /// than the 128 MiB used here.
    #[test]
    fn counts_what_is_allocated_and_released() {
        const SIZE: usize = 128 << 20;
        const HALF: u64 = (SIZE as u64) / 2;
        let layout = Layout::from_size_align(SIZE, 8).expect("layout");
        let before = live_bytes();
        // SAFETY: a valid non-zero layout; the block is released below with
        // the layout it has at that point.
        let p = unsafe { Counting.alloc(layout) };
        assert!(!p.is_null());
        let held = live_bytes();
        assert!(held >= before + HALF, "{before} -> {held}");
        // SAFETY: `p` came from `Counting.alloc(layout)`.
        let p = unsafe { Counting.realloc(p, layout, SIZE * 2) };
        assert!(!p.is_null());
        let grown = live_bytes();
        assert!(grown >= held + HALF, "{held} -> {grown}");
        let layout = Layout::from_size_align(SIZE * 2, 8).expect("layout");
        // SAFETY: `p` is the reallocated block and `layout` its current layout.
        unsafe { Counting.dealloc(p, layout) };
        let after = live_bytes();
        assert!(after + 3 * HALF < grown, "{grown} -> {after}");

        // A block freed on another thread still balances: the two threads'
        // slots differ, only their sum is read.
        let layout = Layout::from_size_align(SIZE, 8).expect("layout");
        // SAFETY: a valid non-zero layout, released on the other thread.
        let p = unsafe { Counting.alloc_zeroed(layout) } as usize;
        assert!(p != 0);
        let held = live_bytes();
        assert!(held >= after + HALF, "{after} -> {held}");
        std::thread::spawn(move || {
            // SAFETY: `p` came from `Counting.alloc_zeroed(layout)`.
            unsafe { Counting.dealloc(p as *mut u8, layout) };
        })
        .join()
        .expect("join");
        let freed = live_bytes();
        assert!(freed + HALF < held, "{held} -> {freed}");
    }
}
