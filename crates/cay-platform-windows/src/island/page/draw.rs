//! How a page looks: Cay's navy on off-white, or its dark twin, after Windows' app theme.

use cay_platform::{ControlId, Dot, PlatformError, Result};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
};
use windows_numerics::{Matrix3x2, Vector2};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::w as ws;

use super::super::draw::{Type, high_contrast, line_height, rgba, sys};
use super::super::layout::{Rc, Style};
use super::layout::{Laid, Part, Tone, What, style_of};
use crate::error::from_hresult;

const CARD_CORNER: f32 = 6.0;
const PANE_CORNER: f32 = 8.0;

/// The colours of one theme.
#[derive(Clone, Copy)]
pub struct Look {
    pub bg: D2D1_COLOR_F,
    pane: D2D1_COLOR_F,
    pub card: D2D1_COLOR_F,
    line: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    soft: D2D1_COLOR_F,
    sel: D2D1_COLOR_F,
    field_line: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    hot_accent: D2D1_COLOR_F,
    on_accent: D2D1_COLOR_F,
    attention: D2D1_COLOR_F,
    bad: D2D1_COLOR_F,
    pub dark: bool,
}

/// Whether Windows' app theme is light, which it is without a setting.
fn light_apps() -> bool {
    let mut value = 1_u32;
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
    r != 0 || value != 0
}

pub fn look() -> Look {
    let solid = |hex| rgba(hex, 1.0);
    if high_contrast() {
        let (window, text) = (sys(COLOR_WINDOW), sys(COLOR_WINDOWTEXT));
        let (accent, on_accent) = (sys(COLOR_HIGHLIGHT), sys(COLOR_HIGHLIGHTTEXT));
        return Look {
            bg: window,
            pane: window,
            card: window,
            line: text,
            text,
            soft: text,
            sel: window,
            field_line: text,
            accent,
            hot_accent: accent,
            on_accent,
            attention: text,
            bad: text,
            dark: window.r + window.g + window.b < 1.5,
        };
    }
    if light_apps() {
        return Look {
            bg: solid(0xF3F4F7),
            pane: solid(0xFAFBFC),
            card: solid(0xFFFFFF),
            line: solid(0xE4E7EE),
            text: solid(0x1F2847),
            soft: solid(0x5D6478),
            sel: solid(0xE7EAF0),
            field_line: solid(0x9AA1B2),
            accent: solid(0x007871),
            hot_accent: solid(0x00665F),
            on_accent: solid(0xFFFFFF),
            attention: solid(0xC8A000),
            bad: solid(0xC42B1C),
            dark: false,
        };
    }
    Look {
        bg: solid(0x151A2E),
        pane: solid(0x1A2038),
        card: solid(0x1D2440),
        line: solid(0x2C3557),
        text: solid(0xEEF0F6),
        soft: solid(0xAEB6CC),
        sel: solid(0x262E4C),
        field_line: solid(0x5D6478),
        accent: solid(0x00DACE),
        hot_accent: solid(0x62E3D8),
        on_accent: solid(0x0E0D0C),
        attention: solid(0xE6C14A),
        bad: solid(0xF07A6E),
        dark: true,
    }
}

/// GDI's form of a colour, 0x00BBGGRR.
pub fn colorref(c: &D2D1_COLOR_F) -> COLORREF {
    let byte = |v: f32| (v * 255.0).round() as u32;
    COLORREF(byte(c.r) | byte(c.g) << 8 | byte(c.b) << 16)
}

/// The window's surface. Drawn by the CPU, like the island, so it wakes no GPU.
pub struct Surface {
    target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
}

/// What one frame shows besides the page itself.
pub struct Now {
    pub scroll: f32,
    pub hot: Option<ControlId>,
    /// The control with the keyboard, when the keyboard is what the user is using.
    pub ring: Option<ControlId>,
}

impl Surface {
    pub fn new(hwnd: HWND, (w, h): (u32, u32), dpi: u32) -> Result<Surface> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            ..Default::default()
        };
        let on = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: w,
                height: h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        // SAFETY: the descriptions are complete and live for the calls; each returns a new interface
        // or an error.
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(from_hresult)?;
            let target = factory
                .CreateHwndRenderTarget(&props, &on)
                .map_err(from_hresult)?;
            let brush = target
                .CreateSolidColorBrush(&rgba(0, 1.0), None)
                .map_err(from_hresult)?;
            Ok(Surface { target, brush })
        }
    }

    /// Draws the page. An error means the surface is lost and a new one is needed.
    pub fn draw(&self, l: &Laid, t: &Type, c: &Look, now: &Now) -> Result<()> {
        let p = Painter { s: self, t, c, now };
        // SAFETY: every call between these two is the painter's, on this target.
        unsafe {
            self.target.BeginDraw();
            self.target.SetTransform(&Matrix3x2::identity());
            self.target.Clear(Some(&c.bg));
        }
        p.page(l);
        // SAFETY: ends the draw begun above.
        unsafe { self.target.EndDraw(None, None) }.map_err(|_| PlatformError::Unsupported)
    }
}

struct Painter<'a> {
    s: &'a Surface,
    t: &'a Type,
    c: &'a Look,
    now: &'a Now,
}

// Every method is called between `BeginDraw` and `EndDraw`, with interfaces the surface keeps alive,
// and passes only pointers that live for their call; "as above" in the safety comments means that.
impl Painter<'_> {
    fn page(&self, l: &Laid) {
        if let Some((x, y)) = l.pane {
            // Only the corner that meets the groups is round; the others are past the window.
            let r = Rc {
                x,
                y,
                w: 8192.0,
                h: 8192.0,
            };
            self.round(&r, PANE_CORNER, &self.c.pane);
        }
        for part in &l.fixed {
            self.part(part);
        }
        let clip = D2D_RECT_F {
            left: l.view.x - 8.0,
            top: l.view.y,
            right: l.view.x + l.view.w + 8.0,
            bottom: l.view.y + l.view.h,
        };
        // SAFETY: as above; the clip and the transform are put back.
        unsafe {
            self.s
                .target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.s.target.SetTransform(&Matrix3x2::translation(
                l.view.x,
                l.view.y - self.now.scroll,
            ));
        }
        for part in &l.body {
            let y = part.at.y - self.now.scroll;
            if y < l.view.h && y + part.at.h > 0.0 {
                self.part(part);
            }
        }
        // SAFETY: as above.
        unsafe {
            self.s.target.SetTransform(&Matrix3x2::identity());
            self.s.target.PopAxisAlignedClip();
        }
        self.scroll_bar(l);
        let ringed = l
            .spoken
            .iter()
            .find(|s| s.id.is_some() && s.id == self.now.ring);
        if let Some(s) = ringed {
            let r = l.placed(s, self.now.scroll);
            let around = Rc {
                x: r.x - 3.0,
                y: r.y - 3.0,
                w: r.w + 6.0,
                h: r.h + 6.0,
            };
            self.edge(&around, CARD_CORNER + 3.0, &self.c.text, 2.0);
        }
    }

    /// Where the body is scrolled to, at its right; it only shows, the wheel and the keys move it.
    fn scroll_bar(&self, l: &Laid) {
        if l.max_scroll() <= 0.0 {
            return;
        }
        let high = (l.view.h * l.view.h / l.body_height).max(24.0);
        let y = l.view.y + (l.view.h - high) * self.now.scroll / l.max_scroll();
        let r = Rc {
            x: l.view.x + l.view.w + 8.0,
            y: y + 2.0,
            w: 4.0,
            h: high - 4.0,
        };
        self.round(&r, 2.0, &self.c.field_line);
    }

    fn part(&self, p: &Part) {
        let (c, r) = (self.c, &p.at);
        let hot = |id: ControlId| self.now.hot == Some(id);
        match &p.what {
            What::Nav { id, label, on } => {
                if *on || hot(*id) {
                    self.round(r, CARD_CORNER, &c.sel);
                }
                if *on {
                    let bar = Rc {
                        x: r.x,
                        y: r.y + 9.0,
                        w: 3.0,
                        h: 16.0,
                    };
                    self.round(&bar, 1.5, &c.accent);
                }
                let at = Rc {
                    x: r.x + 12.0,
                    y: r.y + 7.0,
                    w: r.w - 24.0,
                    h: 20.0,
                };
                self.text(label, &at, Style::Body, &c.text, true);
            }
            What::Text { text, style, tone } => {
                let ink = match tone {
                    Tone::Text => &c.text,
                    Tone::Soft => &c.soft,
                };
                self.text(text, r, *style, ink, false);
            }
            What::Card(id) => {
                let fill = if id.is_some_and(hot) { &c.sel } else { &c.card };
                self.round(r, CARD_CORNER, fill);
                self.edge(r, CARD_CORNER, &c.line, 1.0);
            }
            What::Dot(d) => {
                let ink = match d {
                    Dot::Good => &c.accent,
                    Dot::Attention => &c.attention,
                    Dot::Bad => &c.bad,
                };
                self.round(r, r.w / 2.0, ink);
            }
            What::Bar(part) => {
                self.round(r, 2.0, &c.line);
                if *part > 0.0 {
                    let w = (r.w * part).max(r.h);
                    self.round(&Rc { w, ..*r }, 2.0, &c.accent);
                }
            }
            What::Switch(on) => self.switch(r, *on),
            What::Pick(on) => {
                let ring = if *on { &c.accent } else { &c.field_line };
                self.edge(r, r.w / 2.0, ring, if *on { 6.0 } else { 1.5 });
            }
            What::Button(b) => {
                let (fill, ink) = match (b.primary, hot(b.id)) {
                    (true, false) => (&c.accent, &c.on_accent),
                    (true, true) => (&c.hot_accent, &c.on_accent),
                    (false, false) => (&c.card, &c.text),
                    (false, true) => (&c.sel, &c.text),
                };
                self.round(r, CARD_CORNER, fill);
                if !b.primary {
                    self.edge(r, CARD_CORNER, &c.line, 1.0);
                }
                self.middle(&b.label, r, style_of(b), ink);
            }
            What::FieldBox => {
                self.round(r, CARD_CORNER, &c.card);
                self.edge(r, CARD_CORNER, &c.field_line, 1.0);
            }
            What::Keycap(k) => {
                self.round(r, PANE_CORNER, &c.line);
                let top = Rc {
                    x: r.x + 1.0,
                    y: r.y + 1.0,
                    w: r.w - 2.0,
                    h: r.h - 4.0,
                };
                self.round(&top, PANE_CORNER - 1.0, &c.card);
                self.middle(k, &top, Style::Title, &c.text);
            }
        }
    }

    fn switch(&self, r: &Rc, on: bool) {
        let c = self.c;
        let knob = if on {
            self.round(r, r.h / 2.0, &c.accent);
            (r.x + r.w - 10.0, &c.on_accent)
        } else {
            self.edge(r, r.h / 2.0, &c.soft, 1.0);
            (r.x + 10.0, &c.soft)
        };
        let dot = D2D1_ELLIPSE {
            point: Vector2 {
                X: knob.0,
                Y: r.y + r.h / 2.0,
            },
            radiusX: 6.0,
            radiusY: 6.0,
        };
        // SAFETY: as above.
        unsafe { self.s.target.FillEllipse(&dot, self.ink(knob.1)) };
    }

    fn ink(&self, c: &D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        // SAFETY: as above.
        unsafe { self.s.brush.SetColor(c) };
        &self.s.brush
    }

    fn round(&self, r: &Rc, radius: f32, c: &D2D1_COLOR_F) {
        // SAFETY: as above.
        unsafe {
            self.s
                .target
                .FillRoundedRectangle(&rounded(r, radius, 0.0), self.ink(c));
        }
    }

    /// A line inside the rectangle's edge.
    fn edge(&self, r: &Rc, radius: f32, c: &D2D1_COLOR_F, width: f32) {
        let shape = rounded(r, radius, width / 2.0);
        // SAFETY: as above.
        unsafe {
            self.s
                .target
                .DrawRoundedRectangle(&shape, self.ink(c), width, None);
        }
    }

    fn text(&self, s: &str, r: &Rc, style: Style, c: &D2D1_COLOR_F, one_line: bool) {
        let Some(l) = self.t.lay_out(s, style, r.w + 0.5) else {
            return;
        };
        if one_line {
            self.t.one_line(&l);
        }
        self.put(&l, r.x, r.y, c);
    }

    /// One line in the middle of its box.
    fn middle(&self, s: &str, r: &Rc, style: Style, c: &D2D1_COLOR_F) {
        let Some(l) = self.t.lay_out(s, style, r.w) else {
            return;
        };
        self.t.one_line(&l);
        // SAFETY: as above.
        let _ = unsafe { l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) };
        self.put(&l, r.x, r.y + (r.h - line_height(style)) / 2.0, c);
    }

    fn put(
        &self,
        l: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout,
        x: f32,
        y: f32,
        c: &D2D1_COLOR_F,
    ) {
        // SAFETY: as above.
        unsafe {
            self.s.target.DrawTextLayout(
                Vector2 { X: x, Y: y },
                l,
                self.ink(c),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }
}

fn rounded(r: &Rc, radius: f32, inset: f32) -> D2D1_ROUNDED_RECT {
    let radius = (radius - inset).max(0.0);
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: r.x + inset,
            top: r.y + inset,
            right: r.x + r.w - inset,
            bottom: r.y + r.h - inset,
        },
        radiusX: radius,
        radiusY: radius,
    }
}
