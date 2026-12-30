//! Optional single-window reuse via `WM_COPYDATA` to an existing viewer window.
//!
//! Opt-in (settings menu). Payloads are length-prefixed UTF-16 strings bounded to
//! 256 KiB / 512 items, decoded with strict bounds checks, and never executed —
//! paths are only handed to the ordinary asynchronous library scanner.
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::DataExchange::COPYDATASTRUCT,
        UI::WindowsAndMessaging::*,
    },
};

const COPY_DATA_TAG: usize = 0x4E4C_4B31; // "NLK1"
const MAX_ITEMS: u32 = 512;
const MAX_UNITS: u32 = 32_768;
pub const MAX_PAYLOAD: usize = 256 * 1024;

pub fn encode_paths(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + paths.len() * 64);
    out.extend_from_slice(&[0; 4]); // item count placeholder
    let mut count = 0u32;
    for path in paths {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() || wide.len() > MAX_UNITS as usize {
            continue;
        }
        if count >= MAX_ITEMS || out.len() + 4 + wide.len() * 2 > MAX_PAYLOAD {
            break;
        }
        out.extend_from_slice(&(wide.len() as u32).to_le_bytes());
        for unit in wide {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        count += 1;
    }
    out[..4].copy_from_slice(&count.to_le_bytes());
    out
}

fn read_u32(bytes: &[u8], pos: usize) -> Option<u32> {
    let slice = bytes.get(pos..pos + 4)?;
    Some(u32::from_le_bytes(slice.try_into().ok()?))
}

pub fn decode_paths(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() < 4 || bytes.len() > MAX_PAYLOAD {
        return None;
    }
    let count = read_u32(bytes, 0)?;
    if count > MAX_ITEMS {
        return None;
    }
    let mut pos = 4usize;
    let mut result = Vec::with_capacity(count.min(256) as usize);
    for _ in 0..count {
        let units = read_u32(bytes, pos)?;
        if units == 0 || units > MAX_UNITS {
            return None;
        }
        pos += 4;
        let byte_len = (units as usize).checked_mul(2)?;
        let end = pos.checked_add(byte_len)?;
        let raw = bytes.get(pos..end)?;
        let utf16: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        result.push(PathBuf::from(OsString::from_wide(&utf16)));
        pos = end;
    }
    // Reject trailing garbage so one message maps to exactly one batch.
    (pos == bytes.len()).then_some(result)
}

/// Forward paths to an already running NeoLinks window. Returns true only when
/// that window explicitly acknowledged receipt; otherwise caller starts normally.
/// An empty `paths` slice requests pure focus of the existing window.
pub unsafe fn forward_to_running(paths: &[PathBuf]) -> bool {
    let Ok(existing) = FindWindowW(w!("NeoLinks.Viewer"), PCWSTR::null()) else {
        return false;
    };
    if existing == HWND::default() {
        return false;
    }
    let mut payload = encode_paths(paths);
    if payload.len() > MAX_PAYLOAD {
        return false;
    }
    let mut data = COPYDATASTRUCT {
        dwData: COPY_DATA_TAG,
        cbData: payload.len() as u32,
        lpData: payload.as_mut_ptr().cast(),
    };
    let mut msg_result = 0usize;
    let sent = SendMessageTimeoutW(
        existing,
        WM_COPYDATA,
        WPARAM(0),
        LPARAM((&mut data as *mut COPYDATASTRUCT) as isize),
        SMTO_ABORTIFHUNG,
        2500,
        Some(&mut msg_result),
    );
    sent.0 != 0 && msg_result == 1
}

/// Parse `WM_COPYDATA` lParam safely; returns `Some(paths)` only for our tag and
/// well-formed payload. Empty vec means pure focus request.
pub unsafe fn receive(lp: LPARAM) -> Option<Vec<PathBuf>> {
    if lp.0 == 0 {
        return None;
    }
    let ds = &*(lp.0 as *const COPYDATASTRUCT);
    if ds.dwData != COPY_DATA_TAG || ds.cbData == 0 || ds.cbData as usize > MAX_PAYLOAD {
        return None;
    }
    if ds.lpData.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(ds.lpData.cast::<u8>(), ds.cbData as usize);
    decode_paths(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_path_batches_roundtrip_and_reject_malformed_input() {
        let paths = vec![
            PathBuf::from(r"C:\照片 库\第一张.JPG"),
            PathBuf::from(r"D:\a=b\sub\raw-02.dng"),
            PathBuf::from(r"\\NAS\共享\emoji 🌄.png"),
        ];
        let encoded = encode_paths(&paths);
        assert_eq!(decode_paths(&encoded), Some(paths));
        assert_eq!(decode_paths(&encode_paths(&[])), Some(Vec::new()));

        // Trailing byte / truncated payload rejected.
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_paths(&trailing).is_none());
        assert!(decode_paths(&encoded[..encoded.len() - 1]).is_none());
        // Oversized count rejected without allocating 4B items.
        let mut huge = vec![0xff, 0xff, 0xff, 0x7f];
        huge.extend_from_slice(&[0; 64]);
        assert!(decode_paths(&huge).is_none());
        // Zero-length item rejected.
        assert!(decode_paths(&[1, 0, 0, 0, 0, 0, 0, 0]).is_none());
        // Over-limit byte length rejected by slice bounds check.
        assert!(decode_paths(&[1, 0, 0, 0, 0xff, 0xff, 0, 0]).is_none());
        // Encoder caps item count at MAX_ITEMS.
        let many: Vec<PathBuf> = (0..(MAX_ITEMS + 20))
            .map(|i| PathBuf::from(format!("p{i}.jpg")))
            .collect();
        assert_eq!(
            decode_paths(&encode_paths(&many)).unwrap().len(),
            MAX_ITEMS as usize
        );
    }
}
