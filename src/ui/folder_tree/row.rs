use super::{Entry, FolderTree, LEVEL_INDENT, ROW_HEIGHT, Row, icons::TreeIcon};
use crate::ui::{
    fonts::{TREE_ICON_FONT, folder_tree_font},
    grid,
};
use eframe::egui::{
    self, Color32, Pos2, Sense, Stroke, TextWrapMode, Ui, WidgetInfo, WidgetText, WidgetType, pos2,
    vec2,
};
use std::path::Path;
use vast::SyntaxKind;

const RIGHT_PADDING: f32 = 8.0;
const DISCLOSURE_WIDTH: f32 = 14.0;
const ICON_SIZE: f32 = 14.0;
const ICON_LABEL_GAP: f32 = 5.0;
const ACTIVE_MARK_WIDTH: f32 = 2.0;
const GUIDE_STROKE_WIDTH: f32 = 1.0;
const CHEVRON_STROKE_WIDTH: f32 = 1.25;

impl Row {
    /// 状态提示保留与文件名相同的起点，只有目录项和读取错误占用图标槽。
    fn icon(&self) -> Option<TreeIcon> {
        match self {
            Self::Entry(Entry::Directory(_)) => Some(TreeIcon::Folder),
            Self::Entry(Entry::File(path)) => Some(TreeIcon::for_file(path)),
            Self::Entry(Entry::Unavailable(..)) | Self::Retry(..) => Some(TreeIcon::Unavailable),
            Self::Hint(_) | Self::More(_) => None,
        }
    }

    /// 文件系统名称只在显示时转成单行文本，点击和定位仍使用原始路径。
    fn label(&self) -> String {
        match self {
            Self::Entry(entry) => {
                let path = entry.path();
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .replace(['\n', '\r', '\t'], " ")
            }
            Self::Hint(label) => (*label).into(),
            Self::More(_) => "显示更多…".into(),
            Self::Retry(_, error) => format!("重试 · {error}"),
        }
    }

    fn tooltip(&self) -> String {
        match self {
            Self::Entry(Entry::Unavailable(path, reason)) | Self::Retry(path, reason) => {
                format!("{}\n{reason}", path.display())
            }
            Self::Entry(entry) => entry.path().display().to_string(),
            Self::More(_) => "读取下一页目录项".into(),
            Self::Hint(_) => String::new(),
        }
    }
}

impl FolderTree {
    /// 整行参与命中，缩进只移动图形和标签。稳定的条目 ID 防止分页到达时点击落到另一行。
    pub(super) fn paint_row(
        &self,
        ui: &mut Ui,
        depth: usize,
        row: &Row,
        selected: Option<&Path>,
    ) -> egui::Response {
        let interactive = !matches!(row, Row::Hint(_) | Row::Entry(Entry::Unavailable(..)));
        let sense = if interactive {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (slot, rect) = ui.allocate_space(vec2(ui.available_width(), ROW_HEIGHT));
        // 按下与松开必须同时命中同一位置和同一条目，分页插入行后取消原点击。
        let response = ui.interact(rect, slot.with(row), sense);
        let active = matches!(row, Row::Entry(Entry::File(path)) if selected == Some(path));
        let label = row.label();
        let directory = match row {
            Row::Entry(Entry::Directory(path)) => Some(path),
            _ => None,
        };
        let expanded = directory.is_some_and(|path| self.directories.contains_key(path));
        response.widget_info(|| {
            let enabled = interactive && ui.is_enabled();
            if directory.is_some() {
                WidgetInfo::selected(WidgetType::CollapsingHeader, enabled, expanded, &label)
            } else if interactive {
                WidgetInfo::selected(WidgetType::SelectableLabel, enabled, active, &label)
            } else {
                WidgetInfo::labeled(WidgetType::Label, false, &label)
            }
        });

        let visuals = ui.visuals();
        let paper = visuals.panel_fill;
        let ink = grid::editor_text_color(visuals);
        let accent = grid::syntax_inks(SyntaxKind::Type, visuals.dark_mode).0;
        let on_branch =
            directory.is_some_and(|dir| selected.is_some_and(|file| file.starts_with(dir)));
        let context_target =
            matches!(row, Row::Entry(entry) if self.context_entry.as_ref() == Some(entry));
        let emphasized =
            context_target || interactive && (response.hovered() || response.has_focus());
        let painter = ui.painter_at(rect);
        if active {
            painter.rect_filled(rect, 0, paper.lerp_to_gamma(accent, 0.16));
            painter.rect_filled(rect.with_max_x(rect.left() + ACTIVE_MARK_WIDTH), 0, accent);
        } else if emphasized {
            painter.rect_filled(rect, 0, paper.lerp_to_gamma(ink, 0.08));
        }

        let indent = (depth as f32 * LEVEL_INDENT).min(rect.width() * 0.5);
        let center = pos2(
            rect.left() + indent + DISCLOSURE_WIDTH * 0.5,
            rect.center().y,
        );
        if depth > 0 {
            painter.vline(
                center.x - LEVEL_INDENT,
                rect.y_range(),
                Stroke::new(GUIDE_STROKE_WIDTH, paper.lerp_to_gamma(ink, 0.12)),
            );
        }
        if directory.is_some() {
            let color = if on_branch {
                accent
            } else {
                paper.lerp_to_gamma(ink, 0.62)
            };
            paint_chevron(&painter, center, expanded, color);
        }
        let color = if !interactive {
            paper.lerp_to_gamma(ink, 0.62)
        } else if active || emphasized {
            ink
        } else if directory.is_some() {
            paper.lerp_to_gamma(ink, 0.90)
        } else {
            paper.lerp_to_gamma(ink, 0.80)
        };
        let icon_left = center.x + DISCLOSURE_WIDTH * 0.5;
        if let Some(icon) = row.icon() {
            paint_icon(
                &painter,
                pos2(icon_left + ICON_SIZE * 0.5, center.y),
                icon,
                visuals,
            );
        }
        let text_left = icon_left + ICON_SIZE + ICON_LABEL_GAP;
        let width = (rect.right() - RIGHT_PADDING - text_left).max(0.0);
        let galley = WidgetText::from(label).into_galley(
            ui,
            Some(TextWrapMode::Truncate),
            width,
            folder_tree_font(),
        );
        let origin = pos2(text_left, rect.center().y - galley.size().y * 0.5);
        painter.galley(origin, galley, color);
        if matches!(row, Row::Hint(_)) {
            response
        } else {
            response.on_hover_ui(|ui| {
                ui.label(row.tooltip());
            })
        }
    }
}

/// Seti 的不同字形自带不同留白，按实际笔画边界缩放并居中，使同一列的图标视觉大小相近。
fn paint_icon(painter: &egui::Painter, center: Pos2, icon: TreeIcon, visuals: &egui::Visuals) {
    const REFERENCE_SIZE: f32 = 32.0;
    let glyph = icon.glyph().to_string();
    let family = egui::FontFamily::Name(TREE_ICON_FONT.into());
    let layout = |size| {
        painter.layout_no_wrap(
            glyph.clone(),
            egui::FontId::new(size, family.clone()),
            Color32::PLACEHOLDER,
        )
    };
    let measured = layout(REFERENCE_SIZE).mesh_bounds.size().max_elem();
    let galley = layout(REFERENCE_SIZE * ICON_SIZE / measured);
    let origin = center - galley.mesh_bounds.center().to_vec2();
    painter.galley(origin, galley, icon.color(visuals));
}

/// 独立绘制折叠标记，目录和文件的名称在同一列起笔。
fn paint_chevron(painter: &egui::Painter, center: Pos2, expanded: bool, color: Color32) {
    let points = if expanded {
        [vec2(-3.0, -1.5), vec2(0.0, 1.5), vec2(3.0, -1.5)]
    } else {
        [vec2(-1.5, -3.0), vec2(1.5, 0.0), vec2(-1.5, 3.0)]
    };
    painter.add(egui::Shape::line(
        points.map(|offset| center + offset).to_vec(),
        Stroke::new(CHEVRON_STROKE_WIDTH, color),
    ));
}
