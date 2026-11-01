//! The device objects behind one frame: Direct3D 11 for the swap chain, DirectComposition to put it
//! on the window with real transparency, Direct2D and DirectWrite to draw. All of it lives on the UI
//! thread, and a frame that fails drops the lot so the next one starts clean.

use cay_platform::{PlatformError, Result};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory,
    ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
};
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
    CreateDXGIFactory1, DXGI_GPU_PREFERENCE_MINIMUM_POWER, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGIFactory6, IDXGISurface, IDXGISwapChain1,
};
use windows::core::Interface;

use crate::error::from_hresult;

/// One window's drawing objects. The swap chain has the island's largest size at this DPI, so a
/// height change only moves the window's edge.
pub(super) struct Gfx {
    pub dc: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    pub dpi: u32,
}

/// The integrated GPU on a hybrid laptop, so the discrete one never wakes for the island.
fn low_power_adapter() -> Option<IDXGIAdapter> {
    // SAFETY: both only return new interfaces or an error.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().ok()?;
        factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
            .ok()
    }
}

fn device() -> Result<ID3D11Device> {
    let mut device = None;
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    // SAFETY: `device` is a valid out-pointer; an adapter needs the UNKNOWN driver type.
    let hardware = unsafe {
        match low_power_adapter() {
            Some(a) => D3D11CreateDevice(
                &a,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            ),
            None => D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            ),
        }
    };
    if hardware.is_err() {
        // SAFETY: as above; WARP is the software rasterizer, there on a machine with no usable GPU.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .map_err(from_hresult)?;
    }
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
            })
        }
    }

    /// Runs `paint` on the next buffer and shows it, without waiting for the display.
    pub fn frame(&self, paint: impl FnOnce(&ID2D1DeviceContext)) -> Result<()> {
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
            self.dc.Clear(Some(&D2D1_COLOR_F::default()));
            paint(&self.dc);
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
