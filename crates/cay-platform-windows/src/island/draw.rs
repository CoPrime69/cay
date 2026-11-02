//! The island's look: colours, type and how each laid-out item is painted. A redesign changes this
//! file and `layout`, and nothing that decides behaviour.

use std::mem::size_of;

use cay_platform::{Icon, Result};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::w;
use windows_numerics::Vector2;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::w as ws;

use super::layout::{Item, Layout, Measure, Rc, Style, WIDTH};
use crate::error::from_hresult;

const CORNER: f32 = 18.0;
const BUTTON_CORNER: f32 = 8.0;
/// A tick's stroke.
const LINE_ACCENT: f32 = 2.0;

/// The colours of one frame.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub panel: D2D1_COLOR_F,
    pub line: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub dim: D2D1_COLOR_F,
    pub soft: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub on_accent: D2D1_COLOR_F,
    pub border: f32,
}

const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

/// `COLORREF` is 0x00BBGGRR.
fn sys(index: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> D2D1_COLOR_F {
    // SAFETY: only reads a system colour.
    let c = unsafe { GetSysColor(index) };
    rgba(((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff), 1.0)
}

fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `hc` is valid for writing and its size is set, as this call requires.
    let got = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    got.is_ok() && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// Whether Windows' app mode is dark. The value is a small one kept in memory by the registry.
fn dark_mode() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the names are NUL-terminated and `value` is valid for `size` bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            ws!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            ws!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    r == 0 && value == 0
}

/// Read when the island draws after a settings change.
pub(super) fn palette() -> Palette {
    if high_contrast() {
        let (window, text, highlight) = (
            sys(COLOR_WINDOW),
            sys(COLOR_WINDOWTEXT),
            sys(COLOR_HIGHLIGHT),
        );
        return Palette {
            panel: window,
            line: text,
            text,
            dim: text,
            soft: window,
            accent: highlight,
            on_accent: window,
            border: 2.0,
        };
    }
    if dark_mode() {
        Palette {
            panel: rgba(0x202227, 0.96),
            line: rgba(0xffffff, 0.14),
            text: rgba(0xf4f5f7, 1.0),
            dim: rgba(0xffffff, 0.7),
            soft: rgba(0xffffff, 0.08),
            accent: rgba(0x4cc2ff, 1.0),
            on_accent: rgba(0x00131f, 1.0),
            border: 1.0,
        }
    } else {
        Palette {
            panel: rgba(0xf6f6f8, 0.96),
            line: rgba(0x000000, 0.12),
            text: rgba(0x1b1d22, 1.0),
            dim: rgba(0x000000, 0.6),
            soft: rgba(0x000000, 0.06),
            accent: rgba(0x0067c0, 1.0),
            on_accent: rgba(0xffffff, 1.0),
            border: 1.0,
        }
    }
}

/// DirectWrite's factory and the three type styles.
pub(super) struct Type {
    factory: IDWriteFactory,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    title: IDWriteTextFormat,
}

impl Type {
    pub fn new() -> Result<Type> {
        // SAFETY: each call returns a new interface or an error; the names are static.
        unsafe {
            let factory: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(from_hresult)?;
            let format = |weight, size| -> Result<IDWriteTextFormat> {
                let f = factory
                    .CreateTextFormat(
                        w!("Segoe UI Variable Text"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!(""),
                    )
                    .map_err(from_hresult)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)
                    .map_err(from_hresult)?;
                Ok(f)
            };
            Ok(Type {
                body: format(DWRITE_FONT_WEIGHT_NORMAL, 14.0)?,
                small: format(DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
                title: format(DWRITE_FONT_WEIGHT_SEMI_BOLD, 16.0)?,
                factory,
            })
        }
    }

    fn lay_out(&self, text: &str, style: Style, width: f32) -> Option<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let format = match style {
            Style::Body => &self.body,
            Style::Small => &self.small,
            Style::Title => &self.title,
        };
        // SAFETY: `wide` outlives the call, and the format is alive.
        unsafe {
            self.factory
                .CreateTextLayout(&wide, format, width, f32::MAX)
                .ok()
        }
    }

    fn metrics(&self, text: &str, style: Style, width: f32) -> DWRITE_TEXT_METRICS {
        let mut m = DWRITE_TEXT_METRICS::default();
        if let Some(l) = self.lay_out(text, style, width) {
            // SAFETY: `m` is valid for writing.
            let _ = unsafe { l.GetMetrics(&mut m) };
        }
        m
    }
}

impl Measure for Type {
    fn height(&mut self, text: &str, style: Style, width: f32) -> f32 {
        self.metrics(text, style, width).height.ceil()
    }

    fn width(&mut self, text: &str, style: Style) -> f32 {
        self.metrics(text, style, WIDTH)
            .widthIncludingTrailingWhitespace
            .ceil()
    }

    fn caret(&mut self, text: &str, at: usize, style: Style, width: f32) -> (f32, f32, f32) {
        let position = text[..at].encode_utf16().count() as u32;
        let (mut x, mut y) = (0.0, 0.0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        if let Some(l) = self.lay_out(text, style, width) {
            // SAFETY: all three out-pointers are valid for writing.
            let _ = unsafe { l.HitTestTextPosition(position, false, &mut x, &mut y, &mut m) };
        }
        (x, y, m.height.max(16.0))
    }
}

fn rect(r: &Rc, dy: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y + dy,
        right: r.x + r.w,
        bottom: r.y + r.h + dy,
    }
}

/// Paints one laid-out frame. The body is clipped to its view and moved by `scroll`.
pub(super) fn paint(dc: &ID2D1DeviceContext, t: &Type, l: &Layout, scroll: f32, c: &Palette) {
    let Some(brush) = brush(dc, c.panel) else {
        return;
    };
    let whole = D2D_RECT_F {
        left: 0.5,
        top: 0.5,
        right: WIDTH - 0.5,
        bottom: l.height - 0.5,
    };
    let round = D2D1_ROUNDED_RECT {
        rect: whole,
        radiusX: CORNER,
        radiusY: CORNER,
    };
    // SAFETY: the context is between BeginDraw and EndDraw and every pointer lives for the call.
    unsafe {
        dc.FillRoundedRectangle(&round, &brush);
        brush.SetColor(&c.line);
        dc.DrawRoundedRectangle(&round, &brush, c.border, None);
    }
    let each = |items: &[Item], dy: f32| {
        for i in items {
            item(dc, t, i, dy, c, &brush);
        }
    };
    each(&l.header, 0.0);
    each(&l.footer, 0.0);
    let clip = D2D_RECT_F {
        left: 0.0,
        top: l.body_top,
        right: WIDTH,
        bottom: l.body_top + l.body_view,
    };
    // SAFETY: balanced by the pop below, inside the same draw.
    unsafe { dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    each(&l.body, l.body_top - scroll);
    // SAFETY: pops the clip pushed above.
    unsafe { dc.PopAxisAlignedClip() };
}

fn brush(dc: &ID2D1DeviceContext, color: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
    // SAFETY: `color` lives for the call.
    unsafe { dc.CreateSolidColorBrush(&color, None) }.ok()
}

fn item(
    dc: &ID2D1DeviceContext,
    t: &Type,
    i: &Item,
    dy: f32,
    c: &Palette,
    b: &ID2D1SolidColorBrush,
) {
    let text = |s: &str, x: f32, y: f32, w: f32, style: Style, color: &D2D1_COLOR_F| {
        if let Some(l) = t.lay_out(s, style, w) {
            // SAFETY: inside a draw; the layout and brush are alive.
            unsafe {
                b.SetColor(color);
                dc.DrawTextLayout(Vector2 { X: x, Y: y }, &l, b, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            }
        }
    };
    let filled = |r: D2D_RECT_F, radius: f32, color: &D2D1_COLOR_F| {
        // SAFETY: inside a draw; everything lives for the call.
        unsafe {
            b.SetColor(color);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                b,
            );
        }
    };
    match i {
        Item::Text {
            at,
            text: s,
            style,
            dim,
        } => text(
            s,
            at.x,
            at.y + dy,
            at.w,
            *style,
            if *dim { &c.dim } else { &c.text },
        ),
        Item::Icon { at, icon } => match icon {
            Icon::Letter(letter) => {
                filled(rect(at, dy), 6.0, &c.accent);
                let upper: String = letter.to_uppercase().collect();
                text(
                    &upper,
                    at.x + 6.0,
                    at.y + dy + 2.0,
                    at.w,
                    Style::Body,
                    &c.on_accent,
                );
            }
            Icon::Pixels { size, bgra } => {
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                };
                let extent = D2D_SIZE_U {
                    width: *size,
                    height: *size,
                };
                // SAFETY: `bgra` holds `size * size` pixels of four bytes, as the type states; a
                // short buffer is refused before the call.
                unsafe {
                    if bgra.len() >= (*size as usize) * (*size as usize) * 4
                        && let Ok(bitmap) =
                            dc.CreateBitmap(extent, Some(bgra.as_ptr().cast()), size * 4, &props)
                    {
                        dc.DrawBitmap(
                            &bitmap,
                            Some(&rect(at, dy)),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                }
            }
        },
        Item::Button {
            at, label, primary, ..
        } => {
            let (fill, ink) = if *primary {
                (&c.accent, &c.on_accent)
            } else {
                (&c.soft, &c.text)
            };
            filled(rect(at, dy), BUTTON_CORNER, fill);
            text(
                label,
                at.x + 14.0,
                at.y + dy + 6.0,
                at.w - 14.0,
                Style::Body,
                ink,
            );
        }
        Item::Option { at, label, .. } => {
            filled(rect(at, dy), BUTTON_CORNER, &c.soft);
            text(
                label,
                at.x + 8.0,
                at.y + dy + 4.0,
                at.w - 16.0,
                Style::Body,
                &c.text,
            );
        }
        Item::Bars { at } => {
            for n in 0..4 {
                let h = [6.0, 12.0, 16.0, 8.0][n];
                let x = at.x + n as f32 * 4.0;
                let mid = at.y + dy + at.h / 2.0;
                filled(
                    D2D_RECT_F {
                        left: x,
                        top: mid - h / 2.0,
                        right: x + 3.0,
                        bottom: mid + h / 2.0,
                    },
                    1.5,
                    &c.accent,
                );
            }
        }
        Item::Tick { at } => line_tick(dc, at, dy, c, b),
        Item::Spinner { at } => {
            let mid = D2D_RECT_F {
                left: at.x + 3.0,
                top: at.y + dy + 3.0,
                right: at.x + 13.0,
                bottom: at.y + dy + 13.0,
            };
            filled(mid, 5.0, &c.accent);
        }
        Item::Dot { at } => {
            let mid = D2D_RECT_F {
                left: at.x + 4.0,
                top: at.y + dy + 4.0,
                right: at.x + 12.0,
                bottom: at.y + dy + 12.0,
            };
            filled(mid, 4.0, &c.dim);
        }
        Item::Caret { at } => filled(rect(at, dy), 0.0, &c.text),
    }
}

fn line_tick(dc: &ID2D1DeviceContext, at: &Rc, dy: f32, c: &Palette, b: &ID2D1SolidColorBrush) {
    let (x, y) = (at.x, at.y + dy);
    let dot = |ax, ay, bx, by| {
        // SAFETY: inside a draw; the brush is alive.
        unsafe {
            dc.DrawLine(
                Vector2 {
                    X: x + ax,
                    Y: y + ay,
                },
                Vector2 {
                    X: x + bx,
                    Y: y + by,
                },
                b,
                LINE_ACCENT,
                None,
            );
        }
    };
    // SAFETY: inside a draw; the colour lives for the call.
    unsafe { b.SetColor(&c.accent) };
    dot(3.0, 8.5, 6.5, 12.0);
    dot(6.5, 12.0, 13.0, 4.5);
}
