use eframe::egui::{
    self, Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions, pos2, vec2,
};

pub(super) const ART_SIZE: egui::Vec2 = vec2(780.0, 197.0);
// 灰度记录笔触的不透明度，纸白和水面留白直接透出编辑区的背景。
const INK: &[u8] = include_bytes!("estuary-ink.png");
const HORIZON_Y: f32 = 44.5;

/// 首次进入欢迎页时解码随应用发布的笔触蒙版。同一窗口缩放或换主题只改变绘制参数。
fn ink_texture(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::new("欢迎页河口线稿");
    if let Some(texture) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return texture;
    }
    let mask = image::load_from_memory_with_format(INK, image::ImageFormat::Png)
        .expect("内置河口线稿必须是有效的 PNG")
        .into_luma8();
    let size = [mask.width() as usize, mask.height() as usize];
    let pixels = mask
        .into_raw()
        .into_iter()
        .map(Color32::from_white_alpha)
        .collect();
    let texture = ctx.load_texture(
        "河口线稿",
        ColorImage::new(size, pixels),
        TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)),
    );
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    texture
}

/// 等比绘制河口，先在海平线上绘制日轮和倒影，再叠上随主题着墨的透明线稿。
pub(super) fn paint(painter: &Painter, bounds: Rect, dark: bool) {
    let scale = (bounds.width() / ART_SIZE.x).min(bounds.height() / ART_SIZE.y);
    if scale <= 0.0 {
        return;
    }
    let rect = Rect::from_center_size(bounds.center(), ART_SIZE * scale);
    let painter = painter.with_clip_rect(rect);
    let ink = super::super::ink_color(dark);
    let sun = if dark {
        Color32::from_rgb(240, 140, 97)
    } else {
        Color32::from_rgb(216, 87, 57)
    };
    let point = |x, y| rect.min + vec2(x, y) * scale;
    let sun_x = 564.0;
    let horizon = point(0.0, HORIZON_Y).y;
    let sky = painter.with_clip_rect(Rect::from_min_max(rect.min, pos2(rect.right(), horizon)));
    sky.circle_filled(point(sun_x, HORIZON_Y - 12.0), 19.0 * scale, sun);
    for (dx, dy, width) in [(1.5, 3.0, 22.0), (-1.0, 6.1, 12.0), (2.5, 9.6, 5.0)] {
        let y = HORIZON_Y + dy;
        painter.line_segment(
            [
                point(sun_x + dx - width / 2.0, y),
                point(sun_x + dx + width / 2.0, y),
            ],
            ((0.9 * scale).max(0.5), sun.gamma_multiply(0.72)),
        );
    }
    painter.image(
        ink_texture(painter.ctx()).id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
        ink,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estuary_ink_preserves_the_channel_and_open_water_as_negative_space() {
        let mask = image::load_from_memory_with_format(INK, image::ImageFormat::Png).unwrap();
        assert_eq!(mask.color(), image::ColorType::L8);
        let mask = mask.into_luma8();
        assert_eq!(
            vec2(mask.width() as f32, mask.height() as f32),
            ART_SIZE * 2.0
        );
        for (x, y) in [(0, 0), (1559, 393)] {
            assert_eq!(mask.get_pixel(x, y).0[0], 0);
        }
        // 分别取溪流内弯、入海口、远海上的留白，避免转换蒙版时把水道填实。
        for (x, y) in [(525, 345), (740, 231), (1446, 111)] {
            assert!(mask.get_pixel(x, y).0[0] < 10);
        }
        assert!(mask.as_raw().iter().any(|&alpha| alpha > 200));
    }

    #[test]
    fn artwork_fits_resized_bounds_and_reuses_ink_on_theme_change() {
        let ctx = egui::Context::default();
        let mut previous_texture = None;
        for (size, dark) in [
            (ART_SIZE, false),
            (vec2(420.0, 56.0), true),
            (egui::Vec2::ZERO, false),
        ] {
            let bounds = Rect::from_min_size(pos2(21.0, 17.0), size);
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                paint(
                    &ctx.layer_painter(egui::LayerId::background()),
                    bounds,
                    dark,
                );
            });
            if size == egui::Vec2::ZERO {
                assert!(output.shapes.is_empty());
                continue;
            }
            assert!(
                output
                    .shapes
                    .iter()
                    .all(|s| bounds.contains_rect(s.clip_rect))
            );
            let sun = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Circle(c) => Some((c, s.clip_rect)),
                    _ => None,
                })
                .unwrap();
            assert!(sun.0.center.x > bounds.center().x);
            assert!(sun.0.center.y + sun.0.radius > sun.1.bottom());
            let mesh = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) => Some(m),
                    _ => None,
                })
                .unwrap();
            assert!(bounds.expand(0.001).contains_rect(mesh.calc_bounds()));
            assert!((mesh.calc_bounds().center() - bounds.center()).length() < 0.01);
            if let Some(first_id) = previous_texture {
                assert_eq!(mesh.texture_id, first_id);
                assert!(
                    output
                        .textures_delta
                        .set
                        .iter()
                        .all(|(id, _)| *id != first_id)
                );
            } else {
                assert!(
                    output
                        .textures_delta
                        .set
                        .iter()
                        .any(|(id, _)| *id == mesh.texture_id)
                );
            }
            previous_texture = Some(mesh.texture_id);
        }
    }
}
