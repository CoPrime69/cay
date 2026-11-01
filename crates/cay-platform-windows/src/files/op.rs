//! The recycle itself: one `IFileOperation`, with a progress sink that stops it.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use cay_platform::{PlatformError, RecycleError, RecycleReceipt, Result};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_NO_UI, FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SICHINT_CANONICAL, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_core::{ComObject, Error, HRESULT, HSTRING, PCWSTR, Ref, implement};

use super::bin;
use crate::error::{from_hresult, from_win32};

/// A path to recycle, plain and absolute, with its size.
pub(super) struct Item {
    pub(super) path: PathBuf,
    pub(super) size: u64,
}

/// Recycles `items` in order and returns a receipt of each one that reached the Bin, with its
/// recycle time: when the shell started moving it, which is the time the Bin keeps (moving a large
/// folder takes over a second, so the time it ends would be too late to match). Once `stop` is
/// set the sink refuses the next item or progress step, and what moved so far is returned. The
/// sink also refuses an item the shell is about to destroy rather than recycle, which ends the
/// operation with `Unsupported`. Any failure other than a stop, or an end without a stop before
/// every item reached the Bin, puts back what moved and returns the error ([`put_back`]).
pub(super) fn recycle(
    items: &[Item],
    stop: Arc<AtomicBool>,
) -> std::result::Result<RecycleReceipt, RecycleError> {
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
        return Ok(receipt(items, &[]));
    }
    let sink = ComObject::new(Sink {
        stop: Arc::clone(&stop),
        sources,
        started: Cell::default(),
        refused: Cell::default(),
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
    let stopped = stop.load(Ordering::Relaxed);
    if let Err(e) = verdict(done, stopped, sink.refused.get(), moved.len(), items.len()) {
        return Err(put_back(items, moved, e, bin::restore_counted));
    }
    Ok(receipt(items, &moved))
}

/// Puts back what moved after a failed recycle. `restore` says how many of the items it was given
/// it put back, in order, and how it ended. The error is `first` unless the put-back failed; then
/// it is the put-back's own, with everything still not put back as the report.
fn put_back(
    items: &[Item],
    moved: Vec<(usize, SystemTime)>,
    first: PlatformError,
    restore: impl FnOnce(&[(PathBuf, SystemTime)]) -> (usize, Result<()>),
) -> RecycleError {
    if moved.is_empty() {
        return first.into();
    }
    let back = receipt(items, &moved);
    match restore(&back.items) {
        (_, Ok(())) => first.into(),
        (done, Err(cause)) => RecycleError {
            cause,
            left_in_bin: receipt(items, &moved[done..]),
        },
    }
}

/// The receipt for the moved items.
fn receipt(items: &[Item], moved: &[(usize, SystemTime)]) -> RecycleReceipt {
    RecycleReceipt {
        items: moved
            .iter()
            .map(|&(i, at)| (items[i].path.clone(), at))
            .collect(),
        size: moved.iter().map(|&(i, _)| items[i].size).sum(),
    }
}

/// Whether an operation that moved `moved` of its `total` items succeeded: `Ok` keeps what moved,
/// an error puts it back. `refused` is set when the sink refused an item the shell would destroy.
fn verdict(
    done: windows_core::Result<()>,
    stopped: bool,
    refused: bool,
    moved: usize,
    total: usize,
) -> Result<()> {
    if refused {
        return Err(PlatformError::Unsupported);
    }
    match done {
        Ok(()) if stopped || moved == total => Ok(()),
        Err(e) if stopped && e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        // Without a stop, an item the shell skipped or destroyed is not a recycle.
        Ok(()) => Err(from_win32(ERROR_CANCELLED.0)),
        Err(e) => Err(from_hresult(e)),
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
    /// Whether the sink refused an item the shell was about to destroy.
    refused: Cell<bool>,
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

    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> windows_core::Result<()> {
        self.go_on()?;
        // Without this flag the shell is about to destroy the item, and for some paths it does
        // so with no nuke warning (a long path on a second volume of the baseline laptop).
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.set(true);
            return Err(Error::from_hresult(ERROR_CANCELLED.to_hresult()));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    fn three() -> (Vec<Item>, Vec<(usize, SystemTime)>) {
        let item = |name: &str, size| Item {
            path: PathBuf::from(name),
            size,
        };
        let items = vec![item("a", 1), item("b", 2), item("c", 4)];
        let at = |s| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s);
        (items, vec![(0, at(10)), (2, at(11))])
    }

    #[test]
    fn a_put_back_that_works_leaves_nothing_and_keeps_the_first_error() {
        let (items, moved) = three();
        let e = put_back(&items, moved, PlatformError::Busy, |back| {
            assert_eq!(back.len(), 2);
            (back.len(), Ok(()))
        });
        assert_eq!(e, PlatformError::Busy.into());
    }

    #[test]
    fn a_put_back_that_fails_names_every_item_left_in_the_bin() {
        let (items, moved) = three();
        let e = put_back(&items, moved.clone(), PlatformError::Busy, |_| {
            (0, Err(PlatformError::NotFound))
        });
        assert_eq!(e.cause, PlatformError::NotFound);
        assert_eq!(e.left_in_bin, receipt(&items, &moved));
        assert_eq!(e.left_in_bin.size, 5);
        assert_eq!(e.left_in_bin.items[1], (PathBuf::from("c"), moved[1].1));
    }

    #[test]
    fn a_put_back_that_stops_partway_names_only_what_stayed() {
        let (items, moved) = three();
        let e = put_back(&items, moved.clone(), PlatformError::Busy, |_| {
            (1, Err(PlatformError::Denied))
        });
        assert_eq!(e.cause, PlatformError::Denied);
        assert_eq!(e.left_in_bin, receipt(&items, &moved[1..]));
        assert_eq!(e.left_in_bin.size, 4);
    }

    #[test]
    fn nothing_moved_asks_for_no_put_back() {
        let (items, _) = three();
        let e = put_back(&items, Vec::new(), PlatformError::Busy, |_| {
            panic!("nothing to put back")
        });
        assert_eq!(e, PlatformError::Busy.into());
    }

    #[test]
    fn a_stop_keeps_what_moved_and_any_other_short_end_fails() {
        let cancelled = || Err(Error::from_hresult(ERROR_CANCELLED.to_hresult()));
        let not_kept = Err(from_win32(ERROR_CANCELLED.0));
        assert_eq!(verdict(Ok(()), false, false, 2, 2), Ok(()));
        assert_eq!(verdict(Ok(()), true, false, 1, 2), Ok(()));
        assert_eq!(verdict(cancelled(), true, false, 1, 2), Ok(()));
        // The shell finished without a stop, but one item never reached the Bin.
        assert_eq!(verdict(Ok(()), false, false, 1, 2), not_kept);
        assert_eq!(verdict(cancelled(), false, false, 0, 2), not_kept);
        assert_eq!(
            verdict(Err(Error::from_hresult(E_FAIL)), true, false, 1, 2),
            Err(PlatformError::Os(0x8000_4005))
        );
    }

    #[test]
    fn the_sink_refuses_an_item_the_shell_would_destroy_or_a_stop() {
        let stop = Arc::new(AtomicBool::new(false));
        let sink = ComObject::new(Sink {
            stop: Arc::clone(&stop),
            sources: Vec::new(),
            started: Cell::default(),
            refused: Cell::default(),
            moved: RefCell::default(),
        });
        let sink_if: IFileOperationProgressSink = sink.to_interface();
        // The flags the shell gave a recycled file and a destroyed one on the baseline laptop.
        let (recycle, destroy) = (0x282, 0x202);
        // SAFETY: the sink is alive, and it reads nothing from the item.
        assert!(unsafe { sink_if.PreDeleteItem(recycle, None::<&IShellItem>) }.is_ok());
        assert!(!sink.refused.get());
        // SAFETY: as above.
        assert!(unsafe { sink_if.PreDeleteItem(destroy, None::<&IShellItem>) }.is_err());
        assert!(sink.refused.get());
        stop.store(true, Ordering::Relaxed);
        // SAFETY: as above.
        assert!(unsafe { sink_if.PreDeleteItem(recycle, None::<&IShellItem>) }.is_err());
        // SAFETY: as above.
        assert!(unsafe { sink_if.UpdateProgress(1, 2) }.is_err());
    }

    #[test]
    fn an_item_the_shell_would_destroy_fails_the_call() {
        let cancelled = || Err(Error::from_hresult(ERROR_CANCELLED.to_hresult()));
        let refused = Err(PlatformError::Unsupported);
        assert_eq!(verdict(cancelled(), false, true, 0, 1), refused);
        // Even when a stop came at the same time, what moved goes back.
        assert_eq!(verdict(cancelled(), true, true, 1, 2), refused);
    }
}
