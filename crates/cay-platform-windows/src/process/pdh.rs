//! Per-process GPU memory from the `GPU Process Memory` performance counters. Their instances are
//! named `pid_<pid>_luid_<adapter>_phys_<n>`, one per adapter and physical GPU a process uses.

use std::marker::PhantomData;
use std::{iter, ptr, slice};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};

const DEDICATED: &str = r"\GPU Process Memory(*)\Dedicated Usage";
const SHARED: &str = r"\GPU Process Memory(*)\Shared Usage";

/// Dedicated and shared GPU memory of `pid` in bytes, each summed over its instances. Either is 0
/// when it cannot be read (no GPU counters on this machine), so a RAM figure that subtracts them
/// errs high, never low.
pub(super) fn gpu_memory(pid: u32) -> (u64, u64) {
    let Some(query) = Query::open() else {
        return (0, 0);
    };
    let (Some(dedicated), Some(shared)) = (query.add(DEDICATED), query.add(SHARED)) else {
        return (0, 0);
    };
    if !query.collect() {
        return (0, 0);
    }
    let prefix: Vec<u16> = format!("pid_{pid}_").encode_utf16().collect();
    (
        dedicated.sum(&prefix).unwrap_or(0),
        shared.sum(&prefix).unwrap_or(0),
    )
}

/// A real-time PDH query, closed on drop with its counters.
struct Query(PDH_HQUERY);

impl Query {
    fn open() -> Option<Self> {
        let mut h = ptr::null_mut();
        // SAFETY: a null data source asks for live data; `h` receives the query handle.
        (unsafe { PdhOpenQueryW(ptr::null(), 0, &mut h) } == 0).then_some(Self(h))
    }

    fn add(&self, path: &str) -> Option<Counter<'_>> {
        let path: Vec<u16> = path.encode_utf16().chain(iter::once(0)).collect();
        let mut h = ptr::null_mut();
        // SAFETY: the query is open, `path` is NUL-terminated and `h` receives the counter.
        let status = unsafe { PdhAddEnglishCounterW(self.0, path.as_ptr(), 0, &mut h) };
        (status == 0).then_some(Counter(h, PhantomData))
    }

    fn collect(&self) -> bool {
        // SAFETY: the query is open.
        unsafe { PdhCollectQueryData(self.0) == 0 }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: the handle came from PdhOpenQueryW and is closed only here.
        unsafe { PdhCloseQuery(self.0) };
    }
}

/// A counter of a [`Query`], valid while the query is open.
struct Counter<'q>(PDH_HCOUNTER, PhantomData<&'q Query>);

impl Counter<'_> {
    /// The sum of the collected values whose instance name starts with `prefix`.
    fn sum(&self, prefix: &[u16]) -> Option<u64> {
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: a zero size with a null buffer only asks for the size needed.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.0,
                PDH_FMT_LARGE,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA {
            return None;
        }
        // u64 storage keeps the items aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buf` holds `size` aligned bytes. PDH writes `count` items into it, followed
        // by the NUL-terminated names they point to.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.0,
                PDH_FMT_LARGE,
                &mut size,
                &mut count,
                buf.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return None;
        }
        // SAFETY: on success the buffer starts with `count` initialised items.
        let items = unsafe {
            slice::from_raw_parts(
                buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                count as usize,
            )
        };
        let mut total = 0u64;
        for item in items {
            let status = item.FmtValue.CStatus;
            if item.szName.is_null()
                || (status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA)
            {
                continue;
            }
            // SAFETY: `szName` points to a NUL-terminated name inside `buf`, which is alive.
            let name = unsafe { wide_str(item.szName) };
            if name.starts_with(prefix) {
                // SAFETY: PDH_FMT_LARGE was asked for, so `largeValue` is the member written.
                let value = unsafe { item.FmtValue.Anonymous.largeValue };
                total = total.saturating_add(u64::try_from(value).unwrap_or(0));
            }
        }
        Some(total)
    }
}

/// The wide string at `p`, without its NUL.
///
/// # Safety
/// `p` points to a NUL-terminated UTF-16 string that outlives the returned slice.
unsafe fn wide_str<'a>(p: *const u16) -> &'a [u16] {
    let mut len = 0;
    // SAFETY: every unit up to and including the NUL is part of the string.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL are initialised and outlive `'a`.
    unsafe { slice::from_raw_parts(p, len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_matches_only_its_own_pid() {
        let prefix: Vec<u16> = "pid_12_".encode_utf16().collect();
        let name = |s: &str| -> Vec<u16> { s.encode_utf16().chain(iter::once(0)).collect() };
        for (instance, mine) in [
            ("pid_12_luid_0x00000000_0x0000D1C2_phys_0", true),
            ("pid_123_luid_0x00000000_0x0000D1C2_phys_0", false),
            ("pid_1_luid_0x00000000_0x0000D1C2_phys_0", false),
            ("pid_12", false),
        ] {
            let w = name(instance);
            // SAFETY: `w` is NUL-terminated and outlives the slice.
            let s = unsafe { wide_str(w.as_ptr()) };
            assert_eq!(s.starts_with(&prefix), mine, "{instance}");
        }
    }
}
