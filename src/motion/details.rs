//! Read just the video sample description and timing boxes, without starting
//! Media Foundation or loading the movie data into memory.
use super::{at, atom, Clip};
use std::{fs::File, ops::Range};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub size: Option<(u16, u16)>,
    pub codec: Option<String>,
    pub seconds: Option<f64>,
    pub fps: Option<f64>,
}

fn child(file: &mut File, mut region: Range<u64>, kind: &[u8; 4]) -> Option<Range<u64>> {
    for _ in 0..512 {
        let a = atom(file, region.start, region.end)?;
        if &a.kind == kind {
            return Some(a.body);
        }
        region.start = a.body.end;
    }
    None
}

fn video_media(file: &mut File, range: Range<u64>) -> Option<Range<u64>> {
    let mut movie = child(file, range, b"moov")?;
    for _ in 0..128 {
        let track = child(file, movie.clone(), b"trak")?;
        movie.start = track.end;
        let Some(media) = child(file, track, b"mdia") else {
            continue;
        };
        let Some(h) = child(file, media.clone(), b"hdlr") else {
            continue;
        };
        if h.end - h.start >= 12 && at::<4>(file, h.start + 8)? == *b"vide" {
            return Some(media);
        }
    }
    None
}

fn duration(file: &mut File, media: Range<u64>) -> Option<f64> {
    let mdhd = child(file, media, b"mdhd")?;
    let len = mdhd.end - mdhd.start;
    if len < 20 {
        return None;
    }
    let (scale, ticks) = match at::<1>(file, mdhd.start)?[0] {
        0 => {
            let scale = u32::from_be_bytes(at(file, mdhd.start + 12)?);
            let ticks = u32::from_be_bytes(at(file, mdhd.start + 16)?);
            if ticks == u32::MAX {
                return None;
            }
            (scale, u64::from(ticks))
        }
        1 if len >= 32 => (
            u32::from_be_bytes(at(file, mdhd.start + 20)?),
            u64::from_be_bytes(at(file, mdhd.start + 24)?),
        ),
        _ => return None,
    };
    if scale == 0 || ticks == 0 || ticks == u64::MAX {
        return None;
    }
    Some(ticks as f64 / scale as f64)
}

fn description(file: &mut File, table: Range<u64>, info: &mut VideoInfo) -> Option<()> {
    let desc = child(file, table, b"stsd")?;
    if desc.end - desc.start < 8 || u32::from_be_bytes(at(file, desc.start + 4)?) == 0 {
        return None;
    }
    let entry = atom(file, desc.start + 8, desc.end)?;
    info.codec = match &entry.kind {
        b"avc1" | b"avc3" => Some("H.264".into()),
        b"hvc1" | b"hev1" => Some("HEVC".into()),
        b"dvhe" | b"dvh1" => Some("Dolby Vision".into()),
        b"av01" => Some("AV1".into()),
        b"vp09" => Some("VP9".into()),
        b"mp4v" => Some("MPEG-4".into()),
        k if k.iter().all(u8::is_ascii_graphic) => String::from_utf8(k.to_vec()).ok(),
        _ => None,
    };
    if entry.body.end - entry.body.start >= 28 {
        let width = u16::from_be_bytes(at(file, entry.body.start + 24)?);
        let height = u16::from_be_bytes(at(file, entry.body.start + 26)?);
        info.size = (width > 0 && height > 0).then_some((width, height));
    }
    Some(())
}

fn details(clip: &Clip) -> Option<VideoInfo> {
    let mut file = File::open(&clip.path).ok()?;
    let media = video_media(&mut file, clip.range.clone())?;
    let mut info = VideoInfo {
        seconds: duration(&mut file, media.clone()),
        ..Default::default()
    };
    let table = child(&mut file, media, b"minf").and_then(|m| child(&mut file, m, b"stbl"));
    if let Some(table) = table {
        description(&mut file, table.clone(), &mut info);
        if let (Some(seconds), Some(sizes)) = (info.seconds, child(&mut file, table, b"stsz")) {
            if sizes.end - sizes.start >= 12 {
                if let Some(count) = at(&mut file, sizes.start + 8).map(u32::from_be_bytes) {
                    let rate = count as f64 / seconds;
                    info.fps = (rate > 0. && rate <= 1000.).then_some(rate);
                }
            }
        }
    }
    Some(info)
}

impl Clip {
    pub fn video_info(&self) -> VideoInfo {
        details(self).unwrap_or_default()
    }
}
