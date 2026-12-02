use super::{visible_regex_match_iter, EventProxy, Scrollback, TerminalBackend};
use alacritty_terminal::{
    grid::Dimensions,
    index::{Boundary, Column, Direction, Line, Point, Side},
    term::{
        search::{Match, RegexSearch},
        Term, TermMode,
    },
};

pub(super) struct GridSearch {
    regex: RegexSearch,
    current: Option<Match>,
    alternate: bool,
    last_view: Option<(Scrollback, usize)>,
    scan_before: Option<Line>,
    output_changed: bool,
}

impl GridSearch {
    /// 坐标以当前屏幕为原点；切换到 Vim 等备用屏幕时不能沿用主屏幕坐标。
    fn check_screen(&mut self, term: &Term<EventProxy>) {
        let alternate = term.mode().contains(TermMode::ALT_SCREEN);
        if alternate != self.alternate {
            self.current = None;
            self.scan_before = None;
            self.output_changed = true;
            self.alternate = alternate;
            self.last_view = None;
        }
    }

    fn advance(&mut self, term: &mut Term<EventProxy>, backwards: bool) -> bool {
        self.check_screen(term);
        let direction = if backwards {
            Direction::Left
        } else {
            Direction::Right
        };
        let top = Line(-(term.grid().display_offset() as i32));
        let origin = match (&self.current, backwards) {
            (Some(hit), true) => {
                hit.start()
                    .grid_clamp(term, Boundary::Grid)
                    .sub(term, Boundary::None, 1)
            }
            (Some(hit), false) => {
                hit.end()
                    .grid_clamp(term, Boundary::Grid)
                    .add(term, Boundary::None, 1)
            }
            (None, true) => Point::new(top + term.bottommost_line(), term.last_column()),
            (None, false) => Point::new(top, Column(0)),
        };
        let side = if backwards { Side::Right } else { Side::Left };
        self.current = term.search_next(&mut self.regex, origin, direction, side, None);
        if let Some(hit) = &self.current {
            term.scroll_to_point(*hit.start());
        }
        self.current.is_some()
    }

    /// 未命中时仍监听 PTY 新输出。一次最多回查一批物理行及其跨界的折行文本，
    /// 输出连续到达时合并为下一轮检查，不为每次输出或每一处匹配保留任务。
    pub(super) fn refresh(&mut self, term: &mut Term<EventProxy>, dirty: bool) -> bool {
        self.check_screen(term);
        let resized = self.last_view.is_some_and(|(view, columns)| {
            columns != term.columns() || view.visible_rows != term.screen_lines()
        });
        let dirty = dirty || resized;
        if let Some(hit) = self.current.as_ref().filter(|_| dirty) {
            let (start, end) = (*hit.start(), *hit.end());
            // 进度输出可能原地覆盖文字，历史也会从顶部淘汰。只验证当前命中的区间。
            if start.grid_clamp(term, Boundary::Grid) != start
                || end.grid_clamp(term, Boundary::Grid) != end
                || term
                    .regex_search_right(&mut self.regex, start, end)
                    .as_ref()
                    != Some(hit)
            {
                self.current = None;
            }
        }
        if self.current.is_some() {
            self.scan_before = None;
            self.output_changed = false;
            return false;
        }
        self.output_changed |= dirty;
        if self.scan_before.is_none() && self.output_changed {
            self.scan_before = Some(term.bottommost_line());
            self.output_changed = false;
        }
        let Some(end) = self.scan_before else {
            return false;
        };
        let top = term.topmost_line();
        let end = end.clamp(top, term.bottommost_line());
        const BATCH_LINES: usize = 128;
        let batch_start = (end - (BATCH_LINES - 1)).max(top);
        let start = term.line_search_left(Point::new(batch_start, Column(0)));
        self.current =
            term.regex_search_left(&mut self.regex, Point::new(end, term.last_column()), start);
        if let Some(hit) = self.current.as_ref() {
            term.scroll_to_point(*hit.start());
            self.scan_before = None;
            return true;
        }
        self.scan_before = (start.line > top).then(|| start.line - 1);
        self.scan_before.is_some() || self.output_changed
    }

    /// 输出与滚动持续变化，仅收集可见命中。只在输入查询或用户跳转时搜索整段保留历史。
    pub(super) fn visible(
        &mut self,
        term: &Term<EventProxy>,
        dirty: bool,
        matches: &mut Vec<Match>,
    ) -> Option<Match> {
        let view = (Scrollback::read(term), term.columns());
        if !dirty && self.last_view == Some(view) {
            return self.current.clone();
        }
        self.last_view = Some(view);
        matches.clear();
        matches.extend(visible_regex_match_iter(term, &mut self.regex));
        // 已定位的命中可能跨过数百个折行，超出可见命中迭代器的扫描边界。
        if self.current.is_none() {
            self.current = matches.first().cloned();
        }
        self.current.clone()
    }
}

impl TerminalBackend {
    /// 接受已编码的正则；空查询清除高亮。编译失败时移除旧命中并将错误返回给查找栏。
    pub fn set_search(&mut self, pattern: &str) -> Result<bool, String> {
        self.search = None;
        if pattern.is_empty() {
            return Ok(false);
        }
        let regex = RegexSearch::new(pattern).map_err(|error| error.to_string())?;
        self.search = Some(GridSearch {
            regex,
            current: None,
            alternate: false,
            last_view: None,
            scan_before: None,
            output_changed: false,
        });
        Ok(self.search_next(false))
    }

    /// 向前或向后寻找下一处，越过缓冲区边界时循环。
    pub fn search_next(&mut self, backwards: bool) -> bool {
        self.search
            .as_mut()
            .is_some_and(|search| search.advance(&mut self.term.lock(), backwards))
    }

    pub fn has_search_match(&self) -> bool {
        self.search
            .as_ref()
            .is_some_and(|search| search.current.is_some())
    }

    pub fn clear_search(&mut self) {
        self.search = None;
    }
}
