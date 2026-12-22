//! The island's look: colours, type and how each laid-out item is painted. A redesign changes this
//! file, `layout`, `motion` and `companion`, and nothing that decides behaviour.

use std::mem::size_of;

use cay_platform::{ControlId, Icon, PlatformError, Result};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT,
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, ID2D1DeviceContext, ID2D1Factory, ID2D1GradientStopCollection,
    ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_ISOLATED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory5, IDWriteFontCollection1, IDWriteInMemoryFontFileLoader, IDWriteTextFormat,
    IDWriteTextLayout, IDWriteTextLayout1,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW,
};
use windows::core::{BOOL, Interface, w};
use windows_numerics::{Matrix3x2, Vector2};

use super::companion::Face;
use super::layout::{Ink, Item, Kind, Layout, Measure, Rc, Style, TROUBLE_H};
use super::motion::{BOX, Pose};
use super::waveform;
use crate::error::from_hresult;

/// The canvas the island moves in: its largest size and a little over, for a spring that overshoots.
pub const CANVAS_W: f32 = 400.0;
pub const CANVAS_H: f32 = 372.0;

/// The bottom corners; the top ones are beyond the screen's edge.
const CORNER: f32 = 22.0;
pub(super) const BUTTON_CORNER: f32 = 10.0;
const PANEL_CORNER: f32 = 12.0;
const SMALL_CORNER: f32 = 6.0;
const STROKE: f32 = 2.0;
/// The focus ring's width, also in high contrast.
const RING: f32 = 2.0;
/// The width of the light that crosses the Thinking island.
const BAND: f32 = 120.0;
/// How far the light behind the companion reaches, in companion boxes.
const GLOW: f32 = 1.1;

/// The colours of one frame.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    panel: D2D1_COLOR_F,
    rim: D2D1_COLOR_F,
    rule: D2D1_COLOR_F,
    raised: D2D1_COLOR_F,
    control: D2D1_COLOR_F,
    hot: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    soft: D2D1_COLOR_F,
    meta: D2D1_COLOR_F,
    faint: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    hot_accent: D2D1_COLOR_F,
    on_accent: D2D1_COLOR_F,
    ask: D2D1_COLOR_F,
    good: D2D1_COLOR_F,
    bad: D2D1_COLOR_F,
    border: f32,
    /// High contrast: only the system's colours, and nothing see-through.
    system: bool,
}

impl Palette {
    fn ink(&self, i: Ink) -> D2D1_COLOR_F {
        match i {
            Ink::Text => self.text,
            Ink::Soft => self.soft,
            Ink::Meta => self.meta,
            Ink::Faint => self.faint,
            Ink::Accent => self.accent,
            Ink::Ask => self.ask,
            Ink::Good => self.good,
            Ink::Bad => self.bad,
        }
    }
}

pub(super) const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a,
    }
}

/// `COLORREF` is 0x00BBGGRR.
pub(super) fn sys(index: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> D2D1_COLOR_F {
    // SAFETY: only reads a system colour.
    let c = unsafe { GetSysColor(index) };
    rgba(((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff), 1.0)
}

pub(super) fn high_contrast() -> bool {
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

/// Whether Windows' "Animation effects" are off.
pub(super) fn reduced_motion() -> bool {
    let mut on = BOOL(1);
    // SAFETY: `on` is valid for writing, as this call requires.
    let got = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    got.is_ok() && !on.as_bool()
}

/// Read when the island draws after a settings change. It is black in the light theme too, like the
/// edge of the screen it hangs from.
pub(super) fn palette() -> Palette {
    if high_contrast() {
        let (window, text) = (sys(COLOR_WINDOW), sys(COLOR_WINDOWTEXT));
        let (accent, on_accent) = (sys(COLOR_HIGHLIGHT), sys(COLOR_HIGHLIGHTTEXT));
        return Palette {
            panel: window,
            rim: text,
            rule: text,
            raised: window,
            control: window,
            hot: window,
            text,
            soft: text,
            meta: text,
            faint: text,
            accent,
            hot_accent: accent,
            on_accent,
            ask: text,
            good: text,
            bad: text,
            border: 2.0,
            system: true,
        };
    }
    Palette {
        panel: rgba(0x0E0D0C, 1.0),
        rim: rgba(0xFFFFFF, 0.08),
        rule: rgba(0x222120, 1.0),
        raised: rgba(0x1A1918, 1.0),
        control: rgba(0x2A2928, 1.0),
        hot: rgba(0x353433, 1.0),
        text: rgba(0xF3F3F3, 1.0),
        soft: rgba(0xC9C9C9, 1.0),
        meta: rgba(0xA8A8A8, 1.0),
        faint: rgba(0x8C8C8C, 1.0),
        accent: rgba(0x00DACE, 1.0),
        hot_accent: rgba(0x62E3D8, 1.0),
        on_accent: rgba(0x0E0D0C, 1.0),
        ask: rgba(0xE6C14A, 1.0),
        good: rgba(0x5BD68A, 1.0),
        bad: rgba(0xF07A6E, 1.0),
        border: 1.0,
        system: false,
    }
}

/// Urbanist (OFL 1.1), the Latin part of the variable font. Windows' own fonts cover the rest.
static URBANIST: &[u8] = include_bytes!("../../assets/urbanist.ttf");

const STYLES: [Style; 10] = [
    Style::Body,
    Style::Lead,
    Style::Small,
    Style::Title,
    Style::Heard,
    Style::Label,
    Style::Button,
    Style::Primary,
    Style::Heading,
    Style::Section,
];

/// A style's weight, size and line height.
fn spec(style: Style) -> (DWRITE_FONT_WEIGHT, f32, f32) {
    match style {
        Style::Body => (DWRITE_FONT_WEIGHT_NORMAL, 14.0, 20.0),
        Style::Lead => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0, 20.0),
        Style::Small => (DWRITE_FONT_WEIGHT_NORMAL, 12.0, 16.0),
        Style::Title => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 16.0, 22.0),
        Style::Heard => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 18.0, 24.0),
        Style::Label => (DWRITE_FONT_WEIGHT_BOLD, 11.0, 15.0),
        Style::Button => (DWRITE_FONT_WEIGHT_MEDIUM, 14.0, 20.0),
        Style::Primary => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0, 20.0),
        Style::Heading => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 26.0, 33.0),
        Style::Section => (DWRITE_FONT_WEIGHT_SEMI_BOLD, 12.0, 16.0),
    }
}

pub(super) fn line_height(style: Style) -> f32 {
    spec(style).2
}

/// Urbanist's ascent and descent, as parts of its size.
const ASCENT: f32 = 0.95;
const DESCENT: f32 = 0.25;

/// DirectWrite's factory, the font and a format for each style.
pub(super) struct Type {
    factory: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
    formats: [IDWriteTextFormat; 10],
}

impl Type {
    pub fn new() -> Result<Type> {
        // SAFETY: each call returns a new interface or an error, and the names are static.
        unsafe {
            // Not the shared factory: the loader is registered with this one and goes with it.
            let factory: IDWriteFactory5 =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED).map_err(from_hresult)?;
            let loader = factory
                .CreateInMemoryFontFileLoader()
                .map_err(from_hresult)?;
            factory
                .RegisterFontFileLoader(&loader)
                .map_err(from_hresult)?;
            let fonts = collection(&factory, &loader)?;
            let made = STYLES
                .iter()
                .map(|s| format(&factory, &fonts, *s))
                .collect::<Result<Vec<_>>>()?;
            Ok(Type {
                factory,
                loader,
                formats: made.try_into().map_err(|_| PlatformError::Unsupported)?,
            })
        }
    }

    pub(super) fn lay_out(
        &self,
        text: &str,
        style: Style,
        width: f32,
    ) -> Option<IDWriteTextLayout> {
        let label = style == Style::Label;
        let wide: Vec<u16> = if label {
            text.to_uppercase().encode_utf16().collect()
        } else {
            text.encode_utf16().collect()
        };
        let format = &self.formats[STYLES.iter().position(|s| *s == style)?];
        // SAFETY: `wide` outlives the call, and the format is alive.
        unsafe {
            let l = self
                .factory
                .CreateTextLayout(&wide, format, width.max(0.0), f32::MAX)
                .ok()?;
            if label && let Ok(spaced) = l.cast::<IDWriteTextLayout1>() {
                let all = DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: wide.len() as u32,
                };
                let _ = spaced.SetCharacterSpacing(0.0, 1.2, 0.0, all);
            }
            Some(l)
        }
    }

    /// One line that ends in "…" where it runs out of room.
    pub(super) fn one_line(&self, l: &IDWriteTextLayout) {
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        // SAFETY: live interfaces; `trim` lives for the call.
        unsafe {
            let _ = l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(sign) = self.factory.CreateEllipsisTrimmingSign(l) {
                let _ = l.SetTrimming(&trim, &sign);
            }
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

impl Drop for Type {
    fn drop(&mut self) {
        // SAFETY: it was registered with this factory when both were made.
        let _ = unsafe { self.factory.UnregisterFontFileLoader(&self.loader) };
    }
}

fn collection(
    factory: &IDWriteFactory5,
    loader: &IDWriteInMemoryFontFileLoader,
) -> Result<IDWriteFontCollection1> {
    // SAFETY: the bytes are static and their length is their own; the rest are live interfaces.
    unsafe {
        let file = loader
            .CreateInMemoryFontFileReference(
                factory,
                URBANIST.as_ptr().cast(),
                URBANIST.len() as u32,
                None,
            )
            .map_err(from_hresult)?;
        let set = factory.CreateFontSetBuilder().map_err(from_hresult)?;
        set.AddFontFile(&file).map_err(from_hresult)?;
        let set = set.CreateFontSet().map_err(from_hresult)?;
        factory
            .CreateFontCollectionFromFontSet(&set)
            .map_err(from_hresult)
    }
}

fn format(
    factory: &IDWriteFactory5,
    fonts: &IDWriteFontCollection1,
    style: Style,
) -> Result<IDWriteTextFormat> {
    let (weight, size, line) = spec(style);
    let baseline = (line - (ASCENT + DESCENT) * size) / 2.0 + ASCENT * size;
    // SAFETY: live interfaces and static names.
    unsafe {
        let f = factory
            .CreateTextFormat(
                w!("Urbanist"),
                fonts,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )
            .map_err(from_hresult)?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)
            .map_err(from_hresult)?;
        f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, baseline)
            .map_err(from_hresult)?;
        Ok(f)
    }
}

impl Measure for Type {
    fn height(&mut self, text: &str, style: Style, width: f32) -> f32 {
        self.metrics(text, style, width).height.ceil()
    }

    fn width(&mut self, text: &str, style: Style) -> f32 {
        self.metrics(text, style, CANVAS_W)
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
        (x, y, spec(style).1 + 2.0)
    }
}

/// One view's content and how far it is scrolled.
pub(super) struct Content<'a> {
    pub layout: &'a Layout,
    pub scroll: f32,
}

/// One frame: the shape and companion where the springs have them, what shows now and what showed
/// before it, and the control under the pointer.
pub(super) struct Frame<'a> {
    pub now: Content<'a>,
    pub old: Option<Content<'a>>,
    pub pose: &'a Pose,
    pub hot: Option<ControlId>,
    /// The control the keyboard moved to.
    pub ring: Option<ControlId>,
}

/// Paints one frame on the canvas, whose top edge is the screen's.
pub(super) fn paint(dc: &ID2D1DeviceContext, t: &Type, f: &Frame, c: &Palette) {
    let pose = f.pose;
    if pose.height <= 0.5 || pose.opacity <= 0.0 {
        return;
    }
    let Some(p) = Painter::new(dc, t, c, f) else {
        return;
    };
    let left = (CANVAS_W - pose.width) / 2.0;
    let shape = D2D_RECT_F {
        left,
        top: -2.0 * CORNER,
        right: left + pose.width,
        bottom: pose.height,
    };
    let radius = CORNER.min(pose.height / 2.0);
    let faded = pose.opacity < 1.0;
    if faded {
        let layer = D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: CANVAS_W,
                bottom: CANVAS_H,
            },
            maskTransform: Matrix3x2::identity(),
            opacity: pose.opacity,
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
            ..Default::default()
        };
        // SAFETY: balanced by the pop below, inside the same draw.
        unsafe { (**dc).PushLayer(&layer, None) };
    }
    p.round(shape, radius, &c.panel, 1.0);
    if let Some(at) = pose.shimmer.filter(|_| !c.system) {
        p.shimmer(shape, radius, left - BAND + (pose.width + BAND) * at);
    }
    if !c.system {
        p.glow(shape, radius, left);
    }
    p.edge(shape, radius, c.border, 1.0);
    // What is in the island keeps clear of its bottom corners, so a plain rectangle is clip enough.
    // SAFETY: balanced by the pop below, inside the same draw.
    unsafe { dc.PushAxisAlignedClip(&shape, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    if let Some(old) = f.old.as_ref().filter(|_| pose.old > 0.0) {
        p.content(old, pose.old, 0.0);
    }
    if pose.content > 0.0 {
        p.content(&f.now, pose.content, pose.rise);
        p.ring(&f.now, pose.content, pose.rise);
    }
    p.companion(left);
    // SAFETY: pops the clip pushed above, and the layer if there is one.
    unsafe {
        dc.PopAxisAlignedClip();
        if faded {
            dc.PopLayer();
        }
    }
}

fn at(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn clear(c: &D2D1_COLOR_F, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a, ..*c }
}

fn rect(r: &Rc) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

/// What text does where it meets the end of its line.
#[derive(Clone, Copy)]
enum Fit {
    Wrap,
    OneLine,
    /// One line in the middle of its box.
    Middle,
}

/// What painting one frame needs. Every method is called between `BeginDraw` and `EndDraw`, with
/// interfaces the painter keeps alive, and passes only pointers that live for their call; the safety
/// comments in it say "as above" for that.
struct Painter<'a> {
    dc: &'a ID2D1DeviceContext,
    t: &'a Type,
    c: &'a Palette,
    frame: &'a Frame<'a>,
    factory: ID2D1Factory,
    brush: ID2D1SolidColorBrush,
    round_ends: ID2D1StrokeStyle,
}

impl<'a> Painter<'a> {
    fn new(
        dc: &'a ID2D1DeviceContext,
        t: &'a Type,
        c: &'a Palette,
        frame: &'a Frame<'a>,
    ) -> Option<Self> {
        let ends = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            ..Default::default()
        };
        // SAFETY: as above.
        unsafe {
            let factory = dc.GetFactory().ok()?;
            Some(Painter {
                dc,
                t,
                c,
                frame,
                brush: dc.CreateSolidColorBrush(&c.panel, None).ok()?,
                round_ends: factory.CreateStrokeStyle(&ends, None).ok()?,
                factory,
            })
        }
    }

    fn ink(&self, color: &D2D1_COLOR_F, opacity: f32) -> &ID2D1SolidColorBrush {
        // SAFETY: as above.
        unsafe {
            self.brush.SetColor(color);
            self.brush.SetOpacity(opacity);
        }
        &self.brush
    }

    fn round(&self, r: D2D_RECT_F, radius: f32, color: &D2D1_COLOR_F, opacity: f32) {
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: as above.
        unsafe {
            self.dc
                .FillRoundedRectangle(&shape, self.ink(color, opacity));
        }
    }

    /// A button, an option or a card's panel. With only the system's colours to use, an edge is what
    /// tells one from the island behind it.
    fn surface(&self, r: &Rc, radius: f32, color: &D2D1_COLOR_F, opacity: f32) {
        self.round(rect(r), radius, color, opacity);
        if self.c.system {
            self.edge(rect(r), radius, 1.0, opacity);
        }
    }

    fn edge(&self, r: D2D_RECT_F, radius: f32, width: f32, opacity: f32) {
        let half = width / 2.0;
        let shape = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.left + half,
                top: r.top + half,
                right: r.right - half,
                bottom: r.bottom - half,
            },
            radiusX: radius - half,
            radiusY: radius - half,
        };
        let brush = self.ink(&self.c.rim, opacity);
        // SAFETY: as above.
        unsafe { self.dc.DrawRoundedRectangle(&shape, brush, width, None) };
    }

    fn stops(&self, stops: &[(f32, D2D1_COLOR_F)]) -> Option<ID2D1GradientStopCollection> {
        let stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|(position, color)| D2D1_GRADIENT_STOP {
                position: *position,
                color: *color,
            })
            .collect();
        // The plain call, not the device context's newer one of the same name.
        let target: &ID2D1RenderTarget = self.dc;
        // SAFETY: as above.
        unsafe {
            target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
        }
        .ok()
    }

    /// A soft band of light crossing the island, its left edge at `x`.
    fn shimmer(&self, r: D2D_RECT_F, radius: f32, x: f32) {
        let white = rgba(0xFFFFFF, 0.0);
        let Some(stops) = self.stops(&[(0.0, white), (0.5, clear(&white, 0.1)), (1.0, white)])
        else {
            return;
        };
        let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: at(x, 0.0),
            endPoint: at(x + BAND, 0.0),
        };
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: as above.
        unsafe {
            if let Ok(brush) = self.dc.CreateLinearGradientBrush(&line, None, &stops) {
                self.dc.FillRoundedRectangle(&shape, &brush);
            }
        }
    }

    /// One view's items, `rise` below their place. The body is clipped to its view and scrolled.
    fn content(&self, content: &Content, opacity: f32, rise: f32) {
        let l = content.layout;
        let left = (CANVAS_W - l.width) / 2.0;
        // SAFETY: as above; the transform is put back at the end and the clip is balanced.
        unsafe {
            self.dc.SetTransform(&Matrix3x2::translation(left, rise));
            for i in l.header.iter().chain(&l.footer) {
                self.item(i, opacity);
            }
            let clip = D2D_RECT_F {
                left: 0.0,
                top: l.body_top,
                right: l.width,
                bottom: l.body_top + l.body_view,
            };
            self.dc
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let down = rise + l.body_top - content.scroll;
            self.dc.SetTransform(&Matrix3x2::translation(left, down));
            for i in &l.body {
                let y = i.at.y - content.scroll;
                if y < l.body_view && y + i.at.h > 0.0 {
                    self.item(i, opacity);
                }
            }
            self.dc.PopAxisAlignedClip();
            self.dc.SetTransform(&Matrix3x2::identity());
        }
    }

    /// The ring around the control with the keyboard, a gap away from it so it also shows around the
    /// accent's own button. In high contrast the text's colour is the one sure to show.
    fn ring(&self, content: &Content, opacity: f32, rise: f32) {
        let l = content.layout;
        let Some((r, corner, clip)) = self.frame.ring.and_then(|id| l.ring(id, content.scroll))
        else {
            return;
        };
        let left = (CANVAS_W - l.width) / 2.0;
        let half = RING / 2.0;
        let shape = D2D1_ROUNDED_RECT {
            rect: rect(&Rc {
                x: r.x + half,
                y: r.y + half,
                w: r.w - RING,
                h: r.h - RING,
            }),
            radiusX: corner - half,
            radiusY: corner - half,
        };
        let color = if self.c.system {
            &self.c.text
        } else {
            &self.c.hot_accent
        };
        let brush = self.ink(color, opacity);
        // SAFETY: as above; the clip is balanced and the transform is put back.
        unsafe {
            self.dc.SetTransform(&Matrix3x2::translation(left, rise));
            self.dc
                .PushAxisAlignedClip(&rect(&clip), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.dc.DrawRoundedRectangle(&shape, brush, RING, None);
            self.dc.PopAxisAlignedClip();
            self.dc.SetTransform(&Matrix3x2::identity());
        }
    }

    fn text(&self, s: &str, r: &Rc, style: Style, color: &D2D1_COLOR_F, o: f32, fit: Fit) {
        let Some(l) = self.t.lay_out(s, style, r.w) else {
            return;
        };
        let mut y = r.y;
        match fit {
            Fit::Wrap => {}
            Fit::OneLine => self.t.one_line(&l),
            Fit::Middle => {
                self.t.one_line(&l);
                // SAFETY: as above.
                let _ = unsafe { l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) };
                y += (r.h - spec(style).2) / 2.0;
            }
        }
        let brush = self.ink(color, o);
        // SAFETY: as above.
        unsafe {
            self.dc.DrawTextLayout(
                at(r.x, y),
                &l,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    fn line(&self, points: &[(f32, f32)], color: &D2D1_COLOR_F, width: f32, o: f32) {
        let brush = self.ink(color, o);
        for p in points.windows(2) {
            let (a, b) = (at(p[0].0, p[0].1), at(p[1].0, p[1].1));
            // SAFETY: as above.
            unsafe { self.dc.DrawLine(a, b, brush, width, &self.round_ends) };
        }
    }

    /// Strokes part of a circle, clockwise from `turn.0` by `turn.1`, both in whole turns.
    fn arc(&self, mid: (f32, f32), r: f32, turn: (f32, f32), color: &D2D1_COLOR_F, w: f32, o: f32) {
        let on = |turn: f32| {
            let a = turn * std::f32::consts::TAU;
            at(mid.0 + r * a.cos(), mid.1 + r * a.sin())
        };
        let part = D2D1_ARC_SEGMENT {
            point: on(turn.0 + turn.1),
            size: D2D_SIZE_F {
                width: r,
                height: r,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if turn.1 > 0.5 {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            },
        };
        // SAFETY: as above; the sink is closed before the geometry is used.
        unsafe {
            let Ok(path) = self.factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = path.Open() else {
                return;
            };
            sink.BeginFigure(on(turn.0), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&part);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                self.dc
                    .DrawGeometry(&path, self.ink(color, o), w, &self.round_ends);
            }
        }
    }

    fn item(&self, i: &Item, o: f32) {
        let c = self.c;
        let r = &i.at;
        let hot = |id: &ControlId| self.frame.hot == Some(*id);
        match &i.kind {
            Kind::Text {
                text,
                style,
                ink,
                one_line,
            } => {
                let fit = if *one_line { Fit::OneLine } else { Fit::Wrap };
                self.text(text, r, *style, &c.ink(*ink), o, fit);
            }
            Kind::Icon(icon) => self.icon(icon, r, o),
            Kind::Panel => self.surface(r, PANEL_CORNER, &c.raised, o),
            Kind::Rule => self.round(rect(r), 0.0, &c.rule, o),
            Kind::Button { id, label, primary } => {
                let (fill, ink, style) = match (primary, hot(id)) {
                    (true, false) => (&c.accent, &c.on_accent, Style::Primary),
                    (true, true) => (&c.hot_accent, &c.on_accent, Style::Primary),
                    (false, false) => (&c.control, &c.text, Style::Button),
                    (false, true) => (&c.hot, &c.text, Style::Button),
                };
                self.surface(r, BUTTON_CORNER, fill, o);
                let inner = Rc {
                    x: r.x + 8.0,
                    w: r.w - 16.0,
                    ..*r
                };
                self.text(label, &inner, style, ink, o, Fit::Middle);
            }
            Kind::Status {
                id,
                label,
                dot: ink,
                w,
            } => {
                if hot(id) {
                    self.round(rect(r), TROUBLE_H / 2.0, &c.raised, o);
                }
                let r = &Rc {
                    x: r.x + (r.w - w) / 2.0,
                    w: *w,
                    h: TROUBLE_H,
                    ..*r
                };
                let dot = Rc {
                    x: r.x + 10.0,
                    y: r.y + r.h / 2.0 - 3.0,
                    w: 6.0,
                    h: 6.0,
                };
                self.round(rect(&dot), 3.0, &c.ink(*ink), o);
                let words = Rc {
                    x: r.x + 22.0,
                    w: r.w - 22.0,
                    ..*r
                };
                self.text(label, &words, Style::Small, &c.meta, o, Fit::Middle);
            }
            Kind::Send(id) => {
                let fill = if hot(id) { &c.hot_accent } else { &c.accent };
                self.round(rect(r), r.w / 2.0, fill, o);
                let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let ink = &c.on_accent;
                self.line(&[(x, y + 5.0), (x, y - 5.0)], ink, STROKE, o);
                let head = [(x - 4.0, y - 1.0), (x, y - 5.0), (x + 4.0, y - 1.0)];
                self.line(&head, ink, STROKE, o);
            }
            Kind::Mic(id) => {
                let (fill, ink) = if hot(id) {
                    (&c.control, &c.text)
                } else {
                    (&c.raised, &c.soft)
                };
                self.round(rect(r), r.w / 2.0, fill, o);
                let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let head = Rc {
                    x: x - 2.5,
                    y: y - 8.0,
                    w: 5.0,
                    h: 9.0,
                };
                self.round(rect(&head), 2.5, ink, o);
                let cup = [
                    (-5.0, -1.0),
                    (-4.2, 1.8),
                    (-2.2, 3.6),
                    (0.0, 4.2),
                    (2.2, 3.6),
                    (4.2, 1.8),
                    (5.0, -1.0),
                ];
                self.line(&cup.map(|(a, b)| (x + a, y + b)), ink, STROKE, o);
                self.line(&[(x, y + 4.2), (x, y + 7.5)], ink, STROKE, o);
            }
            Kind::Option { id, n, label, on } => {
                let fill = if hot(id) { &c.control } else { &c.raised };
                self.surface(r, BUTTON_CORNER, fill, o);
                let key = Rc {
                    x: r.x + 10.0,
                    y: r.y + (r.h - 20.0) / 2.0,
                    w: 20.0,
                    h: 20.0,
                };
                self.surface(&key, SMALL_CORNER, &c.hot, o);
                let ink = if hot(id) { &c.accent } else { &c.meta };
                if *on {
                    let mark = [(5.0, 10.5), (8.5, 14.0), (15.0, 6.5)];
                    let mark = mark.map(|(x, y)| (key.x + x, key.y + y));
                    self.line(&mark, &c.accent, STROKE, o);
                } else {
                    self.text(&n.to_string(), &key, Style::Small, ink, o, Fit::Middle);
                }
                let words = Rc {
                    x: r.x + 40.0,
                    y: r.y + 8.0,
                    w: r.w - 50.0,
                    h: r.h,
                };
                self.text(label, &words, Style::Body, &c.text, o, Fit::Wrap);
            }
            Kind::Number(n) => {
                self.surface(r, r.w / 2.0, &c.control, o);
                self.text(&n.to_string(), r, Style::Small, &c.ask, o, Fit::Middle);
            }
            Kind::Tick => {
                let mark = [(3.0, 8.5), (6.5, 12.0), (13.0, 4.5)];
                let mark = mark.map(|(x, y)| (r.x + x, r.y + y));
                self.line(&mark, &c.accent, STROKE, o);
            }
            Kind::Spinner => {
                let mid = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let turn = (self.frame.pose.clock / 0.9).fract();
                self.arc(mid, 5.5, (turn, 0.7), &c.accent, STROKE, o);
            }
            Kind::Dot => {
                let small = D2D_RECT_F {
                    left: r.x + r.w / 2.0 - 3.0,
                    top: r.y + r.h / 2.0 - 3.0,
                    right: r.x + r.w / 2.0 + 3.0,
                    bottom: r.y + r.h / 2.0 + 3.0,
                };
                self.round(small, 3.0, &c.faint, o);
            }
            // The keyboard has left the text.
            Kind::Caret if self.frame.ring.is_some() => {}
            Kind::Caret => self.round(rect(r), 0.0, &c.accent, o),
            Kind::Bar(from_middle) => {
                let bar = waveform::bar(r, self.frame.pose.wave[*from_middle]);
                self.round(rect(&bar), bar.w / 2.0, &c.accent, o);
            }
        }
    }

    fn icon(&self, icon: &Icon, r: &Rc, o: f32) {
        let (size, bgra) = match icon {
            Icon::Letter(letter) => {
                self.surface(r, SMALL_CORNER, &self.c.control, o);
                let upper: String = letter.to_uppercase().collect();
                let ink = if self.c.system {
                    &self.c.text
                } else {
                    &self.c.accent
                };
                self.text(&upper, r, Style::Small, ink, o, Fit::Middle);
                return;
            }
            Icon::Pixels { size, bgra } => (*size, bgra),
        };
        if bgra.len() < (size as usize) * (size as usize) * 4 {
            return;
        }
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
            width: size,
            height: size,
        };
        // SAFETY: `bgra` holds `size * size` pixels of four bytes, checked above.
        unsafe {
            if let Ok(bitmap) =
                self.dc
                    .CreateBitmap(extent, Some(bgra.as_ptr().cast()), size * 4, &props)
            {
                self.dc.DrawBitmap(
                    &bitmap,
                    Some(&rect(r)),
                    o,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                );
            }
        }
    }

    /// The companion. It never fades with the content: it stays, and its face changes.
    fn companion(&self, left: f32) {
        let pose = self.frame.pose;
        let face = &pose.face;
        let (x, y) = (left + pose.x + BOX / 2.0, pose.y + BOX / 2.0);
        let [r, g, b] = face.color;
        let color = if self.c.system {
            self.c.text
        } else {
            D2D1_COLOR_F { r, g, b, a: 1.0 }
        };
        // The face is drawn in a box 48 wide and 40 high, as wide as the companion's own.
        let k = BOX / 48.0 * pose.scale;
        let place = Matrix3x2 {
            M11: k,
            M12: 0.0,
            M21: 0.0,
            M22: k,
            M31: x - 24.0 * k,
            M32: y - 20.0 * k,
        };
        // SAFETY: as above; the transform is put back.
        unsafe {
            self.dc.SetTransform(&place);
            if let Some(body) = self.body(face) {
                self.dc.FillGeometry(&body, self.ink(&color, 1.0), None);
            }
            self.features(face);
            self.dc.SetTransform(&Matrix3x2::identity());
        }
    }

    /// The light behind the companion, on the island's whole shape so it ends where that does.
    fn glow(&self, r: D2D_RECT_F, corner: f32, left: f32) {
        let pose = self.frame.pose;
        let face = &pose.face;
        let radius = GLOW * BOX * pose.scale;
        let shape = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: corner,
            radiusY: corner,
        };
        let [r, g, b] = face.color;
        let light = |part: f32| D2D1_COLOR_F {
            r,
            g,
            b,
            a: face.glow * part,
        };
        let Some(stops) = self.stops(&[(0.0, light(1.0)), (0.45, light(0.45)), (1.0, light(0.0))])
        else {
            return;
        };
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: at(left + pose.x + BOX / 2.0, pose.y + BOX / 2.0),
            gradientOriginOffset: at(0.0, 0.0),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: as above.
        unsafe {
            if let Ok(brush) = self.dc.CreateRadialGradientBrush(&props, None, &stops) {
                self.dc.FillRoundedRectangle(&shape, &brush);
            }
        }
    }

    fn body(&self, face: &Face) -> Option<ID2D1PathGeometry> {
        let p = face.body.map(|(x, y)| at(x, y));
        // SAFETY: as above; the sink is closed before the geometry is used.
        unsafe {
            let path = self.factory.CreatePathGeometry().ok()?;
            let sink = path.Open().ok()?;
            sink.BeginFigure(p[0], D2D1_FIGURE_BEGIN_FILLED);
            for c in p[1..].as_chunks::<3>().0 {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: c[0],
                    point2: c[1],
                    point3: c[2],
                });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
            Some(path)
        }
    }

    /// Eyes and mouth, in the island's own colour so they look cut out.
    fn features(&self, face: &Face) {
        let ink = &self.c.panel;
        let (w, h) = (face.eye.0, (face.eye.1 * face.open).max(1.0));
        for x in [17.0, 31.0] {
            let (x, y) = (x + face.look.0, 22.0 + face.look.1);
            if face.happy < 1.0 {
                let eye = D2D_RECT_F {
                    left: x - w / 2.0,
                    top: y - h / 2.0,
                    right: x + w / 2.0,
                    bottom: y + h / 2.0,
                };
                self.round(eye, w.min(h) / 2.0, ink, 1.0 - face.happy);
            }
            if face.happy > 0.0 {
                self.arc((x, y + 1.0), 2.6, (0.5, 0.5), ink, 1.9, face.happy);
            }
        }
        if face.mouth > 0.0 {
            let mouth = D2D_RECT_F {
                left: 20.0,
                top: 28.0,
                right: 28.0,
                bottom: 29.6,
            };
            self.round(mouth, 0.8, ink, face.mouth);
        }
    }
}
