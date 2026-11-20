//! MP3 (MPEG-1/2/2.5 audio Layers I, II and III). The MP3 patents have expired; decoding is
//! royalty-free. Tags are skipped, and the encoder delay and padding are trimmed when the file's
//! LAME tag records them (gapless).
//!
//! Every layer is decoded by `rusty_mp3` (Remade With Rust, pure Rust, MIT OR Apache-2.0).
//!
//! * Layer III, with the trims minimp3's reader applies (`nanomp3`'s, before): a Xing/Info frame
//!   at the start holds no audio, and with the LAME/Lavc extension the encoder delay plus the
//!   decoder's 529 samples are dropped from the start and the padding less 529 from the end of the
//!   length the tag records.
//! * Layers I and II are framed by `rff-format-mp3` and decoded a frame at a time (as Freehold Sound
//!   and Deck read them): fed the bytes whole, `rusty_mp3` gives nothing for one whole frame
//!   followed by a cut-off one, and the demuxer delivers that frame. A stream the demuxer finds no
//!   frame in is fed whole.
//! * A file whose first frame isn't right after its ID3v2 tags (junk before it) starts at the first
//!   frame minimp3's sync rule confirms, as `nanomp3` found it; with no such frame, `rusty_mp3` is
//!   fed the bytes whole and finds what frames it can.
//!
//! `nanomp3` (a port of minimp3) decoded Layers I and II and those odd starts before; it is gone.

use crate::{AudioError, Collector, Pcm};
use rff_core::{Error as RffError, MediaType};

pub fn decode(data: &[u8]) -> Result<Pcm, AudioError> {
    let body = data.get(id3v2_end(data)..).unwrap_or_default();
    let start = if mpeg_header(body).is_some() { Some(0) } else { find_frame(body).map(|(at, _)| at) };
    let Some(s) = start.and_then(|at| body.get(at..)) else {
        // No frame the sync rule confirms: rusty_mp3 looks for frames itself.
        return decode_rusty_mp3(body, 0, None);
    };
    match mpeg_header(s) {
        Some(h) if h.layer == 3 => layer3(s, &h),
        Some(_) => layer12(s),
        None => decode_rusty_mp3(s, 0, None),
    }
}

/// Layer III from its first frame `s`: the Xing/LAME trims, then rusty_mp3.
fn layer3(s: &[u8], h: &Mpeg) -> Result<Pcm, AudioError> {
    let frame = s.get(..h.frame_len.min(s.len())).unwrap_or_default();
    // A tag frame holds no audio (and no bit reservoir): decoding starts after it, as minimp3's does.
    let (from, skip, keep) = match vbr_tag(frame, h) {
        Some(VbrTag { frames: Some(frames), delay, padding }) => {
            let mut total = u64::from(frames) * h.spf;
            total = total.checked_sub(delay).unwrap_or(total);
            if padding > 0 && total >= padding.unsigned_abs() {
                total -= padding.unsigned_abs();
            }
            if total == 0 { (frame.len(), 0, None) } else { (frame.len(), delay, Some(total)) }
        }
        Some(VbrTag { frames: None, .. }) => (frame.len(), 0, None),
        None => (0, 0, None),
    };
    decode_rusty_mp3(s.get(from..).unwrap_or_default(), skip, keep)
}

/// Layer I or II from its first frame `s`: one packet per frame from `rff-format-mp3`, each
/// decoded by rusty_mp3; fed whole when the demuxer finds no frame.
fn layer12(s: &[u8]) -> Result<Pcm, AudioError> {
    let frames = match demux_frames(s) {
        Some(f) if !f.is_empty() => f,
        _ => return decode_rusty_mp3(s, 0, None),
    };
    let mut dec = rusty_mp3::Mp3Decoder::new();
    let mut out = Out::default();
    for f in &frames {
        dec.push(f);
        if out.drain(&mut dec, &mut 0, &mut None)? {
            return out.finish();
        }
    }
    dec.flush();
    out.drain(&mut dec, &mut 0, &mut None)?;
    out.finish()
}

/// The frames of a Layer I/II stream, as `rff-format-mp3` frames them (`None`: it can't read the
/// stream at all).
fn demux_frames(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut formats = rff_format::FormatRegistry::new();
    rff_format_mp3::register(&mut formats);
    let mut demux = formats.open_demuxer("mp2", Box::new(std::io::Cursor::new(s.to_vec()))).ok()?;
    let streams = demux.read_header().ok()?;
    let stream = streams.into_iter().find(|st| st.media_type == MediaType::Audio)?;
    let mut frames = Vec::new();
    loop {
        match demux.read_packet() {
            Ok(p) if p.stream_index == stream.index => frames.push(p.data.to_vec()),
            Ok(_) => {}
            Err(RffError::Eof) => break,
            // A damaged tail: keep the frames before it.
            Err(_) => break,
        }
    }
    Some(frames)
}

/// What rusty_mp3 has decoded so far, with the trims and the channel rule applied.
#[derive(Default)]
struct Out {
    col: Option<Collector>,
    rate: u32,
}

impl Out {
    /// Takes every frame rusty_mp3 has ready, dropping `skip` leading frames (samples per channel)
    /// and keeping at most `keep` after them. `Ok(true)`: the sound has ended (a block with another
    /// channel count than the first, or `keep` reached).
    fn drain(&mut self, dec: &mut rusty_mp3::Mp3Decoder, skip: &mut u64, keep: &mut Option<u64>) -> Result<bool, AudioError> {
        loop {
            match dec.next_frame() {
                Ok(f) => {
                    let ch = usize::from(f.channels).max(1);
                    let c = self.col.get_or_insert_with(|| Collector::new(ch));
                    if c.channels != ch {
                        return Ok(true);
                    }
                    self.rate = f.sample_rate;
                    let n = (f.samples.len() / ch) as u64;
                    let lo = (*skip).min(n);
                    *skip -= lo;
                    let mut hi = n;
                    if let Some(k) = keep.as_mut() {
                        hi = lo + (*k).min(n - lo);
                        *k -= hi - lo;
                    }
                    if let Some(block) = f.samples.get(lo as usize * ch..hi as usize * ch) {
                        c.push(block)?;
                    }
                    if *keep == Some(0) {
                        return Ok(true);
                    }
                }
                Err(rusty_mp3::Error::Again | rusty_mp3::Error::Eof) => return Ok(false),
                Err(_) => return Err(AudioError::Unreadable),
            }
        }
    }

    fn finish(self) -> Result<Pcm, AudioError> {
        let col = self.col.ok_or(AudioError::Unreadable)?;
        Pcm::new(self.rate, col.out_channels(), col.samples)
    }
}

/// Decodes from the first frame, dropping `skip` leading frames (samples per channel) and keeping
/// at most `keep` after them. Blocks with another channel count than the first end the sound, as
/// before.
fn decode_rusty_mp3(s: &[u8], mut skip: u64, mut keep: Option<u64>) -> Result<Pcm, AudioError> {
    let mut dec = rusty_mp3::Mp3Decoder::new();
    let mut out = Out::default();
    for chunk in s.chunks(64 * 1024) {
        dec.push(chunk);
        if out.drain(&mut dec, &mut skip, &mut keep)? {
            return out.finish();
        }
    }
    dec.flush();
    out.drain(&mut dec, &mut skip, &mut keep)?;
    out.finish()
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
    /// Frame length in bytes, header included (0 for a free-format Layer I/II frame, whose
    /// header doesn't give it).
    frame_len: usize,
    /// Samples per frame.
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
    // Bit-rate index 0 is free format: rusty_mp3 decodes it for Layers I and II, not Layer III.
    if version == 1 || bitrate == 15 || rate == 3 || (bitrate == 0 && layer == 3) {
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
    let kbps = *kbps_table(layer, mpeg1).get(bitrate as usize)?;
    let frame_len = match layer {
        _ if kbps == 0 => 0,
        1 => (12_000 * kbps / sample_rate + padding) * 4,
        3 if !mpeg1 => 72_000 * kbps / sample_rate + padding,
        _ => 144_000 * kbps / sample_rate + padding,
    };
    Some(Mpeg {
        layer,
        has_crc: (h >> 16) & 1 == 0,
        frame_len,
        spf: match layer {
            1 => 384,
            3 if !mpeg1 => 576,
            _ => 1152,
        },
        side_info: match (mpeg1, mono) {
            (true, true) => 17,
            (true, false) => 32,
            (false, true) => 9,
            (false, false) => 17,
        },
    })
}

/// Bit rates in kb/s by index, for a layer (1-3) of MPEG-1 or MPEG-2/2.5.
fn kbps_table(layer: u8, mpeg1: bool) -> &'static [usize; 15] {
    const L1_V1: [usize; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
    const L2_V1: [usize; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const L3_V1: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const L1_V2: [usize; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
    const L23_V2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    match (layer, mpeg1) {
        (1, true) => &L1_V1,
        (2, true) => &L2_V1,
        (_, true) => &L3_V1,
        (1, false) => &L1_V2,
        _ => &L23_V2,
    }
}

// ---------------------------------------------------------------------------------------------
// Finding MPEG audio by its frames: minimp3's rule (`mp3d_find_frame`, `mp3dec_detect`), which
// nanomp3 applied before.
// ---------------------------------------------------------------------------------------------

/// A 4-byte frame header as minimp3 reads it.
#[derive(Clone, Copy)]
struct Hdr([u8; 4]);

impl Hdr {
    fn at(b: &[u8], i: usize) -> Option<Hdr> {
        b.get(i..i + 4).and_then(|h| h.try_into().ok()).map(Hdr)
    }
    fn layer(self) -> u8 {
        (self.0[1] >> 1) & 3
    }
    fn valid(self) -> bool {
        let h = self.0;
        h[0] == 0xff && (h[1] & 0xF0 == 0xF0 || h[1] & 0xFE == 0xE2) && self.layer() != 0 && h[2] >> 4 != 15 && (h[2] >> 2) & 3 != 3
    }
    fn free_format(self) -> bool {
        self.0[2] & 0xF0 == 0
    }
    /// Another valid header of the same stream.
    fn same_stream(self, o: Hdr) -> bool {
        o.valid() && (self.0[1] ^ o.0[1]) & 0xFE == 0 && (self.0[2] ^ o.0[2]) & 0x0C == 0 && self.free_format() == o.free_format()
    }
    fn mpeg1(self) -> bool {
        self.0[1] & 0x8 != 0
    }
    fn layer1(self) -> bool {
        self.0[1] & 6 == 6
    }
    fn padding(self) -> usize {
        match (self.0[2] & 2 != 0, self.layer1()) {
            (false, _) => 0,
            (true, true) => 4,
            (true, false) => 1,
        }
    }
    /// The frame's length without padding (`free` for free format).
    fn frame_bytes(self, free: usize) -> usize {
        let samples = if self.layer1() {
            384
        } else if self.0[1] & 14 == 2 {
            576
        } else {
            1152
        };
        // minimp3's table index: 1 = Layer III, 2 = Layer II, 3 = Layer I.
        let layer = match self.layer() {
            1 => 3,
            2 => 2,
            _ => 1,
        };
        let kbps = kbps_table(layer, self.mpeg1()).get(usize::from(self.0[2] >> 4)).copied().unwrap_or(0);
        let rate = [44_100usize, 48_000, 32_000].get(usize::from((self.0[2] >> 2) & 3)).copied().unwrap_or(44_100) >> usize::from(!self.mpeg1()) >> usize::from(self.0[1] & 0x10 == 0);
        let mut n = samples * kbps * 125 / rate.max(1);
        if self.layer1() {
            n &= !3;
        }
        if n != 0 { n } else { free }
    }
}

/// minimp3's frame-sync check: up to 10 following headers of the same stream, each where the one
/// before says it ends, or the end of `b` after at least one.
fn frames_follow(b: &[u8], free: usize) -> bool {
    let Some(first) = Hdr::at(b, 0) else { return false };
    let mut i = 0usize;
    for matched in 0..10 {
        let Some(h) = Hdr::at(b, i) else { return false };
        i += h.frame_bytes(free) + h.padding();
        if i + 4 > b.len() {
            return matched > 0;
        }
        match Hdr::at(b, i) {
            Some(n) if first.same_stream(n) => {}
            _ => return false,
        }
    }
    true
}

/// The first frame in `b` that minimp3 would sync on: its offset and length with padding.
fn find_frame(b: &[u8]) -> Option<(usize, usize)> {
    const MAX_FREE_FORMAT_FRAME: usize = 2304;
    let mut i = 0usize;
    while i + 4 < b.len() {
        let buf = &b[i..];
        if let Some(h) = Hdr::at(buf, 0).filter(|h| h.valid()) {
            // A free-format frame's length is measured to the next header of its stream.
            let mut frame_bytes = h.frame_bytes(0);
            let mut with_padding = frame_bytes + h.padding();
            let mut k = 4usize;
            while frame_bytes == 0 && k < MAX_FREE_FORMAT_FRAME && i + 2 * k + 4 < b.len() {
                if let Some(next) = Hdr::at(buf, k)
                    && h.same_stream(next)
                {
                    let fb = k - h.padding();
                    let next_fb = fb + next.padding();
                    if i + k + next_fb + 4 <= b.len() && Hdr::at(buf, k + next_fb).is_some_and(|n| h.same_stream(n)) {
                        with_padding = k;
                        frame_bytes = fb;
                    }
                }
                k += 1;
            }
            if (frame_bytes != 0 && i + with_padding <= b.len() && frames_follow(buf, frame_bytes)) || (i == 0 && with_padding == b.len()) {
                return Some((i, with_padding));
            }
        }
        i += 1;
    }
    None
}

/// Whether `data` is MPEG audio, by the rule nanomp3's `detect` applied: an ID3v2 tag, or a frame
/// minimp3 syncs on in the first 16 KiB once ID3v1 and APEv2 tags are taken off the end.
pub(crate) fn detect(data: &[u8]) -> bool {
    if data.len() < 10 {
        return false;
    }
    let id3v2 = data.starts_with(b"ID3") && data[5] & 15 == 0 && data[6..10].iter().all(|&b| b & 0x80 == 0);
    if id3v2 {
        return true;
    }
    let body = strip_trailing_tags(data);
    find_frame(&body[..body.len().min(16 * 1024)]).is_some()
}

/// `b` without an ID3v1 tag (and its extended `TAG+` block) and an APEv2 tag at the end.
fn strip_trailing_tags(b: &[u8]) -> &[u8] {
    let mut n = b.len();
    if n >= 128 && &b[n - 128..n - 125] == b"TAG" {
        n -= 128;
        if n >= 227 && &b[n - 227..n - 223] == b"TAG+" {
            n -= 227;
        }
    }
    if n > 32 && &b[n - 32..n - 24] == b"APETAGEX" {
        let footer = &b[n - 32..n];
        let size = u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]) as usize;
        let header = footer[23] & 0x80 != 0;
        // The size counts the items and the footer, not the optional header.
        let rest = size.saturating_sub(32) + if header { 32 } else { 0 };
        n -= 32;
        if n >= rest {
            n -= rest;
        }
    }
    &b[..n]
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

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
    }

    /// MPEG-1 Layer II frames of silence, 48 kHz stereo at 192 kb/s (576 bytes each): a valid
    /// header, then all-zero allocation, so each decodes to 1,152 samples of silence.
    fn layer2_silence(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..frames {
            let mut f = vec![0u8; 576];
            f[..4].copy_from_slice(&[0xFF, 0xFD, 0xA4, 0x00]);
            out.extend_from_slice(&f);
        }
        out
    }

    #[test]
    fn layer3_fixture_decodes_at_its_rate_and_length() {
        let pcm = decode(&fixture("tone.mp3")).unwrap();
        // -1's decode of the same file (rusty_mp3 for Layer III, nanomp3's trims).
        assert_eq!((pcm.rate, pcm.channels, pcm.frames()), (22_050, 1, 11_554));
    }

    #[test]
    fn layer_one_and_two_go_through_rff_format_mp3_to_rusty_mp3() {
        let data = layer2_silence(6);
        assert!(detect(&data), "Layer II is MPEG audio");
        let frames = demux_frames(&data).unwrap();
        assert_eq!(frames.len(), 6, "one packet per frame");
        let pcm = decode(&data).unwrap();
        assert_eq!((pcm.rate, pcm.channels, pcm.frames()), (48_000, 2, 6 * 1152));
        assert!(pcm.samples.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn one_whole_frame_before_a_cut_off_one_decodes() {
        // Freehold Sound -4's case: the demuxer confirms the first frame by the next header.
        let mut data = layer2_silence(2);
        data.truncate(576 + 576 * 6 / 10);
        let pcm = decode(&data).unwrap();
        assert_eq!(pcm.frames(), 1152);
    }

    #[test]
    fn junk_before_the_first_frame_is_skipped_as_minimp3_skips_it() {
        let mut data = b"not audio, then frames".to_vec();
        data.extend(layer2_silence(4));
        assert_eq!(find_frame(&data), Some((22, 576)));
        assert_eq!(decode(&data).unwrap().frames(), 4 * 1152);
        // Layer III after junk keeps its LAME trims (the tag frame is found first).
        let mut l3 = b"JUNK".to_vec();
        let tone = fixture("tone.mp3");
        l3.extend_from_slice(&tone[id3v2_end(&tone)..]);
        assert_eq!(decode(&l3).unwrap().frames(), 11_554);
    }

    #[test]
    fn only_mpeg_audio_is_detected() {
        assert!(detect(&fixture("tone.mp3")));
        assert!(!detect(b"just some text that is long enough to look at"));
        assert!(!detect(&[0xFF; 64]), "sync bytes alone are not frames");
        assert!(!detect(&[0u8; 4096]));
    }
}
