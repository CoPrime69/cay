//! `WinGpu`: `match_device` against real `llama-server --list-devices` output (llama.cpp b11714,
//! CUDA and Vulkan builds, on a laptop with an RTX 3060 Laptop GPU and an AMD integrated GPU),
//! and the DXGI, DXCore and PDH queries on the real OS.

#![cfg(windows)]

use std::process;
use std::time::Instant;

use cay_platform::{Adapter, Gpu, GpuDevice, PlatformError};
use cay_platform_windows::WinGpu;

const CUDA_LIST: &str = include_str!("fixtures/list-devices-cuda.txt");
const VULKAN_LIST: &str = include_str!("fixtures/list-devices-vulkan.txt");
const MIB: u64 = 1 << 20;
/// DXGI's name for WARP, the software adapter every Windows machine has.
const WARP: &str = "Microsoft Basic Render Driver";

/// The RTX 3060 Laptop GPU as DXGI reports it on the laptop the fixtures come from.
fn rtx() -> Adapter {
    Adapter {
        luid: 0x0001_0E6B,
        name: "NVIDIA GeForce RTX 3060 Laptop GPU".into(),
        vram: 6_285_164_544,
        discrete: true,
    }
}

/// The integrated GPU of the same laptop, as DXGI reports it.
fn igpu() -> Adapter {
    Adapter {
        luid: 0x0001_0265,
        name: "AMD Radeon(TM) Graphics".into(),
        vram: 2_130_460_672,
        discrete: false,
    }
}

fn adapter(name: &str, vram_mib: u64) -> Adapter {
    Adapter {
        luid: 1,
        name: name.into(),
        vram: vram_mib * MIB,
        discrete: true,
    }
}

fn device(id: &str) -> Option<GpuDevice> {
    Some(GpuDevice(id.into()))
}

#[test]
fn the_cuda_list_names_the_discrete_gpu() {
    assert_eq!(
        WinGpu::default().match_device(&rtx(), CUDA_LIST),
        device("CUDA0")
    );
}

#[test]
fn the_vulkan_list_names_the_discrete_gpu() {
    assert_eq!(
        WinGpu::default().match_device(&rtx(), VULKAN_LIST),
        device("Vulkan0")
    );
}

#[test]
fn an_integrated_gpu_does_not_match_its_vulkan_line() {
    // Vulkan counts the shared system memory an integrated GPU may use; DXGI's dedicated figure
    // leaves it out, so the sizes disagree. Only discrete adapters are pinned.
    assert_eq!(WinGpu::default().match_device(&igpu(), VULKAN_LIST), None);
}

#[test]
fn a_list_with_only_an_integrated_gpu_has_no_match() {
    let list = "Available devices:\n  Vulkan0: AMD Radeon(TM) Graphics (8886 MiB, 8441 MiB free)\n";
    assert_eq!(WinGpu::default().match_device(&rtx(), list), None);
    assert_eq!(
        WinGpu::default().match_device(&rtx(), "Available devices:\n"),
        None
    );
    assert_eq!(WinGpu::default().match_device(&rtx(), ""), None);
}

#[test]
fn two_identical_gpus_match_neither() {
    let list = "Available devices:\n\
                \x20 CUDA0: NVIDIA GeForce RTX 3060 (12287 MiB, 11000 MiB free)\n\
                \x20 CUDA1: NVIDIA GeForce RTX 3060 (12287 MiB, 11800 MiB free)\n";
    let a = adapter("NVIDIA GeForce RTX 3060", 12_120);
    assert_eq!(WinGpu::default().match_device(&a, list), None);
}

#[test]
fn the_same_name_with_other_memory_does_not_match() {
    // Both RTX 3060 desktop cards share one name; only the size tells them apart.
    let list = "Available devices:\n\
                \x20 CUDA0: NVIDIA GeForce RTX 3060 (8191 MiB, 7000 MiB free)\n\
                \x20 CUDA1: NVIDIA GeForce RTX 3060 (12287 MiB, 11800 MiB free)\n";
    let gpu = WinGpu::default();
    assert_eq!(
        gpu.match_device(&adapter("NVIDIA GeForce RTX 3060", 12_120), list),
        device("CUDA1")
    );
    assert_eq!(
        gpu.match_device(&adapter("NVIDIA GeForce RTX 3060", 8_040), list),
        device("CUDA0")
    );
    assert_eq!(
        gpu.match_device(&adapter("NVIDIA GeForce RTX 3060", 4_000), list),
        None
    );
}

#[test]
fn a_name_mismatch_does_not_match() {
    // The desktop card's name is a prefix of the laptop card's; memory alone must not decide.
    let a = adapter("NVIDIA GeForce RTX 3060", 5_994);
    assert_eq!(WinGpu::default().match_device(&a, CUDA_LIST), None);
    let a = adapter("NVIDIA GeForce RTX 3060 Laptop GPU Max-Q", 5_994);
    assert_eq!(WinGpu::default().match_device(&a, CUDA_LIST), None);
}

#[test]
fn names_compare_without_case_or_spacing() {
    let a = adapter("nvidia geforce  RTX 3060 laptop gpu", 5_994);
    assert_eq!(
        WinGpu::default().match_device(&a, VULKAN_LIST),
        device("Vulkan0")
    );
}

#[test]
fn log_lines_and_crlf_endings_are_ignored() {
    let list = "ggml_cuda_init: found 1 CUDA devices:\r\n\
                \x20 Device 0: NVIDIA GeForce RTX 3060 Laptop GPU, compute capability 8.6, VMM: yes\r\n\
                load_backend: loaded CUDA backend from ggml-cuda.dll\r\n\
                Available devices:\r\n\
                \x20 CUDA0: NVIDIA GeForce RTX 3060 Laptop GPU (6143 MiB, 5118 MiB free)\r\n";
    assert_eq!(
        WinGpu::default().match_device(&rtx(), list),
        device("CUDA0")
    );
}

#[test]
fn adapters_lists_at_least_the_software_adapter() {
    let adapters = WinGpu::default().adapters().unwrap();
    assert!(adapters.iter().any(|a| a.name == WARP), "{adapters:?}");
    for a in &adapters {
        assert!(!a.name.is_empty(), "{a:?}");
        assert_eq!(
            adapters.iter().filter(|b| b.luid == a.luid).count(),
            1,
            "{a:?}"
        );
        if a.name == WARP {
            assert!(!a.discrete, "{a:?}");
        }
    }
}

#[test]
fn every_adapter_has_a_budget() {
    let gpu = WinGpu::default();
    for a in gpu.adapters().unwrap() {
        let v = gpu.budget(&a).unwrap();
        if a.discrete {
            assert!(v.budget > 0 && v.budget <= a.vram, "{a:?}: {v:?}");
        }
        if a.name == WARP {
            assert!(v.budget > 0, "{a:?}: {v:?}");
        }
    }
}

#[test]
fn an_unknown_adapter_has_no_budget() {
    let gone = Adapter {
        luid: u64::MAX,
        name: "gone".into(),
        vram: 0,
        discrete: true,
    };
    assert_eq!(
        WinGpu::default().budget(&gone),
        Err(PlatformError::NotFound)
    );
}

#[test]
fn this_process_has_a_3d_use_fraction() {
    // CI runners may have no GPU Engine counters, which is `Unsupported`.
    let gpu = WinGpu::default();
    for _ in 0..2 {
        match gpu.process_3d_use(process::id()) {
            Ok(v) => assert!((0.0..=1.0).contains(&v), "{v}"),
            Err(e) => assert_eq!(e, PlatformError::Unsupported),
        }
    }
}

/// Needs a machine with a discrete GPU, which CI runners lack, so it runs by hand:
/// `cargo test -p cay-platform-windows -- --ignored --nocapture`.
#[test]
#[ignore = "needs a discrete GPU"]
fn this_machine_has_a_discrete_gpu_with_a_budget() {
    let gpu = WinGpu::default();
    let t = Instant::now();
    let adapters = gpu.adapters().unwrap();
    println!("adapters: {:?}", t.elapsed());
    for a in &adapters {
        let t = Instant::now();
        let v = gpu.budget(a).unwrap();
        println!(
            "{a:?}: dedicated {} MiB, budget {} MiB, usage {} MiB in {:?}",
            a.vram / MIB,
            v.budget / MIB,
            v.usage / MIB,
            t.elapsed()
        );
    }
    let discrete = adapters
        .iter()
        .find(|a| a.discrete)
        .expect("a discrete adapter");
    let v = gpu.budget(discrete).unwrap();
    assert!(
        v.budget > discrete.vram / 2 && v.budget <= discrete.vram,
        "{v:?}"
    );
    for _ in 0..2 {
        let t = Instant::now();
        let use_3d = gpu.process_3d_use(process::id()).unwrap();
        println!("process_3d_use: {use_3d} in {:?}", t.elapsed());
        assert!((0.0..=1.0).contains(&use_3d), "{use_3d}");
    }
}
