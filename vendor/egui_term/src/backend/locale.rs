//! 图形入口常常没有 LANG。ls 和交互式 Shell 需要可用的 UTF-8 字符分类才能识别中文。
use std::{collections::HashMap, ffi::CString, ptr};

const POSIX_CATEGORIES: libc::c_int = libc::LC_COLLATE_MASK
    | libc::LC_CTYPE_MASK
    | libc::LC_MESSAGES_MASK
    | libc::LC_MONETARY_MASK
    | libc::LC_NUMERIC_MASK
    | libc::LC_TIME_MASK;

/// 字符分类以外的类别可能各自指定地区；展开 LC_ALL 时也要保留 GNU 扩展类别。
fn other_categories() -> impl Iterator<Item = &'static str> {
    let categories = [
        "LC_COLLATE",
        "LC_MESSAGES",
        "LC_MONETARY",
        "LC_NUMERIC",
        "LC_TIME",
    ]
    .into_iter();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let categories = categories.chain([
        "LC_PAPER",
        "LC_NAME",
        "LC_ADDRESS",
        "LC_TELEPHONE",
        "LC_MEASUREMENT",
        "LC_IDENTIFICATION",
    ]);
    categories
}

/// 从该窗格实际继承的环境推导覆盖项，同时保留日期、数值、排序和消息语言。
pub(super) fn utf8_overrides(
    settings: &HashMap<String, String>,
) -> Result<HashMap<String, String>, &'static str> {
    let inherited = |name: &str| {
        settings
            .get(name)
            .cloned()
            .or_else(|| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned()))
    };
    let variable = |name: &str| inherited(name).filter(|value| !value.is_empty());
    let mut env = HashMap::new();
    let all = variable("LC_ALL");
    let ctype = variable("LC_CTYPE");
    let lang = variable("LANG");
    if let Some(all) = &all {
        let utf8 = uses_utf8(all, POSIX_CATEGORIES);
        if utf8 == Some(true) {
            return Ok(env);
        }
        // LC_ALL 优先于 LC_CTYPE。将有效的全局设置展开，才能只替换字符类别。
        env.insert("LC_ALL".into(), String::new());
        if utf8 == Some(false) {
            for category in other_categories() {
                env.insert(category.into(), all.clone());
            }
            env.insert(
                "LC_CTYPE".into(),
                fallback_ctype([Some(all), ctype.as_ref(), lang.as_ref()])?,
            );
            #[cfg(target_os = "linux")]
            if let Some(neutral) = neutral_utf8(Some(all)) {
                // uutils 会优先采用已设置的 LC_ALL，连空值也按 C 处理。
                // 只在原本要求全局中性格式时使用其 UTF-8 版本。
                env.insert("LC_ALL".into(), neutral.into());
            }
            return Ok(env);
        }
    }
    let lang_utf8 = lang.as_ref().and_then(|name| {
        let utf8 = uses_utf8(name, POSIX_CATEGORIES);
        if utf8.is_none() {
            // 不存在的 LANG 会让应用的 setlocale(LC_ALL, "") 失败，即使 LC_CTYPE 有效。
            env.insert("LANG".into(), "C".into());
        }
        utf8
    });
    let ctype_utf8 = ctype
        .as_ref()
        .map_or(lang_utf8, |name| uses_utf8(name, libc::LC_CTYPE_MASK));
    if ctype_utf8 != Some(true) {
        env.insert(
            "LC_CTYPE".into(),
            fallback_ctype([ctype.as_ref(), lang.as_ref(), None])?,
        );
    }
    #[cfg(target_os = "linux")]
    {
        let default = lang.filter(|_| lang_utf8.is_some());
        let effective = |category| variable(category).or_else(|| default.clone());
        let collate = effective("LC_COLLATE");
        if let Some(neutral) = neutral_utf8(collate.as_deref()) {
            // 部分 ls 实现用排序类别决定文件名是否转义。中性 UTF-8 仍按字节排序，
            // 只替换缺省或 POSIX 排序，显式的地区排序和其他类别继续独立生效。
            if matches!(collate.as_deref(), None | Some("C" | "POSIX")) {
                env.insert("LC_COLLATE".into(), neutral.into());
            }
            // uutils 将已存在的空 LC_ALL 也视为最高优先级。只有其他类别均为中性时，
            // 才能赋予全局中性值；否则继续由各地区类别决定日期、金额等格式。
            if inherited("LC_ALL").is_some()
                && (ctype_utf8 != Some(true) || is_neutral(effective("LC_CTYPE").as_deref()))
                && other_categories().all(|category| is_neutral(effective(category).as_deref()))
            {
                env.insert("LC_ALL".into(), neutral.into());
            }
        }
    }
    Ok(env)
}

#[cfg(target_os = "linux")]
fn neutral_utf8(original: Option<&str>) -> Option<&'static str> {
    if !is_neutral(original) {
        return None;
    }
    ["C.UTF-8", "C.utf8"]
        .into_iter()
        .find(|name| uses_utf8(name, POSIX_CATEGORIES) == Some(true))
}

#[cfg(target_os = "linux")]
fn is_neutral(name: Option<&str>) -> bool {
    matches!(name, None | Some("C" | "POSIX"))
        || name.is_some_and(|name| {
            name.eq_ignore_ascii_case("C.utf8") || name.eq_ignore_ascii_case("C.UTF-8")
        })
}

/// 首选系统的中性 UTF-8 字符分类；较旧系统可能只安装了某些地区的 UTF-8 版本。
fn fallback_ctype(preferences: [Option<&String>; 3]) -> Result<String, &'static str> {
    #[cfg(target_os = "macos")]
    let defaults = ["UTF-8", "C.UTF-8", "C.utf8"];
    #[cfg(target_os = "linux")]
    let defaults = ["C.UTF-8", "C.utf8", "UTF-8"];
    let region_locales = preferences.into_iter().flatten().filter_map(|name| {
        name.split(['.', '@'])
            .next()
            .filter(|s| !s.is_empty())
            .map(|region| format!("{region}.UTF-8"))
    });
    defaults
        .into_iter()
        .map(str::to_owned)
        .chain(region_locales)
        .chain(["en_US.UTF-8".into()])
        .find(|name| uses_utf8(name, libc::LC_CTYPE_MASK) == Some(true))
        .ok_or("系统没有可用的 UTF-8 字符区域设置，终端将使用原语言环境")
}

fn uses_utf8(name: &str, categories: libc::c_int) -> Option<bool> {
    let name = CString::new(name).ok()?;
    let locale = unsafe { libc::newlocale(categories, name.as_ptr(), ptr::null_mut()) };
    if locale.is_null() {
        return None;
    }
    let utf8 = is_utf8_locale(locale);
    unsafe { libc::freelocale(locale) };
    Some(utf8)
}

/// macOS 上 en_US 等别名没有编码后缀，nl_langinfo(CODESET) 也可能返回空串。
#[cfg(target_os = "macos")]
fn is_utf8_locale(locale: libc::locale_t) -> bool {
    unsafe extern "C" {
        fn mbstowcs_l(
            result: *mut libc::wchar_t,
            bytes: *const libc::c_char,
            capacity: usize,
            locale: libc::locale_t,
        ) -> usize;
    }
    let mut result = [0; 2];
    let count = unsafe { mbstowcs_l(result.as_mut_ptr(), c"中".as_ptr(), result.len(), locale) };
    count == 1 && result[0] == '中' as libc::wchar_t
}

/// glibc 和 musl 都可在局部 locale 上查询实际字符集，无需改动宿主线程的 locale。
#[cfg(target_os = "linux")]
fn is_utf8_locale(locale: libc::locale_t) -> bool {
    let name = unsafe { libc::nl_langinfo_l(libc::CODESET, locale) };
    if name.is_null() {
        return false;
    }
    let encoding = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
    encoding.eq_ignore_ascii_case(b"UTF-8") || encoding.eq_ignore_ascii_case(b"UTF8")
}
