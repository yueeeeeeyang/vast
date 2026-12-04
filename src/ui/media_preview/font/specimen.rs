use eframe::egui::{Color32, ColorImage};
use resvg::tiny_skia::{FillRule, Mask, Path, PathBuilder, Transform};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

pub(super) const PIXELS_PER_POINT: f32 = 2.0;
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 640;
const LEFT: f32 = 8.0;
const MAX_PATH_SEGMENTS: usize = 16_384;

/// 限制每个字形的路径长度，复合字形展开后的内存与字体文件大小没有固定比例。
#[derive(Default)]
struct GlyphOutline(PathBuilder);

impl OutlineBuilder for GlyphOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.0.len() < MAX_PATH_SEGMENTS {
            self.0.move_to(x, y);
        }
    }
    fn line_to(&mut self, x: f32, y: f32) {
        if self.0.len() < MAX_PATH_SEGMENTS {
            self.0.line_to(x, y);
        }
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        if self.0.len() < MAX_PATH_SEGMENTS {
            self.0.quad_to(x1, y1, x, y);
        }
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        if self.0.len() < MAX_PATH_SEGMENTS {
            self.0.cubic_to(x1, y1, x2, y2, x, y);
        }
    }
    fn close(&mut self) {
        if self.0.len() < MAX_PATH_SEGMENTS {
            self.0.close();
        }
    }
}

/// 从字面的表读取实际轮廓；空白和位图字形可无轮廓，超出路径预算则停止生成样张。
fn outline(face: &Face<'_>, glyph: GlyphId, cancelled: &AtomicBool) -> io::Result<Option<Path>> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "已取消生成字体样张。",
        ));
    }
    let mut outline = GlyphOutline::default();
    let bounds = face.outline_glyph(glyph, &mut outline);
    if outline.0.len() >= MAX_PATH_SEGMENTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "字形轮廓过于复杂，无法生成字体样张。",
        ));
    }
    Ok(bounds.and_then(|_| outline.0.finish()))
}

fn draw(mask: &mut Mask, path: &Path, scale: f32, x: f32, baseline: f32) {
    mask.fill_path(
        path,
        FillRule::Winding,
        true,
        Transform::from_row(scale, 0.0, 0.0, -scale, x, baseline),
    );
}

/// 根据文件内的字宽排版，字体缺少该组的大部分字符时省略该行。
fn draw_text(
    face: &Face<'_>,
    mask: &mut Mask,
    text: &str,
    size: f32,
    top: f32,
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    let mut glyphs = Vec::new();
    for c in text.chars() {
        if let Some(glyph) = face.glyph_index(c).filter(|glyph| glyph.0 != 0) {
            glyphs.push((
                glyph,
                f32::from(face.glyph_hor_advance(glyph).unwrap_or(face.units_per_em())),
            ));
        }
    }
    if glyphs.len() * 2 < text.chars().count() {
        return Ok(false);
    }
    let width: f32 = glyphs.iter().map(|(_, advance)| advance).sum();
    let scale =
        (size / f32::from(face.units_per_em())).min((WIDTH as f32 - 2.0 * LEFT) / width.max(1.0));
    let mut x = LEFT;
    let mut drawn = false;
    for (glyph, advance) in glyphs {
        if let Some(path) = outline(face, glyph, cancelled)? {
            draw(mask, &path, scale, x, top + size);
            drawn = true;
        }
        x += advance * scale;
    }
    Ok(drawn)
}

/// 符号字体往往只有私用区码点；按字形编号取样，无需展开整张 Unicode 映射表。
fn draw_glyph_grid(face: &Face<'_>, mask: &mut Mask, cancelled: &AtomicBool) -> io::Result<()> {
    const CELL: f32 = 88.0;
    const COLUMNS: usize = 10;
    const SAMPLES: usize = 3 * COLUMNS;
    let mut count = 0;
    for id in 1..face.number_of_glyphs().min(257) {
        let Some(path) = outline(face, GlyphId(id), cancelled)? else {
            continue;
        };
        let bounds = path.bounds();
        let extent = bounds.width().max(bounds.height());
        if extent <= 0.0 {
            continue;
        }
        let scale = (CELL - 20.0) / extent;
        let x = LEFT + (count % COLUMNS) as f32 * CELL + (CELL - bounds.width() * scale) / 2.0
            - bounds.left() * scale;
        let baseline = (count / COLUMNS) as f32 * CELL
            + (CELL - bounds.height() * scale) / 2.0
            + bounds.bottom() * scale;
        draw(mask, &path, scale, x, baseline);
        count += 1;
        if count == SAMPLES {
            break;
        }
    }
    Ok(())
}

/// 输出固定预算内的白色透明样张，裁去末尾空白，使窄窗格按实际内容缩放。
pub(super) fn render(face: &Face<'_>, cancelled: &AtomicBool) -> io::Result<Option<ColorImage>> {
    let mut mask = Mask::new(WIDTH, HEIGHT).expect("字体样张尺寸固定有效");
    let mut top = 0.0;
    for (sample, size) in [
        ("Aa Bb Gg 0123", 92.0),
        ("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 45.0),
        ("abcdefghijklmnopqrstuvwxyz", 45.0),
        ("0123456789 !?@#%&()[]{}", 45.0),
        ("天地玄黄，宇宙洪荒。", 56.0),
    ] {
        if draw_text(face, &mut mask, sample, size, top, cancelled)? {
            top += size * 1.4;
        }
    }
    if top == 0.0 {
        draw_glyph_grid(face, &mut mask, cancelled)?;
    }
    let mut right = 0;
    let mut bottom = 0;
    let (rows, _) = mask.data().as_chunks::<{ WIDTH as usize }>();
    for (y, row) in rows.iter().enumerate() {
        if let Some(x) = row.iter().rposition(|&pixel| pixel != 0) {
            right = right.max(x + 1);
            bottom = y + 1;
        }
    }
    if bottom == 0 {
        return Ok(None);
    }
    let width = (right + LEFT as usize).min(WIDTH as usize);
    let pixels = rows[..bottom]
        .iter()
        .flat_map(|row| {
            row[..width]
                .iter()
                .map(|&alpha| Color32::from_white_alpha(alpha))
        })
        .collect();
    Ok(Some(ColorImage::new([width, bottom], pixels)))
}
