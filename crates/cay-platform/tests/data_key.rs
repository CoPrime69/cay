//! A data key leaves no readable bytes behind: every 32-byte block freed while a key is unwrapped
//! and dropped must hold zeroes by then. The only test here, since the allocator is global.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use cay_platform::fakes::FakeCrypto;
use cay_platform::{DataKey, wipe};

static WATCHING: AtomicBool = AtomicBool::new(false);
static CLEAN: AtomicUsize = AtomicUsize::new(0);
static DIRTY: AtomicUsize = AtomicUsize::new(0);

struct Watch;

// SAFETY: every call goes straight to `System`; `dealloc` first reads the block it was handed.
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if l.size() == 32 && WATCHING.load(Ordering::SeqCst) {
            let block = unsafe { std::slice::from_raw_parts(p, 32) };
            let n = if block.iter().all(|b| *b == 0) {
                &CLEAN
            } else {
                &DIRTY
            };
            n.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOC: Watch = Watch;

#[test]
fn freed_key_bytes_are_zero() {
    let c = FakeCrypto::default();
    let key = DataKey::generate(&c);
    let wrapped = key.wrap(&c).unwrap();

    WATCHING.store(true, Ordering::SeqCst);
    let back = DataKey::from_wrapped(&c, &wrapped).unwrap();
    drop(back);
    drop(key);
    WATCHING.store(false, Ordering::SeqCst);

    // The two keys, and the unwrapped copy `from_wrapped` held.
    assert_eq!(CLEAN.load(Ordering::SeqCst), 3);
    assert_eq!(DIRTY.load(Ordering::SeqCst), 0);

    let mut buf = [7u8; 4];
    wipe(&mut buf);
    assert_eq!(buf, [0; 4]);
}
