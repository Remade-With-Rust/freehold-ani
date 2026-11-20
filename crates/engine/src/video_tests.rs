//! House build: video export on Remade With Rust codecs. Each file is read back with rff's own
//! demuxers and decoded by the house decoders, and compared with what was rendered.

use crate::video::{self, Kind, Settings, Writer};
use crate::Session;
use anicraft_doc::sample;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anicraft-videotest-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What a video file holds, decoded.
pub(crate) struct Decoded {
    /// (width, height, Y, U, V), display order.
    pub frames: Vec<(usize, usize, Vec<u8>, Vec<u8>, Vec<u8>)>,
    /// First video packet's pts, and first audio packet's pts (stream time bases).
    pub first_video_pts: Option<i64>,
    pub first_audio_pts: Option<i64>,
    /// Stereo 48 kHz, with the container's start trim applied (MP4: what is timed before 0;
    /// WebM: the OpusHead pre-skip) and the end trim (WebM: DiscardPadding).
    pub audio: Vec<f32>,
    pub has_audio: bool,
    pub keyframes: usize,
    /// The index of each video packet the container marks as a key frame.
    pub key_at: Vec<usize>,
}

fn tight(plane: &[u8], stride: usize, w: usize, h: usize) -> Vec<u8> {
    (0..h).flat_map(|y| plane[y * stride..y * stride + w].to_vec()).collect()
}

pub(crate) fn decode_file(path: &Path) -> Decoded {
    let webm = path.extension().is_some_and(|e| e == "webm");
    let mov = path.extension().is_some_and(|e| e == "mov");
    let mut reg = rff_format::FormatRegistry::new();
    rff_format_mp4::register(&mut reg);
    rff_format_mkv::register(&mut reg);
    let f = std::fs::File::open(path).unwrap();
    let mut dmx = reg.open_demuxer_seekable(if webm { "webm" } else if mov { "mov" } else { "mp4" }, Box::new(f)).unwrap();
    let streams = dmx.read_header().unwrap();
    let (mut vpk, mut apk) = (Vec::new(), Vec::new());
    while let Ok(p) = dmx.read_packet() {
        if streams[p.stream_index].media_type == rff_core::MediaType::Video { vpk.push(p) } else { apk.push(p) }
    }
    let mut frames = Vec::new();
    if webm {
        let mut d = rusty_vp9::Vp9Decoder::new();
        let take = |d: &mut rusty_vp9::Vp9Decoder, frames: &mut Vec<_>| {
            while let Ok(fr) = d.next_frame() {
                let (w, h) = (fr.width as usize, fr.height as usize);
                frames.push((w, h, tight(&fr.planes[0], fr.strides[0], w, h), tight(&fr.planes[1], fr.strides[1], w / 2, h / 2), tight(&fr.planes[2], fr.strides[2], w / 2, h / 2)));
            }
        };
        for p in &vpk {
            d.push(&p.data, p.pts).unwrap();
            take(&mut d, &mut frames);
        }
        d.flush();
        take(&mut d, &mut frames);
    } else {
        let stream: Vec<u8> = vpk.iter().flat_map(|p| p.data.clone()).collect();
        for fr in rusty_h264::Decoder::new().decode_stream(&stream).unwrap() {
            frames.push((fr.width, fr.height, fr.y, fr.u, fr.v));
        }
    }
    let mut audio = Vec::new();
    if let Some(a) = streams.iter().find(|s| s.media_type == rff_core::MediaType::Audio) {
        if webm {
            let pre = usize::from(u16::from_le_bytes([a.extradata[10], a.extradata[11]]));
            let mut dec = rusty_opus::OpusDecoder::new(48_000, 2).unwrap();
            let mut pcm = vec![0f32; 960 * 2 * 6];
            for p in &apk {
                let got = dec.decode(&p.data, 960 * 6, &mut pcm).unwrap();
                let keep = got.saturating_sub(p.discard_padding as usize);
                audio.extend_from_slice(&pcm[..keep * 2]);
            }
            audio.drain(..(pre * 2).min(audio.len()));
        } else {
            let mut dec = rusty_aac::AacDecoder::with_config_bytes(&a.extradata).unwrap();
            for p in &apk {
                let d = dec.decode(&p.data, p.pts).unwrap();
                let pts = p.pts.unwrap_or(0);
                let skip = if pts < 0 { ((-pts) as usize).min(d.frames()) } else { 0 };
                audio.extend_from_slice(&d.samples[skip * 2..]);
            }
        }
    }
    Decoded {
        keyframes: vpk.iter().filter(|p| p.flags.keyframe).count(),
        key_at: vpk.iter().enumerate().filter(|(_, p)| p.flags.keyframe).map(|(i, _)| i).collect(),
        first_video_pts: vpk.first().and_then(|p| p.pts),
        first_audio_pts: apk.first().and_then(|p| p.pts),
        has_audio: !apk.is_empty(),
        frames,
        audio,
    }
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mse: f64 = a.iter().zip(b).map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2)).sum::<f64>() / a.len().max(1) as f64;
    if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
}

/// Box order at the top of an MP4: is `moov` before `mdat`?
fn moov_first(bytes: &[u8]) -> bool {
    let mut at = 0usize;
    let mut seen = Vec::new();
    while at + 8 <= bytes.len() {
        let mut size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let ty = &bytes[at + 4..at + 8];
        if size == 1 {
            size = u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize;
        }
        seen.push(ty.to_vec());
        if size < 8 {
            break;
        }
        at += size;
    }
    let pos = |t: &[u8]| seen.iter().position(|x| x == t);
    matches!((pos(b"moov"), pos(b"mdat")), (Some(m), Some(d)) if m < d)
}

#[test]
fn each_container_reads_back_as_the_frames_rendered() {
    let dir = temp_dir("frames");
    let mut s = Session::new(sample::demo());
    for name in ["clip.mp4", "clip.webm", "clip.mov"] {
        let out = dir.join(name);
        // 0.1025 of the demo's 1280×720 is an odd 131×74 picture, coded as 132×74.
        let v = run(&mut s, "file.export_video", json!({"path": out.display().to_string(), "from": 0, "to": 11, "scale": 0.1025, "confirm": true}));
        assert_eq!(v["frames"], 12);
        let (w, h) = (v["width"].as_u64().unwrap() as u32, v["height"].as_u64().unwrap() as u32);
        assert!(w % 2 == 1 || h % 2 == 1, "the test wants an odd size: {w}×{h}");
        let d = decode_file(&out);
        assert_eq!(d.frames.len(), 12, "{name}: every frame comes back");
        assert_eq!(d.first_video_pts, Some(0), "{name}: video starts at 0");
        assert!(d.keyframes >= 1);
        let view = anicraft_render::View::stage(&s.doc, 0.1025);
        for (k, fr) in d.frames.iter().enumerate() {
            let (pm, _) = anicraft_render::render(&anicraft_doc::evaluate(&s.doc, k as u32), &view).unwrap();
            let src = video::rgba_to_yuv420(&pm.to_rgba8(), w, h);
            assert_eq!((fr.0, fr.1), (src.width, src.height), "{name}: coded size is the padded size");
            let p = psnr(&src.y, &fr.2);
            assert!(p > 32.0, "{name} frame {k}: luma PSNR {p:.2}");
        }
        if name != "clip.webm" {
            assert!(moov_first(&std::fs::read(&out).unwrap()), "{name}: moov is moved in front (faststart)");
            assert_eq!(v["faststart"], true);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 48 kHz stereo test sound: a sweep with a click every 0.1 s (left; right at 0.7).
fn test_sound(frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|i| {
            let t = i as f64 / 48_000.0;
            let mut x = 0.3 * (2.0 * std::f64::consts::PI * (220.0 + 400.0 * t.fract()) * t).sin();
            if i % 4800 < 24 {
                x += 0.4;
            }
            [x as f32, (x * 0.7) as f32]
        })
        .collect()
}

/// Lag (frames) of `out` against `inp` on the left channel, by cross-correlation.
fn lag(inp: &[f32], out: &[f32], max: usize) -> usize {
    let n = (inp.len() / 2).min(24_000);
    (0..max)
        .max_by(|&a, &b| {
            let c = |d: usize| (0..n).map(|i| f64::from(inp[i * 2]) * f64::from(out.get((i + d) * 2).copied().unwrap_or(0.0))).sum::<f64>();
            c(a).total_cmp(&c(b))
        })
        .unwrap_or(0)
}

#[test]
fn the_sound_track_is_in_time_and_the_right_length() {
    let dir = temp_dir("sound");
    let frames = 24usize; // one second at 24 fps
    let sound = test_sound(48_000);
    let picture = vec![128u8; 64 * 36 * 4];
    for (kind, name) in [(Kind::Mp4, "a.mp4"), (Kind::WebM, "a.webm")] {
        let out = dir.join(name);
        let mut w = Writer::create(&out, Settings::new(kind, 64, 36, 24.0), Some(&sound)).unwrap();
        for _ in 0..frames {
            w.push_rgba(&picture).unwrap();
        }
        assert_eq!(w.finish().unwrap(), frames as u32);
        let d = decode_file(&out);
        assert!(d.has_audio);
        // Both tracks start at 0 (so remade_ffmpeg_rs#115, a late stream losing its delay, can't
        // shift them apart): the first audio packet is the encoder's priming, timed before 0.
        assert_eq!(d.first_video_pts, Some(0));
        assert!(d.first_audio_pts.is_some_and(|p| p <= 0), "{name}: audio starts at or before 0");
        assert_eq!(lag(&sound, &d.audio, 2000), 0, "{name}: the sound comes out in time");
        let n = d.audio.len() / 2;
        match kind {
            // WebM trims both ends exactly (pre-skip, DiscardPadding).
            Kind::WebM => assert_eq!(n, 48_000, "{name}: length"),
            // MP4: the priming is trimmed; the tail keeps the encoder's last frame, under one AAC
            // frame. (rff-format-mp4 0.6 takes a caller edit list, but its movie timescale is fixed
            // at 1000, so a tail trim would round to 1 ms: remade_ffmpeg_rs#114. Not used.)
            _ => assert!((48_000..48_000 + 1024).contains(&n), "{name}: length {n}"),
        }
        let snr = {
            let (mut sig, mut err) = (0.0f64, 0.0f64);
            for (a, b) in sound.iter().zip(&d.audio) {
                sig += f64::from(*a).powi(2);
                err += (f64::from(*a) - f64::from(*b)).powi(2);
            }
            10.0 * (sig / err.max(1e-30)).log10()
        };
        assert!(snr > 12.0, "{name}: SNR {snr:.1} dB");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Ani's own moov-moving glue is gone: rff-format-mp4 0.6's `movflags=+faststart` writes `moov`
/// first. The same frames muxed without the option (moov last, rff's default) decode to the same
/// pictures, and the sound's priming trim survives the reordering.
#[test]
fn mp4_and_mov_are_written_with_moov_first_by_rff() {
    let dir = temp_dir("faststart");
    let sound = test_sound(12_000);
    for (kind, name) in [(Kind::Mp4, "fast.mp4"), (Kind::Mov, "fast.mov")] {
        let fast = dir.join(name);
        let mut w = Writer::create(&fast, Settings::new(kind, 32, 32, 24.0), Some(&sound)).unwrap();
        assert!(w.faststart(), "{name}: the muxer takes movflags=+faststart");
        for k in 0..10u8 {
            w.push_rgba(&vec![k * 20; 32 * 32 * 4]).unwrap();
        }
        w.finish().unwrap();
        let bytes = std::fs::read(&fast).unwrap();
        assert!(moov_first(&bytes), "{name}: moov before mdat");
        let d = decode_file(&fast);
        assert_eq!(d.frames.len(), 10);
        assert_eq!(d.first_audio_pts, Some(-video::AAC_PRIMING), "{name}: the priming is timed before 0");
        assert_eq!(lag(&sound, &d.audio, 2000), 0, "{name}: in time");
        // The same packets muxed by rff without the option: moov last, the same pictures.
        let plain = dir.join(format!("plain-{name}"));
        remux(&fast, &plain, kind == Kind::Mov);
        assert!(!moov_first(&std::fs::read(&plain).unwrap()), "rff's default writes moov last");
        let p = decode_file(&plain);
        assert!(p.frames.len() == 10 && p.frames.iter().zip(&d.frames).all(|(x, y)| x.2 == y.2 && x.3 == y.3 && x.4 == y.4), "{name}: the same pictures");
        assert_eq!(p.audio, d.audio, "{name}: the same sound");
    }
    // WebM has no moov.
    let w = Writer::create(&dir.join("x.webm"), Settings::new(Kind::WebM, 32, 32, 24.0), None).unwrap();
    assert!(!w.faststart());
    drop(w);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Copies an MP4's packets into a new MP4 written with rff's default layout (moov last).
fn remux(src: &Path, dst: &Path, mov: bool) {
    let mut reg = rff_format::FormatRegistry::new();
    rff_format_mp4::register(&mut reg);
    let name = if mov { "mov" } else { "mp4" };
    let mut dmx = reg.open_demuxer_seekable(name, Box::new(std::fs::File::open(src).unwrap())).unwrap();
    let streams = dmx.read_header().unwrap();
    let mut mux = reg.open_muxer_seekable(name, Box::new(std::fs::File::create(dst).unwrap())).unwrap();
    mux.write_header(&streams).unwrap();
    while let Ok(p) = dmx.read_packet() {
        mux.write_packet(&p).unwrap();
    }
    mux.write_trailer().unwrap();
}

/// rusty_vp9's `keyframe_interval` (0.3) replaces Ani's restart of the VP9 stream every 250 frames:
/// a key frame at 0, 250 and 500, and every frame decodes. H.264's GOP is the same length.
#[test]
fn a_key_frame_comes_every_250_frames_in_both_codecs() {
    let dir = temp_dir("keyint");
    let n = 2 * video::KEYINT as usize + 3;
    for (kind, name) in [(Kind::WebM, "k.webm"), (Kind::Mp4, "k.mp4")] {
        let out = dir.join(name);
        let mut w = Writer::create(&out, Settings::new(kind, 16, 16, 24.0), None).unwrap();
        for k in 0..n {
            // A small moving pattern, so P frames carry something.
            let rgba: Vec<u8> = (0..16 * 16).flat_map(|i| {
                let v = (((i % 16) + k) % 16 * 16) as u8;
                [v, 255 - v, 128, 255]
            }).collect();
            w.push_rgba(&rgba).unwrap();
        }
        assert_eq!(w.finish().unwrap(), n as u32);
        let d = decode_file(&out);
        assert_eq!(d.frames.len(), n, "{name}: every frame decodes");
        if kind == Kind::WebM {
            assert_eq!(d.key_at, vec![0, 250, 500], "{name}: key frames");
        } else {
            // rusty_h264 also starts a GOP at a scene cut (this pattern wraps every 16 frames), as
            // x264 does: a key frame first, and never more than 250 frames apart.
            assert_eq!(d.key_at.first(), Some(&0), "{name}");
            let gaps: Vec<usize> = d.key_at.windows(2).map(|w| w[1] - w[0]).chain(std::iter::once(n - d.key_at.last().unwrap())).collect();
            assert!(gaps.iter().all(|&g| g <= video::KEYINT as usize), "{name}: key frames at {:?}", d.key_at);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn colour_conversion_is_bt601_limited_range() {
    // White, black and pure red, as ffmpeg's `format=yuv420p` gives them for RGB input.
    let px = |r: u8, g: u8, b: u8| [r, g, b, 255].repeat(4);
    for ((r, g, b), (y, u, v)) in [((255, 255, 255), (235, 128, 128)), ((0, 0, 0), (16, 128, 128)), ((255, 0, 0), (81, 90, 240))] {
        let yuv = video::rgba_to_yuv420(&px(r, g, b), 2, 2);
        assert_eq!((yuv.y[0], yuv.u[0], yuv.v[0]), (y, u, v), "rgb {r},{g},{b}");
    }
    // An odd size pads with black to even.
    let yuv = video::rgba_to_yuv420(&[255u8; 3 * 4], 3, 1);
    assert_eq!((yuv.width, yuv.height), (4, 2));
    assert_eq!((yuv.y[0], yuv.y[3], yuv.y[4]), (235, 16, 16));
}
