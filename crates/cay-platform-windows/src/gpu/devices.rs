//! Picks the `llama-server --list-devices` line for a DXGI adapter. Every backend prints its
//! devices the same way, one per line: `  <id>: <name> (<total> MiB, <free> MiB free)`, such as
//! `CUDA0` or `Vulkan0` for the id.

use cay_platform::{Adapter, GpuDevice};

/// A listed total may differ from the adapter's dedicated VRAM by up to 1/`SLACK` of it and
/// still match. CUDA counts the whole card while DXGI and Vulkan leave out what the driver
/// reserves: 149 MiB, 2.5%, on the 6 GB RTX 3060 Laptop GPU. Cards that share a name differ in
/// size by far more than 10%.
const SLACK: u64 = 10;

/// The id of the one line whose name and size match `a`; `None` when no line or more than one
/// does (two identical cards cannot be told apart by name and size).
pub(super) fn find(a: &Adapter, list: &str) -> Option<GpuDevice> {
    let mut hits = list.lines().filter_map(parse).filter(|d| {
        same_name(d.name, &a.name)
            && d.mib.saturating_mul(1 << 20).abs_diff(a.vram) <= a.vram / SLACK
    });
    let hit = hits.next()?;
    hits.next().is_none().then(|| GpuDevice(hit.id.to_owned()))
}

/// One device line.
struct Line<'a> {
    id: &'a str,
    name: &'a str,
    /// Total memory in MiB.
    mib: u64,
}

/// A device line, or `None` for any other line (the header, log lines).
fn parse(line: &str) -> Option<Line<'_>> {
    let (id, rest) = line.trim().split_once(": ")?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let (name, memory) = rest.rsplit_once(" (")?;
    let (total, _) = memory.split_once(" MiB, ")?;
    Some(Line {
        id,
        name,
        mib: total.parse().ok()?,
    })
}

/// Equal names, ignoring case and runs of spaces.
fn same_name(a: &str, b: &str) -> bool {
    a.split_whitespace()
        .map(str::to_lowercase)
        .eq(b.split_whitespace().map(str::to_lowercase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_line_parses_and_others_do_not() {
        let d = parse("  Vulkan1: AMD Radeon(TM) Graphics (8886 MiB, 8441 MiB free)").unwrap();
        assert_eq!(
            (d.id, d.name, d.mib),
            ("Vulkan1", "AMD Radeon(TM) Graphics", 8886)
        );
        // The memory is the last parenthesis; a name may hold one of its own.
        let d = parse("  Vulkan0: Some GPU (rev 2) (4096 MiB, 4000 MiB free)").unwrap();
        assert_eq!((d.name, d.mib), ("Some GPU (rev 2)", 4096));
        for other in [
            "Available devices:",
            "  Device 0: NVIDIA GeForce RTX 3060 Laptop GPU, compute capability 8.6, VMM: yes",
            "  CUDA0: NVIDIA GeForce RTX 3060 Laptop GPU",
            "  CUDA0: NVIDIA GeForce RTX 3060 Laptop GPU (lots MiB, 1 MiB free)",
            ": NVIDIA (1 MiB, 1 MiB free)",
            "",
        ] {
            assert!(parse(other).is_none(), "{other}");
        }
    }
}
