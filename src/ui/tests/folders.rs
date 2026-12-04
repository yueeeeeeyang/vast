use super::*;
use egui::PointerButton;

/// 状态栏也可能显示文件名，只点击侧栏内真正可见的文字。
fn tree_row(ctx: &egui::Context, window: &mut Workspace, name: &str) -> Option<Pos2> {
    let output = scroll_frame(ctx, window, egui::vec2(900.0, 600.0), vec![]);
    let panel = egui::containers::panel::PanelState::load(ctx, egui::Id::new("工作区目录树"))?.rect;
    output.shapes.into_iter().find_map(|item| {
        let egui::Shape::Text(text) = item.shape else {
            return None;
        };
        let position = text.visual_bounding_rect().center();
        (text.galley.text() == name
            && item.clip_rect.contains(position)
            && panel.contains(position))
        .then_some(position)
    })
}

fn click_tree_row(ctx: &egui::Context, window: &mut Workspace, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(position) = tree_row(ctx, window, name) {
            click(ctx, window, position, PointerButton::Primary);
            return;
        }
        assert!(Instant::now() < deadline, "目录树未显示 {name}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn folder_title_is_the_full_directory_path_across_file_and_folder_changes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap().join("项目");
    let nested = root.join("源码");
    std::fs::create_dir_all(&nested).unwrap();
    let file = nested.join("笔记.txt");
    std::fs::write(&file, "内容").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(root.clone()));
    editing::expect_title(&ctx, &mut window, vec![], root.to_str().unwrap());
    let assert_title_retained = |window: &mut Workspace| {
        let frame = scroll_frame(&ctx, window, egui::vec2(900.0, 600.0), vec![]);
        assert!(
            editing::title_command(&frame).is_none(),
            "窗格不应覆盖目录标题"
        );
    };
    window.open_current_path(&ctx, file.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert_title_retained(&mut window);
        let session = window.documents.source().unwrap();
        if session.path() == Some(file.as_path()) && session.length().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "等待文件打开超时");
        thread::yield_now();
    }
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, "改")
        .unwrap();
    assert_title_retained(&mut window);
    window.open_current_path(&ctx, nested.clone());
    editing::expect_title(&ctx, &mut window, vec![], nested.to_str().unwrap());
    window.open_current_path(&ctx, nested.join(".."));
    editing::expect_title(&ctx, &mut window, vec![], root.to_str().unwrap());
    window.open_current_path(&ctx, root.join("已移走的项目"));
    assert_title_retained(&mut window);
    window.open_current_path(&ctx, ".".into());
    editing::expect_title(
        &ctx,
        &mut window,
        vec![],
        std::path::absolute(".").unwrap().to_str().unwrap(),
    );
}

#[test]
fn tree_rows_align_compact_code_labels_at_both_pixel_densities() {
    let long_name = "workspace_较长的文件名应在目录树边缘收拢而不会挤到下一行.unknown";
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("目录");
    let nested = folder.join("源码");
    std::fs::create_dir_all(nested.join("模块")).unwrap();
    std::fs::write(nested.join("file_actions.rs"), "").unwrap();
    std::fs::write(nested.join(long_name), "").unwrap();
    std::fs::write(folder.join("main.js"), "").unwrap();
    std::fs::write(folder.join("说明.md"), "").unwrap();
    let file = folder.join("Cargo.toml");
    std::fs::write(&file, "body").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(file));
    ready(&ctx, &mut window);
    window.open_current_path(&ctx, folder);
    click_tree_row(&ctx, &mut window, "源码");
    markdown_modes::await_label(&ctx, &mut window, "file_actions.rs");
    for scale in [1.0, 2.0] {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let output = ctx.run(input, |ctx| window.show(ctx));
        let painted = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("未找到 {label} 的排版结果"))
        };
        assert!(
            !output.shapes.iter().any(|item| {
                matches!(&item.shape, egui::Shape::Text(text) if text.galley.text() == "目录")
            }),
            "已打开的目录不占用目录树的一行"
        );
        let rows = [
            "源码",
            "模块",
            "file_actions.rs",
            long_name,
            "Cargo.toml",
            "main.js",
            "说明.md",
        ]
        .map(painted);
        let font = &rows[0].galley.job.sections[0].format.font_id;
        assert_eq!(*font, FontId::monospace(14.0));
        ctx.fonts_mut(|fonts| {
            assert_eq!(fonts.glyph_width(font, 'i'), fonts.glyph_width(font, 'W'));
            assert_eq!(
                fonts.definitions().families[&font.family][0],
                "JetBrains Mono"
            );
            assert!(fonts.has_glyphs(font, "目录源码文件"));
        });
        let panel = egui::containers::panel::PanelState::load(&ctx, egui::Id::new("工作区目录树"))
            .unwrap()
            .rect;
        assert_eq!(panel.left(), ctx.content_rect().left());
        assert_eq!(
            rows[0].pos.x - panel.left(),
            14.0 + 14.0 + 5.0,
            "顶层从窗口左边框起只预留展开箭头、图标和图文间距"
        );
        let mut file_glyphs = std::collections::HashSet::new();
        for (index, row) in rows.iter().enumerate() {
            assert!(
                row.galley
                    .job
                    .sections
                    .iter()
                    .all(|s| &s.format.font_id == font)
            );
            let top = panel.top() + 20.0 * index as f32;
            let ink = row.galley.mesh_bounds.translate(row.pos.to_vec2());
            assert!(
                ink.is_positive() && ink.top() >= top && ink.bottom() <= top + 20.0,
                "{} 在 {scale}x 的墨迹 {ink:?} 超出从 {top} 开始的行框",
                row.galley.text()
            );
            let icon = tree_icon(&output, ink.center());
            let bounds = icon.visual_bounding_rect();
            let edge = bounds.width().max(bounds.height());
            assert!(
                bounds.is_positive() && (edge - 14.0).abs() <= 2.0 / scale,
                "{} 的图标墨迹在 {scale}× 时为 {bounds:?}",
                row.galley.text()
            );
            assert!(bounds.top() >= top && bounds.bottom() <= top + 20.0);
            assert!(panel.contains_rect(bounds) && bounds.right() < row.pos.x);
            if index != 1 {
                assert!(
                    file_glyphs.insert(icon.galley.text()),
                    "文件夹、不同语言、配置、文档和通用文件应有独立字形"
                );
            }
        }
        assert!(
            painted("body")
                .galley
                .job
                .sections
                .iter()
                .all(|s| s.format.font_id == FontId::monospace(14.0))
        );
        for pair in rows.windows(2) {
            assert_eq!(
                pair[1].pos.y - pair[0].pos.y,
                20.0,
                "完整行距应包括行间留白"
            );
        }
        assert!(rows[3].galley.elided, "过长的文件名应单行省略");
        assert_eq!(rows[3].galley.rows.len(), 1);
        assert_eq!(rows[1].pos.x - rows[0].pos.x, 12.0, "目录每层缩进");
        assert_eq!(rows[2].pos.x - rows[4].pos.x, 12.0, "文件每层缩进");
        assert_eq!(rows[0].pos.x, rows[4].pos.x, "顶层目录和文件的名称应对齐");
        assert_eq!(rows[1].pos.x, rows[2].pos.x, "同层目录和文件的名称应对齐");
    }
}

/// 用名称的实际位置寻找同一行的图标，避免将编辑器中文字或其他行的标记误认为图标。
fn tree_icon(output: &egui::FullOutput, label: Pos2) -> &egui::epaint::TextShape {
    let mut icons = output.shapes.iter().filter_map(|item| {
        let egui::Shape::Text(text) = &item.shape else { return None };
        let section = text.galley.job.sections.first()?;
        let bounds = text.visual_bounding_rect();
        (matches!(&section.format.font_id.family, egui::FontFamily::Name(family) if family.as_ref() == "Seti")
            && bounds.right() < label.x && (bounds.center().y - label.y).abs() < 8.0)
            .then_some(text)
    });
    let icon = icons.next().expect("文件或目录名称之前应有图标");
    assert!(icons.next().is_none(), "同一行只应出现一个文件类型图标");
    icon
}

fn icon_ink(icon: &egui::epaint::TextShape) -> egui::Color32 {
    let format = icon.galley.job.sections[0].format.color;
    icon.override_text_color
        .unwrap_or(if format == egui::Color32::PLACEHOLDER {
            icon.fallback_color
        } else {
            format
        })
}

/// 从名称前的独立路径读取箭尖方向和笔色，同时校验标记与对应行的几何关系。
fn tree_chevron(output: &egui::FullOutput, label: Pos2) -> (Vec2, egui::Color32) {
    output
        .shapes
        .iter()
        .find_map(|item| {
            let egui::Shape::Path(path) = &item.shape else {
                return None;
            };
            let [start, tip, end] = path.points.as_slice() else {
                return None;
            };
            let egui::epaint::ColorMode::Solid(color) = path.stroke.color else {
                return None;
            };
            (path.visual_bounding_rect().y_range().contains(label.y) && tip.x < label.x)
                .then(|| (*tip - start.lerp(*end, 0.5), color))
        })
        .expect("目录名前应绘制折叠箭头")
}

#[test]
fn tree_marks_the_active_branch_and_distinguishes_hover_in_both_themes() {
    let directory = tempfile::tempdir().unwrap();
    let branch = directory.path().join("src-extra");
    std::fs::create_dir(&branch).unwrap();
    std::fs::create_dir(directory.path().join("src")).unwrap();
    let active_file = branch.join("active.rs");
    std::fs::write(&active_file, "正文").unwrap();
    std::fs::write(directory.path().join("other.rs"), "").unwrap();
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let ctx = egui::Context::default();
        ctx.set_theme(theme);
        let mut window = Workspace::new(&ctx, Some(active_file.clone()));
        ready(&ctx, &mut window);
        window.open_current_path(&ctx, directory.path().into());
        let branch_label = markdown_modes::await_label(&ctx, &mut window, "src-extra");
        let other_branch = markdown_modes::await_label(&ctx, &mut window, "src");
        let size = egui::vec2(900.0, 600.0);
        let collapsed = scroll_frame(&ctx, &mut window, size, vec![]);
        let (right, branch_color) = tree_chevron(&collapsed, branch_label);
        assert!(right.x > 0.0 && right.y == 0.0, "收起时箭尖应向右");
        assert_ne!(
            branch_color,
            tree_chevron(&collapsed, other_branch).1,
            "有相同名称前缀的另一目录不应使用当前路径的颜色"
        );
        let folder_icon = tree_icon(&collapsed, branch_label);
        let folder_ink = folder_icon.visual_bounding_rect();
        assert!(
            collapsed.shapes.iter().any(|item| {
                matches!(&item.shape, egui::Shape::Path(path) if {
                    let arrow = path.visual_bounding_rect();
                    arrow.y_range().contains(branch_label.y) && arrow.right() < folder_ink.left()
                })
            }),
            "文件夹箭头与图标应分列显示"
        );
        click(
            &ctx,
            &mut window,
            folder_ink.center(),
            PointerButton::Primary,
        );
        let active = markdown_modes::await_label(&ctx, &mut window, "active.rs");
        let other = markdown_modes::await_label(&ctx, &mut window, "other.rs");
        let panel = egui::containers::panel::PanelState::load(&ctx, egui::Id::new("工作区目录树"))
            .unwrap()
            .rect;
        let background = |output: &egui::FullOutput, point: Pos2| {
            output.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Rect(shape)
                    if shape.rect.contains(point)
                        && shape.rect.height() <= 20.0
                        && shape.rect.width() >= panel.width() - 12.0 =>
                {
                    assert!(panel.contains_rect(shape.rect), "行底色应限于目录树");
                    assert_eq!(shape.stroke.width, 0.0, "行反馈应使用平面底色");
                    Some(shape.fill)
                }
                _ => None,
            })
        };
        let idle = scroll_frame(&ctx, &mut window, size, vec![egui::Event::PointerGone]);
        let (down, expanded_color) = tree_chevron(&idle, branch_label);
        assert!(down.y > 0.0 && down.x == 0.0, "展开时箭尖应向下");
        assert_eq!(expanded_color, branch_color);
        let selected = background(&idle, active).expect("打开的文件应有整行底色");
        assert_ne!(selected, ctx.style().visuals.panel_fill);
        assert!(background(&idle, other).is_none());
        highlighting::assert_contrast(icon_ink(tree_icon(&idle, active)), selected, 3.0);
        highlighting::assert_contrast(icon_ink(folder_icon), ctx.style().visuals.panel_fill, 3.0);
        let mark = idle.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Rect(shape)
                if (1.0..=3.0).contains(&shape.rect.width())
                    && shape.rect.left() == panel.left()
                    && shape.rect.right() < active.x
                    && shape.rect.y_range().contains(active.y)
                    && shape.rect.height() <= 20.0 =>
            {
                Some(shape.fill)
            }
            _ => None,
        });
        let mark = mark.expect("打开的文件应有侧边标记");
        assert_eq!(mark, branch_color, "父目录应使用当前文件的标记颜色");
        highlighting::assert_contrast(mark, selected, 3.0);
        // 在文字以外的行尾悬停，整行参与命中，当前文件仍可辨认。
        let outside_label = egui::pos2(panel.right() - 10.0, other.y);
        let hover = scroll_frame(
            &ctx,
            &mut window,
            size,
            vec![egui::Event::PointerMoved(outside_label)],
        );
        let hovered = background(&hover, other).expect("悬停应突出整行");
        assert_ne!(hovered, selected);
        assert_ne!(hovered, ctx.style().visuals.panel_fill);
        assert_eq!(background(&hover, active), Some(selected));
        let other_icon = tree_icon(&hover, other);
        highlighting::assert_contrast(icon_ink(other_icon), hovered, 3.0);
        click(
            &ctx,
            &mut window,
            other_icon.visual_bounding_rect().center(),
            PointerButton::Primary,
        );
        ready(&ctx, &mut window);
        assert_eq!(
            window.documents.source().unwrap().path(),
            Some(directory.path().join("other.rs").as_path())
        );
    }
}

#[test]
fn folder_scrollbar_overlays_only_overflow_and_drags_without_opening_a_file() {
    let directory = tempfile::tempdir().unwrap();
    let subdirectory = directory.path().join("长目录");
    std::fs::create_dir(&subdirectory).unwrap();
    for index in 0..80 {
        std::fs::write(subdirectory.join(format!("{index:02}.txt")), "").unwrap();
    }
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().into()));
    ready(&ctx, &mut window);
    let size = egui::vec2(900.0, 600.0);
    let hover = egui::Event::PointerMoved(egui::pos2(60.0, 50.0));
    let short = scroll_frame(&ctx, &mut window, size, vec![hover.clone()]);
    assert_eq!(painted_thumb_areas(&short), [None, None]);
    click_tree_row(&ctx, &mut window, "长目录");
    markdown_modes::await_label(&ctx, &mut window, "00.txt");
    let scrolled = scroll_frame(&ctx, &mut window, size, vec![hover]);
    let [None, Some(rail)] = painted_thumb_areas(&scrolled) else {
        panic!("悬停目录树时应只显示纵向滑块");
    };
    let thumb = thumb_in_area(&scrolled, rail);
    assert_eq!(thumb.right_top(), rail.right_top());
    assert_eq!(thumb.width(), 7.0);
    assert_eq!(rail.top(), ctx.content_rect().top(), "滑轨顶部应贴边");
    assert_eq!(
        rail.bottom(),
        size.y - STATUS_BAR_HEIGHT,
        "滑轨底部应贴着状态栏"
    );
    let outside = scroll_frame(&ctx, &mut window, size, vec![egui::Event::PointerGone]);
    assert_eq!(painted_thumb_areas(&outside), [None, None]);

    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    let start = thumb.center();
    let end = rail.right_bottom() + egui::vec2(40.0, 0.0);
    let width = folder_width(&ctx);
    scroll_frame(
        &ctx,
        &mut window,
        size,
        vec![egui::Event::PointerMoved(start), button(start, true)],
    );
    let edge = egui::pos2(width + 0.5, rail.center().y);
    let crossing = scroll_frame(
        &ctx,
        &mut window,
        size,
        vec![egui::Event::PointerMoved(edge)],
    );
    assert_eq!(
        vertical_divider_color(&crossing, edge),
        ctx.style().visuals.widgets.noninteractive.bg_stroke.color
    );
    assert_ne!(
        crossing.platform_output.cursor_icon,
        egui::CursorIcon::ResizeHorizontal
    );
    let moved = scroll_frame(
        &ctx,
        &mut window,
        size,
        vec![egui::Event::PointerMoved(end)],
    );
    assert_eq!(
        thumb_in_area(&moved, rail).right_bottom(),
        rail.right_bottom()
    );
    assert_eq!(folder_width(&ctx), width);
    scroll_frame(&ctx, &mut window, size, vec![button(end, false)]);
    assert!(tree_row(&ctx, &mut window, "79.txt").is_some());
    assert!(window.documents.source().unwrap().path().is_none());
}

#[test]
fn opening_a_folder_window_navigates_its_tree_in_the_active_pane() {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("子目录");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("笔记.txt");
    std::fs::write(&file, "嵌套文件正文").unwrap();
    let other = directory.path().join("说明.txt");
    std::fs::write(&other, "根目录正文").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().into()));
    ready(&ctx, &mut window);
    let initial = window.active;
    assert!(window.documents.source().unwrap().path().is_none());
    assert!(tree_row(&ctx, &mut window, "笔记.txt").is_none());
    click_tree_row(&ctx, &mut window, "子目录");
    click_tree_row(&ctx, &mut window, "笔记.txt");
    ready(&ctx, &mut window);
    assert_eq!(
        window.documents.source().unwrap().path(),
        Some(file.as_path())
    );
    assert_eq!(window.active, initial);
    assert_eq!(window.panes.len(), 1);

    click_tree_row(&ctx, &mut window, "子目录");
    assert!(tree_row(&ctx, &mut window, "笔记.txt").is_none());
    assert_eq!(
        window.documents.source().unwrap().path(),
        Some(file.as_path())
    );

    let modifiers = if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::COMMAND | Modifiers::SHIFT
    };
    find_input(&ctx, &mut window, vec![key_event(Key::D, modifiers)]);
    let split = window.active;
    assert_ne!(split, initial);
    click_tree_row(&ctx, &mut window, "说明.txt");
    ready(&ctx, &mut window);
    assert_eq!(window.active, split);
    assert_eq!(
        window.documents.source().unwrap().path(),
        Some(other.as_path())
    );
    let workspace::Pane::Document(left) = &window.panes[&initial] else {
        panic!("原文档窗格应保留");
    };
    assert_eq!(
        left.documents.source().unwrap().path(),
        Some(file.as_path())
    );
}

#[test]
fn changing_the_folder_preserves_edits_and_switching_tree_files_confirms_departure() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("原稿.txt");
    std::fs::write(&original, "原文").unwrap();
    let second = tempfile::tempdir().unwrap();
    let next = second.path().join("下一份.txt");
    std::fs::write(&next, "另一份正文").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(original.clone()));
    ready(&ctx, &mut window);
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, "修改")
        .unwrap();
    window.open_current_path(&ctx, directory.path().into());
    click_tree_row(&ctx, &mut window, "原稿.txt");
    assert!(!window.files.has_dialog());
    assert!(window.documents.source().unwrap().is_dirty());

    window.open_current_path(&ctx, second.path().into());
    click_tree_row(&ctx, &mut window, "下一份.txt");
    let edge = egui::pos2(folder_width(&ctx) + 0.5, 80.0);
    let blocked = scroll_frame(
        &ctx,
        &mut window,
        egui::vec2(900.0, 600.0),
        vec![egui::Event::PointerMoved(edge)],
    );
    assert_eq!(
        vertical_divider_color(&blocked, edge),
        ctx.style().visuals.widgets.noninteractive.bg_stroke.color
    );
    assert_ne!(
        blocked.platform_output.cursor_icon,
        egui::CursorIcon::ResizeHorizontal
    );
    let cancel = markdown_modes::await_label(&ctx, &mut window, "Cancel");
    click(&ctx, &mut window, cancel, PointerButton::Primary);
    let session = window.documents.source().unwrap();
    assert_eq!(session.path(), Some(original.as_path()));
    assert_eq!(
        session.read_text(0..session.length().unwrap()).unwrap(),
        "修改原文"
    );

    click_tree_row(&ctx, &mut window, "下一份.txt");
    let discard = markdown_modes::await_label(&ctx, &mut window, "Discard Changes");
    click(&ctx, &mut window, discard, PointerButton::Primary);
    ready(&ctx, &mut window);
    assert_eq!(
        window.documents.source().unwrap().path(),
        Some(next.as_path())
    );
    assert_eq!(std::fs::read_to_string(original).unwrap(), "原文");
    assert_eq!(window.panes.len(), 1);
    assert!(tree_row(&ctx, &mut window, "原稿.txt").is_none());
}

#[test]
fn clicking_a_deleted_tree_file_reports_its_path_and_keeps_the_current_document() {
    let directory = tempfile::tempdir().unwrap();
    let current = directory.path().join("当前.txt");
    let stale = directory.path().join("已移走.txt");
    std::fs::write(&current, "正文").unwrap();
    std::fs::write(&stale, "待移动").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(current.clone()));
    ready(&ctx, &mut window);
    window.open_current_path(&ctx, directory.path().into());
    click_tree_row(&ctx, &mut window, "当前.txt");

    std::fs::remove_file(&stale).unwrap();
    click_tree_row(&ctx, &mut window, "已移走.txt");
    let original = window.documents.source().unwrap();
    assert_eq!(original.path(), Some(current.as_path()));
    assert_eq!(
        original.read_text(0..original.length().unwrap()).unwrap(),
        "正文"
    );
    assert!(
        window
            .notifications
            .message
            .as_deref()
            .unwrap()
            .contains(stale.to_str().unwrap())
    );
}

fn folder_width(ctx: &egui::Context) -> f32 {
    egui::containers::panel::PanelState::load(ctx, egui::Id::new("工作区目录树"))
        .expect("目录树面板应已绘制")
        .rect
        .width()
}

/// 从完整窗口的绘制结果读取细线，覆盖正文和目录树实际参与指针命中的路径。
fn vertical_divider_color(output: &egui::FullOutput, point: Pos2) -> egui::Color32 {
    output
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Rect(rect) if rect.rect.width() == 1.0 && rect.rect.contains(point) => {
                Some(rect.fill)
            }
            _ => None,
        })
        .expect("应绘制竖向分隔线")
}

#[test]
fn folder_divider_matches_pane_highlight_and_cursor_while_hovered_and_dragged() {
    let directory = tempfile::tempdir().unwrap();
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        let ctx = egui::Context::default();
        ctx.set_theme(theme);
        let mut window = Workspace::new(&ctx, Some(directory.path().into()));
        ready(&ctx, &mut window);
        let modifiers = if cfg!(target_os = "macos") {
            Modifiers::COMMAND
        } else {
            Modifiers::COMMAND | Modifiers::SHIFT
        };
        find_input(&ctx, &mut window, vec![key_event(Key::D, modifiers)]);
        let size = egui::vec2(900.0, 600.0);
        let frame = |window: &mut Workspace, events| scroll_frame(&ctx, window, size, events);
        let y = 80.0;
        let edge = || egui::pos2(folder_width(&ctx) + 0.5, y);
        let pane = egui::pos2((folder_width(&ctx) + size.x) * 0.5, y);
        let ordinary = frame(&mut window, vec![]);
        let idle = vertical_divider_color(&ordinary, pane);
        assert_eq!(vertical_divider_color(&ordinary, edge()), idle);
        let hover_pane = frame(&mut window, vec![egui::Event::PointerMoved(pane)]);
        let active = vertical_divider_color(&hover_pane, pane);
        assert_ne!(idle, active);
        let start = edge();
        let hover_tree = frame(&mut window, vec![egui::Event::PointerMoved(start)]);
        assert_eq!(vertical_divider_color(&hover_tree, start), active);
        let resize = egui::CursorIcon::ResizeHorizontal;
        assert_eq!(hover_tree.platform_output.cursor_icon, resize);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        frame(&mut window, vec![button(start, true)]);
        // 超过侧栏宽度上限后，指针已经在正文内，拖动仍属于分隔线。
        let beyond = egui::pos2(size.x - 40.0, y);
        let held = frame(&mut window, vec![egui::Event::PointerMoved(beyond)]);
        assert_eq!(folder_width(&ctx), size.x * 0.5);
        assert_eq!(vertical_divider_color(&held, edge()), active);
        assert_eq!(held.platform_output.cursor_icon, resize);
        let released = frame(&mut window, vec![button(beyond, false)]);
        assert_eq!(vertical_divider_color(&released, edge()), idle);
        assert_ne!(released.platform_output.cursor_icon, resize);
        frame(&mut window, vec![egui::Event::PointerMoved(edge())]);
        let outside = frame(&mut window, vec![egui::Event::PointerGone]);
        assert_eq!(vertical_divider_color(&outside, edge()), idle);
        assert_ne!(outside.platform_output.cursor_icon, resize);

        let grab = edge();
        frame(
            &mut window,
            vec![egui::Event::PointerMoved(grab), button(grab, true)],
        );
        let narrower = grab - egui::vec2(80.0, 0.0);
        frame(&mut window, vec![egui::Event::PointerMoved(narrower)]);
        let before_cancel = folder_width(&ctx);
        assert_eq!(before_cancel, size.x * 0.5 - 80.0);
        frame(&mut window, vec![key_event(Key::Escape, Modifiers::NONE)]);
        let cancelled = frame(&mut window, vec![egui::Event::PointerMoved(beyond)]);
        assert_eq!(folder_width(&ctx), before_cancel);
        assert_eq!(vertical_divider_color(&cancelled, edge()), idle);
        assert_ne!(cancelled.platform_output.cursor_icon, resize);
        frame(&mut window, vec![button(beyond, false)]);
        let grab = edge();
        drag_primary(&ctx, &mut window, grab, grab + egui::vec2(20.0, 0.0));
        assert_eq!(folder_width(&ctx), before_cancel + 20.0);
    }
}

#[test]
fn folder_divider_resets_only_after_two_clicks_on_its_handle() {
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().into()));
    ready(&ctx, &mut window);
    let width = || folder_width(&ctx);
    let initial = width();
    assert_eq!(initial, 220.0);
    let grab = 2.0;
    let start = egui::pos2(initial + grab, 100.0);
    let end = start + egui::vec2(100.0, 0.0);
    drag_primary(&ctx, &mut window, start, end);
    assert_eq!(width(), initial + 100.0);

    // 在目录内先点一下，即使与热区相距几像素也不能算作这条线上的第一次点击。
    click(
        &ctx,
        &mut window,
        end - egui::vec2(grab + 1.0, 0.0),
        PointerButton::Primary,
    );
    click(&ctx, &mut window, end, PointerButton::Primary);
    assert_eq!(width(), initial + 100.0);
    click(&ctx, &mut window, end, PointerButton::Primary);
    assert_eq!(width(), initial);

    scroll_frame(&ctx, &mut window, egui::vec2(300.0, 600.0), vec![]);
    assert_eq!(width(), 150.0, "窄窗口应为编辑区留出一半空间");
    scroll_frame(&ctx, &mut window, egui::vec2(1200.0, 600.0), vec![]);
    assert_eq!(width(), initial);
}

#[test]
fn resizing_and_resetting_the_folder_preserve_the_active_editor_selection_and_focus() {
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().into()));
    ready(&ctx, &mut window);
    click(
        &ctx,
        &mut window,
        egui::pos2(500.0, 70.0),
        PointerButton::Primary,
    );
    find_input(&ctx, &mut window, vec![egui::Event::Text("draft".into())]);
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    assert_eq!(window.editor.cursor.selection(), 0..5);
    let start = egui::pos2(222.0, 70.0);
    let end = egui::pos2(150.0, 70.0);
    find_input(&ctx, &mut window, vec![egui::Event::PointerMoved(start)]);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    // 向左拖动可能把最初的按压位置暴露给编辑器，按下与移动在同一帧发生时也要保留选区。
    find_input(
        &ctx,
        &mut window,
        vec![
            egui::Event::PointerMoved(start),
            button(start, true),
            egui::Event::PointerMoved(end),
        ],
    );
    let release = end - egui::vec2(8.0, 0.0);
    find_input(
        &ctx,
        &mut window,
        vec![egui::Event::PointerMoved(release), button(release, false)],
    );
    assert_eq!(folder_width(&ctx), release.x - 2.0);
    click(&ctx, &mut window, release, PointerButton::Primary);
    click(&ctx, &mut window, release, PointerButton::Primary);
    assert_eq!(folder_width(&ctx), 220.0);
    let wide = egui::pos2(332.0, 70.0);
    drag_primary(&ctx, &mut window, start, wide);
    assert_eq!(folder_width(&ctx), 330.0);
    // 复位后旧热区出现在正文内，两次合并的按压均属于原来的分隔线。
    find_input(
        &ctx,
        &mut window,
        vec![
            button(wide, true),
            button(wide, false),
            button(wide, true),
            button(wide, false),
        ],
    );
    assert_eq!(folder_width(&ctx), 220.0);
    assert_eq!(window.editor.cursor.selection(), 0..5);
    find_input(&ctx, &mut window, vec![egui::Event::Text("已替换".into())]);
    let document = window.documents.source().unwrap();
    assert_eq!(
        document.read_text(0..document.length().unwrap()).unwrap(),
        "已替换"
    );
}
