use super::{INVALID_IMAGE, ImageSource, PIXEL_LIMIT, check_cancelled, check_pixels, decode_error};
use eframe::egui::ColorImage;
use resvg::{
    tiny_skia,
    usvg::{self, roxmltree},
};
use std::sync::atomic::AtomicBool;

const UNBOUNDED_SVG: &str = "SVG 含有无法限定像素开销的资源或效果。";
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const MAX_XML_NODES: u32 = 100_000;

fn patterns(path: &usvg::Path) -> impl Iterator<Item = &usvg::Pattern> {
    [
        path.fill().map(|fill| fill.paint()),
        path.stroke().map(|stroke| stroke.paint()),
    ]
    .into_iter()
    .flatten()
    .filter_map(|paint| match paint {
        usvg::Paint::Pattern(pattern) => Some(pattern.as_ref()),
        _ => None,
    })
}

/// 路径、渐变和普通变换组可以直接画入已有的图案、遮罩或裁剪面。
fn has_only_shapes(group: &usvg::Group) -> bool {
    !group.should_isolate()
        && group.children().iter().all(|node| match node {
            usvg::Node::Group(child) => has_only_shapes(child),
            usvg::Node::Path(path) => patterns(path).next().is_none(),
            _ => false,
        })
}

/// 透明度与裁剪组可能另建离屏画布。沿当前递归路径扣除这些画布，兄弟组可复用预算。
fn check_layers(
    group: &usvg::Group,
    mut remaining: u64,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    check_cancelled(cancelled)?;
    if group.should_isolate() {
        let bounds = group.abs_layer_bounding_box();
        // 栅格器将包围框向外扩展两像素，并用有符号整数定位边缘。
        if [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
            .iter()
            .any(|edge| edge.abs() > (i32::MAX / 4) as f32)
        {
            return Err(PIXEL_LIMIT.into());
        }
        let surfaces = if group.clip_path().is_some() || group.mask().is_some() {
            3
        } else {
            1
        };
        let used = check_pixels(
            bounds.width().ceil() as u32 + 4,
            bounds.height().ceil() as u32 + 4,
            surfaces,
            remaining,
        )?;
        remaining -= used;
    }
    for child in group.children() {
        match child {
            usvg::Node::Group(child) => check_layers(child, remaining, cancelled)?,
            usvg::Node::Path(path) => {
                for tile in patterns(path) {
                    // resvg 按当前路径和图案组合后的缩放比例栅格化，图案坐标系的标称宽高不足以计费。
                    let (sx, sy) = path
                        .abs_transform()
                        .pre_concat(tile.transform())
                        .get_scale();
                    let width = (tile.rect().width() * sx).round() as u32;
                    let height = (tile.rect().height() * sy).round() as u32;
                    if width != 0 && height != 0 {
                        check_pixels(width, height, 1, remaining)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// 仅解析当前响应中的独立矢量图。外部图片、嵌套位图和滤镜不能借用主图的额度。
pub(super) fn decode(
    bytes: &[u8],
    cancelled: &AtomicBool,
    limit: u64,
    source: ImageSource,
) -> Result<ColorImage, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| INVALID_IMAGE)?;
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: MAX_XML_NODES,
            ..Default::default()
        },
    )
    .map_err(decode_error)?;
    if !doc.root_element().has_tag_name((SVG_NAMESPACE, "svg")) {
        return Err(INVALID_IMAGE.into());
    }
    for node in doc.descendants().filter(|node| node.is_element()) {
        check_cancelled(cancelled)?;
        if matches!(node.tag_name().name(), "image" | "feImage") {
            return Err(UNBOUNDED_SVG.into());
        }
        // 项目使用基础矢量栅格器，渲染器会跳过文字；文件预览应告知用户内容会缺失。
        if matches!(source, ImageSource::File) && node.has_tag_name((SVG_NAMESPACE, "text")) {
            return Err("此 SVG 包含预览暂不支持的文字元素，可从右键菜单查看源码。".into());
        }
    }
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_xmltree(&doc, &options).map_err(decode_error)?;
    let size = tree.size().to_int_size();
    let pixels = check_pixels(size.width(), size.height(), 1, limit)?;
    // 滤镜可为多个输入、命名结果和原语分别开缓冲。栅格器没有可注入的内存预算。
    if !tree.filters().is_empty()
        || tree
            .patterns()
            .iter()
            .any(|tile| !has_only_shapes(tile.root()))
        || tree
            .masks()
            .iter()
            .any(|mask| mask.mask().is_some() || !has_only_shapes(mask.root()))
        || tree
            .clip_paths()
            .iter()
            .any(|clip| clip.clip_path().is_some() || !has_only_shapes(clip.root()))
    {
        return Err(UNBOUNDED_SVG.into());
    }
    check_layers(tree.root(), limit - pixels, cancelled)?;
    let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height()).ok_or(PIXEL_LIMIT)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    check_cancelled(cancelled)?;
    Ok(ColorImage::from_rgba_premultiplied(
        [size.width() as usize, size.height() as usize],
        pixmap.data(),
    ))
}
