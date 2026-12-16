//! An app's own icon, as the shell draws it. Read at run time; Cay ships none.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;

use cay_platform::{Icon, IconOf, PlatformError, Result};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    ExtractIconExW, IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_PIDL,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetIDListFromObject,
    SIIGBF_ICONONLY,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::error::from_hresult;
use crate::shell::{APPS_FOLDER, Sta};

/// Larger than any icon asked for.
const MOST: i32 = 256;

pub(crate) fn read(of: &IconOf, size: u32) -> Result<Icon> {
    let name = match of {
        IconOf::App(id) => HSTRING::from(format!("{APPS_FOLDER}\\{id}")),
        IconOf::File(path) => {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            // The shell draws a plain window for a program with no icon of its own.
            // SAFETY: `wide` is NUL-terminated and lives for the call, which here only counts.
            if unsafe { ExtractIconExW(PCWSTR(wide.as_ptr()), -1, None, None, 0) } == 0 {
                return Err(PlatformError::NotFound);
            }
            HSTRING::from(path.as_os_str())
        }
    };
    let side = size as i32;
    let _sta = Sta::enter();
    // SAFETY: the item lives only here, inside the apartment, and the bitmap is this call's to free.
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&name, None).map_err(from_hresult)?;
        if matches!(of, IconOf::App(_)) && is_blank(&item) {
            return Err(PlatformError::NotFound);
        }
        let bitmap = item
            .GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY)
            .map_err(from_hresult)?;
        let icon = pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        icon.ok_or(PlatformError::NotFound)
    }
}

/// Whether the shell has only its blank page for this, as it does for an app whose list entry has lost
/// its icon. The program itself can still have one.
fn is_blank(item: &IShellItemImageFactory) -> bool {
    let index = |path: PCWSTR, flags| {
        let mut info = SHFILEINFOW::default();
        // SAFETY: `path` is what `flags` says it is and lives for the call, and `info` is valid for
        // the size given.
        let got = unsafe {
            SHGetFileInfoW(
                path,
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut info),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_SYSICONINDEX | flags,
            )
        };
        (got != 0).then_some(info.iIcon)
    };
    // SAFETY: the list is this call's to free, and is not used after.
    let its = unsafe {
        let Ok(list) = SHGetIDListFromObject(item) else {
            return false;
        };
        let its = index(PCWSTR(list.cast_const().cast()), SHGFI_PIDL);
        CoTaskMemFree(Some(list.cast_const().cast()));
        its
    };
    // A name is enough for the second: no such file is looked for.
    its.is_some() && its == index(w!("a.no-such-type"), SHGFI_USEFILEATTRIBUTES)
}

/// The bitmap's pixels from the top row down. The caller keeps the bitmap.
fn pixels(bitmap: HBITMAP) -> Option<Icon> {
    let mut b = BITMAP::default();
    // SAFETY: `b` is valid for the size given.
    let read = unsafe {
        GetObjectW(
            bitmap.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut b).cast::<c_void>()),
        )
    };
    if read == 0 || b.bmWidth != b.bmHeight || !(1..=MOST).contains(&b.bmWidth) {
        return None;
    }
    let side = b.bmWidth as usize;
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: b.bmWidth,
            // Below zero: the top row first.
            biHeight: -b.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bgra = vec![0u8; side * side * 4];
    // SAFETY: `bgra` holds `side` rows of `side` pixels of four bytes, which is what `info` asks for.
    let rows = unsafe {
        let dc = GetDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            side as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        rows
    };
    if rows != b.bmHeight {
        return None;
    }
    premultiply(&mut bgra);
    Some(Icon::Pixels {
        size: side as u32,
        bgra: Arc::from(bgra),
    })
}

/// The shell gives most icons premultiplied and some not, and an old one has no alpha at all.
fn premultiply(bgra: &mut [u8]) {
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    if pixels.iter().all(|p| p[3] == 0) {
        for p in pixels {
            p[3] = 255;
        }
    } else if pixels.iter().any(|p| p[..3].iter().any(|c| *c > p[3])) {
        for p in pixels {
            let alpha = u16::from(p[3]);
            for c in &mut p[..3] {
                *c = (u16::from(*c) * alpha / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::premultiply;

    #[test]
    fn every_kind_of_alpha_comes_out_premultiplied() {
        let after = |mut p: [u8; 8]| {
            premultiply(&mut p);
            p
        };
        let ready = [10, 20, 30, 128, 0, 0, 0, 0];
        assert_eq!(after(ready), ready);
        assert_eq!(
            after([255, 0, 0, 128, 9, 9, 9, 255]),
            [128, 0, 0, 128, 9, 9, 9, 255]
        );
        assert_eq!(
            after([1, 2, 3, 0, 0, 0, 0, 0]),
            [1, 2, 3, 255, 0, 0, 0, 255]
        );
    }
}
