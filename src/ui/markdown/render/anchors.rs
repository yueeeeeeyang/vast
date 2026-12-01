use super::prepare::PreparedDocument;
use percent_encoding::percent_decode_str;
use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::Path,
};
use vast::{MarkdownPageSearch, Session};

/// 跨页时使用文档顺序确定重名标题的编号。只有可能影响这一次跳转的名称才需要计数。
pub(in crate::ui::markdown) fn find_anchor(
    session: &Session,
    fragment: &str,
) -> io::Result<MarkdownPageSearch<String>> {
    let mut query = AnchorQuery::new(fragment);
    MarkdownPageSearch::start(session, move |text, path| query.search_page(text, path))
}

struct AnchorQuery {
    target: String,
    // 所有相关基本名都是目标名的前缀，只存长度，避免深层编号反复复制目标字符串。
    families: HashMap<usize, Suffixes>,
}

/// 大量同名标题只需要一个连续计数；显式带编号的标题可能提前占用某个后缀。
struct Suffixes {
    used_base: bool,
    next: u64,
    limit: u64,
    reserved: BTreeSet<u64>,
}

impl Suffixes {
    fn reserve(&mut self, number: u64) {
        if number >= self.next && number <= self.limit {
            self.reserved.insert(number);
            while self.reserved.remove(&self.next) {
                self.next = self.next.saturating_add(1);
            }
        }
    }
}

fn numbered(name: &str) -> Option<(&str, u64)> {
    let (base, suffix) = name.rsplit_once('-')?;
    if suffix.starts_with('0') || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((base, suffix.parse().ok()?))
}

impl AnchorQuery {
    fn new(fragment: &str) -> Self {
        let target = percent_decode_str(fragment)
            .decode_utf8_lossy()
            .into_owned();
        let mut families = HashMap::new();
        let mut part = target.as_str();
        while let Some((parent, limit)) = numbered(part) {
            families.insert(
                parent.len(),
                Suffixes {
                    used_base: false,
                    next: 1,
                    limit,
                    reserved: BTreeSet::new(),
                },
            );
            part = parent;
        }
        Self { target, families }
    }

    /// 返回当前标题是否占用目标名称。只计数到目标后缀为止，因此通常无需保存其他页的标题。
    fn matches(&mut self, base: &str) -> bool {
        let base = percent_decode_str(base).decode_utf8_lossy();
        let candidate = match self
            .families
            .get(&base.len())
            .filter(|_| self.target.starts_with(base.as_ref()))
        {
            Some(sequence) if sequence.used_base => {
                if sequence.next > sequence.limit {
                    return false;
                }
                format!("{base}-{}", sequence.next).into()
            }
            _ => base,
        };
        if candidate == self.target {
            return true;
        }
        if self.target.starts_with(candidate.as_ref())
            && let Some(sequence) = self.families.get_mut(&candidate.len())
        {
            sequence.used_base = true;
        }
        if let Some((root, number)) = numbered(&candidate)
            && self.target.starts_with(root)
            && let Some(sequence) = self.families.get_mut(&root.len())
        {
            sequence.reserve(number);
        }
        false
    }

    fn search_page(&mut self, text: String, path: Option<&Path>) -> io::Result<Option<String>> {
        if !text.contains(['#', '=', '-', '[', '<']) {
            return Ok(None);
        }
        let mut target = None;
        PreparedDocument::with_anchors(text, path, |base, local| {
            if target.is_none() && self.matches(base) {
                target = Some(local.to_owned());
            }
        })?;
        // 跳转到带极大编号的标题时，限制由稀疏、乱序编号产生的额外索引。
        const MAX_RESERVED_SUFFIXES: usize = 16 * 1024;
        if target.is_none()
            && self
                .families
                .values()
                .map(|f| f.reserved.len())
                .sum::<usize>()
                > MAX_RESERVED_SUFFIXES
        {
            return Err(io::Error::other(
                "文档内相似标题的编号过多，无法在预览内定位此锚点。",
            ));
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_unicode_and_reserves_heading_suffixes_across_pages() {
        let mut query = AnchorQuery::new("%E4%B8%AD-2");
        assert_eq!(
            query
                .search_page("# 中-1\n\n中\n===\n".into(), None)
                .unwrap(),
            None
        );
        assert_eq!(
            query
                .search_page("# 忽略\n\n# 中\n".into(), None)
                .unwrap()
                .as_deref(),
            Some("中")
        );
    }
}
