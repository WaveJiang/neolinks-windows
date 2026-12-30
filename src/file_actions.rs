//! Native file actions. Copies the decoded still, independent of the viewport.
use crate::{photos::Pixels, strings::*, view::Action};
use std::{
    ffi::{c_void, OsStr, OsString},
    fs,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS, LCS_GM_IMAGES},
        System::{Com::*, DataExchange::*, Memory::*},
        UI::{Shell::*, WindowsAndMessaging::*},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    Deleted,
    Cancelled,
    Failed,
}

/// Move a file to the Windows Recycle Bin via IFileOperation after explicit
/// user confirmation. Never permanently deletes and never overwrites anything.
pub unsafe fn recycle(hwnd: HWND, lang: usize, path: &Path) -> DeleteOutcome {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let body = format!("{}\n\n{name}", DELETE_CONFIRM_BODY[lang]);
    let answer = MessageBoxW(
        Some(hwnd),
        &HSTRING::from(body),
        &HSTRING::from(DELETE_CONFIRM_TITLE[lang]),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
    );
    if answer != IDYES {
        return DeleteOutcome::Cancelled;
    }
    match recycle_inner(hwnd, path) {
        Ok(()) => {
            SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, None, None);
            DeleteOutcome::Deleted
        }
        Err(_) => DeleteOutcome::Failed,
    }
}

unsafe fn recycle_inner(hwnd: HWND, path: &Path) -> windows::core::Result<()> {
    let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
    op.SetOwnerWindow(hwnd)?;
    op.SetOperationFlags(
        FOF_SILENT
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOFX_RECYCLEONDELETE
            | FOFX_EARLYFAILURE
            | FOFX_ADDUNDORECORD,
    )?;
    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
    op.DeleteItem(&item, None)?;
    op.PerformOperations()?;
    if op.GetAnyOperationsAborted()?.as_bool() {
        return Err(windows::core::Error::from_hresult(HRESULT_CANCEL));
    }
    Ok(())
}

const HRESULT_CANCEL: windows::core::HRESULT = windows::core::HRESULT(0x800704C7_u32 as i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameError {
    Empty,
    Chars,
    Trailing,
    Reserved,
    Long,
    Conflict,
    Io,
}

impl RenameError {
    pub fn message(self, lang: usize) -> &'static str {
        match self {
            Self::Empty => RENAME_ERR_EMPTY[lang],
            Self::Chars => RENAME_ERR_CHARS[lang],
            Self::Trailing => RENAME_ERR_TRAILING[lang],
            Self::Reserved => RENAME_ERR_RESERVED[lang],
            Self::Long => RENAME_ERR_LONG[lang],
            Self::Conflict => RENAME_ERR_CONFLICT[lang],
            Self::Io => RENAME_FAILED[lang],
        }
    }
}

/// Validate a user-entered file name against Windows rules and always keep the
/// original file extension. Pure function so tests never touch user photos.
pub fn rename_target(current: &Path, raw_input: &str) -> Result<Option<PathBuf>, RenameError> {
    let raw = raw_input;
    if raw.trim().is_empty() || raw == "." || raw == ".." {
        return Err(RenameError::Empty);
    }
    let ext = current
        .extension()
        .map(|e| e.to_string_lossy().into_owned());
    let stem = match &ext {
        Some(extension) => {
            let suffix = format!(".{extension}");
            if raw.len() > suffix.len()
                && raw
                    .get(raw.len() - suffix.len()..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(&suffix))
            {
                raw.get(..raw.len() - suffix.len())
                    .unwrap_or(raw)
                    .to_owned()
            } else {
                raw.to_owned()
            }
        }
        None => raw.to_owned(),
    };
    if stem.is_empty() {
        return Err(RenameError::Empty);
    }
    if stem.chars().any(|c| {
        c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(RenameError::Chars);
    }
    if stem.ends_with('.') || stem.ends_with(' ') {
        return Err(RenameError::Trailing);
    }
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && matches!(upper.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        return Err(RenameError::Reserved);
    }
    let file_name = match &ext {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem.clone(),
    };
    if file_name.encode_utf16().count() > 255 {
        return Err(RenameError::Long);
    }
    let dir = current.parent().ok_or(RenameError::Io)?;
    let target = dir.join(file_name);
    if target == current {
        return Ok(None);
    }
    let same_name_casefolded = target
        .as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&current.as_os_str().to_string_lossy());
    if !same_name_casefolded && target.exists() {
        return Err(RenameError::Conflict);
    }
    Ok(Some(target))
}

/// Native filename prompt (IFileSaveDialog configured for rename, never
/// overwriting). Returns None when the user cancels.
pub unsafe fn rename_image(
    hwnd: HWND,
    lang: usize,
    current: &Path,
) -> Option<Result<Option<PathBuf>, RenameError>> {
    let ext = current
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default();
    let original_name = current
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut prefill = original_name;
    for _ in 0..4 {
        let dialog: IFileSaveDialog =
            match CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) {
                Ok(dialog) => dialog,
                Err(_) => return Some(Err(RenameError::Io)),
            };
        let options = FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_DONTADDTORECENT;
        if dialog.SetOptions(options).is_err() {
            return Some(Err(RenameError::Io));
        }
        let _ = dialog.SetTitle(&HSTRING::from(RENAME_TITLE[lang]));
        let _ = dialog.SetFileNameLabel(&HSTRING::from(RENAME_LABEL[lang]));
        let _ = dialog.SetOkButtonLabel(&HSTRING::from(RENAME_OK[lang]));
        let _ = dialog.SetFileName(&HSTRING::from(prefill.clone()));
        if !ext.is_empty() {
            let _ = dialog.SetDefaultExtension(&HSTRING::from(ext.clone()));
        }
        if let Some(dir) = current.parent() {
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(dir.as_os_str()),
                None,
            ) {
                let _ = dialog.SetDefaultFolder(&folder);
                let _ = dialog.SetFolder(&folder);
            }
        }
        if dialog.Show(Some(hwnd)).is_err() {
            return None;
        }
        let Ok(item) = dialog.GetResult() else {
            return None;
        };
        let Ok(raw_path) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
            return None;
        };
        let chosen = PathBuf::from(OsString::from_wide(raw_path.as_wide()));
        CoTaskMemFree(Some(raw_path.0.cast()));
        let raw_name = chosen
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match rename_target(current, &raw_name) {
            Ok(None) => return Some(Ok(None)),
            Ok(Some(target)) => {
                if fs::rename(current, &target).is_err() {
                    let _ = MessageBoxW(
                        Some(hwnd),
                        &HSTRING::from(RenameError::Io.message(lang)),
                        &HSTRING::from(RENAME_TITLE[lang]),
                        MB_OK | MB_ICONWARNING,
                    );
                    return Some(Err(RenameError::Io));
                }
                let old_w: Vec<u16> = current.as_os_str().encode_wide().chain([0]).collect();
                let new_w: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
                SHChangeNotify(
                    SHCNE_RENAMEITEM,
                    SHCNF_PATHW,
                    Some(old_w.as_ptr() as *const c_void),
                    Some(new_w.as_ptr() as *const c_void),
                );
                return Some(Ok(Some(target)));
            }
            Err(err) => {
                prefill = raw_name;
                let _ = MessageBoxW(
                    Some(hwnd),
                    &HSTRING::from(err.message(lang)),
                    &HSTRING::from(RENAME_TITLE[lang]),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
    Some(Err(RenameError::Io))
}

#[cfg(test)]
mod rename_tests {
    use super::*;

    #[test]
    fn rename_keeps_extension_and_rejects_windows_invalid_names() {
        let current = Path::new("C:/photos/holiday.jpg");
        assert_eq!(rename_target(current, "holiday.jpg"), Ok(None));
        assert_eq!(
            rename_target(current, "summer.2026"),
            Ok(Some(PathBuf::from("C:/photos/summer.2026.jpg")))
        );
        assert_eq!(
            rename_target(current, "summer.jpg"),
            Ok(Some(PathBuf::from("C:/photos/summer.jpg")))
        );
        assert_eq!(rename_target(current, "holiday"), Ok(None));
        assert_eq!(rename_target(current, ""), Err(RenameError::Empty));
        assert_eq!(rename_target(current, "a/b"), Err(RenameError::Chars));
        assert_eq!(rename_target(current, "bad:name"), Err(RenameError::Chars));
        assert_eq!(
            rename_target(current, "trailing."),
            Err(RenameError::Trailing)
        );
        assert_eq!(
            rename_target(current, "trailing "),
            Err(RenameError::Trailing)
        );
        for reserved in ["CON", "con", "Nul", "COM1", "lpt9"] {
            assert_eq!(rename_target(current, reserved), Err(RenameError::Reserved));
        }
        assert_eq!(
            rename_target(current, &"x".repeat(256)),
            Err(RenameError::Long)
        );
        // Case-only rename on same path is allowed (not blocked as identical).
        assert_eq!(
            rename_target(current, "HOLIDAY.JPG"),
            Ok(Some(PathBuf::from("C:/photos/HOLIDAY.jpg")))
        );
        assert_eq!(rename_target(current, "holiday.JPG"), Ok(None));
    }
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
