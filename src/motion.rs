//! Locate an embedded movie without decoding it or writing a temporary file.
mod details;
#[path = "motion/pairing.rs"]
mod pairing;
pub use details::VideoInfo;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_CLIP: u64 = 128 * 1024 * 1024;
const BLOCK: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub struct Clip {
    path: PathBuf,
    range: Range<u64>,
}

impl Clip {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(self.range.start))?;
        let mut data = vec![0; (self.range.end - self.range.start) as usize];
        file.read_exact(&mut data)?;
        Ok(data)
    }
}

fn at<const N: usize>(file: &mut File, pos: u64) -> Option<[u8; N]> {
    let mut data = [0; N];
    file.seek(SeekFrom::Start(pos)).ok()?;
    file.read_exact(&mut data).ok()?;
    Some(data)
}

struct Atom {
    kind: [u8; 4],
    body: Range<u64>,
}

fn atom(file: &mut File, pos: u64, end: u64) -> Option<Atom> {
    if end.checked_sub(pos)? < 8 {
        return None;
    }
    let h = at::<8>(file, pos)?;
    let size = u32::from_be_bytes(h[..4].try_into().ok()?);
    let (header, len) = match size {
        0 => (8, end - pos),
        1 => (16, u64::from_be_bytes(at(file, pos + 8)?)),
        n => (8, n as u64),
    };
    if len < header || len > end - pos {
        return None;
    }
    Some(Atom {
        kind: h[4..].try_into().ok()?,
        body: pos + header..pos + len,
    })
}

fn video_track(file: &mut File, mut range: Range<u64>, depth: usize) -> bool {
    for _ in 0..128 {
        let Some(a) = atom(file, range.start, range.end) else {
            break;
        };
        range.start = a.body.end;
        match (depth, &a.kind) {
            (0, b"trak") | (1, b"mdia") if video_track(file, a.body.clone(), depth + 1) => {
                return true
            }
            (2, b"hdlr") if a.body.end - a.body.start >= 12 => {
                return at::<4>(file, a.body.start + 8) == Some(*b"vide")
            }
            _ => {}
        }
    }
    false
}

// Validate box boundaries and the video handler. Exclude private vendor trailers
// and any following copy of the movie embedded by a reversible editor.
fn movie(file: &mut File, start: u64, total: u64) -> Option<Range<u64>> {
    let first = atom(file, start, total)?;
    if &first.kind != b"ftyp" || !(16..=256).contains(&(first.body.end - start)) {
        return None;
    }
    let mut end = first.body.end;
    let (mut video, mut data) = (false, false);
    for _ in 0..512 {
        let Some(a) = atom(file, end, total) else {
            break;
        };
        if a.body.end - start > MAX_CLIP {
            break;
        }
        match &a.kind {
            b"moov" => video = video_track(file, a.body.clone(), 0),
            b"mdat" => data |= a.body.end > a.body.start,
            b"free" | b"skip" | b"wide" | b"uuid" | b"moof" | b"sidx" | b"styp" | b"mfra"
            | b"emsg" | b"prft" | b"pvat" | b"meta" => {}
            _ => break,
        }
        end = a.body.end;
    }
    (video && data).then_some(start..end)
}

fn number(tag: &str, key: &str) -> Option<u64> {
    let after = tag
        .split_once(key)?
        .1
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    let quote = after.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    after[1..].split_once(quote)?.0.parse().ok()
}

fn declared_len(data: &[u8]) -> Option<u64> {
    let header = String::from_utf8_lossy(data);
    number(&header, "MicroVideoOffset").or_else(|| {
        header
            .split('<')
            .filter_map(|s| s.split_once('>'))
            .map(|(tag, _)| tag)
            .find(|tag| {
                tag.contains("Semantic") && tag.contains("MotionPhoto") && tag.contains("video/")
            })
            .and_then(|tag| number(tag, ":Length"))
    })
}

fn embedded(file: &mut File, total: u64) -> Option<Range<u64>> {
    let mut buf = vec![0; BLOCK];
    let mut pos = 0;
    let mut attempts = 0;
    let mut best: Option<Range<u64>> = None;
    while total - pos >= 16 {
        let n = (total - pos).min(BLOCK as u64) as usize;
        file.seek(SeekFrom::Start(pos)).ok()?;
        file.read_exact(&mut buf[..n]).ok()?;
        if pos == 0 {
            // The primary XMP points past any older movie in a restoration record.
            if let Some(start) = declared_len(&buf[..n]).and_then(|len| total.checked_sub(len)) {
                if start > 0 {
                    if let Some(range) = movie(file, start, total) {
                        return Some(range);
                    }
                }
            }
            // Most ordinary JPEGs end with EOI, without any appended data.
            if buf.starts_with(&[0xff, 0xd8]) && at(file, total - 2) == Some([0xff, 0xd9]) {
                return None;
            }
        }
        for (i, &b) in buf[..n - 7].iter().enumerate() {
            if b != 0 || &buf[i + 4..i + 8] != b"ftyp" {
                continue;
            }
            let start = pos + i as u64;
            if start == 0 {
                continue;
            }
            attempts += 1;
            if attempts > 32 {
                return best;
            }
            if let Some(range) = movie(file, start, total) {
                if range.end == total {
                    return Some(range);
                }
                if best
                    .as_ref()
                    .is_none_or(|r| range.end - range.start > r.end - r.start)
                {
                    best = Some(range);
                }
            }
        }
        if n < BLOCK || pos + n as u64 == total {
            break;
        }
        pos += n as u64 - 7;
    }
    best
}

pub fn detect(path: &Path) -> Option<Clip> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "jfif" | "heic" | "heif" | "avif"
    ) {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let total = file.metadata().ok()?.len();
    if total <= 2 * MAX_CLIP {
        if let Some(range) = embedded(&mut file, total) {
            return Some(Clip {
                path: path.into(),
                range,
            });
        }
    }
    // iPhone exports commonly arrive as IMG_...HEIC/JPG and IMG_...MOV. Verify
    // content identifier / timestamps / aspect so same-name files do not pair.
    let sidecar = path.with_extension("MOV");
    let mut side = File::open(&sidecar).ok()?;
    let len = side.metadata().ok()?.len();
    if len > MAX_CLIP {
        return None;
    }
    let range = movie(&mut side, 0, len)?;
    let clip = Clip {
        path: sidecar,
        range,
    };
    if !pairing::sidecar_matches(path, &clip) {
        return None;
    }
    Some(clip)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub const VIDEO: &[u8] = include_bytes!("../tests/fixtures/sdr_avc.mp4");
    #[test]
    fn embedded_and_paired() {
        let dir = std::env::temp_dir().join(format!("neolinks-live-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("实况 01.jpg");
        let cover = include_bytes!("../tests/fixtures/pattern.jpg");
        let write = |chunks: &[&[u8]]| std::fs::write(&path, chunks.concat()).unwrap();
        write(&[cover]);
        assert!(detect(&path).is_none());
        let mov = path.with_extension("MOV");
        std::fs::write(&mov, VIDEO).unwrap();
        let paired = detect(&path).unwrap();
        assert_eq!(paired.read().unwrap(), VIDEO);
        let info = paired.video_info();
        assert_eq!(info.size, Some((640, 360)));
        assert_eq!(info.codec.as_deref(), Some("H.264"));
        assert_eq!(info.seconds, Some(2.));
        assert_eq!(info.fps, Some(30.));
        std::fs::remove_file(mov).unwrap();
        write(&[cover, b"Samsung MotionPhoto_Data", VIDEO, b"VP File"]);
        assert_eq!(detect(&path).unwrap().read().unwrap(), VIDEO);
        assert_eq!(detect(&path).unwrap().video_info(), info);
        write(&[cover, &VIDEO[..VIDEO.len() / 2]]);
        assert!(detect(&path).is_none());
        write(&[cover, b"\0\0\0\x14ftypisomFakeHeader...."]);
        assert!(detect(&path).is_none());
        let xmp = format!(
            "<rdf:Description GCamera:MicroVideoOffset='{}'>",
            VIDEO.len()
        );
        write(&[xmp.as_bytes(), cover, VIDEO, b"recovery", VIDEO]);
        let clip = detect(&path).unwrap();
        assert_eq!(clip.range.end, std::fs::metadata(&path).unwrap().len());
        assert_eq!(clip.read().unwrap(), VIDEO);
        write(&[&vec![1; BLOCK - 5], VIDEO]);
        assert_eq!(detect(&path).unwrap().read().unwrap(), VIDEO);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn sidecar_pairing_respects_content_id_and_timestamp_guard() {
        fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }
        fn mov_with_id(video: &[u8], uuid: &str) -> Vec<u8> {
            let key = b"com.apple.quicktime.content.identifier";
            let mut key_entry = Vec::new();
            key_entry.extend_from_slice(&((8 + key.len()) as u32).to_be_bytes());
            key_entry.extend_from_slice(b"mdta");
            key_entry.extend_from_slice(key);
            let mut keys_body = vec![0, 0, 0, 0];
            keys_body.extend_from_slice(&1u32.to_be_bytes());
            keys_body.extend_from_slice(&key_entry);
            let mut data_body = vec![0, 0, 0, 1, 0, 0, 0, 0];
            data_body.extend_from_slice(uuid.as_bytes());
            let item = atom(&1u32.to_be_bytes(), &atom(b"data", &data_body));
            let mut meta_body = vec![0, 0, 0, 0];
            meta_body.extend_from_slice(&atom(b"keys", &keys_body));
            meta_body.extend_from_slice(&atom(b"ilst", &item));
            let meta = atom(b"meta", &meta_body);
            let mut pos = 0usize;
            while pos + 8 <= video.len() {
                let size = u32::from_be_bytes(video[pos..pos + 4].try_into().unwrap()) as usize;
                if &video[pos + 4..pos + 8] == b"moov" {
                    let mut out = video[..pos].to_vec();
                    out.extend_from_slice(&((size + meta.len()) as u32).to_be_bytes());
                    out.extend_from_slice(b"moov");
                    out.extend_from_slice(&video[pos + 8..pos + size]);
                    out.extend_from_slice(&meta);
                    out.extend_from_slice(&video[pos + size..]);
                    return out;
                }
                pos += size;
            }
            unreachable!("moov box in fixture");
        }
        fn jpg_with_xmp(cover: &[u8], uuid: &str) -> Vec<u8> {
            let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
            payload.extend_from_slice(
                format!(r#"<rdf:Description apple-fi:ContentIdentifier="{uuid}"/>"#).as_bytes(),
            );
            let mut seg = vec![0xff, 0xe1];
            seg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
            seg.extend_from_slice(&payload);
            let mut out = vec![0xff, 0xd8];
            out.extend_from_slice(&seg);
            out.extend_from_slice(&cover[2..]);
            out
        }
        fn age_mtime(path: &Path, seconds_ago: u64) {
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds_ago);
            file.set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        }

        let dir = std::env::temp_dir().join(format!("neolinks-pair-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let cover = include_bytes!("../tests/fixtures/pattern.jpg");
        let id_a = "11112222-3333-4444-5555-666677778888";
        let id_b = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE";
        let path = dir.join("IMG_0042.JPG");
        let mov = dir.join("IMG_0042.MOV");

        std::fs::write(&path, jpg_with_xmp(cover, id_a)).unwrap();
        std::fs::write(&mov, mov_with_id(VIDEO, id_a)).unwrap();
        age_mtime(&path, 3600);
        assert!(
            detect(&path).is_some(),
            "matching Content ID pairs across times"
        );

        std::fs::write(&mov, mov_with_id(VIDEO, id_b)).unwrap();
        assert!(
            detect(&path).is_none(),
            "conflicting Content IDs must not pair"
        );

        // Plain cover without XMP relies on mtime / aspect consistency.
        std::fs::write(&path, cover).unwrap();
        std::fs::write(&mov, VIDEO).unwrap();
        age_mtime(&path, 3600);
        age_mtime(&mov, 60);
        assert!(detect(&path).is_none(), "stale same-name MOV must not pair");
        age_mtime(&mov, 3600 + 2);
        assert!(
            detect(&path).is_some(),
            "capture-time-matched pair is accepted"
        );

        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(mov).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn reads_container_length() {
        assert_eq!(declared_len(br#"<Container:Item Item:Length="4342" Item:Semantic="MotionPhoto" Item:Mime="video/mp4"/>"#),Some(4342));
    }
}
