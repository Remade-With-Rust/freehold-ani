//! Ogg Vorbis through `rusty_vorbis` (Remade With Rust, pure Rust, MIT OR Apache-2.0), by way of
//! `rff-codec-vorbis`, with the Ogg pages read by `rff-format-ogg`. The decoder outputs what
//! FFmpeg's does: `f32`, more than two channels in WAV order (so the front pair the collector
//! keeps is left and right), and the stream cut at its final granule position (the encoder's end
//! padding dropped). `lewton`, before, kept Vorbis channel order and the padding.

use crate::{AudioError, Collector, Pcm};
use rff_core::{CodecId, Error as RffError, Frame, MediaType, SampleFormat};

pub fn decode(data: &[u8]) -> Result<Pcm, AudioError> {
    // A final page cut short by the end of the file is left out, as libogg and FFmpeg leave it: rff
    // hands it on clamped, so its last packet would decode to a tail that isn't in the file.
    let data = data.get(..whole_len(data)).unwrap_or(data);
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

/// How much of `data` is whole Ogg pages: up to the end of the last page that fits, stepping over
/// pages by their own lengths (and over bytes that aren't a page, to the next `OggS`, as the demuxer
/// resyncs). A file that doesn't start with pages is taken whole.
fn whole_len(data: &[u8]) -> usize {
    let mut at = 0usize;
    let mut whole = 0usize;
    while let Some(hdr) = data.get(at..at + 27) {
        if &hdr[..4] != b"OggS" {
            match data.get(at + 1..).and_then(|rest| rest.windows(4).position(|w| w == b"OggS")) {
                Some(k) => {
                    at += 1 + k;
                    continue;
                }
                None => break,
            }
        }
        let segments = usize::from(hdr[26]);
        let Some(lacing) = data.get(at + 27..at + 27 + segments) else { break };
        let end = at + 27 + segments + lacing.iter().map(|&b| usize::from(b)).sum::<usize>();
        if end > data.len() {
            break; // cut short
        }
        at = end;
        whole = end;
    }
    if whole == 0 { data.len() } else { whole }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone() -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tone.ogg")).expect("tone.ogg")
    }

    #[test]
    fn a_page_cut_short_by_the_end_of_the_file_is_left_out() {
        let data = tone();
        // tone.ogg: the identification page, the comment and setup page, then one page of audio at 3705.
        assert_eq!(whole_len(&data), data.len(), "a whole file is taken whole");
        for cut in [3705 + 30, data.len() - 7] {
            assert_eq!(whole_len(&data[..cut]), 3705, "cut at {cut}: up to the last whole page");
        }
        // With its only audio page cut short, nothing decodes (rather than a made-up tail).
        assert!(decode(&data[..data.len() - 7]).is_err());
        assert!(decode(&data).is_ok());
        // Bytes that aren't pages: taken whole, as before.
        assert_eq!(whole_len(b"not an ogg file"), 15);
    }
}

