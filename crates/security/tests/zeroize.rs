//! Proof that a dropped [`SecretBytes`] is zeroized **before** its heap buffer is
//! returned to the allocator.
//!
//! A conventional "check the bytes zeroize" test cannot observe the buffer after the
//! value is dropped (that would be a use-after-free). This test therefore installs a
//! tracking global allocator for its own test binary and records the buffer contents
//! inside `dealloc`, i.e. after `Drop`/`Zeroize` ran but before the memory is freed.
//! Seeing all-zero bytes there is the actual zeroization guarantee; seeing the
//! original pattern would mean the secret survived in freed memory.
//!
//! The allocator only records one explicitly registered allocation at a time, so it
//! does not disturb the rest of the test harness. There is a single test in this
//! binary, so the registry cannot be clobbered by another test running in parallel.

use camdeck_security::{SecretBytes, SessionKey};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fixed-size capture buffer (no allocation inside `dealloc`, which would recurse).
struct Capture(UnsafeCell<[u8; 256]>);

// SAFETY: the capture buffer is only written by `dealloc` for the single registered
// allocation and read after the drop of that allocation completes in the same test.
unsafe impl Sync for Capture {}

static CAPTURE: Capture = Capture(UnsafeCell::new([0u8; 256]));
static CAPTURED_LEN: AtomicUsize = AtomicUsize::new(0);
static TRACKED_PTR: AtomicUsize = AtomicUsize::new(0);
static TRACKED_LEN: AtomicUsize = AtomicUsize::new(0);

struct TrackingAllocator;

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwards to the system allocator with the same layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if TRACKED_PTR.load(Ordering::SeqCst) == ptr as usize
            && TRACKED_LEN.load(Ordering::SeqCst) == layout.size()
        {
            let len = layout.size().min(256);
            // SAFETY: `ptr` is still owned by the allocator at this point (we are
            // inside `dealloc`), and the destination is a static buffer of 256 bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, CAPTURE.0.get() as *mut u8, len);
            }
            CAPTURED_LEN.store(len, Ordering::SeqCst);
            TRACKED_PTR.store(0, Ordering::SeqCst);
        }
        // SAFETY: forwards the exact layout the caller passed to `dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

#[test]
fn secret_buffers_are_zeroed_before_free() {
    // 1. The payload buffer owned by `SecretBytes`.
    let payload = vec![0xAAu8; 64];
    let secret = SecretBytes::new(payload).expect("valid secret");
    assert_eq!(secret.len(), 64);
    TRACKED_LEN.store(secret.len(), Ordering::SeqCst);
    TRACKED_PTR.store(secret.expose_secret().as_ptr() as usize, Ordering::SeqCst);
    drop(secret);

    let captured_len = CAPTURED_LEN.load(Ordering::SeqCst);
    assert_eq!(
        captured_len, 64,
        "dealloc of the tracked buffer was not observed"
    );
    // SAFETY: `CAPTURE` is only read here, after the drop completed.
    let captured = unsafe { *CAPTURE.0.get() };
    assert!(
        captured[..64].iter().all(|byte| *byte == 0),
        "secret buffer was not zeroized before being freed: {captured:?}"
    );

    // 2. The base64 encoding of a session key (also secret material, also on the heap).
    let key = SessionKey::generate().expect("csprng");
    let encoded = key.to_base64();
    TRACKED_LEN.store(encoded.len(), Ordering::SeqCst);
    TRACKED_PTR.store(encoded.expose_secret().as_ptr() as usize, Ordering::SeqCst);
    drop(encoded);

    let captured_len = CAPTURED_LEN.load(Ordering::SeqCst);
    assert_eq!(
        captured_len, 43,
        "base64 encoding allocation was not tracked"
    );
    let captured = unsafe { *CAPTURE.0.get() };
    assert!(
        captured[..43].iter().all(|byte| *byte == 0),
        "session-key encoding was not zeroized before being freed"
    );
}
