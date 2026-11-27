use std::fs::File;
use std::{io, path::Path};
use tempfile::TempPath;

/// 替换后的文件沿用原文件的访问权限。无法保留权限时在提交前返回错误。
#[cfg(unix)]
pub(super) fn permissions(original: &File, output: &File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
    let old = original.metadata()?;
    let new = output.metadata()?;
    if old.uid() != new.uid() || old.gid() != new.gid() {
        fchown(output, Some(old.uid()), Some(old.gid()))?;
    }
    output.set_permissions(std::fs::Permissions::from_mode(old.mode() & 0o1777))?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // 两个描述符在整个调用期间均有效；只复制 ACL 与扩展属性，保留新正文和修改时间。
        let result = unsafe {
            libc::fcopyfile(
                original.as_raw_fd(),
                output.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::{
            fs::{XattrFlags, fgetxattr, flistxattr, fremovexattr, fsetxattr},
            io::Errno,
        };
        let name = c"system.posix_acl_access";
        // Linux 单个扩展属性上限为 64 KiB。原文件没有 ACL 时也须移除目录继承来的 ACL。
        let mut value = vec![0; 64 * 1024];
        match fgetxattr(original, name, value.as_mut_slice()) {
            Ok(length) => fsetxattr(output, name, &value[..length], XattrFlags::empty())?,
            Err(Errno::NODATA) => match fremovexattr(output, name) {
                Ok(()) | Err(Errno::NODATA) => {}
                Err(error) => return Err(error.into()),
            },
            Err(Errno::NOTSUP) => {}
            Err(error) => return Err(error.into()),
        }
        let mut names = vec![0; value.len()];
        let length = match flistxattr(original, names.as_mut_slice()) {
            Ok(length) => length,
            Err(Errno::NOTSUP) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for name in names[..length].split(|byte| *byte == 0) {
            // 用户标签和强制访问控制标签随文件保留。改写过的正文不能继承可执行文件能力或内容签名。
            let is_label = matches!(name, b"security.selinux" | b"security.SMACK64");
            if name.starts_with(b"user.") || is_label {
                let count = fgetxattr(original, name, value.as_mut_slice())?;
                if is_label {
                    let mut current = vec![0; value.len()];
                    match fgetxattr(output, name, current.as_mut_slice()) {
                        Ok(n) if current[..n] == value[..count] => continue,
                        Ok(_) | Err(Errno::NODATA) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                fsetxattr(output, name, &value[..count], XattrFlags::empty())?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn replace(temporary: TempPath, destination: &Path) -> io::Result<()> {
    temporary.persist(destination).map_err(|error| error.error)
}

/// 读取卷支持的文件安全描述符，用于按原有所有者、组和 DACL 创建替换文件。
#[cfg(windows)]
pub(super) fn security_descriptor(original: &File) -> io::Result<Vec<u32>> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
        OWNER_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    let mut flags = 0;
    // FAT/exFAT 没有文件级 ACL。在支持 ACL 的卷上，临时文件从创建时就应用原件的访问范围。
    let volume = unsafe {
        GetVolumeInformationByHandleW(
            original.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    if volume == 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Ok(Vec::new());
    }
    let access =
        OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut bytes = 0;
    // 第一次查询只取得长度，第二次传入 DWORD 对齐的自相对安全描述符缓冲区。
    let probe = unsafe {
        GetKernelObjectSecurity(original.as_raw_handle(), access, null_mut(), 0, &mut bytes)
    };
    if probe == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(error);
        }
    }
    let mut descriptor = vec![0u32; (bytes as usize).div_ceil(size_of::<u32>())];
    let ok = unsafe {
        GetKernelObjectSecurity(
            original.as_raw_handle(),
            access,
            descriptor.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(descriptor)
}

/// 以原 ACL 安全创建临时文件并保留原件的命名数据流，返回可覆写默认数据流的句柄。
#[cfg(windows)]
pub(super) fn prepare_output(
    original: File,
    path: &Path,
    parent: &Path,
) -> io::Result<(File, TempPath)> {
    use std::fs::OpenOptions;
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let mut descriptor = security_descriptor(&original)?;
    drop(original);
    let temporary = tempfile::Builder::new()
        .prefix(".vast-")
        .make_in(parent, |name| {
            let wide = name
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>();
            let security = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.as_mut_ptr().cast(),
                bInheritHandle: 0,
            };
            let attributes = if descriptor.is_empty() {
                null()
            } else {
                &security
            };
            // 保留新文件标识，不请求数据访问，以便 CopyFileEx 随后取得自己的写句柄。
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_READ_ATTRIBUTES,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    attributes,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(unsafe { File::from_raw_handle(handle) })
        })?;
    // 复制 NTFS 附加数据流、扩展属性和加密状态，再覆盖默认数据流。整个过程原件仍可读。
    let (guard, temp_path) = temporary.into_parts();
    let output = (|| {
        std::fs::copy(path, &temp_path)?;
        let output = OpenOptions::new().read(true).write(true).open(&temp_path)?;
        if same_file::Handle::from_file(guard)?
            != same_file::Handle::from_file(output.try_clone()?)?
        {
            return Err(io::Error::other("The temporary save file was replaced"));
        }
        output.set_len(0)?;
        Ok(output)
    })()?;
    Ok((output, temp_path))
}

#[cfg(windows)]
pub(super) fn replace(mut temporary: TempPath, destination: &Path) -> io::Result<()> {
    // 源版本的读取句柄仍然有效。标准库在 Windows 上会按需采用允许替换已打开目标的重命名。
    std::fs::rename(&temporary, destination)?;
    temporary.disable_cleanup(true);
    Ok(())
}
