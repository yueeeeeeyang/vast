use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Point as TerminalGridPoint;
use alacritty_terminal::term::cell;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use egui::epaint::RectShape;
use egui::Modifiers;
use egui::MouseWheelUnit;
use egui::Shape;
use egui::Widget;
use egui::{Align2, Painter, Pos2, Rect, Response, Stroke, Vec2};
use egui::{CornerRadius, Key};
use egui::{Id, PointerButton};
use std::{borrow::Cow, sync::OnceLock};

use crate::backend::BackendCommand;
use crate::backend::TerminalBackend;
use crate::backend::{LinkAction, MouseButton, Scrollback, SelectionType};
use crate::bindings::Binding;
use crate::bindings::{BindingAction, BindingsLayout, InputKind};
use crate::font::TerminalFont;
use crate::theme::TerminalTheme;
use crate::types::Size;

const EGUI_TERM_WIDGET_ID_PREFIX: &str = "egui_term::instance::";

#[derive(Debug, Clone)]
enum InputAction {
    BackendCall(BackendCommand),
    WriteToClipboard(String),
    Ignore,
}

#[derive(Clone, Default)]
pub struct TerminalViewState {
    is_dragged: bool,
    reported_button: Option<PointerButton>,
    scroll_pixels: f32,
    preedit: Option<String>,
    current_mouse_position_on_grid: TerminalGridPoint,
}

pub struct TerminalView<'a> {
    widget_id: Id,
    has_focus: bool,
    size: Vec2,
    backend: &'a mut TerminalBackend,
    font: TerminalFont,
    theme: Cow<'static, TerminalTheme>,
    bindings_layout: Cow<'static, BindingsLayout>,
}

impl Widget for TerminalView<'_> {
    fn ui(self, ui: &mut egui::Ui) -> Response {
        self.show_with_scrollbar(ui, |_, _, _| (None, false))
    }
}

impl<'a> TerminalView<'a> {
    /// 在更新网格尺寸和滚轮位置后交由外部滑块处理。回调返回距底部的目标行数及本帧
    /// 鼠标手势是否归滑块所有；调用方可在终端绘制完毕后将滑块叠画于文字上方。
    pub fn show_with_scrollbar(
        self,
        ui: &mut egui::Ui,
        scrollbar: impl FnOnce(&mut egui::Ui, Rect, Scrollback) -> (Option<usize>, bool),
    ) -> Response {
        let (layout, painter) = ui.allocate_painter(self.size, egui::Sense::click_and_drag());

        let widget_id = self.widget_id;
        let mut state = ui.memory(|m| {
            m.data
                .get_temp::<TerminalViewState>(widget_id)
                .unwrap_or_default()
        });

        let view = self.focus(&layout).resize(&layout);
        let focused = view.has_focus && layout.has_focus();
        let events = ui.input(|input| (focused && input.focused).then(|| input.events.clone()));
        if ui.rect_contains_pointer(layout.rect) {
            for event in events.iter().flatten() {
                if let egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } = event
                {
                    if view
                        .backend
                        .last_content()
                        .terminal_mode
                        .intersects(TermMode::MOUSE_MODE)
                        && !modifiers.shift
                    {
                        continue;
                    }
                    let rows = wheel_rows(&mut state, view.font.font_type().size, *unit, *delta);
                    if rows != 0 {
                        view.backend.process_command(BackendCommand::Scroll(rows));
                    }
                }
            }
        }
        let (target, pointer_captured) = scrollbar(ui, layout.rect, view.backend.scrollback());
        if let Some(offset) = target {
            view.backend.scroll_to_offset(offset);
        }
        view.process_input(&layout, &mut state, events, pointer_captured)
            .show(&mut state, &layout, &painter);

        ui.memory_mut(|m| m.data.insert_temp(widget_id, state));
        layout
    }

    pub fn new(ui: &mut egui::Ui, backend: &'a mut TerminalBackend) -> Self {
        let widget_id =
            ui.make_persistent_id(format!("{}{}", EGUI_TERM_WIDGET_ID_PREFIX, backend.id()));

        static THEME: OnceLock<TerminalTheme> = OnceLock::new();
        static BINDINGS: OnceLock<BindingsLayout> = OnceLock::new();
        Self {
            widget_id,
            has_focus: false,
            size: ui.available_size(),
            backend,
            font: TerminalFont::default(),
            theme: Cow::Borrowed(THEME.get_or_init(TerminalTheme::default)),
            bindings_layout: Cow::Borrowed(BINDINGS.get_or_init(BindingsLayout::new)),
        }
    }

    #[inline]
    pub fn set_theme(mut self, theme: TerminalTheme) -> Self {
        self.theme = Cow::Owned(theme);
        self
    }

    #[inline]
    pub fn set_font(mut self, font: TerminalFont) -> Self {
        self.font = font;
        self
    }

    #[inline]
    pub fn set_focus(mut self, has_focus: bool) -> Self {
        self.has_focus = has_focus;
        self
    }

    #[inline]
    pub fn set_size(mut self, size: Vec2) -> Self {
        self.size = size;
        self
    }

    #[inline]
    pub fn add_bindings(mut self, bindings: Vec<(Binding<InputKind>, BindingAction)>) -> Self {
        self.bindings_layout.to_mut().add_bindings(bindings);
        self
    }

    fn focus(self, layout: &Response) -> Self {
        if self.has_focus {
            layout.request_focus();
        } else {
            layout.surrender_focus();
        }

        self
    }

    fn resize(self, layout: &Response) -> Self {
        self.backend.process_command(BackendCommand::Resize(
            Size::from(layout.rect.size()),
            self.font.font_measure(&layout.ctx),
        ));

        self
    }

    fn process_input(
        self,
        layout: &Response,
        state: &mut TerminalViewState,
        events: Option<Vec<egui::Event>>,
        pointer_captured: bool,
    ) -> Self {
        let Some(events) = events else {
            state.preedit = None;
            state.is_dragged = false;
            state.reported_button = None;
            return self;
        };
        if pointer_captured {
            state.is_dragged = false;
            state.reported_button = None;
        }
        let hovered = layout.contains_pointer();

        let modifiers = layout.ctx.input(|i| i.modifiers);
        let mut events = events.into_iter().peekable();
        while let Some(event) = events.next() {
            let mut input_actions = vec![];

            match event {
                egui::Event::Ime(egui::ImeEvent::Enabled) => state.preedit = Some(String::new()),
                egui::Event::Ime(egui::ImeEvent::Preedit(text)) => state.preedit = Some(text),
                egui::Event::Ime(egui::ImeEvent::Disabled) => state.preedit = None,
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    state.preedit = None;
                    input_actions.push(InputAction::BackendCall(BackendCommand::Write(
                        text.into_bytes(),
                    )));
                }
                egui::Event::Text(_) | egui::Event::Key { .. } if state.preedit.is_some() => {}
                egui::Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    ..
                } if modifiers.matches_exact(Modifiers::ALT)
                    && key.name().len() == 1
                    && key.name().as_bytes()[0].is_ascii_alphabetic() =>
                {
                    // winit 紧接着交付同一次按键的文本。Option 组合生成的实际字符优先于 Meta。
                    if let Some(egui::Event::Text(text)) = events.peek() {
                        if !text.eq_ignore_ascii_case(key.name()) {
                            continue;
                        }
                        events.next();
                    }
                    input_actions.push(process_keyboard_key(
                        self.backend,
                        &self.bindings_layout,
                        key,
                        modifiers,
                        true,
                    ));
                }
                egui::Event::Text(_)
                | egui::Event::Key { .. }
                | egui::Event::Cut
                | egui::Event::Copy
                | egui::Event::Paste(_) => input_actions.push(process_keyboard_event(
                    event,
                    self.backend,
                    &self.bindings_layout,
                    modifiers,
                )),
                egui::Event::PointerButton {
                    button,
                    pressed,
                    modifiers,
                    pos,
                    ..
                } if !pointer_captured
                    && ((hovered && layout.rect.contains(pos))
                        || (!pressed
                            && (state.is_dragged || state.reported_button == Some(button)))) =>
                {
                    input_actions.push(process_button_click(
                        state,
                        layout,
                        self.backend,
                        &self.bindings_layout,
                        button,
                        pos,
                        &modifiers,
                        pressed,
                    ))
                }
                egui::Event::PointerMoved(pos)
                    if !pointer_captured
                        && (hovered || state.is_dragged || state.reported_button.is_some()) =>
                {
                    input_actions = process_mouse_move(state, layout, self.backend, pos, &modifiers)
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if hovered
                    && !pointer_captured
                    && !modifiers.shift
                    && self
                        .backend
                        .last_content()
                        .terminal_mode
                        .intersects(TermMode::MOUSE_MODE) =>
                {
                    let rows = wheel_rows(state, self.font.font_type().size, unit, delta);
                    let button = if rows > 0 {
                        MouseButton::ScrollUp
                    } else {
                        MouseButton::ScrollDown
                    };
                    // 极大的触控板增量最多报告一屏，避免一次输入挤满 PTY 写入队列。
                    for _ in 0..(rows.unsigned_abs() as usize)
                        .min(self.backend.scrollback().visible_rows)
                    {
                        self.backend.process_command(BackendCommand::MouseReport(
                            button.clone(),
                            modifiers,
                            state.current_mouse_position_on_grid,
                            true,
                        ));
                    }
                }
                _ => {}
            };

            for action in input_actions {
                match action {
                    InputAction::BackendCall(cmd) => {
                        self.backend.process_command(cmd);
                    }
                    InputAction::WriteToClipboard(data) => {
                        layout.ctx.copy_text(data);
                    }
                    InputAction::Ignore => {}
                }
            }
        }

        self
    }

    fn show(self, state: &mut TerminalViewState, layout: &Response, painter: &Painter) {
        let running = !self.backend.exited();
        let content = self.backend.sync();
        let layout_min = layout.rect.min;
        let layout_max = layout.rect.max;
        let cell_height = content.terminal_size.cell_height as f32;
        let cell_width = content.terminal_size.cell_width as f32;
        let columns = content.terminal_size.columns();
        let last_row = content.terminal_size.bottommost_line().0;
        let global_bg = self.theme.get_color(Color::Named(NamedColor::Background));

        let mut shapes = vec![Shape::Rect(RectShape::filled(
            Rect::from_min_max(layout_min, layout_max),
            CornerRadius::ZERO,
            global_bg,
        ))];

        let mut ime_rect = None;
        let mut matches = content.search_matches.iter().peekable();
        for indexed in &content.cells {
            let flags = indexed.cell.flags;
            let is_wide_char_spacer = flags.contains(cell::Flags::WIDE_CHAR_SPACER);
            if is_wide_char_spacer {
                continue;
            }

            let span = if flags.contains(cell::Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let is_inverse = flags.contains(cell::Flags::INVERSE);
            let is_dim = flags.contains(cell::Flags::DIM);
            let is_selected = content
                .selectable_range
                .is_some_and(|r| r.contains(indexed.point));
            let is_hovered_hyperling = content.hovered_hyperlink.as_ref().is_some_and(|r| {
                r.contains(&indexed.point) && r.contains(&state.current_mouse_position_on_grid)
            });

            let x = layout_min.x + (cell_width * indexed.point.column.0 as f32);
            let line_num = indexed.point.line.0 + content.display_offset as i32;
            let y = layout_min.y + (cell_height * line_num as f32);

            let mut fg = self.theme.get_color(indexed.fg);
            let mut bg = self.theme.get_color(indexed.bg);
            let cell_width = cell_width * span as f32;
            // PTY 只容纳整行整列。背景与框线填满余量，光标和鼠标仍按原网格定位。
            let at_row_end = indexed.point.column.0 + span == columns;
            // 上滚后网格行号可能为负，末行以加上历史偏移后的可见行号为准。
            let at_bottom = line_num == last_row;
            let right = if at_row_end {
                layout_max.x.max(x + cell_width)
            } else {
                x + cell_width
            };

            if is_dim {
                fg = fg.linear_multiply(0.7);
            }

            if is_inverse || is_selected {
                std::mem::swap(&mut fg, &mut bg);
            }

            // 网格和命中均按阅读顺序排列，遍历只随可见单元格与命中数线性增长。
            while matches.peek().is_some_and(|hit| *hit.end() < indexed.point) {
                matches.next();
            }
            if content
                .search_current
                .as_ref()
                .is_some_and(|hit| hit.contains(&indexed.point))
            {
                bg = egui::Color32::from_rgb(245, 192, 83);
                fg = egui::Color32::BLACK;
            } else if matches
                .peek()
                .is_some_and(|hit| hit.contains(&indexed.point))
            {
                bg = egui::Color32::from_rgb(110, 84, 40);
                fg = egui::Color32::WHITE;
            }

            if global_bg != bg {
                // 相邻格之间保留原有的重叠，避免取整后露出底色。
                let bg_right = if at_row_end { right } else { right + 1.0 };
                let bg_bottom = if at_bottom {
                    layout_max.y
                } else {
                    y + cell_height + 1.0
                };
                shapes.push(Shape::Rect(RectShape::filled(
                    Rect::from_min_max(Pos2::new(x, y), Pos2::new(bg_right, bg_bottom)),
                    CornerRadius::ZERO,
                    bg,
                )));
            }

            // Handle cursor rendering
            let at_cursor = self.has_focus && running && content.cursor_position == indexed.point;
            if at_cursor {
                ime_rect = Some(Rect::from_min_size(
                    Pos2::new(x, y),
                    Vec2::new(cell_width, cell_height),
                ));
            }
            let show_cursor = at_cursor && content.terminal_mode.contains(TermMode::SHOW_CURSOR);
            if show_cursor {
                let cursor_color = self.theme.get_color(content.cursor.fg);
                shapes.push(Shape::Rect(RectShape::filled(
                    Rect::from_min_size(Pos2::new(x, y), Vec2::new(cell_width, cell_height)),
                    CornerRadius::default(),
                    cursor_color,
                )));
            }

            if flags.contains(cell::Flags::HIDDEN) {
                continue;
            }
            if is_hovered_hyperling || flags.intersects(cell::Flags::ALL_UNDERLINES) {
                let color = indexed
                    .underline_color()
                    .map_or(fg, |c| self.theme.get_color(c));
                let baseline = y + cell_height - 1.0;
                shapes.push(Shape::hline(
                    x..=right,
                    baseline,
                    Stroke::new(1.0_f32, color),
                ));
                if flags.contains(cell::Flags::DOUBLE_UNDERLINE) {
                    shapes.push(Shape::hline(
                        x..=right,
                        baseline - 2.0,
                        Stroke::new(1.0_f32, color),
                    ));
                }
            }
            if flags.contains(cell::Flags::STRIKEOUT) {
                shapes.push(Shape::hline(
                    x..=right,
                    y + cell_height * 0.5,
                    Stroke::new(1.0_f32, fg),
                ));
            }
            if indexed.c != ' ' && indexed.c != '\t' {
                if show_cursor {
                    fg = bg;
                }

                let text: String = std::iter::once(indexed.c)
                    .chain(indexed.zerowidth().unwrap_or_default().iter().copied())
                    .collect();
                let galley = if flags.contains(cell::Flags::ITALIC) {
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        &text,
                        0.0,
                        egui::TextFormat {
                            font_id: self.font.font_type(),
                            italics: true,
                            color: fg,
                            ..Default::default()
                        },
                    );
                    painter.layout_job(job)
                } else {
                    painter.layout_no_wrap(text, self.font.font_type(), fg)
                };
                let pos = Align2::CENTER_TOP
                    .anchor_size(Pos2::new(x + cell_width * 0.5, y), galley.size())
                    .min;
                // 沿原方向续画制表线，保持字形的粗细和位置，由窗格裁掉多余部分。
                let continuation =
                    if right > x + cell_width && matches!(galley.text(), "─" | "━" | "═") {
                        Some(Vec2::new(cell_width, 0.0))
                    } else if at_bottom
                        && y + cell_height < layout_max.y
                        && matches!(galley.text(), "│" | "┃" | "║")
                    {
                        Some(Vec2::new(0.0, cell_height))
                    } else {
                        None
                    };
                if let Some(offset) = continuation {
                    shapes.push(Shape::galley(pos + offset, galley.clone(), fg));
                }
                if flags.contains(cell::Flags::BOLD) {
                    // 等宽字体及其回退字体共享同一列宽；水平描重保留中英文混排对齐。
                    shapes.push(Shape::galley(
                        pos + Vec2::new(0.65, 0.0),
                        galley.clone(),
                        fg,
                    ));
                }
                shapes.push(Shape::galley(pos, galley, fg));
            }
        }

        painter.extend(shapes);
        if let Some(cursor_rect) = ime_rect {
            layout.ctx.output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    rect: layout.rect,
                    cursor_rect,
                });
            });
            if let Some(text) = state.preedit.as_ref().filter(|s| !s.is_empty()) {
                let ink = self.theme.get_color(Color::Named(NamedColor::Foreground));
                let galley = painter.layout_no_wrap(text.clone(), self.font.font_type(), ink);
                let rect = Rect::from_min_size(cursor_rect.min, galley.size());
                painter.rect_filled(rect, 0.0, global_bg);
                painter.galley(rect.min, galley, ink);
                painter.hline(rect.x_range(), rect.bottom(), (1.0, ink));
            }
        }
    }
}

fn process_keyboard_event(
    event: egui::Event,
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
    modifiers: Modifiers,
) -> InputAction {
    match event {
        egui::Event::Text(text) => process_text_event(&text, modifiers, backend, bindings_layout),
        egui::Event::Paste(text) => {
            let bytes = if backend
                .last_content()
                .terminal_mode
                .contains(TermMode::BRACKETED_PASTE)
            {
                // 粘贴内容不得提前结束括号粘贴，退出标记只由终端控件添加。
                let text = text.replace(['\x1b', '\x03'], "");
                format!("\x1b[200~{text}\x1b[201~").into_bytes()
            } else {
                text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
            };
            InputAction::BackendCall(BackendCommand::Write(bytes))
        }
        #[cfg(not(any(target_os = "ios", target_os = "macos")))]
        egui::Event::Cut if modifiers.ctrl && !modifiers.shift => {
            InputAction::BackendCall(BackendCommand::Write(vec![0x18]))
        }
        egui::Event::Copy => {
            #[cfg(not(any(target_os = "ios", target_os = "macos")))]
            if !modifiers.ctrl || modifiers.shift {
                let content = backend.selectable_content();
                InputAction::WriteToClipboard(content)
            } else {
                // egui-winit 将物理 Ctrl+C 转换为 Copy；终端仍需写入中断字符。
                InputAction::BackendCall(BackendCommand::Write([0x3].to_vec()))
            }
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            {
                let content = backend.selectable_content();
                InputAction::WriteToClipboard(content)
            }
        }
        egui::Event::Key {
            key,
            pressed,
            modifiers,
            ..
        } => process_keyboard_key(backend, bindings_layout, key, modifiers, pressed),
        _ => InputAction::Ignore,
    }
}

fn process_text_event(
    text: &str,
    modifiers: Modifiers,
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
) -> InputAction {
    if let Some(key) = Key::from_name(text) {
        if bindings_layout.get_action(
            InputKind::KeyCode(key),
            modifiers,
            backend.last_content().terminal_mode,
        ) == BindingAction::Ignore
        {
            InputAction::BackendCall(BackendCommand::Write(text.as_bytes().to_vec()))
        } else {
            InputAction::Ignore
        }
    } else {
        InputAction::BackendCall(BackendCommand::Write(text.as_bytes().to_vec()))
    }
}

fn process_keyboard_key(
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
    key: Key,
    modifiers: Modifiers,
    pressed: bool,
) -> InputAction {
    if !pressed {
        return InputAction::Ignore;
    }
    if key == Key::Enter && backend.modified_return() && modifiers.matches_exact(Modifiers::SHIFT) {
        return InputAction::BackendCall(BackendCommand::Write(b"\x1b[27;2;13~".to_vec()));
    }

    let terminal_mode = backend.last_content().terminal_mode;
    let binding_action =
        bindings_layout.get_action(InputKind::KeyCode(key), modifiers, terminal_mode);

    match binding_action {
        BindingAction::Char(c) => {
            let mut buf = [0, 0, 0, 0];
            let str = c.encode_utf8(&mut buf);
            InputAction::BackendCall(BackendCommand::Write(str.as_bytes().to_vec()))
        }
        BindingAction::Esc(seq) => {
            InputAction::BackendCall(BackendCommand::Write(seq.as_bytes().to_vec()))
        }
        _ => InputAction::Ignore,
    }
}

fn wheel_rows(
    state: &mut TerminalViewState,
    font_size: f32,
    unit: MouseWheelUnit,
    delta: Vec2,
) -> i32 {
    match unit {
        MouseWheelUnit::Line => {
            let lines = delta.y.signum() * delta.y.abs().ceil();
            lines as i32
        }
        MouseWheelUnit::Point => {
            state.scroll_pixels -= delta.y;
            let lines = (state.scroll_pixels / font_size).trunc();
            state.scroll_pixels %= font_size;
            -lines as i32
        }
        MouseWheelUnit::Page => 0,
    }
}

fn process_button_click(
    state: &mut TerminalViewState,
    layout: &Response,
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
    button: PointerButton,
    position: Pos2,
    modifiers: &Modifiers,
    pressed: bool,
) -> InputAction {
    let mode = backend.last_content().terminal_mode;
    if mode.intersects(TermMode::MOUSE_MODE)
        && !state.is_dragged
        && (!modifiers.shift || state.reported_button == Some(button))
    {
        // 右键仍由 Vast 窗格菜单使用，Shift 配合左键保留本地选区。
        let report = match button {
            PointerButton::Primary => MouseButton::LeftButton,
            PointerButton::Middle => MouseButton::MiddleButton,
            _ => return InputAction::Ignore,
        };
        state.reported_button = pressed.then_some(button);
        state.current_mouse_position_on_grid = grid_point(layout, backend, position);
        return InputAction::BackendCall(BackendCommand::MouseReport(
            report,
            *modifiers,
            state.current_mouse_position_on_grid,
            pressed,
        ));
    }
    match button {
        PointerButton::Primary => process_left_button(
            state,
            layout,
            backend,
            bindings_layout,
            position,
            modifiers,
            pressed,
        ),
        _ => InputAction::Ignore,
    }
}

fn process_left_button(
    state: &mut TerminalViewState,
    layout: &Response,
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
    position: Pos2,
    modifiers: &Modifiers,
    pressed: bool,
) -> InputAction {
    if pressed {
        process_left_button_pressed(state, layout, position)
    } else {
        process_left_button_released(state, layout, backend, bindings_layout, position, modifiers)
    }
}

fn process_left_button_pressed(
    state: &mut TerminalViewState,
    layout: &Response,
    position: Pos2,
) -> InputAction {
    state.is_dragged = true;
    InputAction::BackendCall(build_start_select_command(layout, position))
}

fn process_left_button_released(
    state: &mut TerminalViewState,
    layout: &Response,
    backend: &TerminalBackend,
    bindings_layout: &BindingsLayout,
    position: Pos2,
    modifiers: &Modifiers,
) -> InputAction {
    state.is_dragged = false;
    if layout.double_clicked() || layout.triple_clicked() {
        InputAction::BackendCall(build_start_select_command(layout, position))
    } else {
        let terminal_content = backend.last_content();
        let binding_action = bindings_layout.get_action(
            InputKind::Mouse(PointerButton::Primary),
            *modifiers,
            terminal_content.terminal_mode,
        );

        if binding_action == BindingAction::LinkOpen {
            InputAction::BackendCall(BackendCommand::ProcessLink(
                LinkAction::Open,
                state.current_mouse_position_on_grid,
            ))
        } else {
            InputAction::Ignore
        }
    }
}

fn build_start_select_command(layout: &Response, cursor_position: Pos2) -> BackendCommand {
    let selection_type = if layout.double_clicked() {
        SelectionType::Semantic
    } else if layout.triple_clicked() {
        SelectionType::Lines
    } else {
        SelectionType::Simple
    };

    BackendCommand::SelectStart(
        selection_type,
        cursor_position.x - layout.rect.min.x,
        cursor_position.y - layout.rect.min.y,
    )
}

fn process_mouse_move(
    state: &mut TerminalViewState,
    layout: &Response,
    backend: &TerminalBackend,
    position: Pos2,
    modifiers: &Modifiers,
) -> Vec<InputAction> {
    let terminal_content = backend.last_content();
    let cursor_x = position.x - layout.rect.min.x;
    let cursor_y = position.y - layout.rect.min.y;
    let previous = state.current_mouse_position_on_grid;
    state.current_mouse_position_on_grid = grid_point(layout, backend, position);

    let mut actions = vec![];
    // Handle command or selection update based on terminal mode and modifiers
    if state.is_dragged {
        actions.push(InputAction::BackendCall(BackendCommand::SelectUpdate(
            cursor_x, cursor_y,
        )));
    } else if previous != state.current_mouse_position_on_grid
        && (terminal_content
            .terminal_mode
            .contains(TermMode::MOUSE_MOTION)
            || (state.reported_button.is_some()
                && terminal_content
                    .terminal_mode
                    .contains(TermMode::MOUSE_DRAG)))
        && (!modifiers.shift || state.reported_button.is_some())
    {
        let button = match state.reported_button {
            Some(PointerButton::Primary) => MouseButton::LeftMove,
            Some(PointerButton::Middle) => MouseButton::MiddleMove,
            _ => MouseButton::NoneMove,
        };
        actions.push(InputAction::BackendCall(BackendCommand::MouseReport(
            button,
            *modifiers,
            state.current_mouse_position_on_grid,
            true,
        )));
    }

    // Handle link hover if applicable
    if modifiers.command_only() {
        actions.push(InputAction::BackendCall(BackendCommand::ProcessLink(
            LinkAction::Hover,
            state.current_mouse_position_on_grid,
        )));
    }

    actions
}

fn grid_point(layout: &Response, backend: &TerminalBackend, position: Pos2) -> TerminalGridPoint {
    let content = backend.last_content();
    // 鼠标协议使用可见屏幕坐标；本地链接、选区则使用带历史偏移的坐标。
    let offset = if content.terminal_mode.intersects(TermMode::MOUSE_MODE) {
        0
    } else {
        content.display_offset
    };
    TerminalBackend::selection_point(
        position.x - layout.rect.min.x,
        position.y - layout.rect.min.y,
        &content.terminal_size,
        offset,
    )
}
