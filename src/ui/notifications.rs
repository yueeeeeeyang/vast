use eframe::egui::{self, Align2, Rect, Vec2};
use std::time::Duration;
use vast::Session;

use super::{Reader, split};

#[derive(Default)]
pub(super) struct PaneNotifications {
    pub(super) message: Option<String>,
    pub(super) font_warning: Option<String>,
    pub(super) copy_status: Option<String>,
    pub(super) dismissed_error: Option<String>,
    pub(super) waiting_since: Option<f64>,
}

impl Reader {
    /// 提示浮于正文之上。快速滚动不闪烁加载提示，较慢的定位可以看到索引进度。
    pub(super) fn show_notifications(
        &mut self,
        ctx: &egui::Context,
        bounds: Rect,
        pane_id: split::PaneId,
    ) {
        const WAIT_DELAY: f64 = 0.25;
        const EDGE_INSET: f32 = 12.0;
        let highlight_error = self.documents.display().and_then(Session::highlight_error);
        let session_error = self.documents.display().and_then(Session::error);
        let message = session_error.or(highlight_error.as_deref());
        if message.is_none() {
            self.notifications.dismissed_error = None;
        }
        let error =
            message.filter(|&text| Some(text) != self.notifications.dismissed_error.as_deref());
        let selection_pending = self.editor.selection_pending();
        let copying = self.editor.clipboard_read_pending();
        let waiting = if (selection_pending
            || copying
            || self.documents.display().is_some_and(Session::is_loading))
            && session_error.is_none()
        {
            let now = ctx.input(|input| input.time);
            let remaining =
                WAIT_DELAY - (now - *self.notifications.waiting_since.get_or_insert(now));
            if remaining > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(remaining));
            }
            remaining <= 0.0
        } else {
            self.notifications.waiting_since = None;
            false
        };
        let has_notice = self.notifications.message.is_some()
            || error.is_some()
            || self.notifications.font_warning.is_some()
            || self.notifications.copy_status.is_some();
        if !has_notice && !waiting {
            return;
        }
        let id = egui::Id::new(("临时提示", pane_id));
        let previous_rect = ctx.memory(|memory| memory.area_rect(id));
        let popup = egui::Area::new(id)
            .constrain_to(bounds)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE_INSET, -EDGE_INSET))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let popup = egui::Frame::popup(ui.style());
                let width = bounds.width() - 2.0 * EDGE_INSET - popup.total_margin().sum().x;
                popup
                    .show(ui, |ui| {
                        ui.set_max_width(width.clamp(1.0, 480.0));
                        for message in [self.notifications.message.as_deref(), error]
                            .into_iter()
                            .flatten()
                        {
                            ui.colored_label(ui.visuals().error_fg_color, message);
                        }
                        if let Some(warning) = &self.notifications.font_warning {
                            ui.colored_label(ui.visuals().warn_fg_color, warning);
                        }
                        if let Some(status) = &self.notifications.copy_status {
                            ui.label(status);
                        }
                        if waiting && selection_pending {
                            ui.label("Resolving selection…");
                        } else if waiting && copying {
                            ui.label("Copying selection…");
                        } else if waiting && let Some(session) = self.documents.display() {
                            let progress = session.progress();
                            if let Some(length) = session.length().filter(|_| !progress.complete) {
                                let percent =
                                    100.0 * progress.scanned as f64 / length.max(1) as f64;
                                ui.label(format!("Locating… Line index {percent:.1}% complete"));
                            } else {
                                ui.label("Locating…");
                            }
                        }
                        has_notice && ui.small_button("Dismiss").clicked()
                    })
                    .inner
            });
        // Area 按上次尺寸贴右下角。短进度变成长错误时，在同一帧重新定位文字和关闭按钮。
        if previous_rect.is_some_and(|rect| rect.size() != popup.response.rect.size()) {
            ctx.request_discard("通知尺寸变化，重新定位右下角");
        }
        if popup.inner {
            self.notifications.dismissed_error = message.map(str::to_owned);
            self.notifications.font_warning = None;
            self.notifications.message = None;
            self.notifications.copy_status = None;
        }
    }
}
