//! `Gpu` on DXGI, DXCore and PDH (docs/architecture.md, "Windows backend").

mod devices;

use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{Adapter, Gpu, GpuDevice, PlatformError, Result, VramInfo};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::DXCore::{
    DXCoreCreateAdapterFactory, IDXCoreAdapter, IDXCoreAdapterFactory, IsIntegrated,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1,
    IDXGIFactory4,
};

use crate::error::from_hresult;
use crate::pdh::Sampler;

/// Every GPU engine of every process; instances end in `_engtype_<type>`.
const ENGINE: &str = r"\GPU Engine(*)\Utilization Percentage";
/// The shortest span a 3D use is measured over (est.).
const WINDOW: Duration = Duration::from_millis(200);
/// A reading older than this starts a new [`WINDOW`] instead of being measured from.
const STALE: Duration = Duration::from_secs(2);

/// [`Gpu`] on DXGI, DXCore and PDH.
///
/// - `adapters` lists DXGI's adapters, the software one (WARP) included, so the list is never
///   empty. An adapter is `discrete` when it is hardware and DXCore says it is not integrated;
///   when DXCore cannot say, it is not discrete, so Cay never pins to a GPU it cannot classify.
/// - `budget` is the adapter's local segment (`IDXGIAdapter3::QueryVideoMemoryInfo`, node 0):
///   the OS's budget for Cay under the current global pressure, and Cay's own current usage.
///   An adapter no longer present is `NotFound`.
/// - `process_3d_use` sums the process's `GPU Engine` 3D instances over its adapters, clamped to
///   1.0. Utilization is a rate, so a value needs two counter reads: the query stays open and
///   each call measures from the previous call when that was at most 2 s ago, otherwise the call
///   reads twice, 200 ms (est.) apart, and blocks that long. A 1 Hz sampler therefore gets each
///   second's use. `Unsupported` when the machine has no `GPU Engine` counters; a pid with no
///   GPU work, or no process, is 0.0.
/// - `match_device` is pure parsing (`devices`).
///
/// DXGI and DXCore are not apartment COM: their factories come from plain functions and need no
/// `CoInitializeEx`, so any thread may call. Every COM object lives only inside one call and is
/// released when its wrapper drops.
#[derive(Default)]
pub struct WinGpu {
    engine: Mutex<Option<Engine>>,
}

/// The open `GPU Engine` query and when it last read.
struct Engine {
    sampler: Sampler,
    read_at: Instant,
}

impl Gpu for WinGpu {
    fn adapters(&self) -> Result<Vec<Adapter>> {
        // SAFETY: no preconditions; the result is an owned interface.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(from_hresult)?;
        // SAFETY: as for CreateDXGIFactory1.
        let dxcore: Option<IDXCoreAdapterFactory> = unsafe { DXCoreCreateAdapterFactory() }.ok();
        let mut adapters = Vec::new();
        for i in 0u32.. {
            // SAFETY: the factory is alive; an index past the last adapter is DXGI_ERROR_NOT_FOUND.
            let adapter = match unsafe { factory.EnumAdapters1(i) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(from_hresult(e)),
            };
            // SAFETY: the adapter is alive.
            let desc = unsafe { adapter.GetDesc1() }.map_err(from_hresult)?;
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            let name = &desc.Description;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let integrated = dxcore
                .as_ref()
                .and_then(|f| integrated(f, desc.AdapterLuid));
            adapters.push(Adapter {
                luid: from_luid(desc.AdapterLuid),
                name: String::from_utf16_lossy(&name[..len]),
                vram: desc.DedicatedVideoMemory as u64,
                discrete: is_discrete(software, integrated),
            });
        }
        Ok(adapters)
    }

    fn budget(&self, a: &Adapter) -> Result<VramInfo> {
        // SAFETY: no preconditions; the result is an owned interface.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1() }.map_err(from_hresult)?;
        // SAFETY: the factory is alive; an unknown LUID is an error, not undefined behaviour.
        let adapter: IDXGIAdapter3 =
            unsafe { factory.EnumAdapterByLuid(to_luid(a.luid)) }.map_err(from_hresult)?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: the adapter is alive, node 0 always exists and `info` is writable.
        unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
            .map_err(from_hresult)?;
        Ok(VramInfo {
            budget: info.Budget,
            usage: info.CurrentUsage,
        })
    }

    fn process_3d_use(&self, pid: u32) -> Result<f32> {
        let mut engine = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        // A failed read leaves `engine` empty, so the next call opens a new query.
        let sampler = match engine.take() {
            Some(e) if e.read_at.elapsed() <= STALE => e.sampler,
            old => {
                let sampler = match old {
                    Some(e) => e.sampler,
                    None => Sampler::open(ENGINE).ok_or(PlatformError::Unsupported)?,
                };
                if !sampler.collect() {
                    return Err(PlatformError::Unsupported);
                }
                thread::sleep(WINDOW);
                sampler
            }
        };
        if !sampler.collect() {
            return Err(PlatformError::Unsupported);
        }
        let read_at = Instant::now();
        let percent = sampler
            .counter()
            .sum_f64(is_3d_engine_of(pid))
            .ok_or(PlatformError::Unsupported)?;
        *engine = Some(Engine { sampler, read_at });
        Ok((percent / 100.0).clamp(0.0, 1.0) as f32)
    }

    fn match_device(&self, a: &Adapter, list: &str) -> Option<GpuDevice> {
        devices::find(a, list)
    }
}

/// Discrete: hardware that DXCore calls not integrated. One DXCore cannot classify is not.
fn is_discrete(software: bool, integrated: Option<bool>) -> bool {
    !software && integrated == Some(false)
}

/// Accepts the `GPU Engine` instances of `pid`'s 3D engines, named
/// `pid_<pid>_luid_<adapter>_phys_<n>_eng_<n>_engtype_3D`.
fn is_3d_engine_of(pid: u32) -> impl Fn(&[u16]) -> bool {
    let prefix: Vec<u16> = format!("pid_{pid}_").encode_utf16().collect();
    let suffix: Vec<u16> = "_engtype_3D".encode_utf16().collect();
    move |name| name.starts_with(&prefix) && name.ends_with(&suffix)
}

/// Whether DXCore calls the adapter integrated; `None` when it cannot say.
fn integrated(factory: &IDXCoreAdapterFactory, luid: LUID) -> Option<bool> {
    // SAFETY: the factory is alive and `luid` outlives the call.
    let adapter: IDXCoreAdapter = unsafe { factory.GetAdapterByLuid(&luid) }.ok()?;
    // SAFETY: the adapter is alive.
    if !unsafe { adapter.IsPropertySupported(IsIntegrated) } {
        return None;
    }
    let mut value = 0u8;
    // SAFETY: IsIntegrated is a one-byte bool and `value` is one writable byte.
    unsafe { adapter.GetProperty(IsIntegrated, size_of::<u8>(), (&raw mut value).cast()) }.ok()?;
    Some(value != 0)
}

fn from_luid(l: LUID) -> u64 {
    (u64::from(l.HighPart as u32) << 32) | u64::from(l.LowPart)
}

fn to_luid(v: u64) -> LUID {
    LUID {
        LowPart: v as u32,
        HighPart: (v >> 32) as u32 as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_luid_survives_the_round_trip() {
        for v in [0, 0x0001_0E6B, 0xFFFF_FFFF_0000_0001, u64::MAX] {
            assert_eq!(from_luid(to_luid(v)), v);
        }
    }

    #[test]
    fn only_hardware_that_dxcore_calls_not_integrated_is_discrete() {
        assert!(is_discrete(false, Some(false)));
        for (software, integrated) in [
            (false, Some(true)),
            (false, None),
            (true, Some(false)),
            (true, Some(true)),
            (true, None),
        ] {
            assert!(
                !is_discrete(software, integrated),
                "{software} {integrated:?}"
            );
        }
    }

    #[test]
    fn only_the_pids_own_3d_engines_count() {
        // Instance names as this laptop's `GPU Engine` counter lists them.
        let keep = is_3d_engine_of(23928);
        for (instance, counted) in [
            (
                "pid_23928_luid_0x00000000_0x00010265_phys_0_eng_0_engtype_3D",
                true,
            ),
            (
                "pid_23928_luid_0x00000000_0x00010E6B_phys_0_eng_0_engtype_3D",
                true,
            ),
            (
                "pid_23928_luid_0x00000000_0x00010265_phys_0_eng_7_engtype_Copy",
                false,
            ),
            (
                "pid_23928_luid_0x00000000_0x00010265_phys_0_eng_1_engtype_High Priority Compute",
                false,
            ),
            (
                "pid_2392_luid_0x00000000_0x00010265_phys_0_eng_0_engtype_3D",
                false,
            ),
            (
                "pid_239281_luid_0x00000000_0x00010265_phys_0_eng_0_engtype_3D",
                false,
            ),
        ] {
            let name: Vec<u16> = instance.encode_utf16().collect();
            assert_eq!(keep(&name), counted, "{instance}");
        }
    }
}
