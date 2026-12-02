//! 各窗口进程共享一组空锁文件；操作系统在持有者退出时回收并发名额。

use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
};

pub(super) const MAX_DOWNLOADS: usize = 4;

/// 尝试占用当前用户的一个下载名额。保留文件句柄直到下载结束；全部占用时返回空值。
/// 缓存目录不可用或文件系统无法加锁时返回错误，避免失去跨窗口限制后继续下载。
pub(super) fn try_acquire() -> io::Result<Option<File>> {
    let cache = dirs::cache_dir().ok_or_else(|| io::Error::other("无法定位用户缓存目录"))?;
    try_acquire_in(&cache.join("Vast").join("remote-images"))
}

fn try_acquire_in(directory: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(directory)?;
    for slot in 0..MAX_DOWNLOADS {
        // 同一个槽必须始终使用同一个文件；删除再创建会使新窗口锁住另一个文件。
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(format!("download-{slot}.lock")))?;
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        process::{self, Command},
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn all_windows_share_the_limit_and_process_exit_releases_the_lock() {
        const CHILD_DIRECTORY: &str = "VAST_TEST_DOWNLOAD_SLOT_DIRECTORY";
        const CHILD_HOLDS_SLOT: i32 = 41;
        if let Some(directory) = env::var_os(CHILD_DIRECTORY) {
            let _last_slot = try_acquire_in(Path::new(&directory)).unwrap().unwrap();
            assert!(try_acquire_in(Path::new(&directory)).unwrap().is_none());
            // 直接退出不运行 Rust 析构，验证窗口崩溃也不会永久占用名额。
            process::exit(CHILD_HOLDS_SLOT);
        }

        let cache = tempfile::tempdir().unwrap();
        let directory = cache.path().join("remote-images");
        let mut held: Vec<_> = (0..MAX_DOWNLOADS)
            .map(|_| try_acquire_in(&directory).unwrap().unwrap())
            .collect();
        assert!(try_acquire_in(&directory).unwrap().is_none());
        drop(held.pop().unwrap());

        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap()])
            .env(CHILD_DIRECTORY, &directory)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(CHILD_HOLDS_SLOT));
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("子进程获取下载名额超时");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _released_slot = try_acquire_in(&directory).unwrap().unwrap();
        assert!(try_acquire_in(&directory).unwrap().is_none());
    }

    #[test]
    fn unusable_slot_directory_reports_an_error() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(try_acquire_in(file.path()).is_err());
    }
}
