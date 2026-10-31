//! PDH performance counters: per-process GPU memory from `GPU Process Memory`, and an open
//! [`Sampler`] for rate counters such as `GPU Engine`. The GPU counters' instances start with
//! `pid_<pid>_luid_<adapter>_phys_<n>`, one per adapter and physical GPU a process uses.

use std::marker::PhantomData;
use std::{iter, ptr, slice};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};

const DEDICATED: &str = r"\GPU Process Memory(*)\Dedicated Usage";
const SHARED: &str = r"\GPU Process Memory(*)\Shared Usage";

/// Dedicated and shared GPU memory of `pid` in bytes, each summed over its instances. Either is 0
/// when it cannot be read (no GPU counters on this machine), so a RAM figure that subtracts them
/// errs high, never low.
pub(crate) fn gpu_memory(pid: u32) -> (u64, u64) {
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

/// A query with one counter that stays open between reads, for rate counters: PDH computes a
/// rate from the query's last two collections, so a value needs two [`collect`](Self::collect)
/// calls some time apart.
pub(crate) struct Sampler {
    query: Query,
    /// Closed with the query.
    counter: PDH_HCOUNTER,
}

// SAFETY: PDH query and counter handles belong to the process, not to the thread that opened
// them, and every use goes through `&self` or `&mut self` of one owner at a time.
unsafe impl Send for Sampler {}

impl Sampler {
    /// Opens a query on the English counter `path`; `None` when the machine has no such counter.
    pub(crate) fn open(path: &str) -> Option<Self> {
        let query = Query::open()?;
        let counter = query.add(path)?.0;
        Some(Self { query, counter })
    }

    /// Takes a reading.
    pub(crate) fn collect(&self) -> bool {
        self.query.collect()
    }

    /// The counter, to read its values.
    pub(crate) fn counter(&self) -> Counter<'_> {
        Counter(self.counter, PhantomData)
    }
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
pub(crate) struct Counter<'q>(PDH_HCOUNTER, PhantomData<&'q Query>);

impl Counter<'_> {
    /// The sum of the collected values whose instance name starts with `prefix`.
    fn sum(&self, prefix: &[u16]) -> Option<u64> {
        let mut total = 0u64;
        let ok = self.each(PDH_FMT_LARGE, |name, value| {
            if name.starts_with(prefix) {
                // SAFETY: PDH_FMT_LARGE was asked for, so `largeValue` is the member written.
                let value = unsafe { value.Anonymous.largeValue };
                total = total.saturating_add(u64::try_from(value).unwrap_or(0));
            }
        });
        ok.then_some(total)
    }

    /// The sum of the collected values, as floating point, whose instance name `keep` accepts.
    pub(crate) fn sum_f64(&self, keep: impl Fn(&[u16]) -> bool) -> Option<f64> {
        let mut total = 0.0;
        let ok = self.each(PDH_FMT_DOUBLE, |name, value| {
            if keep(name) {
                // SAFETY: PDH_FMT_DOUBLE was asked for, so `doubleValue` is the member written.
                total += unsafe { value.Anonymous.doubleValue };
            }
        });
        ok.then_some(total)
    }

    /// Calls `f` with the name and value, in `format`, of each collected instance that holds
    /// valid data; false when the values cannot be read.
    fn each(&self, format: PDH_FMT, mut f: impl FnMut(&[u16], &PDH_FMT_COUNTERVALUE)) -> bool {
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: a zero size with a null buffer only asks for the size needed.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(self.0, format, &mut size, &mut count, ptr::null_mut())
        };
        if status != PDH_MORE_DATA {
            return false;
        }
        // u64 storage keeps the items aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buf` holds `size` aligned bytes. PDH writes `count` items into it, followed
        // by the NUL-terminated names they point to.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                self.0,
                format,
                &mut size,
                &mut count,
                buf.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return false;
        }
        // SAFETY: on success the buffer starts with `count` initialised items.
        let items = unsafe {
            slice::from_raw_parts(
                buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                count as usize,
            )
        };
        for item in items {
            let status = item.FmtValue.CStatus;
            if item.szName.is_null()
                || (status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA)
            {
                continue;
            }
            // SAFETY: `szName` points to a NUL-terminated name inside `buf`, which is alive.
            f(unsafe { wide_str(item.szName) }, &item.FmtValue);
        }
        true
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
