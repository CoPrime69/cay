//! Top-level windows and the app instance each belongs to. What a window means is decided on plain
//! values, so it is tested without a desktop; `read` fills them in from the OS.

use std::collections::HashMap;
use std::mem::{size_of, zeroed};

use cay_platform::{AppInstance, ProcInfo, Rect, WindowId, WindowInfo};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible,
};

use super::{id, rect};

/// The frame every Store app is drawn in. All of them share its process, the frame host.
const FRAME_CLASS: &str = "ApplicationFrameWindow";
/// The Store app's own window inside that frame, which belongs to the app's process.
const CORE_CLASS: &str = "Windows.UI.Core.CoreWindow";
const FRAME_HOST: &str = "ApplicationFrameHost.exe";

/// Window classes of consoles and terminal emulators, where text with Enter after it is a command.
const TERMINAL_CLASSES: &[&str] = &[
    "ConsoleWindowClass",
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "PseudoConsoleWindow",
    "VirtualConsoleClass",
    "mintty",
    "PuTTY",
    "org.wezfurlong.wezterm",
];

/// One top-level window as the OS reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RawWindow {
    hwnd: u64,
    pid: u32,
    visible: bool,
    /// Visible to `IsWindowVisible` yet not drawn: another virtual desktop's, or a suspended app's.
    cloaked: bool,
    iconic: bool,
    bounds: Rect,
    class: String,
    /// A Store frame's child windows, as class and process; empty for any other window.
    hosted: Vec<(String, u32)>,
    /// The process really is the frame host; read only for a window of its class.
    frame_host: bool,
}

/// Whether an image path names the frame host, in any folder and any case.
fn is_frame_host(image: &str) -> bool {
    image
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|f| f.eq_ignore_ascii_case(FRAME_HOST))
}

impl RawWindow {
    /// The process of the app a person sees: for a Store frame, the one inside it. Any program can
    /// register the frame's class name, so the process must be the frame host too. A frame whose app
    /// is suspended has no such child and stays the host's.
    fn owner(&self) -> u32 {
        if self.class != FRAME_CLASS || !self.frame_host {
            return self.pid;
        }
        self.hosted
            .iter()
            .find(|(class, pid)| class == CORE_CLASS && *pid != self.pid)
            .map_or(self.pid, |(_, pid)| *pid)
    }

    fn on_screen(&self) -> bool {
        self.visible && !self.cloaked && !self.iconic && self.bounds.w > 0 && self.bounds.h > 0
    }
}

/// The visible windows, in the order given. One whose process's start time cannot be read is left
/// out: without it, a reused pid would look like the same app.
pub(super) fn infos(
    raws: &[RawWindow],
    mut app: impl FnMut(u32) -> Option<(u64, String)>,
) -> Vec<WindowInfo> {
    raws.iter()
        .filter(|w| w.visible)
        .filter_map(|w| {
            let pid = w.owner();
            let (started, program) = app(pid)?;
            Some(WindowInfo {
                window: WindowId(w.hwnd),
                app: AppInstance { pid, started },
                program,
                rect: w.bounds,
                on_screen: w.on_screen(),
                terminal: TERMINAL_CLASSES.contains(&w.class.as_str()),
            })
        })
        .collect()
}

/// Every top-level window, topmost first.
pub(super) fn read() -> Vec<RawWindow> {
    unsafe extern "system" fn each(h: HWND, data: isize) -> i32 {
        // SAFETY: `data` is the vector below, alive and unshared for the whole enumeration.
        let found = unsafe { &mut *(data as *mut Vec<HWND>) };
        found.push(h);
        1
    }
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: the callback runs only during this call, and `found` outlives it.
    unsafe { EnumWindows(Some(each), &raw mut found as isize) };
    found.into_iter().map(read_one).collect()
}

fn read_one(h: HWND) -> RawWindow {
    let class = class_of(h);
    let pid = pid_of(h);
    let frame_host = class == FRAME_CLASS && image_of(pid).is_some_and(|i| is_frame_host(&i));
    let mut cloaked = 0u32;
    // SAFETY: all only read; `cloaked` is live and its size is given, and a dead handle fails them.
    let (visible, iconic) = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED as u32,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        (IsWindowVisible(h) != 0, IsIconic(h) != 0)
    };
    RawWindow {
        hwnd: id(h).0,
        pid,
        visible,
        cloaked: cloaked != 0,
        iconic,
        bounds: bounds(h).map(rect).unwrap_or_default(),
        hosted: if frame_host { hosted(h) } else { Vec::new() },
        class,
        frame_host,
    }
}

/// What a person sees of a window, in physical pixels. `GetWindowRect` adds invisible resize borders,
/// which make a maximised window reach past its monitor; it is the fallback for a window DWM has no
/// frame for.
pub(super) fn bounds(h: HWND) -> Option<RECT> {
    // SAFETY: `r` is a live RECT both calls write, with its size given; a dead handle fails them.
    unsafe {
        let mut r: RECT = zeroed();
        let seen = DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        ) == 0
            && r.right > r.left
            && r.bottom > r.top;
        (seen || GetWindowRect(h, &mut r) != 0).then_some(r)
    }
}

fn hosted(frame: HWND) -> Vec<(String, u32)> {
    unsafe extern "system" fn each(h: HWND, data: isize) -> i32 {
        // SAFETY: as in `read`.
        let found = unsafe { &mut *(data as *mut Vec<(String, u32)>) };
        found.push((class_of(h), pid_of(h)));
        1
    }
    let mut found: Vec<(String, u32)> = Vec::new();
    // SAFETY: the callback runs only during this call, and `found` outlives it.
    unsafe { EnumChildWindows(frame, Some(each), &raw mut found as isize) };
    found
}

fn class_of(h: HWND) -> String {
    // A class name is at most 256 characters.
    let mut buf = [0u16; 257];
    // SAFETY: `buf` is valid for the length given; a dead handle gives 0.
    let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: reads only; `pid` is live, and a dead handle leaves it 0.
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    pid
}

/// Runs `f` on a process opened for the least access that reads its image and its times.
fn with_process<T>(
    pid: u32,
    f: impl FnOnce(windows_sys::Win32::Foundation::HANDLE) -> Option<T>,
) -> Option<T> {
    // SAFETY: the handle is checked, used only by `f` and closed once.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            return None;
        }
        let out = f(p);
        CloseHandle(p);
        out
    }
}

fn image_of(pid: u32) -> Option<String> {
    with_process(pid, |p| {
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        // SAFETY: `buf` is valid for `n` characters, and `n` is live.
        let ok =
            unsafe { QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
    })
}

/// An image path's file name, lower case and without `.exe`.
fn program(image: &str) -> String {
    let file = image.rsplit(['\\', '/']).next().unwrap_or_default();
    let file = file.to_lowercase();
    file.strip_suffix(".exe").unwrap_or(&file).to_owned()
}

/// When a process started, in 100 ns ticks since 1601. With its pid, it names one run of one program.
fn started(pid: u32) -> Option<u64> {
    with_process(pid, |p| {
        // SAFETY: FILETIME is plain data; all four are live out-parameters.
        unsafe {
            let mut t: [FILETIME; 4] = zeroed();
            let [created, exited, kernel, user] = &mut t;
            (GetProcessTimes(p, created, exited, kernel, user) != 0).then(|| ticks(*created))
        }
    })
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The visible windows with the app instance each belongs to, topmost first.
pub(super) fn visible() -> Vec<WindowInfo> {
    let mut known: HashMap<u32, Option<(u64, String)>> = HashMap::new();
    infos(&read(), |pid| {
        known
            .entry(pid)
            .or_insert_with(|| Some((started(pid)?, program(&image_of(pid).unwrap_or_default()))))
            .clone()
    })
}

/// The process of the app a window belongs to.
pub(super) fn process(h: HWND) -> Option<ProcInfo> {
    let pid = read_one(h).owner();
    let exe = image_of(pid)?.into();
    Some(ProcInfo { pid, exe })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(hwnd: u64, pid: u32, (x, y, w, h): (i32, i32, i32, i32)) -> RawWindow {
        RawWindow {
            hwnd,
            pid,
            visible: true,
            bounds: Rect { x, y, w, h },
            ..Default::default()
        }
    }

    fn frame(hwnd: u64, app: u32) -> RawWindow {
        RawWindow {
            class: FRAME_CLASS.into(),
            frame_host: true,
            hosted: vec![
                ("ApplicationFrameTitleBarWindow".into(), 500),
                (CORE_CLASS.into(), app),
            ],
            ..raw(hwnd, 500, (0, 0, 300, 400))
        }
    }

    #[test]
    fn a_start_time_joins_both_halves() {
        let t = FILETIME {
            dwLowDateTime: 1,
            dwHighDateTime: 0x01DB_0000,
        };
        assert_eq!(ticks(t), 0x01DB_0000_0000_0001);
    }

    #[test]
    fn hidden_windows_and_unreadable_processes_are_left_out() {
        let mut hidden = raw(3, 10, (0, 0, 100, 100));
        hidden.visible = false;
        let raws = [
            raw(1, 10, (100, 50, 400, 300)),
            raw(2, 99, (0, 0, 10, 10)),
            hidden,
        ];
        let list = infos(&raws, |pid| {
            (pid != 99).then(|| (u64::from(pid) * 1000, program(r"C:\x\Notepad.EXE")))
        });
        assert_eq!(
            list,
            [WindowInfo {
                window: WindowId(1),
                app: AppInstance {
                    pid: 10,
                    started: 10_000
                },
                program: "notepad".into(),
                rect: Rect {
                    x: 100,
                    y: 50,
                    w: 400,
                    h: 300
                },
                on_screen: true,
                terminal: false,
            }]
        );
    }

    #[test]
    fn cloaked_minimised_and_empty_windows_are_not_on_screen() {
        let seen = raw(1, 10, (0, 0, 100, 100));
        assert!(seen.on_screen());
        let not = [
            RawWindow {
                cloaked: true,
                ..seen.clone()
            },
            RawWindow {
                iconic: true,
                ..seen.clone()
            },
            RawWindow {
                visible: false,
                ..seen
            },
            raw(1, 10, (5, 5, 0, 10)),
        ];
        for w in not {
            assert!(!w.on_screen(), "{w:?}");
        }
    }

    #[test]
    fn a_store_frame_belongs_to_the_app_inside_it() {
        let list = infos(&[frame(1, 42), frame(2, 43)], |p| {
            Some((p.into(), String::new()))
        });
        let pids: Vec<u32> = list.iter().map(|w| w.app.pid).collect();
        assert_eq!(pids, [42, 43], "two Store apps are two apps");
    }

    #[test]
    fn a_store_frame_is_the_hosts_when_suspended_or_faked() {
        let mut suspended = frame(1, 42);
        suspended.hosted.truncate(1);
        assert_eq!(suspended.owner(), 500);
        let faked = RawWindow {
            frame_host: false,
            ..frame(1, 42)
        };
        assert_eq!(faked.owner(), 500, "the class name alone proves nothing");
        let mut plain = raw(2, 7, (0, 0, 1, 1));
        plain.hosted = vec![(CORE_CLASS.into(), 42)];
        assert_eq!(plain.owner(), 7);
    }

    #[test]
    fn the_frame_host_is_known_by_its_file_name_only() {
        assert!(is_frame_host(
            r"C:\Windows\System32\ApplicationFrameHost.exe"
        ));
        assert!(is_frame_host(
            r"C:\WINDOWS\system32\applicationframehost.EXE"
        ));
        assert!(!is_frame_host(
            r"C:\Temp\ApplicationFrameHost.exe\other.exe"
        ));
        assert!(!is_frame_host(r"C:\x\NotApplicationFrameHost.exe"));
        assert!(!is_frame_host(""));
    }

    #[test]
    fn a_terminal_is_known_by_its_class() {
        for (class, terminal) in [
            ("ConsoleWindowClass", true),
            ("CASCADIA_HOSTING_WINDOW_CLASS", true),
            ("Notepad", false),
        ] {
            let w = RawWindow {
                class: class.into(),
                ..raw(1, 1, (0, 0, 1, 1))
            };
            assert_eq!(
                infos(&[w], |_| Some((1, String::new())))[0].terminal,
                terminal,
                "{class}"
            );
        }
    }

    #[test]
    fn this_process_has_a_start_time() {
        assert!(started(std::process::id()).is_some_and(|t| t > 0));
    }
}
