//! Video export on Remade With Rust codecs (house build): no external program.
//!
//! * `.mp4`: H.264 (`rusty_h264`, High profile, no B-frames) and AAC-LC (`rusty_aac`) in MP4
//!   (`rff-format-mp4`).
//! * `.webm`: VP9 (`rusty_vp9`) and Opus (`rusty-opus`) in WebM (`rff-format-mkv`).
//!
//! Upstream AniCraft streamed its frames to the person's own ffmpeg (libx264 CRF 18 or
//! libvpx-vp9 CRF 30, AAC 192 kb/s or Opus 160 kb/s, `+faststart`). The frames reach the encoders
//! as ffmpeg's `pad` and `format=yuv420p` filters gave them: padded to even sizes with black, and
//! turned into 4:2:0 BT.601 limited-range YCbCr (alpha dropped). Sound is mixed straight to
//! 48 kHz stereo (upstream mixed a 16-bit WAV for ffmpeg).
//!
//! Frames are encoded as they come; the sound track is encoded once, up front (the movie's
//! sounds are bounded: `anicraft_audio::MAX_SAMPLES`), and interleaved by time. MP4 files are
//! written with their `moov` in front, as upstream's `+faststart` wrote them: rff-format-mp4's own
//! `movflags=+faststart`. Since rff-format-mp4 0.7 it spools the movie's samples to a temporary
//! file (in the system's temp folder, removed when the muxer is dropped) instead of holding them
//! in memory until the trailer.

use rff_core::{CodecId, Packet, Rational};
use rff_format::{FormatRegistry, Muxer, Stream};
use std::collections::VecDeque;
use std::path::Path;

/// The two containers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// H.264 + AAC in MP4.
    Mp4,
    /// H.264 + AAC in QuickTime (`.mov`; upstream's ffmpeg took that extension too).
    Mov,
    /// VP9 + Opus in WebM.
    WebM,
}

/// Sound is encoded at this rate (Opus needs 48 kHz; AAC takes it too).
pub const AUDIO_RATE: u32 = 48_000;
/// H.264 quantiser: chosen by the size/quality sweep in the Freehold note (upstream: x264 CRF 18).
pub const H264_QP: u8 = 20;
/// VP9 quality on the 0..63 scale (upstream: libvpx-vp9 CRF 30; rusty_vp9 maps it to qindex × 4).
pub const VP9_CRF: u32 = 30;
/// Upstream's audio bit rates.
pub const AAC_BITRATE: u32 = 192_000;
pub const OPUS_BITRATE: i32 = 160_000;
/// A key frame at least this often (x264's default keyint; rusty_vp9's `keyframe_interval`).
pub const KEYINT: u32 = 250;
/// Samples the AAC encoder puts before the first real one (one frame of priming).
pub const AAC_PRIMING: i64 = 1024;
/// Opus frame: 20 ms at 48 kHz.
const OPUS_FRAME: usize = 960;
/// Samples the Opus encoder delays its output by (the OpusHead pre-skip), measured in the
/// Freehold note's probe.
pub const OPUS_PRE_SKIP: u16 = 120;

/// What the encoders are told; `width`/`height` are the frame size before padding.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub h264_qp: u8,
    pub vp9_crf: u32,
}

impl Settings {
    pub fn new(kind: Kind, width: u32, height: u32, fps: f32) -> Settings {
        Settings { kind, width, height, fps, h264_qp: H264_QP, vp9_crf: VP9_CRF }
    }
}

/// Coded size: even, as 4:2:0 needs (upstream's `pad=ceil(iw/2)*2:ceil(ih/2)*2`).
pub fn coded_size(w: u32, h: u32) -> (u32, u32) {
    (w + (w & 1), h + (h & 1))
}

/// One 4:2:0 picture.
pub struct Yuv {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// Straight RGBA8 (`w × h`) to padded 4:2:0 BT.601 limited range, alpha dropped, the padding
/// black, chroma the average of each 2×2 block (what ffmpeg's `format=yuv420p` gives for RGB
/// input, to within its rounding).
pub fn rgba_to_yuv420(rgba: &[u8], w: u32, h: u32) -> Yuv {
    let (cw, ch) = coded_size(w, h);
    let (w, h, cw, ch) = (w as usize, h as usize, cw as usize, ch as usize);
    let px = |x: usize, y: usize| -> (i32, i32, i32) {
        if x < w && y < h {
            let i = (y * w + x) * 4;
            match rgba.get(i..i + 3) {
                Some(p) => (i32::from(p[0]), i32::from(p[1]), i32::from(p[2])),
                None => (0, 0, 0),
            }
        } else {
            (0, 0, 0)
        }
    };
    // BT.601, 8-bit limited range, in 1/65536 (rounded).
    let luma = |(r, g, b): (i32, i32, i32)| -> u8 { ((16_829 * r + 33_039 * g + 6_416 * b + (16 << 16) + 32_768) >> 16).clamp(0, 255) as u8 };
    let mut y = vec![0u8; cw * ch];
    for row in 0..ch {
        for col in 0..cw {
            y[row * cw + col] = luma(px(col, row));
        }
    }
    let (hw, hh) = (cw / 2, ch / 2);
    let mut u = vec![0u8; hw * hh];
    let mut v = vec![0u8; hw * hh];
    for row in 0..hh {
        for col in 0..hw {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = px(col * 2 + dx, row * 2 + dy);
                r += p.0;
                g += p.1;
                b += p.2;
            }
            // Sums of four: divide by 4 inside the rounding.
            let cb = (-9_714 * r - 19_070 * g + 28_784 * b + (128 << 18) + (1 << 17)) >> 18;
            let cr = (28_784 * r - 24_103 * g - 4_681 * b + (128 << 18) + (1 << 17)) >> 18;
            u[row * hw + col] = cb.clamp(0, 255) as u8;
            v[row * hw + col] = cr.clamp(0, 255) as u8;
        }
    }
    Yuv { width: cw, height: ch, y, u, v }
}

/// H.264 level for a picture size and rate (Table A-1, by macroblocks per second and frame).
fn h264_level(w: u32, h: u32, fps: f32) -> u8 {
    let mbs = u64::from(w.div_ceil(16)) * u64::from(h.div_ceil(16));
    let rate = (mbs as f64 * f64::from(fps.max(1.0))).ceil() as u64;
    const TABLE: [(u8, u64, u64); 14] = [
        (21, 396, 19_800),
        (22, 1_620, 20_250),
        (30, 1_620, 40_500),
        (31, 3_600, 108_000),
        (32, 5_120, 216_000),
        (40, 8_192, 245_760),
        (41, 8_192, 245_760),
        (42, 8_704, 522_240),
        (50, 22_080, 589_824),
        (51, 36_864, 983_040),
        (52, 36_864, 2_073_600),
        (60, 139_264, 4_177_920),
        (61, 139_264, 8_355_840),
        (62, 139_264, 16_711_680),
    ];
    TABLE.iter().find(|&&(_, f, s)| mbs <= f && rate <= s).map_or(62, |&(l, _, _)| l)
}

/// The stream's time base: one tick per movie frame.
fn video_time_base(fps: f32) -> Rational {
    let fps = if fps.is_finite() && fps > 0.0 { fps } else { 24.0 };
    let milli = (f64::from(fps) * 1000.0).round().clamp(1.0, f64::from(i32::MAX)) as i32;
    if milli % 1000 == 0 { Rational::new(1, milli / 1000) } else { Rational::new(1000, milli) }
}

/// Splits Annex-B H.264 into access units (no B-frames, so one per picture, in order).
fn split_access_units(data: &[u8]) -> Vec<Vec<u8>> {
    // NAL starts (index of the first byte after each start code).
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_has_vcl = false;
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // A 4-byte start code leaves a zero before the next NAL's 3-byte code.
        while end > s && data[end - 1] == 0 && starts.get(k + 1).is_some() {
            end -= 1;
        }
        let nal = &data[s..end];
        let Some(&head) = nal.first() else { continue };
        let ty = head & 0x1F;
        let vcl = matches!(ty, 1 | 5);
        // first_mb_in_slice == 0 is ue(v) "1": the top bit of the slice header's first byte.
        let first_slice = vcl && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        let starts_au = cur_has_vcl && (matches!(ty, 6 | 7 | 8 | 9) || first_slice);
        if starts_au {
            aus.push(std::mem::take(&mut cur));
            cur_has_vcl = false;
        }
        cur.extend_from_slice(&[0, 0, 0, 1]);
        cur.extend_from_slice(nal);
        cur_has_vcl |= vcl;
    }
    if cur_has_vcl {
        aus.push(cur);
    }
    aus
}

enum VideoEnc {
    H264(Box<rusty_h264::Encoder>),
    Vp9(Box<rusty_vp9::Vp9Encoder>),
}

/// A video file being written. Push every frame, then [`Writer::finish`].
pub struct Writer {
    settings: Settings,
    coded: (u32, u32),
    enc: VideoEnc,
    mux: Box<dyn Muxer>,
    time_base: Rational,
    /// Encoded sound, in time order, waiting to be interleaved.
    audio: VecDeque<Packet>,
    audio_tb: Rational,
    frames_in: u32,
    frames_out: i64,
    /// The muxer took `movflags=+faststart`: `moov` goes before `mdat`.
    faststart: bool,
}

fn err<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

impl Writer {
    /// Opens `path` for writing. `audio` is 48 kHz stereo, interleaved, the length of the movie
    /// range (or `None` for no sound track).
    pub fn create(path: &Path, settings: Settings, audio: Option<&[f32]>) -> Result<Writer, String> {
        let (cw, ch) = coded_size(settings.width, settings.height);
        if cw == 0 || ch == 0 {
            return Err("video export: the picture is empty".into());
        }
        let time_base = video_time_base(settings.fps);
        let fps = if settings.fps.is_finite() && settings.fps > 0.0 { settings.fps } else { 24.0 };
        let enc = match settings.kind {
            Kind::Mp4 | Kind::Mov => {
                let mut cfg = rusty_h264::EncoderConfig::new(cw as usize, ch as usize);
                cfg.qp = settings.h264_qp.min(51);
                cfg.framerate = fps;
                cfg.gop_size = KEYINT;
                cfg.bframes = 0;
                cfg.level_idc = h264_level(cw, ch, fps);
                VideoEnc::H264(Box::new(rusty_h264::Encoder::new(cfg).map_err(|e| format!("H.264 encoder: {e:?}"))?))
            }
            Kind::WebM => VideoEnc::Vp9(Box::new(Self::vp9_encoder(settings.vp9_crf, fps)?)),
        };
        let mut reg = FormatRegistry::new();
        let format = match settings.kind {
            Kind::Mp4 | Kind::Mov => {
                rff_format_mp4::register(&mut reg);
                if settings.kind == Kind::Mov { "mov" } else { "mp4" }
            }
            Kind::WebM => {
                rff_format_mkv::register(&mut reg);
                "webm"
            }
        };
        let file = std::fs::File::create(path).map_err(err("video export"))?;
        let mut mux = reg.open_muxer_seekable(format, Box::new(std::io::BufWriter::with_capacity(1 << 20, file))).map_err(err("video export"))?;
        // MP4 and MOV: `moov` in front (the muxer refuses the option only after its header).
        let faststart = settings.kind != Kind::WebM && mux.set_option("movflags", "+faststart");
        let mut video = Stream::new(0, if settings.kind == Kind::WebM { CodecId::Vp9 } else { CodecId::H264 });
        video.time_base = time_base;
        video.width = cw;
        video.height = ch;
        let mut streams = vec![video];
        let audio_tb = Rational::new(1, AUDIO_RATE as i32);
        let mut packets = VecDeque::new();
        if let Some(pcm) = audio {
            let mut a = Stream::new(1, if settings.kind == Kind::WebM { CodecId::Opus } else { CodecId::Aac });
            a.time_base = audio_tb;
            a.sample_rate = AUDIO_RATE;
            a.channels = 2;
            match settings.kind {
                Kind::Mp4 | Kind::Mov => {
                    a.extradata = rusty_aac::audio_specific_config_bytes(AUDIO_RATE, 2);
                    packets = encode_aac(pcm)?;
                }
                Kind::WebM => {
                    a.extradata = opus_head(OPUS_PRE_SKIP);
                    packets = encode_opus(pcm)?;
                }
            }
            streams.push(a);
        }
        mux.write_header(&streams).map_err(err("video export"))?;
        Ok(Writer { settings, coded: (cw, ch), enc, mux, time_base, audio: packets, audio_tb, frames_in: 0, frames_out: 0, faststart })
    }

    /// Whether the file is written with `moov` before `mdat` (MP4 and MOV).
    pub fn faststart(&self) -> bool {
        self.faststart
    }

    fn vp9_encoder(crf: u32, fps: f32) -> Result<rusty_vp9::Vp9Encoder, String> {
        let mut e = rusty_vp9::Vp9Encoder::default();
        let cfg = rusty_vp9::Vp9EncoderConfig { crf: Some(crf.min(63)), fps: Some(f64::from(fps)), keyframe_interval: Some(KEYINT), ..Default::default() };
        e.configure(&cfg).map_err(err("VP9 encoder"))?;
        Ok(e)
    }

    /// Adds the next movie frame: straight RGBA8, `width × height` as in [`Settings`].
    pub fn push_rgba(&mut self, rgba: &[u8]) -> Result<(), String> {
        let (w, h) = (self.settings.width, self.settings.height);
        if rgba.len() != w as usize * h as usize * 4 {
            return Err("video export: a frame of the wrong size".into());
        }
        let yuv = rgba_to_yuv420(rgba, w, h);
        self.push_yuv(&yuv)
    }

    /// Adds the next frame, already coded-size 4:2:0.
    pub fn push_yuv(&mut self, yuv: &Yuv) -> Result<(), String> {
        if (yuv.width as u32, yuv.height as u32) != self.coded {
            return Err("video export: a frame of the wrong size".into());
        }
        self.frames_in += 1;
        match &mut self.enc {
            VideoEnc::H264(e) => {
                let frame = rusty_h264::YuvFrame { width: yuv.width, height: yuv.height, y: yuv.y.clone(), u: yuv.u.clone(), v: yuv.v.clone() };
                let bytes = e.try_encode(&frame).map_err(|e| format!("H.264 encoder: {e:?}"))?;
                self.write_h264(&bytes)
            }
            VideoEnc::Vp9(e) => {
                let hw = yuv.width / 2;
                e.push_frame([&yuv.y, &yuv.u, &yuv.v], [yuv.width, hw, hw], yuv.width as u32, yuv.height as u32).map_err(err("VP9 encoder"))?;
                self.drain_vp9(false)
            }
        }
    }

    fn write_h264(&mut self, bytes: &[u8]) -> Result<(), String> {
        for au in split_access_units(bytes) {
            let key = au.windows(5).any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1F == 5);
            let mut p = Packet::from_data(0, au);
            self.stamp_video(&mut p, key);
            self.write_video(p)?;
        }
        Ok(())
    }

    fn drain_vp9(&mut self, flush: bool) -> Result<(), String> {
        loop {
            let VideoEnc::Vp9(e) = &mut self.enc else { return Ok(()) };
            if flush {
                e.flush();
            }
            match e.next_packet() {
                Ok(pk) => {
                    let mut p = Packet::from_data(0, pk.data);
                    self.stamp_video(&mut p, pk.keyframe);
                    self.write_video(p)?;
                }
                Err(rusty_vp9::Error::Again | rusty_vp9::Error::Eof) => return Ok(()),
                Err(e) => return Err(format!("VP9 encoder: {e}")),
            }
        }
    }

    fn stamp_video(&mut self, p: &mut Packet, key: bool) {
        p.pts = Some(self.frames_out);
        p.dts = Some(self.frames_out);
        p.duration = 1;
        p.time_base = self.time_base;
        p.flags.keyframe = key;
        self.frames_out += 1;
    }

    /// Writes the sound due before this frame, then the frame.
    fn write_video(&mut self, p: Packet) -> Result<(), String> {
        let t = p.pts.unwrap_or(0) as f64 * f64::from(self.time_base.num) / f64::from(self.time_base.den);
        while let Some(a) = self.audio.front() {
            let at = a.pts.unwrap_or(0) as f64 * f64::from(self.audio_tb.num) / f64::from(self.audio_tb.den);
            if at > t {
                break;
            }
            if let Some(a) = self.audio.pop_front() {
                self.mux.write_packet(&a).map_err(err("video export"))?;
            }
        }
        self.mux.write_packet(&p).map_err(err("video export"))
    }

    /// Frames pushed so far.
    pub fn frames(&self) -> u32 {
        self.frames_in
    }

    /// Drains the encoders and closes the file.
    pub fn finish(mut self) -> Result<u32, String> {
        match &mut self.enc {
            VideoEnc::H264(e) => {
                let tail = e.try_flush().map_err(|e| format!("H.264 encoder: {e:?}"))?;
                self.write_h264(&tail)?;
            }
            VideoEnc::Vp9(_) => self.drain_vp9(true)?,
        }
        if self.frames_out != i64::from(self.frames_in) {
            return Err(format!("video export: {} frames went in and {} came out of the encoder", self.frames_in, self.frames_out));
        }
        while let Some(a) = self.audio.pop_front() {
            self.mux.write_packet(&a).map_err(err("video export"))?;
        }
        self.mux.write_trailer().map_err(err("video export"))?;
        Ok(self.frames_in)
    }
}

/// AAC-LC at [`AAC_BITRATE`]: one packet per 1024 samples, the first (priming) timed before 0,
/// so the MP4 muxer writes the edit list that skips it.
fn encode_aac(pcm: &[f32]) -> Result<VecDeque<Packet>, String> {
    let mut enc = rusty_aac::AacEncoder::new(rusty_aac::AacEncoderConfig { bitrate_bps: AAC_BITRATE, ..Default::default() });
    enc.push_pcm(pcm, 2, AUDIO_RATE).map_err(err("AAC encoder"))?;
    enc.finish();
    let tb = Rational::new(1, AUDIO_RATE as i32);
    let mut out = VecDeque::new();
    loop {
        match enc.next_packet() {
            Ok(pk) => {
                let mut p = Packet::from_data(1, pk.data);
                p.pts = Some(pk.pts - AAC_PRIMING);
                p.dts = p.pts;
                p.duration = i64::from(pk.duration);
                p.time_base = tb;
                p.flags.keyframe = true;
                out.push_back(p);
            }
            Err(rusty_aac::Error::Eof) => return Ok(out),
            Err(e) => return Err(format!("AAC encoder: {e}")),
        }
    }
}

/// The Opus identification header (RFC 7845 §5.1): stereo, 48 kHz, family 0.
fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut v = b"OpusHead".to_vec();
    v.push(1);
    v.push(2);
    v.extend_from_slice(&pre_skip.to_le_bytes());
    v.extend_from_slice(&AUDIO_RATE.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes());
    v.push(0);
    v
}

/// Opus at [`OPUS_BITRATE`], 20 ms packets timed from `-pre_skip` (as FFmpeg times them), the
/// end padding marked on the last packet.
fn encode_opus(pcm: &[f32]) -> Result<VecDeque<Packet>, String> {
    let mut enc = rusty_opus::OpusEncoder::new(AUDIO_RATE as i32, 2, rusty_opus::Application::Audio).map_err(err("Opus encoder"))?;
    enc.bitrate_bps = OPUS_BITRATE;
    enc.complexity = 10;
    let pre = usize::from(OPUS_PRE_SKIP);
    let frames = pcm.len() / 2;
    // Encode pre-skip + the sound, padded to whole frames; the decoder drops the pre-skip.
    let total = (frames + pre).div_ceil(OPUS_FRAME) * OPUS_FRAME;
    // The encoder's own delay is the pre-skip: feed the sound from the start, and pad the end
    // so the last real sample comes out.
    let mut input = pcm.to_vec();
    input.resize(total * 2, 0.0);
    let tb = Rational::new(1, AUDIO_RATE as i32);
    let mut out = VecDeque::new();
    let mut buf = vec![0u8; 4000];
    let n = total / OPUS_FRAME;
    for k in 0..n {
        let chunk = input.get(k * OPUS_FRAME * 2..(k + 1) * OPUS_FRAME * 2).ok_or("Opus encoder: short input")?;
        let len = enc.encode(chunk, OPUS_FRAME, &mut buf).map_err(err("Opus encoder"))?;
        let mut p = Packet::from_data(1, buf.get(..len).unwrap_or_default().to_vec());
        p.pts = Some((k * OPUS_FRAME) as i64 - pre as i64);
        p.dts = p.pts;
        p.duration = OPUS_FRAME as i64;
        p.time_base = tb;
        p.flags.keyframe = true;
        out.push_back(p);
    }
    if let Some(last) = out.back_mut() {
        last.discard_padding = (total - pre - frames) as u32;
    }
    Ok(out)
}
