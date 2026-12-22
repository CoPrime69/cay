//! `Shell`: known folders, opening things, and the apps installed for this user, read from the same
//! list the Start menu's All apps shows, so desktop and Store apps come through one path.

use std::path::PathBuf;

use cay_platform::{
    Browser, Icon, IconOf, InstalledApp, Integrity, KnownFolder, NotifState, PlatformError, Result,
    Shell, browser_args,
};
use windows::Win32::Foundation::{E_FAIL, PROPERTYKEY};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, IEnumShellItems, IShellItem, IShellItem2,
    KF_FLAG_DEFAULT, QUNS_ACCEPTS_NOTIFICATIONS, QUNS_BUSY, QUNS_NOT_PRESENT,
    QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME, QUNS_RUNNING_D3D_FULL_SCREEN, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetKnownFolderPath,
    SHQueryUserNotificationState, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR, w};

use crate::error::from_hresult;

/// The shell's list of apps.
pub(crate) const APPS_FOLDER: &str = "shell:AppsFolder";

/// `System.Link.TargetParsingPath`: where a desktop app's entry points.
const LINK_TARGET: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB9B4B3FC_2B51_4A42_B5D8_324146AFCF25),
    pid: 2,
};

/// [`Shell`] on the Windows shell. Each call runs in a single-threaded apartment on the calling
/// thread, as shell COM requires, and every object lives only inside it.
pub struct WinShell;

/// The calling thread in an apartment for one call.
pub(crate) struct Sta {
    owned: bool,
}

impl Sta {
    pub(crate) fn enter() -> Sta {
        // SAFETY: no pointers. A thread already in another apartment keeps it, and is not left.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Sta { owned: hr.is_ok() }
    }
}

impl Drop for Sta {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances this value's successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Takes a string the shell allocated.
fn take(p: PWSTR) -> Option<String> {
    // SAFETY: the shell returned a NUL-terminated string that this call now owns and frees.
    unsafe {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

pub(crate) fn run(target: &str, args: Option<&str>, directory: Option<&str>) -> Result<()> {
    let _sta = Sta::enter();
    let file = HSTRING::from(target);
    let args = args.map(HSTRING::from);
    let dir = directory.map(HSTRING::from);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: args.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` and the strings it points at live for the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(from_hresult)
}

fn app_of(item: &IShellItem) -> Option<InstalledApp> {
    // SAFETY: the item is alive, and each returned string is taken once.
    unsafe {
        let name = take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?)?;
        let id = take(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING).ok()?)?;
        let exe = windows::core::Interface::cast::<IShellItem2>(item)
            .ok()
            .and_then(|i| i.GetString(&LINK_TARGET).ok())
            .and_then(take)
            .filter(|t| t.to_lowercase().ends_with(".exe"))
            .map(PathBuf::from);
        Some(InstalledApp { name, id, exe })
    }
}

impl Shell for WinShell {
    fn known_folder(&self, k: KnownFolder) -> Result<PathBuf> {
        let id = match k {
            KnownFolder::LocalAppData => FOLDERID_LocalAppData,
            KnownFolder::RoamingAppData => FOLDERID_RoamingAppData,
            KnownFolder::Desktop => FOLDERID_Desktop,
            KnownFolder::Documents => FOLDERID_Documents,
            KnownFolder::Downloads => FOLDERID_Downloads,
        };
        // SAFETY: the id is a static GUID; the result is taken once.
        let p =
            unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None) }.map_err(from_hresult)?;
        take(p).map(PathBuf::from).ok_or(PlatformError::NotFound)
    }

    fn open(&self, target: &str) -> Result<()> {
        run(target, None, None)
    }

    /// Not read by anything shipped yet.
    fn integrity_of_foreground(&self) -> Result<Integrity> {
        Err(PlatformError::Unsupported)
    }

    fn notification_state(&self) -> Result<NotifState> {
        // SAFETY: only reads.
        let q = unsafe { SHQueryUserNotificationState() }.map_err(from_hresult)?;
        Ok(match q {
            QUNS_ACCEPTS_NOTIFICATIONS => NotifState::AcceptsNotifications,
            QUNS_BUSY => NotifState::Busy,
            QUNS_RUNNING_D3D_FULL_SCREEN => NotifState::FullscreenD3d,
            QUNS_PRESENTATION_MODE => NotifState::Presentation,
            QUNS_QUIET_TIME => NotifState::QuietTime,
            QUNS_NOT_PRESENT => NotifState::NotPresent,
            _ => NotifState::Busy,
        })
    }

    fn time_of_day(&self) -> u32 {
        // SAFETY: only reads the clock.
        let t = unsafe { GetLocalTime() };
        (u32::from(t.wHour) * 60 + u32::from(t.wMinute)) * 60 + u32::from(t.wSecond)
    }

    fn installed_apps(&self) -> Result<Vec<InstalledApp>> {
        let _sta = Sta::enter();
        // SAFETY: each call takes live objects and returns new ones or an error.
        unsafe {
            let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(APPS_FOLDER), None)
                .map_err(from_hresult)?;
            let items: IEnumShellItems = folder
                .BindToHandler(None, &BHID_EnumItems)
                .map_err(from_hresult)?;
            let mut out = Vec::new();
            loop {
                let mut slot = [None];
                if items.Next(&mut slot, None).is_err() {
                    return Err(from_hresult(E_FAIL));
                }
                let Some(item) = slot[0].take() else {
                    return Ok(out);
                };
                out.extend(app_of(&item));
            }
        }
    }

    fn launch_app(&self, app: &InstalledApp) -> Result<()> {
        run(&format!("{APPS_FOLDER}\\{}", app.id), None, None)
    }

    /// Windows finds the program by its App Paths entry. A browser already running takes the request and
    /// this process ends, and one that was not starts outside Cay's job, so it outlives Cay.
    fn open_in_browser(&self, browser: Browser, profile: &str, url: Option<&str>) -> Result<()> {
        let args = browser_args(profile, url).ok_or(PlatformError::Denied)?;
        run(&format!("{}.exe", browser.program()), Some(&args), None)
    }

    fn icon(&self, of: &IconOf, size: u32) -> Result<Icon> {
        crate::app_icon::read(of, size)
    }
}
/// The local date and time, as `2026-12-17 14:31:02.123`.
pub fn local_time() -> String {
    // SAFETY: only reads the clock.
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
