//! 编辑窗格的分割树只记录几何关系，调整布局不会替换仍然打开的文档。
use eframe::egui::{Pos2, Rect};

const DIVIDER_WIDTH: f32 = 1.0;
const MIN_PANE_EXTENT: f32 = 48.0;
const EQUAL_FRACTION: f32 = 0.5;

/// 窗格移动或相邻窗格关闭时仍使用原标识，以保留焦点和控件状态。
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) struct PaneId(u64);

impl PaneId {
    pub(super) const ROOT: Self = Self(0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Right,
    Left,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Horizontal => 0,
            Self::Vertical => 1,
        }
    }
}

/// 记录分隔线所属的区域，让嵌套拖动始终使用父分区的坐标。
#[derive(Clone, Copy)]
pub(super) struct Divider {
    pub(super) id: PaneId,
    pub(super) axis: Axis,
    pub(super) line: Rect,
    pub(super) parent: Rect,
}

/// 极窄分区的分隔线随之缩小，确保其两侧仍有可用空间。
pub(super) fn divider_width(extent: f32) -> f32 {
    DIVIDER_WIDTH.min(extent * 0.5)
}

/// 给两侧留出可操作的正文。深层分区较小时，按可用空间缩小保留量，仍能继续调节。
fn center_offset(extent: f32, requested: f32) -> f32 {
    let line = divider_width(extent);
    let minimum = line * 0.5 + MIN_PANE_EXTENT.min((extent - line) * 0.25);
    requested.clamp(minimum, extent - minimum)
}

enum Node {
    Pane(PaneId),
    Split {
        id: PaneId,
        axis: Axis,
        fraction: f32,
        children: Box<[Node; 2]>,
    },
}

pub(super) struct SplitLayout {
    root: Node,
    last_id: PaneId,
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self {
            root: Node::Pane(PaneId::ROOT),
            last_id: PaneId::ROOT,
        }
    }
}

impl SplitLayout {
    /// 只有存在相邻窗格时，菜单才允许关闭当前分割。
    pub(super) fn is_split(&self) -> bool {
        matches!(self.root, Node::Split { .. })
    }

    /// 在目标的指定方向创建窗格，返回其标识。已关闭的目标不改变布局。
    pub(super) fn split(&mut self, target: PaneId, direction: Direction) -> Option<PaneId> {
        let pane = self
            .root
            .find_mut(|node| matches!(node, Node::Pane(id) if *id == target))?;
        let new_id = PaneId(self.last_id.0.checked_add(1)?);
        let axis = match direction {
            Direction::Right | Direction::Left => Axis::Horizontal,
            Direction::Down | Direction::Up => Axis::Vertical,
        };
        let children = match direction {
            Direction::Left | Direction::Up => [Node::Pane(new_id), Node::Pane(target)],
            Direction::Right | Direction::Down => [Node::Pane(target), Node::Pane(new_id)],
        };
        *pane = Node::Split {
            id: new_id,
            axis,
            fraction: EQUAL_FRACTION,
            children: Box::new(children),
        };
        self.last_id = new_id;
        Some(new_id)
    }

    /// 关闭目标并让其兄弟填满原分区，返回接受焦点的窗格。最后一个窗格始终保留。
    pub(super) fn close(&mut self, target: PaneId) -> Option<PaneId> {
        self.root.close(target)
    }

    /// 将分隔线中心移到父分区内的目标位置；返回是否改变比例，供本帧重算布局。
    pub(super) fn resize(&mut self, divider: &Divider, position: Pos2) -> bool {
        let axis = divider.axis.index();
        let extent = divider.parent.size()[axis];
        if extent <= 0.0 || !position[axis].is_finite() {
            return false;
        }
        let start = divider.parent.min[axis];
        let offset = center_offset(extent, position[axis] - start);
        if start + offset == divider.line.center()[axis] {
            return false;
        }
        self.set_fraction(divider.id, offset / extent)
    }

    /// 将指定分隔线恢复为初次拆分的比例，返回是否改变布局；子分区保留各自的比例。
    pub(super) fn equalize(&mut self, divider: PaneId) -> bool {
        self.set_fraction(divider, EQUAL_FRACTION)
    }

    fn set_fraction(&mut self, divider: PaneId, target: f32) -> bool {
        let Some(Node::Split { fraction, .. }) = self
            .root
            .find_mut(|node| matches!(node, Node::Split { id, .. } if *id == divider))
        else {
            return false;
        };
        if *fraction == target {
            return false;
        }
        *fraction = target;
        true
    }

    /// 依据当前可用区域重算所有窗格与分隔线，不受屏幕缩放或窗口大小变化影响。
    pub(super) fn rects(&self, area: Rect) -> PaneRects {
        let mut rects = PaneRects::default();
        self.root.collect_rects(area, &mut rects);
        rects
    }
}

impl Node {
    fn find_mut(&mut self, matches: impl Fn(&Node) -> bool + Copy) -> Option<&mut Self> {
        if matches(self) {
            return Some(self);
        }
        match self {
            Self::Pane(_) => None,
            Self::Split { children, .. } => {
                children.iter_mut().find_map(|node| node.find_mut(matches))
            }
        }
    }

    fn close(&mut self, target: PaneId) -> Option<PaneId> {
        let Self::Split { children, .. } = self else {
            return None;
        };
        if let Some(index) = children
            .iter()
            .position(|child| matches!(child, Self::Pane(id) if *id == target))
        {
            let sibling = std::mem::replace(&mut children[1 - index], Self::Pane(target));
            // 兄弟本身也可能是分割区；保留整棵子树，并把焦点移交给其中一端。
            let focus = sibling.edge_pane(index);
            *self = sibling;
            Some(focus)
        } else {
            children.iter_mut().find_map(|node| node.close(target))
        }
    }

    fn edge_pane(&self, index: usize) -> PaneId {
        match self {
            Self::Pane(id) => *id,
            Self::Split { children, .. } => children[index].edge_pane(index),
        }
    }

    fn collect_rects(&self, area: Rect, rects: &mut PaneRects) {
        match self {
            Self::Pane(id) => rects.panes.push((*id, area)),
            Self::Split {
                id,
                axis,
                fraction,
                children,
            } => {
                let dimension = axis.index();
                let extent = area.size()[dimension];
                let center = area.min[dimension] + center_offset(extent, extent * fraction);
                let half = divider_width(extent) * 0.5;
                let mut first = area;
                let mut second = area;
                let mut line = area;
                first.max[dimension] = center - half;
                second.min[dimension] = center + half;
                line.min[dimension] = first.max[dimension];
                line.max[dimension] = second.min[dimension];
                rects.dividers.push(Divider {
                    id: *id,
                    axis: *axis,
                    line,
                    parent: area,
                });
                children[0].collect_rects(first, rects);
                children[1].collect_rects(second, rects);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct PaneRects {
    pub(super) panes: Vec<(PaneId, Rect)>,
    pub(super) dividers: Vec<Divider>,
}

impl PaneRects {
    /// 选择指定方向上边缘最近、且侧边有交集的窗格；相邻多个分区时优先靠近当前中心。
    pub(super) fn neighbor(&self, from: PaneId, direction: Direction) -> Option<PaneId> {
        let (_, source) = self.panes.iter().find(|(id, _)| *id == from)?;
        let (axis, positive) = match direction {
            Direction::Right => (0, true),
            Direction::Left => (0, false),
            Direction::Down => (1, true),
            Direction::Up => (1, false),
        };
        let across = 1 - axis;
        self.panes
            .iter()
            .filter_map(|(id, rect)| {
                let gap = if positive {
                    rect.min[axis] - source.max[axis]
                } else {
                    source.min[axis] - rect.max[axis]
                };
                let overlap = rect.max[across].min(source.max[across])
                    - rect.min[across].max(source.min[across]);
                let offset = (rect.center()[across] - source.center()[across]).abs();
                (gap >= 0.0 && overlap > 0.0 && *id != from).then_some((*id, gap, offset))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))
            .map(|(id, _, _)| id)
    }

    /// 点击按左闭右开、上闭下开归属，分隔线上的按压不会误激活两侧的文档。
    pub(super) fn pane_at(&self, pos: Pos2) -> Option<PaneId> {
        self.panes.iter().find_map(|(id, rect)| {
            (rect.contains(pos) && pos.x < rect.right() && pos.y < rect.bottom()).then_some(*id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    fn bounds() -> Rect {
        Rect::from_min_size(pos2(10.0, 20.0), vec2(101.0, 201.0))
    }

    #[test]
    fn new_pane_occupies_requested_side_and_divider_does_not_take_focus() {
        for (direction, point, divider_start, divider_end) in [
            (
                Direction::Right,
                pos2(85.0, 100.0),
                pos2(60.0, 100.0),
                pos2(61.0, 100.0),
            ),
            (
                Direction::Left,
                pos2(35.0, 100.0),
                pos2(60.0, 100.0),
                pos2(61.0, 100.0),
            ),
            (
                Direction::Down,
                pos2(45.0, 170.0),
                pos2(45.0, 120.0),
                pos2(45.0, 121.0),
            ),
            (
                Direction::Up,
                pos2(45.0, 70.0),
                pos2(45.0, 120.0),
                pos2(45.0, 121.0),
            ),
        ] {
            let mut layout = SplitLayout::default();
            let added = layout.split(PaneId::ROOT, direction).unwrap();
            let rects = layout.rects(bounds());
            assert_eq!(rects.panes.len(), 2);
            assert_eq!(rects.panes[0].1.size(), rects.panes[1].1.size());
            assert_eq!(rects.pane_at(point), Some(added));
            assert_eq!(rects.pane_at(rects.dividers[0].line.center()), None);
            assert_eq!(rects.pane_at(divider_start), None);
            assert_eq!(rects.pane_at(divider_end), Some(rects.panes[1].0));
        }
    }

    #[test]
    fn closing_pane_promotes_entire_sibling_and_keeps_ids_stable() {
        let mut layout = SplitLayout::default();
        let right = layout.split(PaneId::ROOT, Direction::Right).unwrap();
        let bottom = layout.split(right, Direction::Down).unwrap();
        let left = layout.split(bottom, Direction::Left).unwrap();
        assert_eq!(layout.close(PaneId::ROOT), Some(right));
        let panes = layout.rects(bounds());
        assert_eq!(panes.pane_at(pos2(100.0, 40.0)), Some(right));
        assert_eq!(panes.pane_at(pos2(20.0, 40.0)), Some(right));
        assert_eq!(panes.pane_at(pos2(20.0, 190.0)), Some(left));
        assert_eq!(panes.pane_at(pos2(100.0, 190.0)), Some(bottom));
        assert_eq!(layout.close(right), Some(left));
        assert_eq!(layout.close(left), Some(bottom));
        assert!(!layout.is_split());
        assert_eq!(layout.close(bottom), None);
        assert_eq!(layout.close(right), None);
        assert_eq!(layout.split(right, Direction::Up), None);
        assert_eq!(layout.rects(bounds()).panes, [(bottom, bounds())]);
        let replacement = layout.split(bottom, Direction::Up).unwrap();
        assert!(replacement > left);
    }

    #[test]
    fn nested_dividers_resize_independently_and_keep_their_proportions() {
        let mut layout = SplitLayout::default();
        let right = layout.split(PaneId::ROOT, Direction::Right).unwrap();
        let bottom = layout.split(right, Direction::Down).unwrap();
        let area = Rect::from_min_size(pos2(50.0, 20.0), vec2(600.0, 400.0));
        let dividers = layout.rects(area).dividers;
        assert_eq!(dividers[0].id, right);
        assert_eq!(dividers[1].id, bottom);
        layout.resize(&dividers[0], pos2(200.0, 0.0));
        let resized = layout.rects(area);
        assert_eq!(resized.dividers[0].line.center().x, 200.0);
        assert_eq!(resized.dividers[1].parent.left(), 200.5);
        layout.resize(&resized.dividers[1], pos2(0.0, 120.0));
        let resized = layout.rects(area);
        assert_eq!(
            resized.dividers[0].line,
            dividers[0].line.translate(vec2(-150.0, 0.0))
        );
        assert_eq!(resized.dividers[1].line.center().y, 120.0);
        assert_eq!(resized.pane_at(pos2(255.0, 125.0)), Some(bottom));
        assert_eq!(resized.pane_at(pos2(255.0, 115.0)), Some(right));

        let larger = Rect::from_min_size(area.min, area.size() * 2.0);
        let dividers = layout.rects(larger).dividers;
        assert_eq!(dividers[0].line.center().x, 350.0);
        assert_eq!(dividers[1].line.center().y, 220.0);
        assert_eq!(layout.close(PaneId::ROOT), Some(right));
        let promoted = layout.rects(larger).dividers;
        assert_eq!(promoted[0].id, bottom);
        assert_eq!(promoted[0].line.center().y, 220.0);
        layout.resize(&dividers[0], pos2(60.0, 150.0));
        assert_eq!(layout.rects(larger).dividers[0].line, promoted[0].line);
    }

    #[test]
    fn dragging_past_edges_preserves_minimum_pane_size_and_tiny_views_share_space() {
        let mut layout = SplitLayout::default();
        layout.split(PaneId::ROOT, Direction::Down).unwrap();
        let area = Rect::from_min_size(pos2(50.0, 20.0), vec2(200.0, 400.0));
        let divider = layout.rects(area).dividers[0];
        layout.resize(&divider, pos2(50.0, -500.0));
        assert_eq!(layout.rects(area).panes[0].1.height(), MIN_PANE_EXTENT);
        layout.resize(&divider, pos2(50.0, 1000.0));
        let normal = layout.rects(area);
        assert_eq!(normal.panes[1].1.height(), MIN_PANE_EXTENT);
        let tiny_area = area.with_max_y(area.top() + 40.0);
        let tiny = layout.rects(tiny_area);
        assert!(tiny.panes.iter().all(|(_, pane)| pane.height() > 0.0));
        assert_eq!(layout.rects(area).panes, normal.panes);
        assert!(layout.resize(&tiny.dividers[0], pos2(50.0, 25.0)));
        let adjusted = layout.rects(tiny_area);
        assert!(adjusted.panes[0].1.height() < tiny.panes[0].1.height());
        assert!(adjusted.panes.iter().all(|(_, pane)| pane.height() > 0.0));
    }

    #[test]
    fn equalizing_parent_preserves_nested_fraction_and_ignores_missing_dividers() {
        let mut layout = SplitLayout::default();
        let outer = layout.split(PaneId::ROOT, Direction::Right).unwrap();
        let nested = layout.split(outer, Direction::Right).unwrap();
        let area = Rect::from_min_size(pos2(50.0, 20.0), vec2(800.0, 200.0));
        let initial = layout.rects(area);
        assert!(!layout.equalize(outer));
        assert!(layout.resize(&initial.dividers[0], pos2(250.0, 20.0)));
        let divider = layout.rects(area).dividers[1];
        let quarter = divider.parent.left() + divider.parent.width() * 0.25;
        assert!(layout.resize(&divider, pos2(quarter, 20.0)));

        assert!(layout.equalize(outer));
        let restored = layout.rects(area);
        assert_eq!(restored.dividers[0].line, initial.dividers[0].line);
        let child = restored.dividers[1];
        assert_eq!(child.id, nested);
        assert_eq!(
            child.line.center().x,
            child.parent.left() + child.parent.width() * 0.25
        );
        assert!(!layout.equalize(outer));
        assert!(!layout.equalize(PaneId::ROOT));
        assert_eq!(layout.rects(area).panes, restored.panes);

        assert_eq!(layout.close(nested), Some(outer));
        assert!(!layout.equalize(nested));
    }

    #[test]
    fn repeated_splits_fit_inside_even_a_subpixel_region() {
        let mut layout = SplitLayout::default();
        let mut active = PaneId::ROOT;
        for _ in 0..100 {
            active = layout.split(active, Direction::Right).unwrap();
        }
        let area = Rect::from_min_size(pos2(7.0, 3.0), vec2(0.5, 2.0));
        let rects = layout.rects(area);
        assert_eq!(rects.panes.len(), 101);
        for rect in rects
            .dividers
            .iter()
            .map(|divider| &divider.line)
            .chain(rects.panes.iter().map(|(_, r)| r))
        {
            assert!(area.contains_rect(*rect));
            assert!(rect.width() >= 0.0 && rect.height() >= 0.0);
        }
    }
}
