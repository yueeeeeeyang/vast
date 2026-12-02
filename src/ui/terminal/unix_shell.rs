//! 交互式 Shell 在真正执行命令时报告标题；不改变用户文件和显式启动的程序。
use super::BackendSettings;
use std::{
    env,
    ffi::{CStr, OsStr, OsString},
    fs, io,
    mem::MaybeUninit,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    ptr,
};
use tempfile::TempDir;

const ZSH_ENV: &str = include_str!("hooks/zshenv");
const FISH_PREEXEC: &str = include_str!("hooks/command.fish");

/// 选择本机交互 Shell 的参数及仅本次会话可见的启动文件。
pub(super) fn interactive_settings() -> io::Result<(BackendSettings, Option<TempDir>)> {
    let shell = env::var("SHELL").ok().filter(|value| !value.is_empty());
    let program = match &shell {
        Some(name) => PathBuf::from(name),
        None => account_shell()?,
    };
    // 未显式设置 SHELL 时仍由原生后端启动账户 Shell（macOS 使用 login 保留登录会话）。
    let args = if cfg!(target_os = "macos") && shell.is_some() {
        vec!["-l".into()]
    } else {
        Vec::new()
    };
    let mut settings = BackendSettings {
        shell,
        args,
        ..Default::default()
    };
    let files = match program.file_name().and_then(OsStr::to_str) {
        Some("zsh") => Some(configure_zsh(
            &mut settings,
            env::var_os("ZDOTDIR").as_deref(),
        )?),
        Some("fish") if settings.shell.is_some() => {
            settings
                .args
                .extend(["-C".to_owned(), FISH_PREEXEC.to_owned()]);
            None
        }
        Some("fish") => Some(configure_default_fish(
            &mut settings,
            &program,
            env::var_os("XDG_DATA_DIRS").as_deref(),
        )?),
        Some("bash") => {
            super::bash::configure(&mut settings.env);
            None
        }
        _ => None,
    };
    Ok((settings, files))
}

/// 查询账户中实际使用的 Shell，只用于选择钩子，保留后端现有的登录和目录跟踪。
fn account_shell() -> io::Result<PathBuf> {
    let size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) }.max(1024) as usize;
    let mut buffer = vec![0u8; size];
    loop {
        let mut entry = MaybeUninit::<libc::passwd>::uninit();
        let mut result = ptr::null_mut();
        let error = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if error == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
        if result.is_null() || unsafe { (*result).pw_shell.is_null() } {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "无法取得账户 Shell",
            ));
        }
        let name = unsafe { CStr::from_ptr((*result).pw_shell) };
        return Ok(OsString::from_vec(name.to_bytes().to_vec()).into());
    }
}

/// Shell 将执行此目录里的代码，创建时即禁止其他用户写入。
fn startup_directory() -> io::Result<TempDir> {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
}

fn configure_zsh(settings: &mut BackendSettings, original: Option<&OsStr>) -> io::Result<TempDir> {
    let files = startup_directory()?;
    fs::write(files.path().join(".zshenv"), ZSH_ENV)?;
    if let Some(original) = original {
        // NUL 作为终止符可以逐字节还原带空格、换行或非 UTF-8 的用户目录。
        let mut bytes = original.as_bytes().to_owned();
        bytes.push(0);
        fs::write(files.path().join("original-zdotdir"), bytes)?;
    }
    settings
        .env
        .insert("ZDOTDIR".into(), unicode_path(files.path())?.into());
    Ok(files)
}

fn unicode_path(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "终端配置目录不能表示为 UTF-8"))
}

/// 账户默认 fish 由原生 login 启动，不能传 -C；通过 fish 的 vendor_conf.d 注入同一钩子。
fn configure_default_fish(
    settings: &mut BackendSettings,
    program: &Path,
    original: Option<&OsStr>,
) -> io::Result<TempDir> {
    let files = startup_directory()?;
    let snippets = files.path().join("fish/vendor_conf.d");
    fs::create_dir_all(&snippets)?;
    let previous_paths = original.unwrap_or_default();
    let mut paths = vec![files.path().to_owned()];
    if previous_paths.is_empty() {
        if let Some(prefix) = program.parent().and_then(Path::parent) {
            paths.push(prefix.join("share"));
        }
        paths.extend([
            PathBuf::from("/usr/local/share"),
            PathBuf::from("/usr/share"),
        ]);
    } else {
        paths.extend(env::split_paths(previous_paths));
    }
    let joined = env::join_paths(paths).map_err(io::Error::other)?;
    let joined = unicode_path(Path::new(&joined))?;
    for name in ["XDG_DATA_DIRS", "VAST_FISH_STARTUP_DIRS"] {
        settings.env.insert(name.into(), joined.into());
    }
    let restore = if let Some(original) = original {
        settings.env.insert(
            "VAST_FISH_XDG_DATA_DIRS".into(),
            unicode_path(Path::new(original))?.into(),
        );
        "set -gx XDG_DATA_DIRS \"$VAST_FISH_XDG_DATA_DIRS\""
    } else {
        "set -eg XDG_DATA_DIRS"
    };
    // fish 先执行用户的 conf.d；如果用户已更改搜索路径，保留其设置。
    fs::write(
        snippets.join("vast-command.fish"),
        format!(
            r#"if test "$XDG_DATA_DIRS" = "$VAST_FISH_STARTUP_DIRS"
    {restore}
end
set -eg VAST_FISH_STARTUP_DIRS
set -eg VAST_FISH_XDG_DATA_DIRS
{FISH_PREEXEC}"#
        ),
    )?;
    Ok(files)
}

#[cfg(test)]
mod tests;
