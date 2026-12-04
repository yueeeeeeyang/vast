use super::*;
use TreeIcon::*;
use ab_glyph::{Font, FontRef};

/// 样本同时用于验证分类结果和安装包中对应字形的轮廓。
const FILE_ICONS: &[(&str, TreeIcon)] = &[
    ("recording.wav", Audio),
    ("Pane.cs", CSharp),
    ("main.c", C),
    ("Cargo.toml", Config),
    ("platform.hpp", Cpp),
    ("AppKit.mm", ObjectiveC),
    ("theme.css", Css),
    ("表格.csv", Csv),
    ("home.dart", Dart),
    ("query.sql", Database),
    ("file.unknown", File),
    ("Dockerfile", Docker),
    ("Fira.ttf", Font),
    (".gitignore", Git),
    ("main.go", Go),
    ("index.html", Html),
    ("图标.png", Image),
    ("说明.txt", Info),
    ("Main.java", Java),
    ("script.mjs", JavaScript),
    ("events.jsonl", Json),
    ("app.kt", Kotlin),
    ("LICENSE", License),
    ("Cargo.lock", Lock),
    ("config.lua", Lua),
    ("Makefile", Build),
    ("概览.MD", Markdown),
    ("analysis.ipynb", Notebook),
    ("package.json", Npm),
    ("手册.pdf", Pdf),
    ("index.php", Php),
    ("deploy.ps1", PowerShell),
    ("module.pyi", Python),
    ("view.tsx", React),
    ("boot.rb", Ruby),
    ("lib.rs", Rust),
    ("postinstall.sh", Shell),
    ("Editor.swift", Swift),
    ("declaration.d.ts", TypeScript),
    ("clip.mp4", Video),
    ("view.vue", Vue),
    ("说明.docx", Word),
    ("预算.xlsx", Spreadsheet),
    ("build.xml", Xml),
    ("workflow.yml", Yaml),
    ("release.tar.gz", Archive),
];

#[test]
fn files_use_their_language_format_or_specific_project_name() {
    for &(name, icon) in FILE_ICONS {
        assert_eq!(TreeIcon::for_file(Path::new(name)), icon, "{name}");
    }
    for (name, icon) in [
        ("AppDelegate.m", ObjectiveC),
        ("字体集.OTC", Font),
        ("include/消息.H", C),
        ("main.C", C),
        ("render.CpP", Cpp),
        ("照片.TIF", Image),
        ("image.jfif", Image),
        ("动画.APNG", Image),
        ("src/模块.RS", Rust),
        ("config/.env.local", Config),
        ("preview.envoy", File),
        (".envoy", File),
        ("Dockerfile.ci", Docker),
        ("Dockerfile2", File),
        ("package-lock.json", Lock),
        ("jsconfig.json", Config),
        ("cmake/CMakeLists.txt", Build),
        ("README", Info),
        ("README.py", Python),
        ("README.md", Markdown),
        ("script.min.js", JavaScript),
        ("file.rs.bak", File),
        ("name.", File),
        ("folder.rs/无扩展名", File),
        (".rs", File),
        ("", File),
    ] {
        assert_eq!(TreeIcon::for_file(Path::new(name)), icon, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_non_utf8_filename_keeps_its_recognizable_extension() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    for (bytes, icon) in [(&b"\xff.RS"[..], Rust), (&b"lib.\xff"[..], File)] {
        assert_eq!(
            TreeIcon::for_file(Path::new(OsStr::from_bytes(bytes))),
            icon
        );
    }
}

#[test]
fn each_icon_has_a_drawable_distinct_outline_in_the_bundled_font() {
    let font =
        FontRef::try_from_slice(include_bytes!("../../../../assets/fonts/Seti.ttf")).unwrap();
    let mut used_glyphs = std::collections::HashSet::new();
    for icon in FILE_ICONS
        .iter()
        .map(|(_, icon)| *icon)
        .chain([Folder, Unavailable])
    {
        let id = font.glyph_id(icon.glyph());
        assert_ne!(id.0, 0, "{icon:?}");
        assert!(
            font.outline(id)
                .is_some_and(|outline| !outline.curves.is_empty()),
            "{icon:?}"
        );
        assert!(used_glyphs.insert(id.0), "重复字形 {icon:?}");
    }
}
