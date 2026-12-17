//! Cay's ordinary window, for Settings and the like: a title bar, the keyboard, a screen reader's tree
//! and a box to paste into. It lives on the UI thread beside the island. Its window procedure only
//! records, as the island's does; while it is closed only the bare window is left.

mod draw;
mod layout;

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use cay_platform::{
    Block, ControlId, Field, IslandInput, Key, Page, PageInput, Result, Secret, TrayIcon, WindowId,
};
use crossbeam_channel::Sender;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, GetMonitorInfoW, HBRUSH, HDC, HFONT,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PROOF_QUALITY, SetBkColor,
    SetTextColor, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_F1, VK_F24,
    VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, ES_AUTOHSCROLL, ES_PASSWORD,
    GetClassNameW, GetClientRect, GetCursorPos, GetParent, GetWindowTextLengthW, GetWindowTextW,
    HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IsIconic, LoadCursorW, MSG, RegisterClassW, SW_HIDE,
    SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetForegroundWindow,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_CTLCOLOREDIT, WM_DPICHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETFONT, WM_SETICON, WM_SETTINGCHANGE,
    WM_SIZE, WM_SYSKEYDOWN, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{HSTRING, w};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};

use self::draw::{Look, Now, Surface};
use self::layout::Laid;
use super::draw::Type;
use super::uia::{self, Node, Shared};
use super::{KEY_STEP, PAGE_STEP, Raw, WHEEL_STEP, WM_MOUSELEAVE, key_of, mods, record, tray};
use crate::error::from_hresult;

const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
/// The edit control's messages for the sign that stands for each hidden character, and for the longest
/// text it takes.
const EM_SETPASSWORDCHAR: u32 = 0x00CC;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SETSEL: u32 = 0x00B1;
const BULLET: usize = 0x25CF;
/// Far longer than a key.
const LIMIT: usize = 1024;

/// What this window's procedure recorded.
pub(super) enum PageRaw {
    Paint,
    Key { vk: u16 },
    Down { x: i32, y: i32 },
    Up { x: i32, y: i32 },
    Moved { x: i32, y: i32 },
    Left,
    Wheel(i32),
    Close,
    Rescaled(RECT),
    Resized,
    Look,
}

thread_local! {
    /// The island's window, whose loop acts on what is recorded here.
    static LOOP: Cell<isize> = const { Cell::new(0) };
    /// The box's text and background colours and the brush for the rest of it.
    static EDIT_LOOK: Cell<(u32, u32, isize)> = const { Cell::new((0, 0, 0)) };
    static UIA: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

fn note(raw: PageRaw) {
    record(HWND(LOOP.get() as *mut _), Raw::Page(raw));
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp.0 & 0xffff) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
    // SAFETY: passes the message's own arguments on.
    let default = || unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    let raw = match msg {
        WM_PAINT => {
            // SAFETY: marks this window as painted; the loop paints it right after.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
            PageRaw::Paint
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_KEYDOWN => PageRaw::Key { vk: wp.0 as u16 },
        // Alt with a key, which may be part of a new shortcut; Alt+F4 and the like still work.
        WM_SYSKEYDOWN => {
            note(PageRaw::Key { vk: wp.0 as u16 });
            return default();
        }
        WM_LBUTTONDOWN => PageRaw::Down { x, y },
        WM_LBUTTONUP => PageRaw::Up { x, y },
        WM_MOUSEMOVE => PageRaw::Moved { x, y },
        WM_MOUSELEAVE => PageRaw::Left,
        WM_MOUSEWHEEL => PageRaw::Wheel(((wp.0 >> 16) & 0xffff) as i16 as i32),
        WM_CLOSE => PageRaw::Close,
        WM_DPICHANGED => {
            // SAFETY: this message's `lp` points to a rectangle that lives for the call.
            PageRaw::Rescaled(unsafe { *(lp.0 as *const RECT) })
        }
        WM_SIZE => PageRaw::Resized,
        WM_SETTINGCHANGE => PageRaw::Look,
        WM_CTLCOLOREDIT => {
            let (text, back, brush) = EDIT_LOOK.get();
            let dc = HDC(wp.0 as *mut _);
            // SAFETY: this message's `wp` is the box's device context, valid for the call.
            unsafe {
                SetTextColor(dc, COLORREF(text));
                SetBkColor(dc, COLORREF(back));
            }
            return LRESULT(brush);
        }
        WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => {
            return match UIA.with(|u| u.borrow().clone()) {
                Some(s) => LRESULT(uia::answer(&s, hwnd, wp, lp)),
                None => default(),
            };
        }
        _ => return default(),
    };
    note(raw);
    LRESULT(0)
}

/// A key pressed in the box that the page acts on. True when the box must not get it.
pub(super) fn takes(msg: &MSG) -> bool {
    let vk = msg.wParam.0 as u16;
    if msg.message != WM_KEYDOWN || ![VK_TAB.0, VK_RETURN.0, VK_ESCAPE.0].contains(&vk) {
        return false;
    }
    let mut name = [0_u16; 16];
    // SAFETY: asks for a window's parent and its class; `name` is valid for writing and its length is
    // passed with it.
    let n = unsafe { GetParent(msg.hwnd).map_or(0, |p| GetClassNameW(p, &mut name)) };
    let in_box = String::from_utf16_lossy(&name[..n.max(0) as usize]) == "CayPage";
    if in_box {
        note(PageRaw::Key { vk });
    }
    in_box
}

/// The box to type in: Windows' own edit control, which brings paste, input methods and a screen
/// reader's support with it.
struct Edit {
    hwnd: HWND,
    font: HFONT,
    brush: HBRUSH,
    /// Its button.
    id: ControlId,
}

impl Drop for Edit {
    fn drop(&mut self) {
        // SAFETY: all three were made by this value on this thread; the window goes before its font.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(self.font.into());
            let _ = DeleteObject(self.brush.into());
        }
    }
}

pub(super) struct PageWindow {
    hwnd: HWND,
    page: Option<Page>,
    laid: Laid,
    scroll: f32,
    surface: Option<Surface>,
    text: Option<Type>,
    look: Option<Look>,
    edit: Option<Edit>,
    icons: [Option<HICON>; 2],
    hot: Option<ControlId>,
    /// Where the mouse button went down.
    down: Option<ControlId>,
    focus: Option<ControlId>,
    /// The keyboard is in use, so its control is ringed.
    ring: bool,
    tracking: bool,
    version: u64,
    shared: Arc<Shared>,
}

/// Which page this is, whatever its values are now: one that only changed keeps its scroll.
fn same_place(a: &Page, b: &Page) -> bool {
    let group = |p: &Page| p.nav.iter().find(|n| n.primary).map(|n| n.id);
    a.title == b.title && group(a) == group(b) && a.blocks.first() == b.blocks.first()
}

impl PageWindow {
    /// The hidden window. `main` is the window whose loop runs this one.
    pub fn new(main: HWND, actions: Sender<IslandInput>) -> Result<PageWindow> {
        LOOP.set(main.0 as isize);
        // SAFETY: a null name asks for this module; the names are static; a class already registered is
        // a harmless failure.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(from_hresult)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("CayPage"),
                ..Default::default()
            });
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("CayPage"),
                w!("Cay"),
                STYLE,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(from_hresult)?;
        let shared = Shared::new(hwnd, actions, |id| IslandInput::Page(PageInput::Press(id)));
        UIA.with(|u| *u.borrow_mut() = Some(shared.clone()));
        Ok(PageWindow {
            hwnd,
            page: None,
            laid: Laid::default(),
            scroll: 0.0,
            surface: None,
            text: None,
            look: None,
            edit: None,
            icons: [None, None],
            hot: None,
            down: None,
            focus: None,
            ring: false,
            tracking: false,
            version: 0,
            shared,
        })
    }

    pub fn window_id(&self) -> WindowId {
        WindowId(self.hwnd.0 as u64)
    }

    /// Ends with the loop, while its window is still there.
    pub fn end(&mut self) {
        self.close();
        UIA.with(|u| *u.borrow_mut() = None);
        uia::window_destroyed(self.hwnd);
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn dpi(&self) -> u32 {
        // SAFETY: only reads; zero for a dead window.
        unsafe { GetDpiForWindow(self.hwnd) }.max(96)
    }

    fn scale(&self) -> f32 {
        self.dpi() as f32 / 96.0
    }

    /// The window's inside, in pixels.
    fn inside(&self) -> (i32, i32) {
        let mut r = RECT::default();
        // SAFETY: `r` is valid for writing.
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        (r.right, r.bottom)
    }

    pub fn show(&mut self, page: Option<Page>, raise: bool) {
        let Some(page) = page else {
            self.close();
            return;
        };
        let opening = self.page.is_none();
        if !self.page.as_ref().is_some_and(|old| same_place(old, &page)) {
            self.scroll = 0.0;
        }
        self.page = Some(page);
        if opening {
            self.open();
        }
        self.lay_out();
        self.draw();
        if raise || opening {
            // SAFETY: the window belongs to this thread. Windows may refuse the foreground, and then
            // the taskbar button flashes.
            unsafe {
                if IsIconic(self.hwnd).as_bool() {
                    let _ = ShowWindow(self.hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }

    /// Puts the window in the middle of the screen the pointer is on, no larger than fits there.
    fn open(&mut self) {
        let Some(page) = &self.page else { return };
        let mut p = POINT::default();
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut other) = (96, 96);
        // SAFETY: every out-pointer is valid for its call; a failure leaves the defaults.
        unsafe {
            let _ = GetCursorPos(&mut p);
            let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(monitor, &mut info);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other);
        }
        let px = |v: u16| (f32::from(v) * dpi as f32 / 96.0).round() as i32;
        let mut r = RECT {
            right: px(page.size.0),
            bottom: px(page.size.1),
            ..Default::default()
        };
        // SAFETY: `r` is valid for writing.
        let _ = unsafe { AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), dpi) };
        let work = info.rcWork;
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let (w, h) = ((r.right - r.left).min(ww), (r.bottom - r.top).min(wh));
        let (x, y) = (work.left + (ww - w) / 2, work.top + (wh - h) / 2);
        let title = HSTRING::from(page.title.as_str());
        self.load_look();
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &title);
            let flags = SWP_NOACTIVATE | SWP_NOZORDER;
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, flags);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
        }
    }

    /// Gives the window its icons, for the title bar and for the taskbar, and destroys the last two.
    fn set_icons(&mut self, icons: [Option<HICON>; 2]) {
        let old = std::mem::replace(&mut self.icons, icons);
        for ((size, new), old) in [ICON_SMALL, ICON_BIG].into_iter().zip(icons).zip(old) {
            let size = Some(WPARAM(size as usize));
            let new = LPARAM(new.map_or(0, |i| i.0 as isize));
            // SAFETY: the window belongs to this thread, and lets go of the old icon, which this type
            // made, before it is destroyed.
            unsafe {
                SendMessageW(self.hwnd, WM_SETICON, size, Some(new));
                if let Some(old) = old {
                    let _ = DestroyIcon(old);
                }
            }
        }
    }

    fn close(&mut self) {
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.set_icons([None, None]);
        self.edit = None;
        self.page = None;
        self.surface = None;
        self.text = None;
        self.look = None;
        self.laid = Laid::default();
        self.scroll = 0.0;
        self.hot = None;
        self.down = None;
        self.focus = None;
        self.ring = false;
        self.version += 1;
        self.shared.show_page("Cay", self.version, Vec::new());
    }

    /// Takes the theme's colours, for the title bar too.
    fn load_look(&mut self) -> Look {
        if let Some(l) = self.look {
            return l;
        }
        let look = draw::look();
        self.set_icons(
            [!look.dark, tray::light_taskbar()].map(|l| tray::make_icon(TrayIcon::Idle, l)),
        );
        let dark = u32::from(look.dark);
        let caption = draw::colorref(&look.bg).0;
        for (what, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, &dark),
            (DWMWA_CAPTION_COLOR, &caption),
        ] {
            let value = std::ptr::from_ref(value).cast();
            // SAFETY: each attribute is a four-byte value that lives for its call. A Windows that
            // doesn't know the caption's colour keeps its own.
            unsafe { DwmSetWindowAttribute(self.hwnd.0, what as u32, value, 4) };
        }
        self.look = Some(look);
        look
    }

    fn lay_out(&mut self) {
        let (w, h) = self.inside();
        let scale = self.scale();
        let Some(page) = &self.page else { return };
        // Minimised: there is nothing to fit it in.
        if w == 0 || h == 0 {
            return;
        }
        if self.text.is_none() {
            self.text = Type::new().ok();
        }
        let Some(text) = self.text.as_mut() else {
            return;
        };
        self.laid = layout::lay_out(page, (w as f32 / scale, h as f32 / scale), text);
        let field = page.blocks.iter().find_map(|b| match b {
            Block::Field(f) => Some(f.clone()),
            _ => None,
        });
        self.scroll = self.scroll.clamp(0.0, self.laid.max_scroll());
        let known = |id: &ControlId| self.laid.spoken.iter().any(|s| s.id == Some(*id));
        self.focus = self.focus.filter(known);
        self.hot = self.hot.filter(known);
        self.place_edit(field);
        self.tell();
    }

    /// Gives a screen reader what is on the page and where.
    fn tell(&mut self) {
        let scale = self.scale();
        let Some(page) = &self.page else { return };
        let nodes = self.laid.spoken.iter().map(|s| {
            let r = self.laid.placed(s, self.scroll);
            Node {
                role: s.role,
                name: s.name.clone(),
                parent: None,
                control: s.id,
                live: None,
                focused: false,
                at: Some([r.x, r.y, r.w, r.h].map(|v| (v * scale).round() as i32)),
            }
        });
        let nodes = nodes.collect();
        self.version += 1;
        self.shared.show_page(&page.title, self.version, nodes);
    }

    /// Makes, moves or removes the box to type in.
    fn place_edit(&mut self, field: Option<Field>) {
        let (Some(f), Some(at)) = (field, self.laid.field) else {
            self.edit = None;
            return;
        };
        if self.edit.as_ref().is_none_or(|e| e.id != f.button.id) {
            self.edit = None;
            self.edit = self.make_edit(&f);
        }
        let Some(e) = &self.edit else { return };
        let scale = self.scale();
        let r = self.laid.shift(at, self.scroll);
        let px = |v: f32| (v * scale).round() as i32;
        // Past the body's edge it would cover what is there.
        let seen = r.y >= self.laid.view.y && r.y + r.h <= self.laid.view.y + self.laid.view.h;
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = SetWindowPos(
                e.hwnd,
                None,
                px(r.x + 10.0),
                px(r.y + 6.0),
                px(r.w - 20.0),
                px(r.h - 12.0),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let _ = ShowWindow(e.hwnd, if seen { SW_SHOW } else { SW_HIDE });
        }
    }

    fn make_edit(&mut self, f: &Field) -> Option<Edit> {
        let look = self.load_look();
        let (text, back) = (draw::colorref(&look.text), draw::colorref(&look.card));
        let hidden = if f.secret { ES_PASSWORD } else { 0 };
        let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE((ES_AUTOHSCROLL | hidden) as u32);
        // SAFETY: the names are static, the parent is this thread's, and what is made here is owned by
        // the value returned.
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                style,
                0,
                0,
                0,
                0,
                Some(self.hwnd),
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let brush = CreateSolidBrush(back);
            EDIT_LOOK.set((text.0, back.0, brush.0 as isize));
            let font = CreateFontW(
                -((14.0 * self.scale()).round() as i32),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                PROOF_QUALITY,
                DEFAULT_PITCH.0.into(),
                w!("Segoe UI"),
            );
            SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
            SendMessageW(hwnd, EM_SETLIMITTEXT, Some(WPARAM(LIMIT)), None);
            if f.secret {
                SendMessageW(hwnd, EM_SETPASSWORDCHAR, Some(WPARAM(BULLET)), None);
            }
            if !f.text.is_empty() {
                // One that cannot be filled starts empty, like any other.
                let _ = SetWindowTextW(hwnd, &HSTRING::from(f.text.as_str()));
                let end = WPARAM(usize::MAX >> 1);
                SendMessageW(hwnd, EM_SETSEL, Some(end), Some(LPARAM(end.0 as isize)));
            }
            Some(Edit {
                hwnd,
                font,
                brush,
                id: f.button.id,
            })
        }
    }

    fn draw(&mut self) {
        let (w, h) = self.inside();
        if self.page.is_none() || w == 0 || h == 0 {
            return;
        }
        let look = self.load_look();
        let now = Now {
            scroll: self.scroll,
            hot: self.hot,
            ring: self.focus.filter(|_| self.ring),
        };
        // A lost surface is made once more; after that the next change tries again.
        for _ in 0..2 {
            if self.surface.is_none() {
                self.surface = Surface::new(self.hwnd, (w as u32, h as u32), self.dpi()).ok();
            }
            let (Some(s), Some(t)) = (&self.surface, &self.text) else {
                return;
            };
            if s.draw(&self.laid, t, &look, &now).is_ok() {
                return;
            }
            self.surface = None;
        }
    }

    /// Acts on one record; what it returns is for the app.
    pub fn on_raw(&mut self, raw: PageRaw) -> Option<PageInput> {
        let page = self.page.as_ref()?;
        match raw {
            PageRaw::Paint => self.draw(),
            PageRaw::Close => return Some(PageInput::Closed),
            PageRaw::Key { vk } if page.capture => {
                return chord_key(vk).map(|key| PageInput::Key { key, mods: mods() });
            }
            PageRaw::Key { vk } => return self.on_key(key_of(vk)?),
            PageRaw::Down { x, y } => {
                self.down = self.hit(x, y);
                self.focus = self.down;
                self.ring = false;
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
                self.draw();
            }
            PageRaw::Up { x, y } => {
                let pressed = self.down.take().filter(|d| self.hit(x, y) == Some(*d))?;
                return Some(self.press(pressed));
            }
            PageRaw::Moved { x, y } => {
                self.track();
                let hot = self.hit(x, y);
                if hot != self.hot {
                    self.hot = hot;
                    self.draw();
                }
            }
            PageRaw::Left => {
                self.tracking = false;
                if self.hot.take().is_some() {
                    self.draw();
                }
            }
            PageRaw::Wheel(d) => self.scroll_to(self.scroll - d as f32 / 120.0 * WHEEL_STEP),
            PageRaw::Rescaled(r) => {
                // Its font is the old size.
                self.edit = None;
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let flags = SWP_NOACTIVATE | SWP_NOZORDER;
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { SetWindowPos(self.hwnd, None, r.left, r.top, w, h, flags) };
                self.again();
            }
            PageRaw::Resized => self.again(),
            PageRaw::Look => {
                self.look = None;
                self.edit = None;
                self.again();
            }
        }
        None
    }

    fn again(&mut self) {
        self.surface = None;
        self.lay_out();
        self.draw();
    }

    fn on_key(&mut self, key: Key) -> Option<PageInput> {
        match key {
            Key::Escape => return Some(PageInput::Closed),
            Key::Tab => self.tab(mods().shift),
            Key::Enter | Key::Space => {
                let in_box = self.typing().then(|| self.edit.as_ref().map(|e| e.id));
                // Enter with the keyboard nowhere means the page's main button, as in any dialog.
                let main = || {
                    let footer = &self.page.as_ref()?.footer;
                    footer.iter().find(|c| c.primary && key == Key::Enter)
                };
                let id = in_box
                    .flatten()
                    .or(self.focus)
                    .or_else(|| main().map(|c| c.id))?;
                return Some(self.press(id));
            }
            Key::Down => return self.arrow(1),
            Key::Up => return self.arrow(-1),
            Key::PageDown => self.scroll_to(self.scroll + PAGE_STEP),
            Key::PageUp => self.scroll_to(self.scroll - PAGE_STEP),
            Key::Home => self.scroll_to(0.0),
            Key::End => self.scroll_to(f32::MAX),
            _ => {}
        }
        None
    }

    /// Up and down move between the groups while one of them has the keyboard, and scroll otherwise.
    fn arrow(&mut self, by: isize) -> Option<PageInput> {
        let nav = &self.page.as_ref()?.nav;
        let Some(here) = nav.iter().position(|n| Some(n.id) == self.focus) else {
            self.scroll_to(self.scroll + by as f32 * KEY_STEP);
            return None;
        };
        let id = nav.get(here.checked_add_signed(by)?)?.id;
        self.focus = Some(id);
        self.ring = true;
        Some(PageInput::Press(id))
    }

    /// Moves the keyboard to the next control. The box comes right before its button.
    fn tab(&mut self, back: bool) {
        let typing = self.typing();
        let button = self.edit.as_ref().map(|e| e.id);
        let next = match (typing, back) {
            (true, false) => button,
            (true, true) => self.laid.next(button, true),
            (false, _) => self.laid.next(self.focus, back),
        };
        let box_next = if back { self.focus } else { next };
        let into_box = !typing && button.is_some() && box_next == button;
        self.focus = if into_box { button } else { next };
        self.ring = !into_box;
        if let Some(id) = self.focus {
            self.scroll_to(self.laid.reveal(id, self.scroll));
        }
        let to = match &self.edit {
            Some(e) if into_box => e.hwnd,
            _ => self.hwnd,
        };
        // SAFETY: both windows belong to this thread.
        let _ = unsafe { SetFocus(Some(to)) };
        self.draw();
    }

    /// Whether the keyboard is in the box.
    fn typing(&self) -> bool {
        // SAFETY: only reads which of this thread's windows has the keyboard.
        let has = unsafe { GetFocus() };
        self.edit.as_ref().is_some_and(|e| e.hwnd == has)
    }

    fn scroll_to(&mut self, to: f32) {
        let to = to.clamp(0.0, self.laid.max_scroll());
        if to != self.scroll {
            self.scroll = to;
            self.lay_out();
            self.draw();
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<ControlId> {
        let scale = self.scale();
        self.laid
            .hit(x as f32 / scale, y as f32 / scale, self.scroll)
    }

    /// What a press means: a field's button sends what is in its box.
    pub fn press(&self, id: ControlId) -> PageInput {
        match self.edit.as_ref().filter(|e| e.id == id) {
            Some(e) => PageInput::Submit {
                id,
                text: take_text(e.hwnd),
            },
            None => PageInput::Press(id),
        }
    }

    fn track(&mut self) {
        if self.tracking {
            return;
        }
        self.tracking = true;
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `t` is complete and valid for the call.
        let _ = unsafe { TrackMouseEvent(&mut t) };
    }
}

/// Reads the box and empties it, so a key stays in this window no longer than it must.
fn take_text(hwnd: HWND) -> Secret {
    // SAFETY: the box belongs to this thread, and the buffer is as long as the call is told.
    unsafe {
        let mut wide = vec![0_u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let n = GetWindowTextW(hwnd, &mut wide).max(0) as usize;
        let text = String::from_utf16_lossy(&wide[..n]).into_bytes();
        for unit in &mut wide {
            std::ptr::write_volatile(unit, 0);
        }
        let _ = SetWindowTextW(hwnd, w!(""));
        Secret(text)
    }
}

/// The key a new shortcut could have: what the island knows, every letter and the function keys.
fn chord_key(vk: u16) -> Option<Key> {
    match vk {
        0x41..=0x5A => Some(Key::Char(char::from(vk as u8).to_ascii_lowercase())),
        v if (VK_F1.0..=VK_F24.0).contains(&v) => Some(Key::F((v - VK_F1.0) as u8 + 1)),
        v => key_of(v),
    }
}
