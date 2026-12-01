use super::*;
use std::{
    io::{Seek, SeekFrom},
    sync::{Mutex, mpsc},
};

#[test]
fn released_large_file_thumb_keeps_its_byte_position_when_line_index_finishes() {
    const LENGTH: u64 = 80 << 20;
    const FAR_BYTE: u64 = LENGTH * 3 / 4;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(LENGTH).unwrap();
    // 绝大多数行集中在文件开头。按行定位会把远端标记放到几乎最底端。
    file.write_all(&b"x\n".repeat(250_000)).unwrap();
    file.seek(SeekFrom::Start(FAR_BYTE - 4_096)).unwrap();
    file.write_all(&b"far\n".repeat(2_048)).unwrap();
    file.seek(SeekFrom::End(-4)).unwrap();
    file.write_all(b"\nend").unwrap();

    for (fraction, marker) in [(0.75, "far"), (1.0, "end")] {
        let (resume, permission) = mpsc::channel();
        let gate = Mutex::new(Some(permission));
        let session = Session::open(file.path().into(), move || {
            if thread::current().name() == Some("vast-index")
                && let Some(permission) = gate.lock().unwrap().take()
            {
                permission.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        })
        .unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader {
            session: Some(session),
            ..Default::default()
        };
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let paint = |reader: &mut Reader| {
            let frame = scroll_frame(
                &ctx,
                reader,
                size,
                vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
            );
            let track = painted_thumb_areas(&frame)[1].expect("大文件应可纵向滚动");
            (track, thumb_in_area(&frame, track))
        };
        let (track, thumb) = paint(&mut reader);
        let start = thumb.center();
        let release = start + egui::vec2(0.0, (track.height() - thumb.height()) * fraction);
        drag_primary(&ctx, &mut reader, start, release);
        ready(&ctx, &mut reader);
        let assert_position = |reader: &mut Reader| {
            let (track, thumb) = paint(reader);
            let expected = track.top() + (track.height() - thumb.height()) * fraction;
            assert!(
                (thumb.top() - expected).abs() < 0.1,
                "松手后应停在全文的 {fraction}"
            );
            let session = reader.session.as_ref().unwrap();
            assert_eq!(session.view().unwrap().rows[0].text, marker);
            assert!(
                session.viewport_bytes_read() < 1024 * 1024,
                "拖动只需读取目标附近的视口"
            );
        };
        assert!(!reader.session.as_ref().unwrap().progress().complete);
        assert_position(&mut reader);
        resume.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert_position(&mut reader);
            let session = reader.session.as_ref().unwrap();
            if session.progress().complete && session.view().unwrap().first_line_number.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "等待行索引完成及远端行号校正超时"
            );
            thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..3 {
            assert_position(&mut reader);
        }
    }
}
