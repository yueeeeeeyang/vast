//! 预览只保留视口附近的源页，页内继续按可见的 Markdown 语法块排版。

mod anchors;
#[cfg(test)]
mod benchmark;
mod images;
mod prepare;
pub(super) use anchors::find_anchor;

use super::remote::RemoteImages;
use eframe::egui::{self, OutputCommand, Rect, Ui};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use images::{ImageUris, PreviewImages};
pub(super) use prepare::PreparedDocument;
use std::sync::Arc;
use url::Url;
use vast::{MARKDOWN_PAGE_BYTES, MarkdownSource, Session, markdown_page_count};

const SIDE_MARGIN: i8 = 12;
const VERTICAL_MARGIN: i8 = 8;

/// 滚动位置跨页时保留整数页号，仅在附近三页使用 egui 的像素坐标。
#[derive(Default)]
pub(super) struct MarkdownRenderer {
    pages: Vec<Page>,
    images: PreviewImages,
    pub(super) horizontal_thumb: Option<Rect>,
    page: u64,
    position: PagePosition,
}

pub(super) enum AnchorAction {
    Local(String),
    Find(String),
}

enum PagePosition {
    Pixels(f32),
    Fraction(f32),
    Anchor(String),
    End,
}

impl Default for PagePosition {
    fn default() -> Self {
        Self::Pixels(0.0)
    }
}

struct Page {
    number: u64,
    source: MarkdownSource<PreparedDocument>,
    layout: PageLayout,
}

#[derive(Default)]
struct PageLayout {
    cache: CommonMarkCache,
    image_uris: Arc<ImageUris>,
    generation: Option<u64>,
    section_tops: Vec<f32>,
    extent: Option<(f32, f32, f32)>,
}

struct DisplayPage<'a> {
    number: u64,
    layout: &'a mut PageLayout,
    document: Result<Option<&'a PreparedDocument>, &'a str>,
    height: f32,
}

impl MarkdownRenderer {
    /// 文档改名后重新解析相对资源，只保留阅读位置。
    pub(super) fn clear_pages(&mut self) {
        self.pages.clear();
        self.images = Default::default();
    }

    /// 把锚点位置留到对应源页读取完成后再换算为像素。
    pub(super) fn go_to_anchor(&mut self, page: u64, fragment: String) {
        self.page = page;
        self.position = PagePosition::Anchor(fragment);
    }

    /// 远跳只创建目标附近的任务，顺序滚动则复用相邻页的解析、图片与实测高度。
    fn keep_neighbors(&mut self, last: u64) {
        self.page = self.page.min(last);
        let first = self.page.saturating_sub(1);
        let end = self.page.saturating_add(1).min(last);
        self.pages
            .retain(|page| (first..=end).contains(&page.number));
        for number in first..=end {
            if let Err(index) = self.pages.binary_search_by_key(&number, |page| page.number) {
                self.pages.insert(
                    index,
                    Page {
                        number,
                        source: MarkdownSource::default(),
                        layout: PageLayout::default(),
                    },
                );
            }
        }
    }

    /// 返回本次点击的锚点，交由预览窗格统一决定跳转位置并取消上一次导航。
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        session: &Session,
        remote: &RemoteImages,
    ) -> Option<AnchorAction> {
        let length = session.length().unwrap_or(0);
        let count = markdown_page_count(length);
        let last = count - 1;
        self.keep_neighbors(last);
        remote.controls(ui);
        let bounds = ui.available_rect_before_wrap();
        let metrics = (
            (bounds.width() - 2.0 * f32::from(SIDE_MARGIN)).max(1.0),
            ui.text_style_height(&egui::TextStyle::Body),
            ui.pixels_per_point(),
        );
        let index = (self.page - self.pages[0].number) as usize;
        let (earlier, current_and_later) = self.pages.split_at_mut(index);
        let (current, later) = current_and_later
            .split_first_mut()
            .expect("窗口包含所请求的预览页");
        let current = current.display(session, metrics, bounds.height(), true);
        let local = self.position.local_offset(&current, bounds.height());
        let loaded = !matches!(current.document, Ok(None));
        let near_start = loaded && local < bounds.height() * 0.5;
        let near_end = loaded && local + bounds.height() * 1.5 >= current.height;
        // 在当前页首屏就能填满窗口时不启动下一页的读取或引用查找。
        let mut pages = Vec::with_capacity(3);
        pages.extend(
            earlier
                .iter_mut()
                .map(|p| p.display(session, metrics, bounds.height(), near_start)),
        );
        pages.push(current);
        pages.extend(
            later
                .iter_mut()
                .map(|p| p.display(session, metrics, bounds.height(), near_end)),
        );
        if self
            .images
            .update(ui.ctx(), pages.iter().map(|page| &page.layout.image_uris))
        {
            remote.retain_pages(
                pages
                    .iter()
                    .flat_map(|page| page.layout.image_uris.iter().map(String::as_str)),
            );
        }
        let before: f32 = pages[..index].iter().map(|page| page.height).sum();
        let total_height =
            pages.iter().map(|page| page.height).sum::<f32>() + 2.0 * f32::from(VERTICAL_MARGIN);
        let local = if matches!(self.position, PagePosition::End) {
            total_height - bounds.height() - before
        } else {
            local
        };
        let requested = (before + local).clamp(0.0, (total_height - bounds.height()).max(0.0));
        let command_start = ui.output(|output| output.commands.len());
        let mut area = egui::ScrollArea::both()
            .id_salt("Markdown 阅读")
            .vertical_scroll_offset(requested)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.shrink_clip_rect(bounds);
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(SIDE_MARGIN, VERTICAL_MARGIN))
                    .show(ui, |ui| {
                        if ui.visuals().dark_mode {
                            // 正文沿用编辑区的近白色，链接和强调文字仍由各自的样式取色。
                            let body = crate::ui::grid::editor_text_color(ui.visuals());
                            ui.visuals_mut().widgets.noninteractive.fg_stroke.color = body;
                        }
                        remote.paint(ui, |ui| {
                            for page in &mut pages {
                                page.paint(ui, metrics.0);
                            }
                        });
                    });
            });
        let maximum = (area.content_size.y - area.inner_rect.height()).max(0.0);
        let at_end = pages.last().unwrap().number == last && area.state.offset.y >= maximum - 0.5;
        // 分页文档始终使用源位置导航，即使拖动途中所有页都进入了排版窗口，也不切换坐标。
        let document_window = (count > 1).then(|| {
            if maximum == 0.0 && count == pages.len() as u64 {
                return 0.0..1.0;
            }
            let offset = area.state.offset.y;
            let start = page_fraction_at_offset(&pages, offset, length);
            let end = if at_end {
                1.0
            } else {
                page_fraction_at_offset(&pages, offset + area.inner_rect.height(), length)
            };
            start..end
        });
        let (drag, horizontal_thumb) =
            crate::ui::scrollbar::scroll_area_bars(ui, &mut area, document_window);
        self.horizontal_thumb = horizontal_thumb;
        let (top, pixels) = page_at_offset(&pages, area.state.offset.y);
        let previous = self.page;
        if let Some(fraction) = drag {
            let target = (fraction * length as f64) as u64;
            self.page = (target / MARKDOWN_PAGE_BYTES).min(last);
            self.position = if fraction >= 1.0 {
                PagePosition::End
            } else {
                let start = self.page * MARKDOWN_PAGE_BYTES;
                let span = (length - start).clamp(1, MARKDOWN_PAGE_BYTES);
                PagePosition::Fraction((target - start) as f32 / span as f32)
            };
            ui.ctx().request_repaint();
        } else if let Some(neighbor) = remaining_scroll(ui, &area, &pages, last) {
            self.page = neighbor;
            self.position = PagePosition::Pixels(0.0);
        } else if loaded && (area.state.offset.y - requested).abs() > 0.01 {
            let keep_end = matches!(self.position, PagePosition::End)
                && area.state.offset.y >= requested.min(maximum) - 0.5;
            if keep_end || at_end && area.state.offset.y > 0.0 {
                self.page = last;
                self.position = PagePosition::End;
            } else {
                self.page = top.number;
                self.position = if matches!(top.document, Ok(None)) {
                    // 快速滚轮可能跨入尚未解析出的页，等正文就绪再消费这页的局部距离。
                    PagePosition::Fraction(if top.number < previous { 1.0 } else { 0.0 })
                } else {
                    PagePosition::Pixels(pixels)
                };
            }
        }
        if previous != self.page {
            ui.ctx().request_repaint();
        }
        // 末页或前一页的实测高度可能与占位高度相差很多，用修正后的末端坐标重排当前帧。
        if matches!(self.position, PagePosition::End) && (requested - maximum).abs() > 0.5 {
            ui.ctx().request_discard("预览末页高度已修正");
        }

        // 页内位置用本页的实际高度，跨页的同名标题需要全文锚点顺序才能区分。
        let fragment = preview_link(ui, session, command_start)?;
        let local = count == 1
            && pages[0]
                .document
                .ok()
                .flatten()
                .is_some_and(|document| document.anchor_section(&fragment).is_some());
        Some(if fragment.is_empty() || local {
            AnchorAction::Local(fragment)
        } else {
            AnchorAction::Find(fragment)
        })
    }
}

/// 处理本次 Markdown 排版发出的链接。文档相对路径跟随当前文件目录。
fn preview_link(ui: &Ui, session: &Session, command_start: usize) -> Option<String> {
    let mut clicked_anchor = None;
    let base = session
        .path()
        .and_then(|path| Url::from_file_path(path).ok());
    ui.output_mut(|output| {
        let mut index = 0;
        output.commands.retain_mut(|command| {
            let belongs_to_view = index >= command_start;
            index += 1;
            if belongs_to_view && let OutputCommand::OpenUrl(link) = command {
                if let Some(fragment) = link.url.strip_prefix('#') {
                    clicked_anchor = Some(fragment.to_owned());
                    return false;
                }
                if let Some(base) = &base
                    && let Ok(url) = base.join(&link.url)
                {
                    link.url = url.to_string();
                }
                return Url::parse(&link.url)
                    .is_ok_and(|url| matches!(url.scheme(), "https" | "http" | "mailto" | "file"));
            }
            true
        });
    });
    clicked_anchor
}

impl PagePosition {
    fn local_offset(&self, page: &DisplayPage<'_>, viewport: f32) -> f32 {
        match self {
            Self::Pixels(offset) => *offset,
            Self::Fraction(fraction) => page.height * fraction,
            Self::End => page.height - viewport,
            Self::Anchor(fragment) => page
                .document
                .ok()
                .flatten()
                .and_then(|document| document.anchor_section(fragment))
                .and_then(|section| page.layout.section_tops.get(section))
                .copied()
                .unwrap_or(0.0),
        }
    }
}

impl Page {
    /// 未进入预读范围的相邻页只占估计的布局高度，不会启动磁盘或解析任务。
    fn display<'a>(
        &'a mut self,
        session: &'a Session,
        extent: (f32, f32, f32),
        viewport: f32,
        load: bool,
    ) -> DisplayPage<'a> {
        let page = if load {
            self.source
                .update_page(session, self.number, PreparedDocument::new)
        } else {
            Ok(None)
        };
        let document = page.map(|loaded| {
            loaded.map(|(generation, document)| {
                self.layout.update(document, generation, extent);
                document
            })
        });
        let height = if self.layout.generation.is_some() {
            self.layout.height()
        } else {
            viewport
        };
        DisplayPage {
            number: self.number,
            layout: &mut self.layout,
            document,
            height,
        }
    }
}

impl DisplayPage<'_> {
    fn paint(&mut self, ui: &mut Ui, width: f32) {
        let origin = ui.next_widget_position();
        match self.document {
            Ok(Some(document)) => {
                self.layout.paint(ui, document, self.number);
                self.height = ui.next_widget_position().y - origin.y;
            }
            result => {
                let rect = egui::Rect::from_min_size(origin, egui::vec2(width, self.height));
                if ui.is_rect_visible(rect) {
                    let mut waiting = ui
                        .new_child(egui::UiBuilder::new().max_rect(rect.intersect(ui.clip_rect())));
                    if let Err(message) = result {
                        waiting.colored_label(ui.visuals().error_fg_color, message);
                    } else {
                        waiting.spinner();
                    }
                }
                ui.add_space(self.height);
            }
        }
    }
}

/// 只有滚轮越过局部边缘才向前或向后借页。连续空白页静止时不应触发全篇遍历。
fn remaining_scroll(
    ui: &Ui,
    area: &egui::scroll_area::ScrollAreaOutput<()>,
    pages: &[DisplayPage<'_>],
    last: u64,
) -> Option<u64> {
    if !crate::ui::scrollbar::pane_hovered(ui, area.inner_rect) {
        return None;
    }
    ui.input_mut(|input| {
        let delta = input.smooth_scroll_delta.y;
        let first = pages.first()?;
        let end = pages.last()?;
        let page = if delta < 0.0
            && end.number < last
            && area.state.offset.y + area.inner_rect.height() >= area.content_size.y - 0.5
        {
            end
        } else if delta > 0.0 && first.number > 0 && area.state.offset.y < 0.5 {
            first
        } else {
            return None;
        };
        if matches!(page.document, Ok(None)) {
            return None;
        }
        input.smooth_scroll_delta.y = 0.0;
        Some(page.number)
    })
}

/// 相邻源页的顶部共享同一个局部像素空间，移出窗口的页高度不会积累到浮点坐标中。
fn page_at_offset<'a, 'page>(
    pages: &'a [DisplayPage<'page>],
    offset: f32,
) -> (&'a DisplayPage<'page>, f32) {
    let mut local = offset;
    for (index, page) in pages.iter().enumerate() {
        if local < page.height || index + 1 == pages.len() {
            return (page, local.max(0.0));
        }
        local -= page.height;
    }
    unreachable!("预览始终至少包含一页")
}

/// 把局部排版坐标折算为文档中的字节比例，末页只按实际剩余字节计入。
fn page_fraction_at_offset(pages: &[DisplayPage<'_>], offset: f32, length: u64) -> f64 {
    let (page, pixels) = page_at_offset(pages, offset);
    let start = page.number * MARKDOWN_PAGE_BYTES;
    let span = (length - start).min(MARKDOWN_PAGE_BYTES);
    let in_page = f64::from((pixels / page.height.max(1.0)).clamp(0.0, 1.0));
    (start as f64 + span as f64 * in_page) / length as f64
}

impl PageLayout {
    fn update(&mut self, document: &PreparedDocument, generation: u64, extent: (f32, f32, f32)) {
        if self.generation != Some(generation) || self.extent != Some(extent) {
            self.image_uris = document.image_uris.clone();
            self.generation = Some(generation);
            self.extent = Some(extent);
            self.section_tops = document.estimated_tops(extent.0, extent.1);
        }
    }

    fn height(&self) -> f32 {
        self.section_tops.last().copied().unwrap_or_default()
    }

    /// 可见区的实测高度只在首次排版、宽度变化或图片加载时修正本页的后续语法块。
    fn paint(&mut self, ui: &mut Ui, document: &PreparedDocument, page: u64) {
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
        while index < document.sections.len() && ui.next_widget_position().y < visible.bottom() {
            let section = &document.sections[index];
            let markdown = section
                .markdown
                .as_deref()
                .unwrap_or(&document.text[section.range.clone()]);
            ui.push_id((page, index), |ui| {
                #[cfg(test)]
                benchmark::record_section(markdown.len());
                CommonMarkViewer::new().show(ui, &mut self.cache, markdown);
            });
            index += 1;
            old_end = self.section_tops[index];
            self.section_tops[index] = ui.next_widget_position().y - origin.y;
        }
        let delta = self.section_tops[index] - old_end;
        if delta != 0.0 {
            for top in &mut self.section_tops[index + 1..] {
                *top += delta;
            }
        }
        ui.add_space(self.height() - self.section_tops[index]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_window_is_sorted_and_bounded_when_jumping_in_either_direction() {
        let mut renderer = MarkdownRenderer::default();
        let last = 1_u64 << 40;
        for target in [0, 1, 3, 1, last, last - 2, 0] {
            renderer.page = target;
            renderer.keep_neighbors(last);
            let numbers: Vec<_> = renderer.pages.iter().map(|page| page.number).collect();
            assert_eq!(
                numbers,
                (target.saturating_sub(1)..=target.saturating_add(1).min(last)).collect::<Vec<_>>()
            );
        }
    }
}
