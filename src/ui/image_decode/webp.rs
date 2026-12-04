use super::{INVALID_IMAGE, ImageSource, check_cancelled, check_pixels};
use std::sync::atomic::AtomicBool;

/// 整个 RIFF 容器和嵌套帧使用同一分块规则，奇数长度后有一个对齐字节。
fn next_chunk<'a>(chunks: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8]), String> {
    let header = chunks.get(..8).ok_or(INVALID_IMAGE)?;
    let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    let rest = &chunks[8..];
    let payload = rest.get(..len).ok_or(INVALID_IMAGE)?;
    *chunks = rest
        .get(len..)
        .and_then(|tail| tail.get(len % 2..))
        .ok_or(INVALID_IMAGE)?;
    Ok((&header[..4], payload))
}

fn read_u24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

/// 有损载荷使用自己的尺寸分配像素，再核对容器；预检必须同时核对这两层。
fn check_bitstream(
    kind: &[u8],
    payload: &[u8],
    expected: Option<(u32, u32)>,
    limit: u64,
) -> Result<(), String> {
    let dimensions = match kind {
        b"VP8 " if payload.len() >= 10 => (
            u32::from(u16::from_le_bytes(payload[6..8].try_into().unwrap()) & 0x3fff),
            u32::from(u16::from_le_bytes(payload[8..10].try_into().unwrap()) & 0x3fff),
        ),
        b"VP8L" if payload.len() >= 5 => {
            let bits = u32::from_le_bytes(payload[1..5].try_into().unwrap());
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        _ => return Err(INVALID_IMAGE.into()),
    };
    check_pixels(dimensions.0, dimensions.1, 1, limit)?;
    if expected.is_some_and(|canvas| canvas != dimensions) {
        return Err(INVALID_IMAGE.into());
    }
    Ok(())
}

pub(super) fn check(
    bytes: &[u8],
    cancelled: &AtomicBool,
    limit: u64,
    source: ImageSource,
) -> Result<(), String> {
    let mut chunks = bytes.get(12..).ok_or(INVALID_IMAGE)?;
    let mut canvas = None;
    let mut first_frame_only = false;
    let mut frames = 0;
    while !chunks.is_empty() {
        check_cancelled(cancelled)?;
        let (kind, payload) = next_chunk(&mut chunks)?;
        match kind {
            b"VP8X" if payload.len() == 10 && canvas.is_none() => {
                let size = (read_u24(&payload[4..7]) + 1, read_u24(&payload[7..]) + 1);
                check_pixels(size.0, size.1, 1, limit)?;
                canvas = Some(size);
                first_frame_only = matches!(source, ImageSource::File) && payload[0] & 2 != 0;
            }
            b"VP8 " | b"VP8L" => check_bitstream(kind, payload, canvas, limit)?,
            b"ANMF" => {
                let (width, height) = canvas.ok_or(INVALID_IMAGE)?;
                frames += 1;
                check_pixels(width, height, frames, limit)?;
                let mut nested = payload.get(16..).ok_or(INVALID_IMAGE)?;
                let size = (read_u24(&payload[6..9]) + 1, read_u24(&payload[9..12]) + 1);
                if read_u24(&payload[..3]) * 2 + size.0 > width
                    || read_u24(&payload[3..6]) * 2 + size.1 > height
                {
                    return Err(INVALID_IMAGE.into());
                }
                while !nested.is_empty() {
                    check_cancelled(cancelled)?;
                    let (kind, body) = next_chunk(&mut nested)?;
                    if matches!(kind, b"VP8 " | b"VP8L") {
                        check_bitstream(kind, body, Some(size), limit)?;
                    }
                }
                // 动画标记启用时，解码器只会将第一个 ANMF 的码流读入完整画布。
                if first_frame_only {
                    return Ok(());
                }
            }
            b"VP8X" => return Err(INVALID_IMAGE.into()),
            _ => {}
        }
    }
    Ok(())
}
