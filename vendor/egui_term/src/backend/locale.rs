//! 图形入口常常没有 LANG。ls 和交互式 Shell 需要可用的 UTF-8 字符分类才能识别中文。
use std::{collections::HashMap, ffi::CString, ptr};

const POSIX_CATEGORIES: libc::c_int = libc::LC_COLLATE_MASK
    | libc::LC_CTYPE_MASK
    | libc::LC_MESSAGES_MASK
    | libc::LC_MONETARY_MASK
    | libc::LC_NUMERIC_MASK
    | libc::LC_TIME_MASK;

/// 只返回子进程需要覆盖的变量，同时保留日期、数值、排序和消息语言。
pub(super) fn utf8_overrides() -> Result<HashMap<String, String>, &'static str> {
    let variable = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string_lossy().into_owned())
    };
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
            for category in [
                "LC_COLLATE",
                "LC_MESSAGES",
                "LC_MONETARY",
                "LC_NUMERIC",
                "LC_TIME",
            ] {
                env.insert(category.into(), all.clone());
            }
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            for category in [
                "LC_PAPER",
                "LC_NAME",
                "LC_ADDRESS",
                "LC_TELEPHONE",
                "LC_MEASUREMENT",
                "LC_IDENTIFICATION",
            ] {
                env.insert(category.into(), all.clone());
            }
            env.insert(
                "LC_CTYPE".into(),
                fallback_ctype([Some(all), ctype.as_ref(), lang.as_ref()])?,
            );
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
    Ok(env)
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
