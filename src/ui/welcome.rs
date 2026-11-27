mod landscape;

use eframe::egui::{self, FontId, Label, Rect, Sense, StrokeKind, Ui, pos2, vec2};

const CORNER_INSET: f32 = 16.0;

/// 在中央面板绘制入海线稿和左下角的打开快捷键，整页响应接收原有的右键菜单。
pub(super) fn show(ui: &mut Ui) -> egui::Response {
    let (bounds, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    let art_width = (bounds.width() - 48.0)
        .clamp(0.0, landscape::ART_SIZE.x)
        .min(bounds.height() * 1.24);
    let art = Rect::from_center_size(
        bounds.center(),
        landscape::ART_SIZE * (art_width / landscape::ART_SIZE.x),
    );
    landscape::paint(&ui.painter_at(bounds), art, ui.visuals().dark_mode);

    let shortcut = match ui.ctx().os() {
        egui::os::OperatingSystem::Windows => "Win + O",
        os if os.is_mac() => "Cmd + O",
        _ => "Ctrl + O",
    };
    let key = ui.painter().layout_no_wrap(
        shortcut.into(),
        FontId::proportional(15.0),
        ui.visuals().text_color(),
    );
    let size = vec2(key.size().x + 16.0, 29.0);
    let cap = Rect::from_min_size(
        pos2(
            bounds.left() + CORNER_INSET,
            bounds.bottom() - CORNER_INSET - size.y,
        ),
        size,
    );
    let style = &ui.visuals().widgets.noninteractive;
    ui.painter().rect(
        cap,
        5.0,
        style.weak_bg_fill,
        style.bg_stroke,
        StrokeKind::Inside,
    );
    ui.place(
        Rect::from_center_size(cap.center(), key.size()),
        Label::new(key).selectable(false),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, Pos2};

    #[test]
    fn art_stays_centered_and_only_the_corner_keycap_is_visible_during_file_drag() {
        for size in [vec2(540.0, 280.0), vec2(1300.0, 900.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            for theme in [egui::Theme::Light, egui::Theme::Dark] {
                let ctx = egui::Context::default();
                ctx.set_os(egui::os::OperatingSystem::Mac);
                ctx.set_theme(theme);
                for dragging_file in [false, true, false] {
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    if dragging_file {
                        input.hovered_files.push(egui::HoveredFile::default());
                    }
                    let output = ctx.run(input, |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                show(ui);
                            });
                    });
                    let art = output
                        .shapes
                        .iter()
                        .find(|s| matches!(s.shape, egui::Shape::Mesh(_)))
                        .unwrap()
                        .clip_rect;
                    assert!((art.center() - screen.center()).length() < 1.0);
                    let mut labels = output.shapes.iter().filter_map(|s| match &s.shape {
                        egui::Shape::Text(text) => Some(text),
                        _ => None,
                    });
                    let key = labels.next().expect("应显示打开快捷键的键帽");
                    assert_eq!(key.galley.job.text, "Cmd + O");
                    assert!(labels.next().is_none(), "欢迎页显示了额外的说明文字");
                    let key_bounds = key.galley.rect.translate(key.pos.to_vec2());
                    let cap = output
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.rect.contains_rect(key_bounds)
                                    && r.rect.width() < screen.width() =>
                            {
                                Some(r.rect)
                            }
                            _ => None,
                        })
                        .expect("快捷键应位于键帽内");
                    assert!((cap.left() - screen.left() - CORNER_INSET).abs() < 1.0);
                    assert!((screen.bottom() - cap.bottom() - CORNER_INSET).abs() < 1.0);
                    assert!(!art.intersects(cap));
                }
            }
        }
    }

    #[test]
    fn ink_uses_theme_color_and_keeps_the_custom_panel_visible() {
        let ctx = egui::Context::default();
        let mut previous_ink = None;
        for (mut visuals, background) in [
            (egui::Visuals::light(), Color32::from_rgb(219, 231, 238)),
            (egui::Visuals::dark(), Color32::from_rgb(29, 36, 48)),
        ] {
            let theme = if visuals.dark_mode {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            };
            visuals.panel_fill = background;
            ctx.set_theme(theme);
            ctx.set_visuals_of(theme, visuals);
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show(ui);
                });
            });
            let mesh = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) => Some(m),
                    _ => None,
                })
                .unwrap();
            let ink = mesh.vertices[0].color;
            assert_ne!(ink, background);
            if let Some(previous) = previous_ink {
                assert_ne!(ink, previous);
            }
            previous_ink = Some(ink);
            let center = mesh.calc_bounds().center();
            let backgrounds: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect.contains(center) && r.fill.a() != 0 => {
                        Some(r.fill)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(backgrounds, [background]);
        }
    }
}
