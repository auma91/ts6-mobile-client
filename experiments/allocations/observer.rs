//! Global only in the harness-free test executable. Nothing here starts a thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[global_allocator]
static OBSERVER: Observer = Observer;
struct Observer;

static ALLOC: AtomicUsize = AtomicUsize::new(0);
static ZEROED: AtomicUsize = AtomicUsize::new(0);
static REALLOC: AtomicUsize = AtomicUsize::new(0);
static DEALLOC: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
// SAFETY: Every operation delegates once to the same System allocator and
// returns its result unchanged, including null on failure. The only additional
// work is a wrapping atomic increment on static storage. It cannot unwind,
// allocate, acquire a lock or reenter the allocator. No TLS or logging here.
unsafe impl GlobalAlloc for Observer {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC.fetch_add(1, Relaxed);
        // SAFETY: The caller supplied a valid, nonzero allocation layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ZEROED.fetch_add(1, Relaxed);
        // SAFETY: Same layout contract as alloc. System performs the zeroing.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOC.fetch_add(1, Relaxed);
        // SAFETY: The caller provides a live block, its original layout and a
        // valid nonzero new size. All our blocks come from System. We never
        // access the old pointer after forwarding, even on failure.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        DEALLOC.fetch_add(1, Relaxed);
        // SAFETY: The caller transfers a live block with its matching layout.
        // It came from System and we release it exactly once.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Counts {
    alloc: usize,
    alloc_zeroed: usize,
    realloc: usize,
    dealloc: usize,
}

impl Counts {
    // Only the main thread runs in this process during a measurement. These
    // counters carry no other data, so per-counter program order suffices.
    fn take() -> Self {
        Self {
            alloc: ALLOC.swap(0, Relaxed),
            alloc_zeroed: ZEROED.swap(0, Relaxed),
            realloc: REALLOC.swap(0, Relaxed),
            dealloc: DEALLOC.swap(0, Relaxed),
        }
    }
}

#[derive(Default)]
pub struct Trace {
    calls: usize,
    total: Counts,
}

impl Trace {
    pub fn measure<T>(&mut self, callback: impl FnOnce() -> T) -> T {
        Counts::take(); // Discard setup and work between callbacks.
        let result = black_box(callback());
        let counts = Counts::take();
        self.calls += 1;
        self.total.alloc += counts.alloc;
        self.total.alloc_zeroed += counts.alloc_zeroed;
        self.total.realloc += counts.realloc;
        self.total.dealloc += counts.dealloc;
        result
    }

    pub fn verify(&self, name: &str, expected: usize) {
        println!("{name}: {} calls, {:?}", self.calls, self.total);
        assert_eq!(self.calls, expected, "{name} coverage");
        assert_eq!(self.total, Counts::default(), "{name} allocator traffic");
    }
}

pub fn self_test() {
    let mut probe = Trace::default();
    probe.measure(|| {
        let mut bytes = Vec::with_capacity(black_box(8));
        bytes.push(1_u8);
        black_box(&mut bytes).reserve_exact(black_box(64));
        drop(black_box(bytes));
        drop(black_box(vec![0_u8; black_box(32)]));
    });
    let counts = probe.total;
    println!("positive control: {counts:?}");
    assert!(
        counts.alloc > 0 && counts.alloc_zeroed > 0 && counts.realloc > 0 && counts.dealloc >= 2,
        "incomplete allocator probe, cannot interpret callback counts"
    );
}
