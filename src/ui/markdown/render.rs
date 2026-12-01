//! Markdown 分页只在顶层语法块之间进行，列表、表格和代码块由同一个 CommonMark 视图排版。

mod prepare;

use eframe::egui::{self, Align, OutputCommand, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
pub(in crate::ui::markdown) use prepare::PreparedDocument;
use url::Url;

#[derive(Default)]
pub(in crate::ui) struct MarkdownRenderer {
    cache: CommonMarkCache,
    revision: Option<u64>,
    section_tops: Vec<f32>,
    extent: Option<(f32, f32, f32)>,
    target_section: Option<usize>,
}

impl MarkdownRenderer {
    /// 从完整快照排版，只在文档版本或路径变化时重新解析。每个阅读窗格保存自己的滚动位置。
    pub(in crate::ui) fn show(&mut self, ui: &mut Ui, document: &PreparedDocument, revision: u64) {
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.extent = None;
            self.target_section = None;
        }
        let command_start = ui.output(|output| output.commands.len());
        let area = egui::ScrollArea::both()
            .id_salt(("Markdown 阅读", &document.base))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        let width = ui.available_width();
                        let line_height = ui.text_style_height(&egui::TextStyle::Body);
                        let extent = (width, line_height, ui.pixels_per_point());
                        if self.extent != Some(extent) {
                            self.section_tops = document.estimated_tops(width, line_height);
                            self.extent = Some(extent);
                        }
                        let origin = ui.next_widget_position();
                        let visible = ui
                            .clip_rect()
                            .expand2(egui::vec2(0.0, ui.clip_rect().height() * 0.5));
                        let first = self
                            .section_tops
                            .partition_point(|y| origin.y + y < visible.top())
                            .saturating_sub(1)
                            .min(document.sections.len());
                        ui.add_space(self.section_tops[first]);
                        let mut index = first;
                        let mut old_end = self.section_tops[first];
                        while index < document.sections.len()
                            && ui.next_widget_position().y < visible.bottom()
                        {
                            let section = &document.sections[index];
                            let markdown = section
                                .markdown
                                .as_deref()
                                .unwrap_or(&document.text[section.range.clone()]);
                            ui.push_id(index, |ui| {
                                CommonMarkViewer::new().show(ui, &mut self.cache, markdown);
                            });
                            index += 1;
                            old_end = self.section_tops[index];
                            self.section_tops[index] = ui.next_widget_position().y - origin.y;
                        }
                        // 可见区的实测高度只在首次排版、宽度变化或图片加载时修正后续页。
                        let delta = self.section_tops[index] - old_end;
                        if delta != 0.0 {
                            for top in &mut self.section_tops[index + 1..] {
                                *top += delta;
                            }
                        }
                        ui.add_space(
                            self.section_tops[document.sections.len()] - self.section_tops[index],
                        );
                        if let Some(index) = self.target_section
                            && let Some(&y) = self.section_tops.get(index)
                        {
                            let target = origin + egui::vec2(0.0, y);
                            ui.scroll_to_rect(
                                egui::Rect::from_min_size(target, egui::Vec2::splat(1.0)),
                                Some(Align::TOP),
                            );
                        }
                    });
            });
        crate::ui::scrollbar::preview_bars(ui, area);
        self.target_section = None;
        // egui 默认把相对地址交给系统浏览器。页内锚点在本窗格定位，其他相对地址以文档路径为基准。
        ui.output_mut(|output| {
            let mut index = 0;
            output.commands.retain_mut(|command| {
                let belongs_to_view = index >= command_start;
                index += 1;
                if belongs_to_view && let OutputCommand::OpenUrl(link) = command {
                    if let Some(fragment) = link.url.strip_prefix('#') {
                        self.target_section = document.anchor_section(fragment);
                        return false;
                    }
                    if let Some(base) = &document.base
                        && let Ok(url) = base.join(&link.url)
                    {
                        link.url = url.to_string();
                    }
                    return Url::parse(&link.url).is_ok_and(|url| {
                        matches!(url.scheme(), "https" | "http" | "mailto" | "file")
                    });
                }
                true
            });
        });
        if self.target_section.is_some() {
            ui.ctx().request_repaint();
        }
    }
}
