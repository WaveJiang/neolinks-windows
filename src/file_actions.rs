//! Native file actions. Copies the decoded still, independent of the viewport.
use crate::{photos::Pixels, strings::*, view::Action};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS, LCS_GM_IMAGES},
        System::{DataExchange::*, Memory::*},
        UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems},
    },
};

const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;

unsafe fn publish(hwnd: HWND, format: u32, size: usize, write: impl FnOnce(&mut [u8])) -> bool {
    // Prepare the payload before opening the clipboard. Only a successful
    // SetClipboardData transfers ownership to the system.
    let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size) else {
        return false;
    };
    let data = GlobalLock(mem);
    if !data.is_null() {
        write(std::slice::from_raw_parts_mut(data.cast(), size));
        let _ = GlobalUnlock(mem);
        if OpenClipboard(Some(hwnd)).is_ok() {
            let ok =
                EmptyClipboard().is_ok() && SetClipboardData(format, Some(HANDLE(mem.0))).is_ok();
            let _ = CloseClipboard();
            if ok {
                return true;
            }
        }
    }
    let _ = GlobalFree(Some(mem));
    false
}

unsafe fn copy_text(hwnd: HWND, text: &OsStr) -> bool {
    let data: Vec<_> = text
        .encode_wide()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    publish(hwnd, CF_UNICODETEXT, data.len(), |out| {
        out.copy_from_slice(&data)
    })
}

fn write_dib(p: &Pixels, out: &mut [u8]) {
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: p.w as i32,
        bV5Height: -(p.h as i32), // top-down, like our WIC buffer
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: p.data.len() as u32,
        bV5RedMask: 0x00ff0000,
        bV5GreenMask: 0x0000ff00,
        bV5BlueMask: 0x000000ff,
        bV5AlphaMask: 0xff000000,
        bV5CSType: u32::from_be_bytes(*b"sRGB"),
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    };
    let (prefix, pixels) = out.split_at_mut(size_of::<BITMAPV5HEADER>());
    unsafe {
        prefix
            .as_mut_ptr()
            .cast::<BITMAPV5HEADER>()
            .write_unaligned(header)
    };
    pixels.copy_from_slice(&p.data);
    // Convert premultiplied BGRA to straight alpha for the clipboard.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = pixel[3] as u32;
        if alpha > 0 && alpha < 255 {
            for c in &mut pixel[..3] {
                *c = ((*c as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}

unsafe fn reveal(path: &Path) -> bool {
    let id = ILCreateFromPathW(&HSTRING::from(path.as_os_str()));
    if id.is_null() {
        return false;
    }
    let ok = SHOpenFolderAndSelectItems(id, None, 0).is_ok();
    ILFree(Some(id));
    ok
}

pub unsafe fn run(
    hwnd: HWND,
    action: Action,
    path: &Path,
    pixels: &Pixels,
    lang: usize,
) -> Option<&'static str> {
    use Action::*;
    let (ok, message) = match action {
        CopyName => (copy_text(hwnd, path.file_name()?), NAME_COPIED),
        CopyPath => (copy_text(hwnd, path.as_os_str()), PATH_COPIED),
        CopyImage => {
            let size = size_of::<BITMAPV5HEADER>() + pixels.data.len();
            (
                publish(hwnd, CF_DIBV5, size, |out| write_dib(pixels, out)),
                IMAGE_COPIED,
            )
        }
        RevealFile => return (!reveal(path)).then_some(REVEAL_FAILED[lang]),
        _ => return None,
    };
    Some(if ok { message[lang] } else { COPY_FAILED[lang] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_clipboard_keeps_size_row_order_and_alpha() {
        let p = Pixels {
            w: 1,
            h: 2,
            data: vec![64, 0, 128, 128, 10, 20, 30, 255],
        };
        let mut out = [0; 124 + 8];
        write_dib(&p, &mut out);
        assert_eq!(&out[0..4], &124u32.to_le_bytes());
        assert_eq!(&out[4..8], &1i32.to_le_bytes());
        assert_eq!(&out[8..12], &(-2i32).to_le_bytes());
        assert_eq!(&out[124..], &[128, 0, 255, 128, 10, 20, 30, 255]);
    }
}
