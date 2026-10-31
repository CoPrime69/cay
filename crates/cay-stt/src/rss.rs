//! The worker's own private commit, for `hello` and `heartbeat`. Std exposes no way to read it,
//! so this is the one FFI declaration in `cay-stt` (no `windows` crate; docs/architecture.md,
//! "Crates").

/// Private commit in KiB, or `None` where it cannot be read (and off Windows).
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn private_commit_kb() -> Option<u64> {
    use std::ffi::c_void;

    /// `PROCESS_MEMORY_COUNTERS_EX` from psapi.h.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        // psapi's GetProcessMemoryInfo, exported by kernel32 under this name since Windows 7.
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, cb: u32) -> i32;
    }

    let size = u32::try_from(size_of::<Counters>()).ok()?;
    let mut c = Counters {
        cb: size,
        ..Counters::default()
    };
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing and is always
    // valid for this process; `c` is a live, writable PROCESS_MEMORY_COUNTERS_EX whose size is
    // passed in `cb`, so the call writes only inside it.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) };
    (ok != 0).then_some(c.private_usage as u64 / 1024)
}

/// Private commit in KiB, or `None` where it cannot be read (and off Windows).
#[cfg(not(windows))]
pub fn private_commit_kb() -> Option<u64> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn reads_a_plausible_private_commit() {
        let kb = super::private_commit_kb().expect("readable");
        assert!(kb > 0 && kb < 4 * 1024 * 1024, "{kb} KiB");
    }
}
