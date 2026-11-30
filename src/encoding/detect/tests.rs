use super::{TextEncoding, from_bytes, from_samples};
use std::io;

const WINDOW: usize = 16 * 1024;
const GB_PAIR: &[u8] = b"\xd6\xd0";
const GB_FOUR: &[u8] = b"\x94\x39\xda\x33";

fn sample(bytes: &[u8]) -> TextEncoding {
    from_samples(bytes.len() as u64, |start, target| {
        let start = start as usize;
        target.copy_from_slice(&bytes[start..start + target.len()]);
        Ok(())
    })
    .unwrap()
}

#[test]
fn complete_bytes_prefer_utf8_then_the_narrowest_valid_gb_encoding() {
    for (bytes, expected) in [
        (b"".as_slice(), TextEncoding::Utf8),
        (b"ASCII\r\n", TextEncoding::Utf8),
        ("©".as_bytes(), TextEncoding::Utf8),
        ("中文🌊".as_bytes(), TextEncoding::Utf8),
        (GB_PAIR, TextEncoding::Gbk),
        (b"\x80", TextEncoding::Gbk),
        (GB_FOUR, TextEncoding::Gb18030),
        (b"\xfe9\xfe9", TextEncoding::Utf8),
        (b"\xd6\xd0\x81", TextEncoding::Utf8),
        (b"\xd6\xd0\x819", TextEncoding::Utf8),
        (b"\xd6\xd0\x819\x81", TextEncoding::Utf8),
        (b"\xd6\xd0\xff", TextEncoding::Utf8),
    ] {
        assert_eq!(from_bytes(bytes), expected, "{bytes:x?}");
        assert_eq!(sample(bytes), expected, "{bytes:x?}");
    }
}

#[test]
fn samples_cover_short_files_and_keep_a_fixed_read_budget_at_100_gib() {
    for length in [3 * WINDOW as u64, 3 * WINDOW as u64 + 1, 100_u64 << 30] {
        let tail = length - WINDOW as u64;
        let mut reads = Vec::new();
        let encoding = from_samples(length, |start, target| {
            reads.push((start, target.len()));
            target.fill(b' ');
            if start + target.len() as u64 == length {
                let end = target.len();
                target[end - GB_FOUR.len()..].copy_from_slice(GB_FOUR);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(encoding, TextEncoding::Gb18030);
        let expected = if length == 3 * WINDOW as u64 {
            vec![(0, 3 * WINDOW)]
        } else {
            vec![(0, WINDOW), (tail / 2, WINDOW), (tail, WINDOW)]
        };
        assert_eq!(reads, expected);
    }
}

#[test]
fn partial_characters_at_either_edge_of_a_sample_preserve_its_encoding() {
    let length = 8 * WINDOW + 1;
    let tail = length - WINDOW;
    for (character, encoding) in [
        ("🌊".as_bytes(), TextEncoding::Utf8),
        (GB_PAIR, TextEncoding::Gbk),
        (GB_FOUR, TextEncoding::Gb18030),
    ] {
        for part in 1..character.len() {
            let mut bytes = vec![b' '; length];
            bytes[..character.len()].copy_from_slice(character);
            for edge in [WINDOW, tail / 2, tail / 2 + WINDOW, tail] {
                let start = edge - part;
                bytes[start..start + character.len()].copy_from_slice(character);
            }
            assert_eq!(sample(&bytes), encoding, "{encoding:?} {part}");
        }
    }
}

#[test]
fn gb_trail_followed_by_ascii_digits_in_separate_windows_stays_gbk() {
    let mut bytes = vec![b' '; 8 * WINDOW];
    let middle = (bytes.len() - WINDOW) / 2;
    bytes[..GB_PAIR.len()].copy_from_slice(GB_PAIR);
    // 两个样本拼起来会有 81 30 81 30，两处 81 在源文件中实际都是双字节的尾字节。
    for end in [WINDOW, middle + 2] {
        bytes[end - 3..end].copy_from_slice(b"\xd6\x810");
    }
    assert_eq!(sample(&bytes), TextEncoding::Gbk);
}

#[test]
fn sample_edges_reject_impossible_bytes_and_truncated_eof() {
    let length = 8 * WINDOW;
    let tail = length - WINDOW;
    for offset in [
        0,
        WINDOW - 1,
        tail / 2,
        tail / 2 + WINDOW - 1,
        tail,
        length - 1,
    ] {
        let mut bytes = vec![b' '; length];
        bytes[4..6].copy_from_slice(GB_PAIR);
        bytes[offset] = 0xff;
        assert_eq!(sample(&bytes), TextEncoding::Utf8, "{offset}");
    }
    for reserved in [b"\xfe9".as_slice(), b"\xfe9\xfe"] {
        let mut bytes = vec![b' '; length];
        bytes[..GB_FOUR.len()].copy_from_slice(GB_FOUR);
        bytes[WINDOW - reserved.len()..WINDOW].copy_from_slice(reserved);
        assert_eq!(sample(&bytes), TextEncoding::Utf8);
    }
    for prefix_len in 1..GB_FOUR.len() {
        let mut bytes = vec![b' '; length];
        bytes[..GB_FOUR.len()].copy_from_slice(GB_FOUR);
        bytes[length - prefix_len..].copy_from_slice(&GB_FOUR[..prefix_len]);
        assert_eq!(sample(&bytes), TextEncoding::Utf8, "{prefix_len}");
    }
}

#[test]
fn any_sampling_read_error_aborts_detection() {
    for failed_read in 1..=3 {
        let mut calls = 0;
        let error = from_samples(100_u64 << 30, |_, target| {
            calls += 1;
            if calls == failed_read {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            target.fill(b' ');
            Ok(())
        })
        .unwrap_err();
        assert_eq!(calls, failed_read);
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
