//! 名称校验和文件系统修改在后台完成，只有成功后才向目录树发布变更。
#[cfg(test)]
mod tests;

use super::{Entry, FolderTree, ListingState, TreeAction, is_tree_child, trash};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub(in crate::ui) enum TreeChange {
    FileCreated(PathBuf),
    FolderCreated(PathBuf),
    Trashed(PathBuf),
}

/// 只接受单个普通名称。直接比较原始拼写，避免路径解析悄悄消去斜杠或点。
fn child_path(parent: &Path, name: &str) -> io::Result<PathBuf> {
    if name.trim().is_empty()
        || name.chars().any(char::is_control)
        || Path::new(name).file_name() != Some(OsStr::new(name))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请输入单个文件或文件夹名称",
        ));
    }
    #[cfg(windows)]
    {
        // Windows 会把冒号解析为数据流，把设备名和结尾的点、空格解析为其他对象。
        let stem = name
            .split('.')
            .next()
            .unwrap_or(name)
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if device
            || name.ends_with([' ', '.'])
            || name.contains([':', '*', '?', '"', '<', '>', '|'])
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "此名称不能用于 Windows 文件或文件夹",
            ));
        }
    }
    Ok(parent.join(name))
}

impl TreeAction {
    pub(in crate::ui) fn apply(self, root: &Path) -> io::Result<TreeChange> {
        self.apply_with(root, trash::move_to_trash)
    }

    fn apply_with(
        self,
        root: &Path,
        recycle: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<TreeChange> {
        let path = match &self {
            Self::NewFile { parent, name } | Self::NewFolder { parent, name } => {
                child_path(parent, name)?
            }
            Self::Trash(path) => path.clone(),
        };
        if !is_tree_child(root, &path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "只能操作打开目录中的子项",
            ));
        }
        let action =
            |error: io::Error| io::Error::new(error.kind(), format!("{}：{error}", path.display()));
        match self {
            Self::NewFile { .. } => {
                fs::File::create_new(&path).map_err(action)?;
                Ok(TreeChange::FileCreated(path))
            }
            Self::NewFolder { .. } => {
                fs::create_dir(&path).map_err(action)?;
                Ok(TreeChange::FolderCreated(path))
            }
            Self::Trash(_) => {
                // 经目录链接浏览时也不能移走当前树根或其祖先。回收链接自身则无需解析其目标。
                if fs::symlink_metadata(&path).map_err(action)?.is_dir()
                    && fs::canonicalize(root)
                        .map_err(action)?
                        .starts_with(fs::canonicalize(&path).map_err(action)?)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "不能移走当前打开的目录或其上级目录",
                    ));
                }
                recycle(&path).map_err(action)?;
                Ok(TreeChange::Trashed(path))
            }
        }
    }
}

impl FolderTree {
    /// 撤回旧的定位和分页，防止后台枚举把刚回收的条目重新加回；已展开的兄弟目录继续保留。
    pub(in crate::ui) fn apply_change(&mut self, change: &TreeChange) {
        let (path, created) = match change {
            TreeChange::FileCreated(path) => (path, Some(Entry::File(path.clone()))),
            TreeChange::FolderCreated(path) => (path, Some(Entry::Directory(path.clone()))),
            TreeChange::Trashed(path) => (path, None),
        };
        let parent = path.parent().expect("树内子项必须有父目录");
        self.reveal = None;
        self.forget_branch(path);
        self.scroll_to_created = created.as_ref().map(|_| path.clone());
        let directory = self.directories.entry(parent.to_owned()).or_default();
        directory.entries.retain(|entry| entry.path() != path);
        if let Some(entry) = created {
            directory.entries.insert(entry);
        }
        if directory.canonical.is_none() || !matches!(directory.state, ListingState::Complete) {
            directory.state = ListingState::Complete;
            self.load(parent.to_owned());
        } else {
            self.rebuild_rows();
        }
    }
}
