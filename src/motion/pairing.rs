//! Guardrails against pairing a cover with an unrelated same-named `.MOV`.
//!
//! Signals, strongest first:
//! 1. Apple Content Identifier present on both still XMP and QuickTime metadata
//!    must match exactly (case-insensitive).
//! 2. Otherwise filesystem modification timestamps must be close together
//!    (ordinary copies preserve capture times or write both files back-to-back).
//! 3. When timestamps are not nearly simultaneous, also require compatible
//!    aspect ratios (orientation-insensitive, tolerating modest cropping).
use super::{at, atom, Clip};
use std::{
    fs::File,
    io::{Read, Seek},
    path::Path,
};

const SCAN_HEAD: u64 = 512 * 1024;
const MTIME_TOLERANCE_SECS: u64 = 120;
const CLOSE_EXPORT_SECS: u64 = 10;
const ASPECT_TOLERANCE: f32 = 0.15;

pub fn filetime_delta_secs(a: u64, b: u64) -> u64 {
    a.abs_diff(b) / 10_000_000
}

pub fn aspect_delta(a: (u32, u32), b: (u32, u32)) -> Option<f32> {
    if a.0 == 0 || a.1 == 0 || b.0 == 0 || b.1 == 0 {
        return None;
    }
    let ratio = |w: u32, h: u32| f32::max(w as f32 / h as f32, h as f32 / w as f32);
    let (ra, rb) = (ratio(a.0, a.1), ratio(b.0, b.1));
    Some((ra - rb).abs() / ra.max(rb))
}

fn normalize_id(raw: &str) -> String {
    raw.trim()
        .trim_matches(['{', '}', '<', '>'])
        .trim()
        .to_ascii_uppercase()
}

fn valid_id(raw: &str) -> Option<String> {
    let clean = raw
        .trim_matches(|c: char| c.is_whitespace() || c == '\0' || c == '{' || c == '}')
        .trim();
    if (8..=128).contains(&clean.len())
        && clean
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        Some(clean.to_owned())
    } else {
        None
    }
}

fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

pub fn pair_verdict(
    still_id: Option<&str>,
    video_id: Option<&str>,
    mtime_delta_secs: u64,
    aspect_delta: Option<f32>,
) -> bool {
    if let (Some(a), Some(b)) = (still_id.and_then(non_empty), video_id.and_then(non_empty)) {
        return normalize_id(a) == normalize_id(b);
    }
    if mtime_delta_secs > MTIME_TOLERANCE_SECS {
        return false;
    }
    if mtime_delta_secs > CLOSE_EXPORT_SECS && aspect_delta.is_some_and(|d| d > ASPECT_TOLERANCE) {
        return false;
    }
    true
}

/// Extract XMP `ContentIdentifier` from attribute or element form in a byte head.
pub fn xmp_content_identifier(bytes: &[u8]) -> Option<String> {
    const KEY: &[u8] = b"ContentIdentifier";
    let pos = bytes.windows(KEY.len()).position(|w| w == KEY)?;
    let after = &bytes[pos + KEY.len()..];
    // Attribute form: ...ContentIdentifier="..." or ='...'
    let mut i = 0;
    while i < after.len().min(16) && after[i].is_ascii_whitespace() {
        i += 1;
    }
    if after.get(i) == Some(&b'=') {
        i += 1;
        while i < after.len().min(24) && after[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = *after.get(i)?;
        if matches!(quote, b'"' | b'\'') {
            let value = &after[i + 1..];
            let end = value.iter().position(|&b| b == quote)?;
            return valid_id(std::str::from_utf8(&value[..end]).ok()?);
        }
    }
    // Element form: <ns:ContentIdentifier>VALUE</ns:ContentIdentifier>
    let tail = after.get(..after.len().min(64))?;
    let close = tail.iter().position(|&b| b == b'>')?;
    let open_before = tail[..close].iter().position(|&b| b == b'<');
    if open_before.is_some() {
        return None;
    }
    let value = tail.get(close + 1..)?;
    let end = value.iter().position(|&b| b == b'<')?;
    valid_id(std::str::from_utf8(&value[..end]).ok()?)
}

pub fn jpeg_dims(head: &[u8]) -> Option<(u32, u32)> {
    if head.get(..2) != Some(&[0xff, 0xd8]) {
        return None;
    }
    let mut p = 2;
    while p + 4 <= head.len() {
        if head[p] != 0xff {
            p += 1;
            continue;
        }
        while p < head.len() && head[p] == 0xff {
            p += 1;
        }
        let marker = *head.get(p)?;
        p += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let len = u16::from_be_bytes(head.get(p..p + 2)?.try_into().ok()?) as usize;
        if len < 2 || p + len > head.len() {
            return None;
        }
        if matches!(
            marker,
            0xc0 | 0xc1
                | 0xc2
                | 0xc3
                | 0xc5
                | 0xc6
                | 0xc7
                | 0xc9
                | 0xca
                | 0xcb
                | 0xcd
                | 0xce
                | 0xcf
        ) {
            let h = u16::from_be_bytes(head.get(p + 3..p + 5)?.try_into().ok()?) as u32;
            let w = u16::from_be_bytes(head.get(p + 5..p + 7)?.try_into().ok()?) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        p += len;
    }
    None
}

fn heic_dims(file: &mut File, total: u64) -> Option<(u32, u32)> {
    let mut pos = 0;
    for _ in 0..64 {
        let a = atom(file, pos, total)?;
        pos = a.body.end;
        if &a.kind != b"meta" || a.body.end - a.body.start < 4 {
            continue;
        }
        let mut iprp_pos = a.body.start + 4;
        for _ in 0..32 {
            let iprp = atom(file, iprp_pos, a.body.end)?;
            iprp_pos = iprp.body.end;
            if &iprp.kind != b"iprp" {
                continue;
            }
            let mut ipco_pos = iprp.body.start;
            for _ in 0..32 {
                let ipco = atom(file, ipco_pos, iprp.body.end)?;
                ipco_pos = ipco.body.end;
                if &ipco.kind != b"ipco" {
                    continue;
                }
                let mut item_pos = ipco.body.start;
                for _ in 0..256 {
                    let item = atom(file, item_pos, ipco.body.end)?;
                    item_pos = item.body.end;
                    if &item.kind == b"ispe" && item.body.end - item.body.start >= 12 {
                        let w = u32::from_be_bytes(at(file, item.body.start + 4)?);
                        let h = u32::from_be_bytes(at(file, item.body.start + 8)?);
                        if w > 0 && h > 0 {
                            return Some((w, h));
                        }
                    }
                }
            }
        }
    }
    None
}

fn child_atom(
    file: &mut File,
    mut region: std::ops::Range<u64>,
    kind: &[u8; 4],
) -> Option<std::ops::Range<u64>> {
    for _ in 0..512 {
        let a = atom(file, region.start, region.end)?;
        if &a.kind == kind {
            return Some(a.body);
        }
        region.start = a.body.end;
    }
    None
}

fn read_string_at(file: &mut File, start: u64, len: u64, cap: usize) -> Option<String> {
    let len = len.min(cap as u64) as usize;
    let mut buf = vec![0u8; len];
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    file.read_exact(&mut buf).ok()?;
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok()
}

/// Locate `com.apple.quicktime.content.identifier` in QuickTime `moov`/`udta`
/// metadata (`meta/keys` + `meta/ilst`) without decoding video.
pub fn mov_content_identifier(file: &mut File, range: std::ops::Range<u64>) -> Option<String> {
    let mut pos = range.start;
    for _ in 0..512 {
        let top = atom(file, pos, range.end)?;
        pos = top.body.end;
        if !matches!(&top.kind, b"moov" | b"udta") {
            continue;
        }
        let mut sub_pos = top.body.start;
        for _ in 0..256 {
            let sub = atom(file, sub_pos, top.body.end)?;
            sub_pos = sub.body.end;
            let meta = if &sub.kind == b"meta" {
                Some(sub.body)
            } else if &sub.kind == b"udta" {
                child_atom(file, sub.body, b"meta")
            } else {
                None
            };
            let Some(meta) = meta.filter(|m| m.end - m.start >= 4) else {
                continue;
            };
            let meta_children = (meta.start + 4)..meta.end;
            let Some(keys) = child_atom(file, meta_children.clone(), b"keys") else {
                continue;
            };
            if keys.end - keys.start < 8 {
                continue;
            }
            let count = u32::from_be_bytes(at::<4>(file, keys.start + 4)?);
            if count == 0 || count > 4096 {
                continue;
            }
            let mut key_entries = Vec::new();
            let mut kp = keys.start + 8;
            for index in 1..=count {
                let header = at::<8>(file, kp)?;
                let size = u32::from_be_bytes(header[..4].try_into().ok()?) as u64;
                if size < 8 || kp + size > keys.end {
                    break;
                }
                let key = read_string_at(file, kp + 8, size - 8, 256)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if key.contains("content.identifier") || key.contains("contentidentifier") {
                    key_entries.push(index);
                }
                kp += size;
            }
            if key_entries.is_empty() {
                continue;
            }
            let Some(ilst) = child_atom(file, meta_children, b"ilst") else {
                continue;
            };
            // Item kind is the 1-based key index; `data` body has an 8-byte header.
            let mut ip = ilst.start;
            for _ in 0..1024 {
                let item = atom(file, ip, ilst.end)?;
                ip = item.body.end;
                if !key_entries.contains(&u32::from_be_bytes(item.kind)) {
                    continue;
                }
                if let Some(data) = child_atom(file, item.body, b"data") {
                    if data.end - data.start >= 8 {
                        if let Some(s) =
                            read_string_at(file, data.start + 8, data.end - data.start - 8, 256)
                                .and_then(|s| valid_id(&s))
                        {
                            return Some(s);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn sidecar_matches(cover_path: &Path, clip: &Clip) -> bool {
    let ext = cover_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut cover_file = match File::open(cover_path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let cover_meta = match cover_file.metadata() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let mut head = vec![0u8; cover_meta.len().min(SCAN_HEAD) as usize];
    if cover_file.read_exact(&mut head).is_err() {
        return false;
    }
    let still_id = xmp_content_identifier(&head);
    let still_dims = match ext.as_str() {
        "jpg" | "jpeg" | "jfif" => jpeg_dims(&head),
        _ => heic_dims(&mut cover_file, cover_meta.len()),
    };
    let still_mtime = std::os::windows::fs::MetadataExt::last_write_time(&cover_meta);

    let mut side_file = match File::open(&clip.path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let side_mtime = side_file
        .metadata()
        .map(|m| std::os::windows::fs::MetadataExt::last_write_time(&m))
        .unwrap_or(0);
    let video_id = mov_content_identifier(&mut side_file, clip.range.clone());
    let video_dims = clip
        .video_info()
        .size
        .map(|(w, h)| (u32::from(w), u32::from(h)));
    let aspect = still_dims
        .zip(video_dims)
        .and_then(|(a, b)| aspect_delta(a, b));
    let delta = filetime_delta_secs(still_mtime, side_mtime);
    pair_verdict(still_id.as_deref(), video_id.as_deref(), delta, aspect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_policy_combines_identifier_timestamp_and_aspect() {
        // Exact content identifier wins even across re-saved timestamps.
        assert!(pair_verdict(
            Some("ABCD-1234"),
            Some("{abcd-1234}"),
            86_400,
            Some(0.4)
        ));
        assert!(!pair_verdict(
            Some("ABCD-1234"),
            Some("FFFF-9999"),
            0,
            Some(0.0)
        ));
        // Without identifiers: close timestamps tolerate modest crop differences.
        assert!(pair_verdict(None, None, 2, Some(0.25)));
        // Stale same-name video hours apart is rejected.
        assert!(!pair_verdict(None, Some("ABCDEF12"), 3600, Some(0.01)));
        // Slightly later re-save plus different aspect ratio is rejected.
        assert!(!pair_verdict(None, None, 60, Some(0.25)));
        // Aspect mismatch only counts when timestamp is not near-simultaneous.
        assert!(pair_verdict(None, None, 5, Some(0.40)));
    }

    #[test]
    fn extracts_xmp_ids_and_jpeg_sof_dimensions() {
        assert_eq!(
            xmp_content_identifier(br#"<rdf:Description apple-fi:ContentIdentifier="a1B2c3d4-e5f6-4789-8123-abcdef012345"/>"#),
            Some("a1B2c3d4-e5f6-4789-8123-abcdef012345".into())
        );
        assert_eq!(
            xmp_content_identifier(
                b"<apple-fi:ContentIdentifier>12345678-ABCD</apple-fi:ContentIdentifier>"
            ),
            Some("12345678-ABCD".into())
        );
        assert_eq!(xmp_content_identifier(b"no identifier here"), None);
        assert_eq!(
            xmp_content_identifier(br#"ContentIdentifier="bad value with spaces""#),
            None
        );
        let cover = include_bytes!("../../tests/fixtures/pattern.jpg");
        assert_eq!(jpeg_dims(cover), Some((1024, 968)));
    }

    #[test]
    fn aspect_and_filetime_math_are_pure() {
        assert_eq!(filetime_delta_secs(5 * 10_000_000, 12 * 10_000_000), 7);
        assert_eq!(aspect_delta((4032, 3024), (1080, 1440)), Some(0.0));
        assert!(aspect_delta((4000, 3000), (1920, 1080)).unwrap() > 0.2);
        assert_eq!(aspect_delta((0, 100), (10, 10)), None);
    }
}
