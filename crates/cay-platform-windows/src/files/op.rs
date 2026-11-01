//! The recycle itself: one `IFileOperation`, with a progress sink that stops it.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use cay_platform::Result;
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_NO_UI, FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SICHINT_CANONICAL,
};
use windows_core::{ComObject, Error, HRESULT, HSTRING, PCWSTR, Ref, implement};

use super::bin;
use crate::error::from_hresult;

/// A path to recycle, plain and absolute, with its size.
pub(super) struct Item {
    pub(super) path: PathBuf,
    pub(super) size: u64,
}

/// Recycles `items` in order and returns the index and recycle time of each one that reached
/// the Bin: when the shell started moving it, which is the time the Bin keeps (moving a large
/// folder takes over a second, so the time it ends would be too late to match). Once `stop` is set the sink refuses the next item or progress step, and what moved so
/// far is returned; any other failure puts back what moved and returns the error.
pub(super) fn recycle(items: &[Item], stop: Arc<AtomicBool>) -> Result<Vec<(usize, SystemTime)>> {
    // SAFETY: COM is initialised on this thread (`on_sta`); the result is an owned interface.
    let op: IFileOperation =
        unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER) }
            .map_err(from_hresult)?;
    let flags = FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING | FOF_NO_UI | FOFX_EARLYFAILURE;
    // SAFETY: the operation is alive and not yet performed.
    unsafe { op.SetOperationFlags(flags) }.map_err(from_hresult)?;
    let mut sources = Vec::with_capacity(items.len());
    for item in items {
        let path = HSTRING::from(item.path.as_os_str());
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        let source: IShellItem =
            unsafe { SHCreateItemFromParsingName(&path, None) }.map_err(from_hresult)?;
        // SAFETY: the operation and the item are alive.
        unsafe { op.DeleteItem(&source, None) }.map_err(from_hresult)?;
        sources.push(source);
    }
    // Setting the operation up can take a few hundred ms; a stop asked meanwhile ends it here.
    if stop.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    let sink = ComObject::new(Sink {
        stop: Arc::clone(&stop),
        sources,
        started: Cell::default(),
        moved: RefCell::default(),
    });
    // SAFETY: the operation and the sink are alive; the cookie is unadvised below.
    let cookie = unsafe { op.Advise(&sink.to_interface::<IFileOperationProgressSink>()) }
        .map_err(from_hresult)?;
    // SAFETY: the operation is set up; this blocks until it ends, calling the sink on this thread.
    let done = unsafe { op.PerformOperations() };
    // SAFETY: `cookie` came from Advise on this operation. A failure only leaves the sink
    // referenced until the operation drops at the end of this function.
    let _ = unsafe { op.Unadvise(cookie) };
    let moved = sink.moved.take();
    match done {
        Ok(()) => Ok(moved),
        Err(e) if stop.load(Ordering::Relaxed) && e.code() == ERROR_CANCELLED.to_hresult() => {
            Ok(moved)
        }
        Err(e) => {
            // An error leaves every path where it was; one that cannot be put back stays in
            // the Bin, so nothing is lost.
            let back: Vec<_> = moved
                .iter()
                .map(|&(i, at)| (items[i].path.clone(), at))
                .collect();
            if !back.is_empty() {
                let _ = bin::restore(&back);
            }
            Err(from_hresult(e))
        }
    }
}

/// Watches the operation: refuses to go on once `stop` is set and records what reached the Bin.
#[implement(IFileOperationProgressSink)]
struct Sink {
    stop: Arc<AtomicBool>,
    /// The items given to the operation, in order.
    sources: Vec<IShellItem>,
    /// When the shell started on the current item.
    started: Cell<Option<SystemTime>>,
    /// Index into `sources` and start time of each item the shell recycled.
    moved: RefCell<Vec<(usize, SystemTime)>>,
}

impl Sink {
    /// Fails once a stop is asked, which makes the shell end the operation.
    fn go_on(&self) -> windows_core::Result<()> {
        if self.stop.load(Ordering::Relaxed) {
            Err(Error::from_hresult(ERROR_CANCELLED.to_hresult()))
        } else {
            Ok(())
        }
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, _: HRESULT) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> windows_core::Result<()> {
        self.go_on()?;
        self.started.set(Some(SystemTime::now()));
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        result: HRESULT,
        recycled: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        let started = self.started.take().unwrap_or_else(SystemTime::now);
        // No new item means the shell deleted it outright; it is not in the Bin, so not here.
        if result.is_ok()
            && recycled.is_some()
            && let Some(item) = item.as_ref()
        {
            let index = self.sources.iter().position(|s| {
                // SAFETY: both items are alive for the call.
                (unsafe { s.Compare(item, SICHINT_CANONICAL.0 as u32) }) == Ok(0)
            });
            if let Some(index) = index {
                self.moved.borrow_mut().push((index, started));
            }
        }
        Ok(())
    }

    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }

    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _: u32, _: u32) -> windows_core::Result<()> {
        self.go_on()
    }

    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}
