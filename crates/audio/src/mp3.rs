//! MP3 (MPEG-1/2/2.5 audio Layers I, II and III). The MP3 patents have expired; decoding is
//! royalty-free. Tags are skipped, and the encoder delay and padding are trimmed when the file's
//! LAME tag records them (gapless).
//!
//! Every layer is decoded by `rusty_mp3` (Remade With Rust, pure Rust, MIT OR Apache-2.0), a frame
//! at a time. Which frames it is given is decided here, by minimp3's reader rule (`nanomp3`, a port
//! of minimp3, decoded MP3 before): a frame is decoded only when its header continues the stream
//! and the next frame's header does too; after a lost sync, decoding starts again (with a fresh
//! decoder) at the next frame a chain of headers confirms. So a frame a byte flip has damaged, and
//! bytes that only look like MPEG audio, are dropped rather than decoded: `rusty_mp3` decodes such
//! frames to samples far outside full scale (up to 7e5 on a movie's bytes, 13.7 on a damaged silent
//! Layer I file), and `rff-format-mp3` framed them (Freehold Ani -2, reported upstream).
//!
//! * Layer III keeps the trims minimp3's reader applies: a Xing/Info frame first holds no audio,
//!   and with the LAME/Lavc extension the encoder delay plus the decoder's 529 samples are dropped
//!   from the start and the padding less 529 from the end of the length the tag records.
//! * Junk before the first frame is skipped to the first frame the sync rule confirms.

use crate::{AudioError, Collector, Pcm};
use std::ops::Range;

pub fn decode(data: &[u8]) -> Result<Pcm, AudioError> {
    // minimp3's reader works on the bytes between the ID3v2 tags and the trailing ID3v1/APE tags.
    let body = strip_trailing_tags(data.get(id3v2_end(data)..).unwrap_or_default());
    let runs = trusted_runs(body);
    let first = runs.first().and_then(|r| r.first()).cloned().ok_or(AudioError::Unreadable)?;
    let frame = body.get(first).unwrap_or_default();
    // Layer III: a Xing/Info frame first holds no audio (and no bit reservoir), and its LAME tag
    // gives the trims, as minimp3's reader reads them.
    let (drop_first, skip, keep) = match mpeg_header(frame) {
        Some(h) if h.layer == 3 => match vbr_tag(frame, &h) {
            Some(VbrTag { frames: Some(frames), delay, padding }) => {
                let mut total = u64::from(frames) * h.spf;
                total = total.checked_sub(delay).unwrap_or(total);
                if padding > 0 && total >= padding.unsigned_abs() {
                    total -= padding.unsigned_abs();
                }
                if total == 0 { (true, 0, None) } else { (true, delay, Some(total)) }
            }
            Some(VbrTag { frames: None, .. }) => (true, 0, None),
            None => (false, 0, None),
        },
        _ => (false, 0, None),
    };
    decode_runs(body, &runs, drop_first, skip, keep)
}

/// The frames minimp3's reader (`mp3dec_decode_frame`) would decode, as runs of back-to-back
/// frames. A frame is taken only when its header continues the stream of the frame before it and
/// the header right after it does too (or it ends the data, or fewer bytes than a header follow
/// it). Anything else is a lost sync: minimp3 starts over at the next frame its sync rule confirms
/// (a chain of headers, [`find_frame`]), with a fresh decoder, so a damaged frame, or bytes that
/// only look like frames, are dropped instead of decoded. Decoding stops for good at a frame of
/// another layer or sample rate than the first, as nanomp3's reader stopped.
fn trusted_runs(b: &[u8]) -> Vec<Vec<Range<usize>>> {
    let mut runs: Vec<Vec<Range<usize>>> = Vec::new();
    let mut pos = 0usize;
    // The previous frame's header and the stream's free-format frame length (0 when not free).
    let mut lock: Option<(Hdr, usize)> = None;
    // Layer, MPEG version bits and sample-rate index of the first frame.
    let mut first: Option<(u8, u8, u8)> = None;
    while pos + 4 <= b.len() {
        let mut size = 0usize;
        if let Some((prev, free)) = lock
            && let Some(h) = Hdr::at(b, pos).filter(|h| prev.same_stream(*h))
        {
            let s = h.frame_bytes(free) + h.padding();
            let end = pos + s;
            let next_ok = |n: Hdr| h.same_stream(n);
            if s > 4 && end <= b.len() && (b.len() - end < 4 || Hdr::at(b, end).is_some_and(next_ok)) {
                size = s;
            }
        }
        if size == 0 {
            // Lost (or never had) the sync: the next frame the sync rule confirms starts a new run.
            let Some((at, with_padding, free)) = b.get(pos..).and_then(find_frame) else { break };
            pos += at;
            if pos + with_padding > b.len() {
                break;
            }
            size = with_padding;
            lock = Hdr::at(b, pos).map(|h| (h, free));
            runs.push(Vec::new());
        } else if let Some((_, free)) = lock {
            lock = Hdr::at(b, pos).map(|h| (h, free));
        }
        // nanomp3's reader stops for good at a frame of another layer or sample rate than the
        // first (`FormatChanged`).
        let key = |h: Hdr| (h.layer(), h.0[1] & 0x18, (h.0[2] >> 2) & 3);
        let Some(h) = Hdr::at(b, pos) else { break };
        match first {
            Some(f) if f != key(h) => break,
            None => first = Some(key(h)),
            _ => {}
        }
        if let Some(run) = runs.last_mut() {
            run.push(pos..pos + size);
        }
        pos += size;
    }
    runs.retain(|r| !r.is_empty());
    runs
}

/// Whether a free-format Layer I/II frame of `len` bytes (padding included) is one the standard
/// allows: Layer I frames are whole 4-byte slots, and no frame is shorter than half a frame at the
/// layer's lowest table bit rate (rusty_mp3's own lower bound when it measures free format). Runs
/// of bytes like `FF FF 00 FF` in an uncompressed picture pass minimp3's sync rule as free-format
/// Layer I; minimp3 decodes such frames to nothing (they ask for more bits than they hold), and
/// rusty_mp3, which can't be checked for that on a free-format frame, to noise. So they aren't
/// decoded.
fn plausible_free(h: &rusty_mp3::layer12::Layer12Header, len: usize) -> bool {
    let free = len.saturating_sub(h.padding_bytes());
    let slots_ok = h.layer != rusty_mp3::layer12::Layer::I || free.is_multiple_of(4);
    slots_ok && free >= h.min_free_format_size() && free <= rusty_mp3::layer12::MAX_FREE_FORMAT_FRAME
}

/// Decodes the runs with rusty_mp3, dropping `skip` leading samples per channel and keeping at most
/// `keep`: Layers I and II a trusted frame at a time, with a fresh decoder for each run (as minimp3
/// resets after a lost sync); Layer III as one span.
fn decode_runs(b: &[u8], runs: &[Vec<Range<usize>>], drop_first: bool, mut skip: u64, mut keep: Option<u64>) -> Result<Pcm, AudioError> {
    let mut out = Out::default();
    for (k, run) in runs.iter().enumerate() {
        // Layers I and II: each trusted frame straight to rusty_mp3's frame decoder (its stream
        // decoder would re-sync on its own terms and take frames this rule dropped).
        let first = run.first().and_then(|r| Hdr::at(b, r.start));
        if first.is_some_and(|h| h.layer() != 1) {
            let mut l12 = rusty_mp3::layer12::Layer12Decode::new();
            for r in run {
                let frame = b.get(r.clone()).unwrap_or_default();
                let Some(head) = frame.first_chunk::<4>() else { continue };
                let Ok(h) = rusty_mp3::layer12::Layer12Header::parse(*head) else { continue };
                if h.is_free_format() && !plausible_free(&h, frame.len()) {
                    l12 = rusty_mp3::layer12::Layer12Decode::new();
                    continue;
                }
                let Some(pcm) = decode_inside(&mut l12, &h, frame) else {
                    // minimp3 drops such a frame and starts over (`bs_frame->pos > limit`).
                    l12 = rusty_mp3::layer12::Layer12Decode::new();
                    continue;
                };
                let channels = if h.channels() == 2 { 2 } else { 1 };
                if out.take(h.sample_rate, channels, &pcm, &mut skip, &mut keep)? {
                    return out.finish();
                }
            }
            continue;
        }
        // Layer III (every run has the first run's layer): one decoder over the bytes from the
        // first trusted frame to the end of the last. rusty_mp3's Layer III decoder skips damage
        // the way minimp3 does (it decoded every damaged Layer III file in the -2 corpus exactly as
        // nanomp3 did), and the bit reservoir carries over a dropped frame as in minimp3; a fresh
        // decoder per run lost more of a damaged file. What isn't a stream at all never gets here.
        let start = if k == 0 && drop_first { run.first().map_or(0, |r| r.end) } else { run.first().map_or(0, |r| r.start) };
        let end = runs.last().and_then(|r| r.last()).map_or(start, |r| r.end);
        let mut dec = rusty_mp3::Mp3Decoder::new();
        for chunk in b.get(start..end).unwrap_or_default().chunks(64 * 1024) {
            dec.push(chunk);
            if out.drain(&mut dec, &mut skip, &mut keep)? {
                return out.finish();
            }
        }
        dec.flush();
        out.drain(&mut dec, &mut skip, &mut keep)?;
        return out.finish();
    }
    out.finish()
}

/// Whether a Layer I/II frame's side information asks for more bits than the frame holds, which
/// minimp3 checks (and drops the frame) and rusty_mp3 doesn't: it reads zeros past the end. Told by
/// decoding the frame once more, from the same decoder state, with set bits after its end: a frame
/// that stays inside itself decodes the same. (A damaged allocation is the usual cause; such a
/// frame decodes to noise. Free-format frames are left alone: their length picks their table.)
/// Returns the frame's samples, advancing `dec`, or `None` (and `dec` untouched) when it does.
fn decode_inside(dec: &mut rusty_mp3::layer12::Layer12Decode, h: &rusty_mp3::layer12::Layer12Header, frame: &[u8]) -> Option<Vec<f32>> {
    if h.is_free_format() {
        return Some(dec.decode_frame(h, frame));
    }
    let mut padded = frame.to_vec();
    padded.resize(frame.len() + 2048, 0xFF);
    let mut probe = dec.clone();
    let pcm = probe.decode_frame(h, frame);
    if dec.clone().decode_frame(h, &padded) != pcm {
        return None;
    }
    *dec = probe;
    Some(pcm)
}

/// A decoded frame with a sample beyond this (+12 dB over full scale) is dropped, as minimp3 drops
/// a Layer I/II frame whose side information asks for more bits than the frame holds: rusty_mp3
/// reads zeros past a frame's end instead, and decodes such a frame (and the reserved scalefactor
/// index 63) to samples up to 7e5. Real MPEG audio stays within a few dB of full scale; every clean
/// file in the Freehold Ani -2 corpus peaks under 0.3.
const MAX_FRAME_PEAK: f32 = 4.0;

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
                    if self.take(f.sample_rate, usize::from(f.channels), &f.samples, skip, keep)? {
                        return Ok(true);
                    }
                }
                Err(rusty_mp3::Error::Again | rusty_mp3::Error::Eof) => return Ok(false),
                Err(_) => return Err(AudioError::Unreadable),
            }
        }
    }

    /// One decoded frame (interleaved `samples`), with the backstop, the trims and the channel
    /// rule. `Ok(true)`: the sound has ended.
    fn take(&mut self, rate: u32, channels: usize, samples: &[f32], skip: &mut u64, keep: &mut Option<u64>) -> Result<bool, AudioError> {
        // The backstop: a frame that decodes far past full scale is damage, not sound.
        if samples.iter().any(|s| s.abs() > MAX_FRAME_PEAK) {
            return Ok(false);
        }
        let ch = channels.max(1);
        let c = self.col.get_or_insert_with(|| Collector::new(ch));
        if c.channels != ch {
            return Ok(true);
        }
        self.rate = rate;
        let n = (samples.len() / ch) as u64;
        let lo = (*skip).min(n);
        *skip -= lo;
        let mut hi = n;
        if let Some(k) = keep.as_mut() {
            hi = lo + (*k).min(n - lo);
            *k -= hi - lo;
        }
        if let Some(block) = samples.get(lo as usize * ch..hi as usize * ch) {
            c.push(block)?;
        }
        Ok(*keep == Some(0))
    }

    fn finish(self) -> Result<Pcm, AudioError> {
        let col = self.col.ok_or(AudioError::Unreadable)?;
        Pcm::new(self.rate, col.out_channels(), col.samples)
    }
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
    // The frame's length comes from the sync walk; here only the fields the trims read.
    let mono = (h >> 6) & 3 == 3;
    kbps_table(layer, mpeg1).get(bitrate as usize)?;
    Some(Mpeg {
        layer,
        has_crc: (h >> 16) & 1 == 0,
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

/// The first frame in `b` that minimp3 would sync on: its offset, its length with padding, and the
/// stream's free-format frame length (0 when the bit rate is given).
fn find_frame(b: &[u8]) -> Option<(usize, usize, usize)> {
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
                return Some((i, with_padding, if h.free_format() { frame_bytes } else { 0 }));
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
    fn layer_one_and_two_are_decoded_by_rusty_mp3_a_frame_at_a_time() {
        let data = layer2_silence(6);
        assert!(detect(&data), "Layer II is MPEG audio");
        let runs = trusted_runs(&data);
        assert_eq!(runs.len(), 1, "one run");
        assert_eq!(runs[0], (0..6).map(|k| k * 576..(k + 1) * 576).collect::<Vec<_>>(), "one range per frame");
        let pcm = decode(&data).unwrap();
        assert_eq!((pcm.rate, pcm.channels, pcm.frames()), (48_000, 2, 6 * 1152));
        assert!(pcm.samples.iter().all(|&s| s == 0.0));
    }

    /// The Freehold Ani -2 gate's damaged file: Sound's four-frame silent Layer I fixture with 16
    /// bytes XORed with 0x5A, 7 apart, from 30% of the file. minimp3 (nanomp3, -1) gave one frame
    /// of silence; rusty_mp3 fed the bytes as rff-format-mp3 framed them gave a frame peaking at
    /// 13.7 (+23 dB over full scale).
    #[test]
    fn a_damaged_silent_layer_one_file_stays_silent() {
        let mut data = fixture("silence.mp1");
        assert_eq!(decode(&data).unwrap().frames(), 4 * 384);
        let at = data.len() * 30 / 100;
        for j in 0..16 {
            if let Some(b) = data.get_mut(at + j * 7) {
                *b ^= 0x5A;
            }
        }
        let pcm = decode(&data).unwrap();
        let peak = pcm.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak <= 1.0, "peak {peak}: a damaged frame was decoded");
        assert_eq!(pcm.frames(), 384, "the frames minimp3 kept");
    }

    /// A frame whose header a flip changed (here the second of six: its sample rate) breaks the
    /// stream: like minimp3, Ani drops it and the frame before it (whose next header doesn't
    /// match), and starts again where a chain of headers confirms the stream.
    #[test]
    fn a_frame_after_a_damaged_header_is_dropped_until_the_stream_is_confirmed() {
        let mut data = layer2_silence(6);
        data[576 + 2] ^= 0x0C; // frame 2: 48 kHz -> another rate
        let runs = trusted_runs(&data);
        assert_eq!(runs, vec![(2..6).map(|k| k * 576..(k + 1) * 576).collect::<Vec<_>>()]);
        let pcm = decode(&data).unwrap();
        assert_eq!(pcm.frames(), 4 * 1152);
        assert!(pcm.samples.iter().all(|&s| s == 0.0));
    }

    /// Bytes like an uncompressed picture's rows (`FF FF 00 FF` every few bytes) pass minimp3's
    /// sync rule as free-format Layer I frames of impossible length; nanomp3 decoded them to
    /// nothing, rusty_mp3 decoded them to noise. They aren't decoded. A frame of another layer or
    /// rate after the stream started ends it, as nanomp3's reader ended it.
    #[test]
    fn impossible_free_format_frames_and_a_change_of_format_give_nothing_more() {
        let pixels: Vec<u8> = [0xFF, 0xFF, 0x00, 0xFF, 0x12, 0x34].repeat(400);
        assert!(detect(&pixels), "minimp3's rule takes these bytes for MPEG audio, as before");
        assert!(!trusted_runs(&pixels).is_empty());
        assert!(decode(&pixels).is_err());
        // 97-byte "frames" (not whole 4-byte slots), as in a picture's rows; their bytes would
        // decode (to silence here), so only the length rule keeps them out.
        let mut rows = Vec::new();
        for _ in 0..40 {
            rows.extend_from_slice(&[0xFF, 0xFF, 0x00, 0xFF]);
            rows.extend_from_slice(&[0u8; 93]);
        }
        assert_eq!(trusted_runs(&rows).first().map(|r| r.len()), Some(40), "minimp3's rule takes them");
        assert!(decode(&rows).is_err(), "{:?}", decode(&rows).map(|p| p.frames()));
        // Twelve Layer II frames at 48 kHz, then four at 44.1 kHz (192 kb/s: 626 bytes).
        let mut mixed = layer2_silence(12);
        for _ in 0..4 {
            let mut f = vec![0u8; 626];
            f[..4].copy_from_slice(&[0xFF, 0xFD, 0xA0, 0x00]);
            mixed.extend_from_slice(&f);
        }
        // The last 48 kHz frame isn't followed by its stream (minimp3 drops it too); the
        // 44.1 kHz frames are another format: eleven frames in all.
        assert_eq!(decode(&mixed).unwrap().frames(), 11 * 1152, "{:?}", trusted_runs(&mixed));
    }

    /// A Layer II frame whose allocation asks for more bits than it holds (its side information
    /// damaged; here all set) is dropped, as minimp3 drops it, and the clean frames around it stay.
    #[test]
    fn a_frame_that_reads_past_its_end_is_dropped() {
        let mut data = layer2_silence(4);
        for b in &mut data[576 + 4..2 * 576] {
            *b = 0xFF;
        }
        let h = rusty_mp3::layer12::Layer12Header::parse([0xFF, 0xFD, 0xA4, 0x00]).unwrap();
        let mut dec = rusty_mp3::layer12::Layer12Decode::new();
        assert!(decode_inside(&mut dec, &h, &data[..576]).is_some(), "a clean frame decodes");
        assert!(decode_inside(&mut dec, &h, &data[576..2 * 576]).is_none(), "the damaged frame is refused");
        let pcm = decode(&data).unwrap();
        assert_eq!(pcm.frames(), 3 * 1152);
        assert!(pcm.samples.iter().all(|&s| s == 0.0));
    }

    /// The backstop: a decoded frame with a sample beyond +12 dB over full scale is dropped; one
    /// within it is kept.
    #[test]
    fn the_backstop_drops_a_frame_far_past_full_scale() {
        let mut out = Out::default();
        let (mut skip, mut keep) = (0u64, None);
        let loud = [0.1f32, -5.0, 0.2, 0.3];
        assert!(!out.take(48_000, 2, &loud, &mut skip, &mut keep).unwrap());
        assert!(out.col.is_none(), "nothing taken from the loud frame");
        let quiet = [0.1f32, -0.9, 1.5, 0.3];
        assert!(!out.take(48_000, 2, &quiet, &mut skip, &mut keep).unwrap());
        assert_eq!(out.finish().unwrap().samples, quiet.to_vec());
    }

    /// Bytes that only look like MPEG audio for a moment (one header after junk, the next one
    /// missing) decode to nothing, as with minimp3.
    #[test]
    fn a_lone_header_in_other_bytes_is_not_decoded() {
        let mut data: Vec<u8> = (0..4000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8 & 0x7F).collect();
        data[1000..1004].copy_from_slice(&[0xFF, 0xFD, 0xA4, 0x00]);
        assert!(trusted_runs(&data).is_empty());
        assert!(decode(&data).is_err());
    }

    #[test]
    fn one_whole_frame_before_a_cut_off_one_decodes() {
        // Freehold Sound -4's case: the next header (of the cut-off frame) confirms the first.
        let mut data = layer2_silence(2);
        data.truncate(576 + 576 * 6 / 10);
        let pcm = decode(&data).unwrap();
        assert_eq!(pcm.frames(), 1152);
    }

    #[test]
    fn junk_before_the_first_frame_is_skipped_as_minimp3_skips_it() {
        let mut data = b"not audio, then frames".to_vec();
        data.extend(layer2_silence(4));
        assert_eq!(find_frame(&data), Some((22, 576, 0)));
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
