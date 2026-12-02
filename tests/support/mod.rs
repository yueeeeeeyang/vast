use std::fs::File;

/// Windows 必须在扩展文件前显式启用稀疏属性，否则大偏移样本会占满磁盘。
#[cfg(windows)]
#[track_caller]
pub(crate) fn mark_sparse(file: &File) {
    use std::{io, os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE};

    let mut returned = 0;
    // 文件句柄在同步调用期间有效；不传输入缓冲区即设置稀疏属性。
    let success = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    assert_ne!(
        success,
        0,
        "无法创建稀疏测试文件：{}",
        io::Error::last_os_error()
    );
}

/// Unix 文件系统在扩展长度或越过文件末尾写入时自然保留空洞。
#[cfg(not(windows))]
pub(crate) fn mark_sparse(_file: &File) {}
