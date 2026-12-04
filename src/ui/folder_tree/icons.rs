//! 目录树使用 Seti UI 的专用字形。文件分类只看名称，滚动时无需读取文件内容。
use crate::ui::media_preview::MediaKind;
use eframe::egui::{Color32, Visuals};
use std::path::Path;

/// 码点来自内置 Seti 字体的官方映射，和普通文件名的字体族分开渲染。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub(super) enum TreeIcon {
    ObjectiveC = 0xe002,
    Audio = 0xe005,
    CSharp = 0xe00b,
    C = 0xe00c,
    Config = 0xe019,
    Cpp = 0xe01a,
    Css = 0xe01d,
    Csv = 0xe01e,
    Dart = 0xe021,
    Database = 0xe022,
    File = 0xe023,
    Docker = 0xe025,
    Unavailable = 0xe02b,
    Folder = 0xe032,
    Font = 0xe033,
    Git = 0xe034,
    Go = 0xe03a,
    Html = 0xe048,
    Image = 0xe04c,
    Info = 0xe04d,
    Java = 0xe050,
    JavaScript = 0xe051,
    Json = 0xe055,
    Kotlin = 0xe058,
    License = 0xe05a,
    Lock = 0xe05d,
    Lua = 0xe05e,
    Build = 0xe05f,
    Markdown = 0xe060,
    Notebook = 0xe066,
    Npm = 0xe067,
    Pdf = 0xe06d,
    Php = 0xe070,
    PowerShell = 0xe074,
    Python = 0xe07b,
    React = 0xe07d,
    Ruby = 0xe081,
    Rust = 0xe082,
    Shell = 0xe089,
    Swift = 0xe092,
    TypeScript = 0xe099,
    Video = 0xe09b,
    Vue = 0xe09c,
    Word = 0xe0a2,
    Spreadsheet = 0xe0a3,
    Xml = 0xe0a4,
    Yaml = 0xe0a6,
    Archive = 0xe0a8,
}

impl TreeIcon {
    /// 配置和构建文件先匹配完整名称，其余文件按最后一个扩展名分类；未知类型显示通用文件图标。
    pub(super) fn for_file(path: &Path) -> Self {
        let mut name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            name.to_mut().make_ascii_lowercase();
        }
        match name.as_ref() {
            ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitconfig" => return Self::Git,
            ".env" | ".envrc" | ".editorconfig" | ".npmrc" | ".prettierrc" | ".eslintrc"
            | "go.mod" | "tsconfig.json" | "jsconfig.json" => return Self::Config,
            "dockerfile" | "containerfile" | ".dockerignore" => return Self::Docker,
            "makefile" | "gnumakefile" | "cmakelists.txt" => return Self::Build,
            "package.json" => return Self::Npm,
            "package-lock.json" | "pnpm-lock.yaml" | "go.sum" => return Self::Lock,
            ".zshrc" | ".bashrc" | ".bash_profile" | ".profile" => return Self::Shell,
            "license" | "licence" | "copying" | "license.md" | "license.txt" => {
                return Self::License;
            }
            "readme" | "changelog" | "authors" => return Self::Info,
            _ if name.starts_with(".env.") => return Self::Config,
            _ if name.starts_with("dockerfile.") || name.starts_with("containerfile.") => {
                return Self::Docker;
            }
            _ => {}
        }
        let extension = Path::new(name.as_ref())
            .extension()
            .and_then(|ext| ext.to_str());
        match extension.unwrap_or_default() {
            "c" | "h" => Self::C,
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "m" | "mm" => Self::ObjectiveC,
            "cs" => Self::CSharp,
            "css" | "scss" | "sass" | "less" => Self::Css,
            "dart" => Self::Dart,
            "go" => Self::Go,
            "htm" | "html" => Self::Html,
            "java" | "class" | "jar" => Self::Java,
            "js" | "cjs" | "mjs" => Self::JavaScript,
            "jsx" | "tsx" => Self::React,
            "kt" | "kts" => Self::Kotlin,
            "lua" => Self::Lua,
            "php" => Self::Php,
            "py" | "pyi" | "pyw" => Self::Python,
            "rb" | "rake" => Self::Ruby,
            "rs" => Self::Rust,
            "sh" | "zsh" | "bash" | "fish" | "bat" | "cmd" => Self::Shell,
            "ps1" | "psm1" => Self::PowerShell,
            "swift" => Self::Swift,
            "ts" | "cts" | "mts" => Self::TypeScript,
            "vue" => Self::Vue,
            "sql" | "db" | "sqlite" | "sqlite3" => Self::Database,
            "ini" | "cfg" | "conf" | "config" | "properties" | "plist" | "toml" | "env" => {
                Self::Config
            }
            "cmake" | "mk" | "gradle" => Self::Build,
            "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" => Self::Json,
            "xml" | "xsd" | "xsl" => Self::Xml,
            "yaml" | "yml" => Self::Yaml,
            "lock" => Self::Lock,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "txt" | "rst" | "log" | "jstack" | "tdump" | "threaddump" => Self::Info,
            "doc" | "docx" | "odt" | "rtf" => Self::Word,
            "xls" | "xlsx" | "ods" => Self::Spreadsheet,
            "csv" | "tsv" => Self::Csv,
            "pdf" => Self::Pdf,
            "ipynb" => Self::Notebook,
            "icns" | "avif" => Self::Image,
            "woff" | "woff2" => Self::Font,
            "aac" | "mp3" | "wav" | "flac" | "ogg" | "m4a" => Self::Audio,
            "avi" | "mp4" | "mkv" | "mov" | "webm" => Self::Video,
            "zip" | "7z" | "rar" | "gz" | "tgz" | "xz" | "bz2" | "tar" | "zst" => Self::Archive,
            ext => match MediaKind::for_extension(ext) {
                Some(MediaKind::Image) => Self::Image,
                Some(MediaKind::Font) => Self::Font,
                None => Self::File,
            },
        }
    }

    pub(super) fn glyph(self) -> char {
        char::from_u32(self as u32).expect("Seti 图标码点均位于 Unicode 私用区")
    }

    /// 同一类图标在深浅主题下保留色相，切换明度以适应侧栏和选中行底色。
    pub(super) fn color(self, visuals: &Visuals) -> Color32 {
        use TreeIcon::*;
        let (dark, light) = match self {
            Folder | JavaScript | Json | Lock | License => ([222, 190, 116], [127, 86, 13]),
            Rust | Java | Html | Git | Swift => ([232, 160, 118], [148, 68, 24]),
            C | Cpp | Css | Docker | Python | TypeScript | Word | PowerShell | Markdown => {
                ([135, 190, 235], [36, 92, 144])
            }
            Go | React | Vue | Database | Dart => ([121, 200, 194], [25, 106, 108]),
            Shell | Csv | Spreadsheet | Build | Yaml => ([164, 201, 141], [66, 102, 49]),
            CSharp | Kotlin | Php | Lua | Font | Image | Audio | Video | Notebook => {
                ([196, 166, 225], [112, 70, 143])
            }
            Ruby | Pdf | Npm | Unavailable => ([228, 150, 155], [154, 59, 69]),
            Config | File | Info | Xml | Archive | ObjectiveC => ([177, 185, 195], [81, 94, 109]),
        };
        let [r, g, b] = if visuals.dark_mode { dark } else { light };
        Color32::from_rgb(r, g, b)
    }
}

#[cfg(test)]
mod tests;
