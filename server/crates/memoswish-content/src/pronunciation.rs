//! 校验上传或导入的短录音。播放时长从实际解码的样本取得。

use std::io::{Cursor, ErrorKind};

use memoswish_core::{
    CoreError, CoreResult,
    pronunciation::{MAX_RECORDING_BYTES, MAX_RECORDING_SECONDS},
};
use symphonia::core::{
    checksum::Crc32,
    codecs::{CODEC_TYPE_MP3, CODEC_TYPE_VORBIS},
    errors::Error,
    io::{MediaSourceStream, Monitor, ReadBytes},
    probe::Instantiate,
};

fn read_id3v2_tag(bytes: &[u8], stream: &mut MediaSourceStream) -> Option<usize> {
    let header = bytes.get(..10)?;
    let allowed_flags = match header[3] {
        2 => 0x80,
        3 => 0xe0,
        4 => 0xf0,
        _ => return None,
    };
    if header[4] == 0xff || header[5] & !allowed_flags != 0 || header[6..].iter().any(|n| n & 0x80 != 0) {
        return None;
    }
    let size = header[6..].iter().fold(0usize, |size, n| (size << 7) | usize::from(*n));
    let body_end = 10 + size;
    let footer_size = if header[5] & 0x10 != 0 {
        let footer = bytes.get(body_end..body_end + 10)?;
        if !footer.starts_with(b"3DI") || footer[3..] != header[3..] {
            return None;
        }
        10
    } else {
        0
    };
    let end = body_end + footer_size;
    bytes.get(..end)?;

    // 从原始位置解析标签体，并核对解析器只消费了声明的长度。
    let start = stream.pos();
    let Instantiate::Metadata(reader) = symphonia::default::get_probe().next(stream).ok()? else { return None };
    if stream.pos() != start {
        return None;
    }
    reader(&Default::default()).read_all(stream).ok()?;
    if stream.pos() != start + body_end as u64 {
        return None;
    }
    // Symphonia 留下 ID3v2.4 页脚，仅读过上面已经核对的字节。
    stream.ignore_bytes(footer_size as u64).ok()?;
    Some(end)
}

fn mp3_frame(bytes: &[u8]) -> Option<(usize, (u8, u8, bool))> {
    let &[sync, format, rate, mode] = bytes.get(..4)? else { return None };
    if sync != 0xff || format & 0xe6 != 0xe2 {
        return None;
    }
    let version = (format >> 3) & 3;
    let rate_index = (rate >> 2) & 3;
    let sample_rate = [44_100, 48_000, 32_000].get(usize::from(rate_index))?
        / match version {
            3 => 1,
            2 => 2,
            0 => 4,
            _ => return None,
        };
    let rates = if version == 3 {
        [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320]
    } else {
        [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]
    };
    let bitrate = rates.get(usize::from((rate >> 4).checked_sub(1)?))?;
    let samples_per_slot = if version == 3 { 144 } else { 72 };
    let length = samples_per_slot * bitrate * 1_000 / sample_rate + usize::from((rate >> 1) & 1);
    Some((length, (version, rate_index, mode >> 6 == 3)))
}

fn mp3_start(mut bytes: &[u8], stream: &mut MediaSourceStream) -> Option<()> {
    while bytes.starts_with(b"ID3") {
        bytes = &bytes[read_id3v2_tag(bytes, stream)?..];
    }
    // 解复用器会重新同步。先确认首帧完整，并在其边界核对后续帧，避免跳过伪帧。
    let (length, format) = mp3_frame(bytes)?;
    let rest = bytes.get(length..)?;
    (rest.is_empty() || mp3_frame(rest).is_some_and(|(_, next)| next == format)).then_some(())
}

fn ogg_vorbis_start(bytes: &[u8]) -> Option<(u32, &[u8])> {
    // Vorbis 的识别包独占首个 BOS 页。校验 CRC，避免解复用器跳过伪造的捕获标记。
    let page = bytes.get(..58)?;
    if !page.starts_with(b"OggS\0\x02") || page[26..35] != *b"\x01\x1e\x01vorbis" {
        return None;
    }
    let mut crc = Crc32::new(0);
    crc.process_buf_bytes(&page[..22]);
    crc.process_buf_bytes(&[0; 4]);
    crc.process_buf_bytes(&page[26..]);
    let serial = u32::from_le_bytes(page[14..18].try_into().ok()?);
    (page[22..26] == crc.crc().to_le_bytes()).then_some((serial, &page[28..]))
}

pub fn validate_recording_bytes(mime: &str, bytes: Vec<u8>) -> CoreResult<Vec<u8>> {
    let invalid = || CoreError::invalid("invalid pronunciation audio");
    if bytes.is_empty() || bytes.len() > MAX_RECORDING_BYTES {
        return Err(CoreError::invalid("pronunciation audio must be at most 200 KiB"));
    }
    let mut stream = MediaSourceStream::new(Box::new(Cursor::new(bytes.clone())), Default::default());
    let (codec, vorbis_start) = match mime {
        "audio/mpeg" => {
            mp3_start(&bytes, &mut stream).ok_or_else(invalid)?;
            (CODEC_TYPE_MP3, None)
        }
        "audio/ogg" => (CODEC_TYPE_VORBIS, Some(ogg_vorbis_start(&bytes).ok_or_else(invalid)?)),
        _ => return Err(invalid()),
    };
    let start = stream.pos();
    let Instantiate::Format(reader) = symphonia::default::get_probe().next(&mut stream).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    if stream.pos() != start {
        return Err(invalid());
    }
    let mut format = reader(stream, &Default::default()).map_err(|_| invalid())?;
    let [track] = format.tracks() else { return Err(invalid()) };
    if track.codec_params.codec != codec {
        return Err(invalid());
    }
    // Symphonia 把已解析的识别包放在 extra_data 开头。绑定首个 BOS 的包与序列号，防止同序列号的后续 BOS 替换它。
    if let Some((serial, identification)) = vorbis_start
        && (serial != track.id
            || !track.codec_params.extra_data.as_deref().is_some_and(|data| data.starts_with(identification)))
    {
        return Err(invalid());
    }
    let Some(rate) = track.codec_params.sample_rate.filter(|rate| *rate > 0) else { return Err(invalid()) };
    let track_id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &Default::default()).map_err(|_| invalid())?;
    let limit = u64::from(rate) * MAX_RECORDING_SECONDS;
    let mut frames = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) if packet.track_id() == track_id => packet,
            Err(Error::IoError(error)) if error.kind() == ErrorKind::UnexpectedEof => break,
            _ => return Err(invalid()),
        };
        let decoded = decoder.decode(&packet).map_err(|_| invalid())?;
        if decoded.spec().rate != rate {
            return Err(invalid());
        }
        // 时间戳也纳入上限，防止容器用非连续时间线延长播放。
        frames += decoded.frames() as u64;
        if frames > limit || packet.ts().saturating_add(packet.dur()) > limit {
            return Err(CoreError::invalid("pronunciation audio exceeds 15 seconds"));
        }
    }
    if frames == 0 {
        return Err(invalid());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp3_requires_frames_at_start_or_directly_after_id3v2() {
        let mut frame = [0; 104];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x10, 0xc4]);
        let mp3 = frame.repeat(8);
        let id3 = b"ID3\x03\0\0\0\0\0\x0eTIT2\0\0\0\x04\0\0\0abc";
        let footered = b"ID3\x04\0\x10\0\0\0\x0eTIT2\0\0\0\x04\0\0\0abc3DI\x04\0\x10\0\0\0\x0e";

        for tag in [id3.as_slice(), footered, b""] {
            let original = [tag, &mp3].concat();
            assert_eq!(validate_recording_bytes("audio/mpeg", original.clone()).unwrap(), original);
        }

        for prefix in [
            b"junk".as_slice(),
            b"<html><script></script></html>",
            b"%PDF-1.7\n%%EOF\n",
            b"ID3\x03\0\0\0\0\0\0junk",
            b"ID3\x03\0\x40\0\0\0\x0a\0\0\0\x05\0\0\0\0\0\0",
            b"ID3\x04\0\x10\0\0\0\0bad footer",
            b"ID3\x03\0\0\x80\0\0\0",
            b"\xff\xfb\x00\xc4",
            &[frame.as_slice(), b"junk"].concat(),
        ] {
            assert!(validate_recording_bytes("audio/mpeg", [prefix, &mp3].concat()).is_err(), "{prefix:?}");
        }
    }

    #[test]
    fn ogg_requires_a_valid_vorbis_capture_page_at_start() {
        // 由 libvorbis 编码的 100 毫秒合成静音。
        let ogg = include_bytes!("../tests/fixtures/silence-vorbis.ogg");
        assert_eq!(validate_recording_bytes("audio/ogg", ogg.to_vec()).unwrap(), ogg);
        for prefix in [b"junk".as_slice(), b"%PDF-1.7\n%%EOF\n", b"OggS\x01fake"] {
            assert!(validate_recording_bytes("audio/ogg", [prefix, ogg.as_slice()].concat()).is_err());
        }
        let mut corrupt_page = ogg[..58].to_vec();
        corrupt_page[22] ^= 1;
        corrupt_page.extend_from_slice(ogg);
        assert!(validate_recording_bytes("audio/ogg", corrupt_page).is_err());
    }

    #[test]
    fn ogg_rejects_an_invalid_first_identification_even_with_a_valid_bos_for_the_same_serial() {
        let ogg = include_bytes!("../tests/fixtures/silence-vorbis.ogg");
        // 分别破坏 Vorbis 版本、声道数和采样率，保留同一序列号和有效的 CRC。
        for (offset, replacement) in [(35, &[1][..]), (39, &[0][..]), (40, &[0; 4][..])] {
            let mut invalid_page = ogg[..58].to_vec();
            invalid_page[offset..offset + replacement.len()].copy_from_slice(replacement);
            invalid_page[22..26].fill(0);
            let mut crc = Crc32::new(0);
            crc.process_buf_bytes(&invalid_page);
            invalid_page[22..26].copy_from_slice(&crc.crc().to_le_bytes());
            assert!(validate_recording_bytes("audio/ogg", [&invalid_page, ogg.as_slice()].concat()).is_err());
        }
    }
}
