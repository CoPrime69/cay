//! The device objects behind one frame: Direct3D 11 for the swap chain, DirectComposition to put it
//! on the window with real transparency, Direct2D and DirectWrite to draw. All of it lives on the UI
//! thread, and a frame that fails drops the lot so the next one starts clean.

use std::cell::Cell;

use cay_platform::{PlatformError, Result};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::core::Interface;

use crate::error::from_hresult;

/// More than any canvas: a new buffer holds nothing yet, so all of it is cleared.
const EVERYTHING: (f32, f32) = (4096.0, 4096.0);

/// One window's drawing objects. The swap chain has the island's largest size at this DPI, so a
/// height change only moves the window's edge.
pub(super) struct Gfx {
    pub dc: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    pub dpi: u32,
    /// The half width and the height the last two frames drew in, one per buffer.
    drawn: Cell<[(f32, f32); 2]>,
}

/// Windows' software rasterizer, on every PC. A hardware device on any adapter makes a hybrid laptop's
/// swap chain load the discrete GPU's driver and wake that GPU; this one costs about 3 MB of private
/// memory against about 60, and a first frame of about 60 ms against about 490 (measured,
/// docs/architecture.md, "Island"). The island is small and redraws rarely, so the CPU does it easily.
fn device() -> Result<ID3D11Device> {
    let mut device = None;
    // SAFETY: `device` is a valid out-pointer.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .map_err(from_hresult)?;
    device.ok_or(PlatformError::Unsupported)
}

impl Gfx {
    pub fn new(hwnd: HWND, width: u32, height: u32, dpi: u32) -> Result<Gfx> {
        let d3d = device()?;
        let dxgi: IDXGIDevice = d3d.cast().map_err(from_hresult)?;
        // SAFETY: every call takes live interfaces and fully initialised descriptions, and returns
        // new interfaces or an error.
        unsafe {
            let adapter = dxgi.GetAdapter().map_err(from_hresult)?;
            let factory: IDXGIFactory2 = adapter.GetParent().map_err(from_hresult)?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = factory
                .CreateSwapChainForComposition(&d3d, &desc, None)
                .map_err(from_hresult)?;
            let d2d: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(from_hresult)?;
            let d2d_device = d2d.CreateDevice(&dxgi).map_err(from_hresult)?;
            let dc = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(from_hresult)?;
            dc.SetDpi(dpi as f32, dpi as f32);
            let dcomp: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi).map_err(from_hresult)?;
            let target = dcomp
                .CreateTargetForHwnd(hwnd, true)
                .map_err(from_hresult)?;
            let visual = dcomp.CreateVisual().map_err(from_hresult)?;
            visual.SetContent(&swap).map_err(from_hresult)?;
            target.SetRoot(&visual).map_err(from_hresult)?;
            dcomp.Commit().map_err(from_hresult)?;
            Ok(Gfx {
                dc,
                swap,
                dcomp,
                _target: target,
                _visual: visual,
                dpi,
                drawn: Cell::new([EVERYTHING; 2]),
            })
        }
    }

    /// Runs `paint` on the next buffer and shows it, without waiting for the display. It draws only
    /// within `half` of `middle` and down to `height`, and clears only what this buffer had besides,
    /// since the CPU pays for every pixel.
    pub fn frame(
        &self,
        (middle, half, height): (f32, f32, f32),
        paint: impl FnOnce(&ID2D1DeviceContext),
    ) -> Result<()> {
        let [older, newer] = self.drawn.get();
        self.drawn.set([newer, (half, height)]);
        let half = half.max(older.0).max(newer.0);
        let clip = D2D_RECT_F {
            left: (middle - half).floor(),
            top: 0.0,
            right: (middle + half).ceil(),
            bottom: height.max(older.1).max(newer.1).ceil(),
        };
        // SAFETY: the buffer and the bitmap over it live until the target is cleared below; the swap
        // chain's own format is what the bitmap's properties name.
        unsafe {
            let surface: IDXGISurface = self.swap.GetBuffer(0).map_err(from_hresult)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi as f32,
                dpiY: self.dpi as f32,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bitmap = self
                .dc
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))
                .map_err(from_hresult)?;
            self.dc.SetTarget(&bitmap);
            self.dc.BeginDraw();
            self.dc
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            self.dc.Clear(Some(&D2D1_COLOR_F::default()));
            paint(&self.dc);
            self.dc.PopAxisAlignedClip();
            let ended = self.dc.EndDraw(None, None);
            self.dc.SetTarget(None);
            ended.map_err(from_hresult)?;
            self.swap
                .Present(0, DXGI_PRESENT(0))
                .ok()
                .map_err(from_hresult)?;
            self.dcomp.Commit().map_err(from_hresult)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hardware device, even on the integrated adapter, makes DXGI load the discrete GPU's driver
    /// and wake that GPU on a hybrid laptop. Windows' software rasterizer is vendor 0x1414, device 0x8c.
    #[test]
    fn the_device_touches_no_gpu() {
        let dxgi: IDXGIDevice = device().unwrap().cast().unwrap();
        // SAFETY: both take a live interface.
        let desc = unsafe { dxgi.GetAdapter().unwrap().GetDesc().unwrap() };
        assert_eq!((desc.VendorId, desc.DeviceId), (0x1414, 0x8c));
    }
}
