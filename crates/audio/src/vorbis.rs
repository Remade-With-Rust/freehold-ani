//! Ogg Vorbis through `rusty_vorbis` (Remade With Rust, pure Rust, MIT OR Apache-2.0), by way of
//! `rff-codec-vorbis`, with the Ogg pages read by `rff-format-ogg`. The decoder outputs what
//! FFmpeg's does: `f32`, more than two channels in WAV order (so the front pair the collector
//! keeps is left and right), and the stream cut at its final granule position (the encoder's end
//! padding dropped). `lewton`, before, kept Vorbis channel order and the padding.
//!
//! A final page cut short by the end of the file is left out, as libogg and FFmpeg leave it:
//! `rff-format-ogg` drops it since 0.6 (remade_ffmpeg_rs#118). 0.4 handed it on clamped, so its last
//! packet decoded to a tail that isn't in the file, and Ani stepped over the pages itself to cut it.

use crate::{AudioError, Collector, Pcm};
use rff_core::{CodecId, Error as RffError, Frame, MediaType, SampleFormat};

pub fn decode(data: &[u8]) -> Result<Pcm, AudioError> {
    let mut formats = rff_format::FormatRegistry::new();
    rff_format_ogg::register(&mut formats);
    let mut demux = formats.open_demuxer("ogg", Box::new(std::io::Cursor::new(data.to_vec()))).map_err(|_| AudioError::Unreadable)?;
    let streams = demux.read_header().map_err(|_| AudioError::Unreadable)?;
    let stream = streams.into_iter().find(|s| s.media_type == MediaType::Audio && s.codec_id == CodecId::Vorbis).ok_or(AudioError::Unreadable)?;

    let mut codecs = rff_codec::CodecRegistry::new();
    rff_codec_vorbis::register(&mut codecs);
    let mut dec = codecs.find_decoder(CodecId::Vorbis).map_err(|_| AudioError::Unreadable)?;
    // The three setup headers, which the demuxer packs into `extradata`.
    let params = rff_codec::CodecParams {
        codec_id: CodecId::Vorbis,
        sample_rate: stream.sample_rate,
        channels: stream.channels,
        extradata: stream.extradata.clone(),
        ..Default::default()
    };
    dec.configure(&params).map_err(|_| AudioError::Unreadable)?;

    let rate = stream.sample_rate;
    let mut col = Collector::new(usize::from(stream.channels));
    let mut buf: Vec<f32> = Vec::new();
    'packets: loop {
        let packet = match demux.read_packet() {
            Ok(p) => p,
            Err(RffError::Eof) => break,
            // A damaged tail: keep what decoded before it.
            Err(_) if !col.samples.is_empty() => break,
            Err(_) => return Err(AudioError::Unreadable),
        };
        if packet.stream_index != stream.index {
            continue;
        }
        if dec.send_packet(&packet).is_err() {
            if col.samples.is_empty() {
                return Err(AudioError::Unreadable);
            }
            break;
        }
        while let Ok(frame) = dec.receive_frame() {
            let Frame::Audio(a) = frame else { continue };
            if usize::from(a.channels) != col.channels {
                break 'packets; // a chained stream with another layout: keep the first part
            }
            let Some(bytes) = a.planes.first().filter(|_| a.format == SampleFormat::F32) else { continue };
            buf.clear();
            buf.extend(bytes.as_chunks::<4>().0.iter().map(|&x| f32::from_le_bytes(x)));
            col.push(&buf)?;
        }
    }
    Pcm::new(rate, col.out_channels(), col.samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone() -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tone.ogg")).expect("tone.ogg")
    }

    /// Holds `rff-format-ogg`'s handling of a cut-short page, which Ani relies on now that its own
    /// page walk is gone: a whole page cut anywhere in its body or header gives exactly the sound of
    /// the pages before it, never a made-up tail.
    #[test]
    fn a_page_cut_short_by_the_end_of_the_file_is_left_out() {
        let data = tone();
        // tone.ogg: the identification page, the comment and setup page, then one page of audio at 3705.
        assert_eq!(&data[3705..3709], b"OggS");
        let whole = decode(&data).expect("the whole file");
        assert_eq!((whole.rate, whole.channels, whole.frames()), (22_050, 2, 11_264), "as -1 decoded it");
        // With its only audio page cut short (in its header or its body), nothing decodes, rather
        // than a made-up tail. On rff-format-ogg 0.4 the body cuts decoded to sound.
        for cut in [3705 + 20, 3705 + 30, 3705 + 200, data.len() - 7, data.len() - 1] {
            assert!(matches!(decode(&data[..cut]), Err(AudioError::Empty)), "cut at {cut}: {:?}", decode(&data[..cut]).map(|p| p.frames()));
        }
    }
}
