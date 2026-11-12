//! MP3 (MPEG-1/2 audio layers I–III). The MP3 patents have expired; decoding is royalty-free.
//! Tags are skipped, and the encoder delay and padding are trimmed when the file's LAME tag
//! records them (gapless).
//!
//! Layer III, the common case, is decoded by `rusty_mp3` (Remade With Rust, pure Rust, MIT OR
//! Apache-2.0), with the trims minimp3's reader applies (`nanomp3`'s, before): a Xing/Info frame
//! at the start holds no audio, and with the LAME/Lavc extension the encoder delay plus the
//! decoder's 529 samples are dropped from the start and the padding less 529 from the end of the
//! length the tag records. Layers I and II (no house decoder yet), and a file whose first frame
//! isn't right after its ID3v2 tags, are decoded by `nanomp3` (pure Rust port of minimp3, MIT OR
//! Apache-2.0) as before.

use crate::{AudioError, Collector, Pcm};

pub fn decode(data: &[u8]) -> Result<Pcm, AudioError> {
    match house(data) {
        Some(Ok(pcm)) => Ok(pcm),
        // Not Layer III at the start, or rusty_mp3 gave nothing: nanomp3 reads it as before.
        Some(Err(_)) | None => decode_nanomp3(data),
    }
}

/// `nanomp3`, as upstream AniCraft decodes every MP3.
fn decode_nanomp3(data: &[u8]) -> Result<Pcm, AudioError> {
    let mut r = nanomp3::SliceReader::<f32>::new(data);
    let mut col: Option<Collector> = None;
    let mut rate = 0;
    let mut buf: Vec<f32> = Vec::new();
    loop {
        match r.read_frame() {
            Ok(Some(frame)) => {
                buf.clear();
                buf.extend_from_slice(frame);
                let ch = r.channels().map_or(1, |c| usize::from(c.num()));
                let c = col.get_or_insert_with(|| Collector::new(ch));
                if c.channels != ch {
                    break;
                }
                rate = r.sample_rate();
                c.push(&buf)?;
            }
            Ok(None) => break,
            // The format changed mid-stream or the data is damaged: keep what came before.
            Err(_) if col.as_ref().is_some_and(|c| !c.samples.is_empty()) => break,
            Err(_) => return Err(AudioError::Unreadable),
        }
    }
    let col = col.ok_or(AudioError::Unreadable)?;
    Pcm::new(rate, col.out_channels(), col.samples)
}

/// Layer III through `rusty_mp3`: `None` when the file isn't Layer III starting right after its
/// ID3v2 tags.
fn house(data: &[u8]) -> Option<Result<Pcm, AudioError>> {
    let at = id3v2_end(data);
    let s = data.get(at..)?;
    let h = mpeg_header(s)?;
    if h.layer != 3 {
        return None;
    }
    let frame = s.get(..h.frame_len.min(s.len()))?;
    // A tag frame holds no audio (and no bit reservoir): decoding starts after it, as minimp3's does.
    let (from, skip, keep) = match vbr_tag(frame, &h) {
        Some(VbrTag { frames: Some(frames), delay, padding }) => {
            let mut total = u64::from(frames) * h.spf;
            total = total.checked_sub(delay).unwrap_or(total);
            if padding > 0 && total >= padding.unsigned_abs() {
                total -= padding.unsigned_abs();
            }
            if total == 0 {
                return None;
            }
            (frame.len(), delay, Some(total))
        }
        Some(VbrTag { frames: None, .. }) => (frame.len(), 0, None),
        None => (0, 0, None),
    };
    Some(decode_rusty_mp3(s.get(from..)?, skip, keep))
}

/// Decodes from the first frame, dropping `skip` leading frames (samples per channel) and keeping
/// at most `keep` after them. Blocks with another channel count than the first end the sound, as
/// before.
fn decode_rusty_mp3(s: &[u8], mut skip: u64, mut keep: Option<u64>) -> Result<Pcm, AudioError> {
    let mut dec = rusty_mp3::Mp3Decoder::new();
    let mut col: Option<Collector> = None;
    let mut rate = 0;
    let mut chunks = s.chunks(64 * 1024);
    'decode: loop {
        match chunks.next() {
            Some(chunk) => dec.push(chunk),
            None => dec.flush(),
        }
        loop {
            match dec.next_frame() {
                Ok(f) => {
                    let ch = usize::from(f.channels).max(1);
                    let c = col.get_or_insert_with(|| Collector::new(ch));
                    if c.channels != ch {
                        break 'decode;
                    }
                    rate = f.sample_rate;
                    let n = (f.samples.len() / ch) as u64;
                    let lo = skip.min(n);
                    skip -= lo;
                    let mut hi = n;
                    if let Some(k) = keep.as_mut() {
                        hi = lo + (*k).min(n - lo);
                        *k -= hi - lo;
                    }
                    if let Some(block) = f.samples.get(lo as usize * ch..hi as usize * ch) {
                        c.push(block)?;
                    }
                    if keep == Some(0) {
                        break 'decode;
                    }
                }
                Err(rusty_mp3::Error::Again) => break,
                Err(rusty_mp3::Error::Eof) => break 'decode,
                Err(_) => return Err(AudioError::Unreadable),
            }
        }
    }
    let col = col.ok_or(AudioError::Unreadable)?;
    Pcm::new(rate, col.out_channels(), col.samples)
}

/// The offset after the chain of ID3v2 tags at the start of `b` (0 without one).
fn id3v2_end(b: &[u8]) -> usize {
    let mut at = 0usize;
    while b.get(at..at + 3) == Some(b"ID3") {
        let Some(size) = b.get(at + 6..at + 10) else { break };
        let size = size.iter().fold(0usize, |a, &x| (a << 7) | usize::from(x & 0x7f));
        let footer = if b.get(at + 5).is_some_and(|f| f & 0x10 != 0) { 10 } else { 0 };
        match at.checked_add(10 + size + footer) {
            Some(n) if n <= b.len() => at = n,
            _ => break,
        }
    }
    at
}

/// An MPEG audio frame header.
struct Mpeg {
    layer: u8,
    has_crc: bool,
    /// Frame length in bytes, header included (Layer III).
    frame_len: usize,
    /// Samples per frame (Layer III).
    spf: u64,
    /// Side information length (Layer III).
    side_info: usize,
}

fn mpeg_header(b: &[u8]) -> Option<Mpeg> {
    let h = u32::from_be_bytes(b.get(..4)?.try_into().ok()?);
    if h >> 21 != 0x7ff {
        return None;
    }
    let version = (h >> 19) & 3; // 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5
    let layer = match (h >> 17) & 3 {
        1 => 3,
        2 => 2,
        3 => 1,
        _ => return None,
    };
    let (bitrate, rate) = ((h >> 12) & 0xf, (h >> 10) & 3);
    if version == 1 || bitrate == 0 || bitrate == 15 || rate == 3 {
        return None;
    }
    let mpeg1 = version == 3;
    let shift = if mpeg1 {
        0
    } else if version == 2 {
        1
    } else {
        2
    };
    let sample_rate = [44_100usize, 48_000, 32_000].get(rate as usize)? >> shift;
    let mono = (h >> 6) & 3 == 3;
    let padding = ((h >> 9) & 1) as usize;
    const L3_V1: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const L3_V2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let kbps = *if mpeg1 { &L3_V1 } else { &L3_V2 }.get(bitrate as usize)?;
    let frame_len = if mpeg1 { 144_000 * kbps / sample_rate } else { 72_000 * kbps / sample_rate } + padding;
    Some(Mpeg {
        layer,
        has_crc: (h >> 16) & 1 == 0,
        frame_len,
        spf: if mpeg1 { 1152 } else { 576 },
        side_info: match (mpeg1, mono) {
            (true, true) => 17,
            (true, false) => 32,
            (false, true) => 9,
            (false, false) => 17,
        },
    })
}

/// A Xing/Info frame as minimp3 reads it (`mp3dec_check_vbrtag`): the frame count it records, and
/// minimp3's trims from the LAME/Lavc extension (the encoder delay plus the decoder's 529, and the
/// padding less 529; both 0 without the extension).
struct VbrTag {
    frames: Option<u32>,
    delay: u64,
    padding: i64,
}

fn vbr_tag(frame: &[u8], h: &Mpeg) -> Option<VbrTag> {
    let size = frame.len();
    if size < 4 + 8 {
        return None;
    }
    let mut off = 4 + if h.has_crc { 2 } else { 0 } + h.side_info;
    if off > size || size - off < 8 {
        return None;
    }
    let tag = frame.get(off..)?;
    if tag.get(..4) != Some(b"Xing") && tag.get(..4) != Some(b"Info") {
        return None;
    }
    // The side information of a tag frame is zero (minimp3 checks it parses).
    if frame.get(4 + if h.has_crc { 2 } else { 0 }..off)?.iter().any(|&x| x != 0) {
        return None;
    }
    let flags = *tag.get(7)?;
    if flags & 1 == 0 {
        return Some(VbrTag { frames: None, delay: 0, padding: 0 });
    }
    off += 8;
    if size - off < 4 {
        return None;
    }
    let frames = u32::from_be_bytes(frame.get(off..off + 4)?.try_into().ok()?);
    off += 4;
    for (flag, len) in [(2u8, 4usize), (4, 100), (8, 4)] {
        if flags & flag != 0 {
            if size - off < len {
                return None;
            }
            off += len;
        }
    }
    if size - off < 1 {
        return None;
    }
    let (mut delay, mut padding) = (0, 0);
    if *frame.get(off)? != 0 {
        // Extension (LAME, Lavc, etc.); they share this layout.
        if size - off <= 35 {
            return None;
        }
        let t = frame.get(off + 21..off + 24)?;
        let (t0, t1, t2) = (u64::from(*t.first()?), u64::from(*t.get(1)?), u64::from(*t.get(2)?));
        delay = ((t0 << 4) | (t1 >> 4)) + 529;
        padding = (((t1 & 0xF) << 8) | t2) as i64 - 529;
    }
    Some(VbrTag { frames: Some(frames), delay, padding })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// The house decoder and the decoder it replaced read the fixture alike: the same rate,
    /// channels and length, and the samples within MP3 decoders' rounding of each other.
    #[test]
    fn rusty_mp3_decodes_the_fixture_like_nanomp3() {
        let data = include_bytes!("../tests/data/tone.mp3");
        let ours = house(data).expect("Layer III at the start").unwrap();
        let theirs = decode_nanomp3(data).unwrap();
        assert_eq!((ours.rate, ours.channels, ours.frames()), (theirs.rate, theirs.channels, theirs.frames()));
        let worst = ours.samples.iter().zip(&theirs.samples).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-3, "largest difference {worst}");
    }

    #[test]
    fn layer_one_and_two_and_junk_go_to_nanomp3() {
        // An MPEG-1 Layer II header: no house decoder.
        assert!(house(&[0xFF, 0xFD, 0x90, 0x00, 0, 0, 0, 0]).is_none());
        assert!(house(b"junk before any frame").is_none());
    }
}
