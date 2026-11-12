//! Ogg Vorbis through `rusty_vorbis` (Remade With Rust, pure Rust, MIT OR Apache-2.0), by way of
//! `rff-codec-vorbis`, with the Ogg pages read by `rff-format-ogg`. The decoder outputs what
//! FFmpeg's does: `f32`, more than two channels in WAV order (so the front pair the collector
//! keeps is left and right), and the stream cut at its final granule position (the encoder's end
//! padding dropped). `lewton`, before, kept Vorbis channel order and the padding.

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
