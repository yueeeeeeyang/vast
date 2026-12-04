//! 目录按展开状态和用户请求分页读取，滚动时只排版可见的行。
mod actions;
mod icons;
mod mutation;
mod reveal;
mod row;
mod trash;
use actions::ActionDialog;
pub(in crate::ui) use actions::TreeAction;
use eframe::egui;
pub(in crate::ui) use mutation::TreeChange;
use reveal::RevealFile;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    iter::Peekable,
    path::{Component, Path, PathBuf},
    thread::{self, JoinHandle},
    time::Duration,
};

const PAGE_SIZE: usize = 256;
const ROW_HEIGHT: f32 = 20.0;
const LEVEL_INDENT: f32 = 12.0;

/// 定位和修改共用树内子项的边界，根目录本身不对应任何可操作的行。
fn is_tree_child(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    })
}

#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Entry {
    Directory(PathBuf),
    File(PathBuf),
    Unavailable(PathBuf, String),
}

impl Entry {
    fn path(&self) -> &Path {
        match self {
            Self::Directory(path) | Self::File(path) | Self::Unavailable(path, _) => path,
        }
    }

    /// 链接取目标类型；断链或无法读取的单项保留在树中，并向用户提供原因。
    fn from_dir_entry(item: fs::DirEntry) -> Self {
        let path = item.path();
        let kind = item.file_type().and_then(|kind| {
            if kind.is_symlink() {
                fs::metadata(&path).map(|metadata| metadata.file_type())
            } else {
                Ok(kind)
            }
        });
        match kind {
            Ok(kind) if kind.is_dir() => Self::Directory(path),
            Ok(kind) if kind.is_file() => Self::File(path),
            Ok(_) => Self::Unavailable(path, "仅支持打开普通文件或文件夹".into()),
            Err(error) => Self::Unavailable(path, format!("无法读取文件属性：{error}")),
        }
    }
}

type Cursor = Peekable<fs::ReadDir>;

struct Page {
    entries: Vec<Entry>,
    canonical: PathBuf,
    next: Option<Cursor>,
}

/// 禁止经符号链接再次展开同一祖先，手动展开和自动定位遵循同一规则。
fn canonical_directory(path: &Path, ancestors: &[PathBuf]) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    if ancestors.contains(&canonical) {
        return Err(io::Error::other("此目录指向已展开的上级目录"));
    }
    Ok(canonical)
}

/// 保留枚举器以便续读时不必重扫前面的项目；收起目录或切换根目录即释放枚举器。
fn read_page(path: &Path, ancestors: &[PathBuf], cursor: Option<Cursor>) -> io::Result<Page> {
    let canonical = canonical_directory(path, ancestors)?;
    let mut cursor = match cursor {
        Some(cursor) => cursor,
        None => fs::read_dir(path)?.peekable(),
    };
    let entries = cursor
        .by_ref()
        .take(PAGE_SIZE)
        .map(|entry| entry.map(Entry::from_dir_entry))
        .collect::<io::Result<_>>()?;
    let has_more = cursor.peek().is_some();
    Ok(Page {
        entries,
        canonical,
        next: has_more.then_some(cursor),
    })
}

#[derive(Default)]
enum ListingState {
    Loading(JoinHandle<io::Result<Page>>),
    More(Cursor),
    #[default]
    Complete,
    Failed(String),
}

#[derive(Default)]
struct Directory {
    entries: BTreeSet<Entry>,
    canonical: Option<PathBuf>,
    state: ListingState,
}

impl Directory {
    /// 续读与定位共用同一排序集合，后续分页遇到已定位的条目时会自动去重。
    fn merge_page(&mut self, page: Page) {
        self.canonical = Some(page.canonical);
        self.entries.extend(page.entries);
        self.state = page.next.map_or(ListingState::Complete, ListingState::More);
    }

    /// 按出栈的相反顺序放入子项，分页、失败和空目录提示与这些子项对齐。
    fn push_children(&self, pending: &mut Vec<(usize, Row)>, path: &Path, depth: usize) {
        let tail = match &self.state {
            ListingState::Loading(_) => Some(Row::Hint("正在读取…")),
            ListingState::More(_) => Some(Row::More(path.to_owned())),
            ListingState::Complete if self.entries.is_empty() => Some(Row::Hint("空文件夹")),
            ListingState::Failed(reason) => Some(Row::Retry(path.to_owned(), reason.clone())),
            ListingState::Complete => None,
        };
        if let Some(tail) = tail {
            pending.push((depth, tail));
        }
        pending.extend(
            self.entries
                .iter()
                .rev()
                .map(|entry| (depth, Row::Entry(entry.clone()))),
        );
    }
}

#[derive(Clone, Hash)]
enum Row {
    Entry(Entry),
    Hint(&'static str),
    More(PathBuf),
    Retry(PathBuf, String),
}

pub(super) struct FolderTree {
    root: PathBuf,
    directories: BTreeMap<PathBuf, Directory>,
    rows: Vec<(usize, Row)>,
    reveal: Option<RevealFile>,
    context_entry: Option<Entry>,
    action_dialog: Option<ActionDialog>,
    scroll_to_created: Option<PathBuf>,
}

impl FolderTree {
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// 根目录始终展开，子目录由用户点击后再向文件系统查询。
    pub(super) fn new(root: PathBuf) -> Self {
        let mut tree = Self {
            root: root.clone(),
            directories: BTreeMap::new(),
            rows: Vec::new(),
            reveal: None,
            context_entry: None,
            action_dialog: None,
            scroll_to_created: None,
        };
        tree.load(root);
        tree
    }

    fn load(&mut self, path: PathBuf) {
        let ancestors: Vec<_> = path
            .ancestors()
            .skip(1)
            .filter_map(|parent| self.directories.get(parent)?.canonical.clone())
            .collect();
        let directory = self.directories.entry(path.clone()).or_default();
        let cursor = match std::mem::replace(&mut directory.state, ListingState::Complete) {
            ListingState::More(cursor) => Some(cursor),
            _ => None,
        };
        directory.state = match thread::Builder::new()
            .name("vast-folder".into())
            .spawn(move || read_page(&path, &ancestors, cursor))
        {
            Ok(task) => ListingState::Loading(task),
            Err(error) => ListingState::Failed(format!("无法启动目录读取：{error}")),
        };
        self.rebuild_rows();
    }

    /// 每个任务只读取一页；已收起目录的任务自行结束，不能覆盖新展开目录的结果。
    fn poll(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        for directory in self.directories.values_mut() {
            let ListingState::Loading(task) = &directory.state else {
                continue;
            };
            if !task.is_finished() {
                ctx.request_repaint_after(Duration::from_millis(50));
                continue;
            }
            let ListingState::Loading(task) =
                std::mem::replace(&mut directory.state, ListingState::Complete)
            else {
                unreachable!("只有已结束的读取任务才会被领取");
            };
            changed = true;
            match task
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("目录读取线程意外退出")))
            {
                Ok(page) => directory.merge_page(page),
                Err(error) => {
                    directory.state = ListingState::Failed(format!("无法读取目录：{error}"))
                }
            }
        }
        if changed {
            self.rebuild_rows();
        }
    }

    /// 仅在目录层级或页内容变化时重建可见行，排版坐标由滚动区根据行号计算。
    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let mut pending = Vec::new();
        self.directories[&self.root].push_children(&mut pending, &self.root, 0);
        while let Some((depth, row)) = pending.pop() {
            if let Row::Entry(Entry::Directory(path)) = &row
                && let Some(directory) = self.directories.get(path)
            {
                directory.push_children(&mut pending, path, depth + 1);
            }
            self.rows.push((depth, row));
        }
    }

    fn collapse(&mut self, path: &Path) {
        self.forget_branch(path);
        self.rebuild_rows();
    }

    /// 丢弃子树的旧分页状态，重试根目录时会在重新排版前启动首页读取。
    fn forget_branch(&mut self, path: &Path) {
        self.directories.retain(|key, _| !key.starts_with(path));
    }

    /// 收起所有子目录时保留根目录的已读页、分页游标和正在进行的读取。
    fn collapse_all(&mut self) {
        self.reveal = None;
        self.directories.retain(|path, _| path == &self.root);
        self.rebuild_rows();
    }

    /// 返回用户点击的文件原始路径，定位失败时返回含目标路径的原因；菜单操作只改变树。
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: Option<&Path>,
    ) -> Result<Option<PathBuf>, String> {
        self.poll(ui.ctx());
        let bounds = ui.available_rect_before_wrap();
        let revealed = self.poll_reveal(ui.ctx(), selected);
        // 虚拟滚动、文件定位和每行的点击区域共用同一节距。
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut clicked = None;
        let mut context_entry = None;
        let open_menu =
            ui.rect_contains_pointer(bounds) && ui.input(|i| i.pointer.secondary_clicked());
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(("目录树", &self.root))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false]);
        // 新建完成后只定位一帧，后续滚轮仍由用户控制。
        let created_index = self.scroll_to_created.take().and_then(|created| {
            self.rows
                .iter()
                .position(|(_, row)| matches!(row, Row::Entry(entry) if entry.path() == created))
        });
        if let Some(index) = created_index.or_else(|| revealed.as_ref().ok().copied().flatten()) {
            let center = (index as f32 + 0.5) * ROW_HEIGHT;
            scroll = scroll.vertical_scroll_offset((center - bounds.height() * 0.5).max(0.0));
        }
        let mut area = scroll.show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, visible| {
            for row_index in visible {
                let (depth, row) = &self.rows[row_index];
                let response = self.paint_row(ui, *depth, row, selected);
                if response.clicked() {
                    clicked = Some(row.clone());
                }
                if open_menu
                    && response.contains_pointer()
                    && let Row::Entry(entry) = row
                {
                    context_entry = Some(entry.clone());
                }
            }
        });
        super::scrollbar::scroll_area_bars(ui, &mut area, None);
        revealed?;
        if open_menu {
            self.context_entry = context_entry;
        }
        self.context_menu(ui, open_menu, selected)?;
        let Some(clicked) = clicked else {
            return Ok(None);
        };
        self.reveal = None;
        match clicked {
            Row::Entry(Entry::File(path)) => return Ok(Some(path)),
            Row::Entry(Entry::Directory(path)) if self.directories.contains_key(&path) => {
                self.collapse(&path)
            }
            Row::Entry(Entry::Directory(path)) | Row::More(path) => self.load(path),
            Row::Retry(path, _) => {
                self.forget_branch(&path);
                self.load(path);
            }
            _ => {}
        }
        ui.ctx().request_repaint();
        Ok(None)
    }
}

#[cfg(test)]
mod tests;
