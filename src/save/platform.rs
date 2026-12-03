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

/// 内部缓冲区只能由内核的安全描述符查询填充，保证偏移、类型和对齐均有效。
#[cfg(windows)]
pub(super) struct FileSecurity(Vec<u32>);

/// 读取卷支持的文件安全描述符，用于按原有所有者、组和 DACL 创建替换文件。
#[cfg(windows)]
pub(super) fn security_descriptor(original: &File) -> io::Result<FileSecurity> {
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
        return Ok(FileSecurity(Vec::new()));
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
    Ok(FileSecurity(descriptor))
}

/// 原件和临时文件的所有者、组、DACL 及其继承方式须相同，忽略 ACL 缓冲区的空余容量。
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileAccess<'a> {
    owner: &'a [u8],
    group: &'a [u8],
    entries: Option<(u8, &'a [u8])>,
    pub(super) protected: bool,
}

#[cfg(windows)]
impl<'a> FileAccess<'a> {
    /// 输入来自 GetKernelObjectSecurity，所有相对偏移和 ACL、SID 均由内核校验。
    pub(super) fn from_descriptor(descriptor: &'a FileSecurity) -> io::Result<Self> {
        use std::slice;
        use windows_sys::Win32::Security::{
            ACL, ACL_SIZE_INFORMATION, AclSizeInformation, GetAclInformation, GetLengthSid,
            SE_DACL_PRESENT, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR_RELATIVE,
        };
        let words = descriptor.0.as_slice();
        if size_of_val(words) < size_of::<SECURITY_DESCRIPTOR_RELATIVE>() {
            return Err(io::Error::other("缺少文件安全描述符"));
        }
        // GetKernelObjectSecurity 返回 DWORD 对齐的自相对描述符。借用的切片不超过原缓冲区的生命周期。
        let header = unsafe { &*words.as_ptr().cast::<SECURITY_DESCRIPTOR_RELATIVE>() };
        let bytes =
            unsafe { slice::from_raw_parts(words.as_ptr().cast::<u8>(), size_of_val(words)) };
        let sid = |offset: u32| {
            if offset == 0 {
                return &[][..];
            }
            let rest = &bytes[offset as usize..];
            let length = unsafe { GetLengthSid(rest.as_ptr().cast_mut().cast()) };
            &rest[..length as usize]
        };
        if header.Control & SE_DACL_PRESENT == 0 {
            return Err(io::Error::other("文件安全描述符缺少 DACL"));
        }
        let entries = if header.Dacl == 0 {
            None
        } else {
            let rest = &bytes[header.Dacl as usize..];
            let acl = rest.as_ptr().cast::<ACL>();
            let mut info = ACL_SIZE_INFORMATION::default();
            if unsafe {
                GetAclInformation(
                    acl,
                    (&raw mut info).cast(),
                    size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Some((
                unsafe { (*acl).AclRevision },
                &rest[size_of::<ACL>()..info.AclBytesInUse as usize],
            ))
        };
        Ok(Self {
            owner: sid(header.Owner),
            group: sid(header.Group),
            entries,
            protected: header.Control & SE_DACL_PROTECTED != 0,
        })
    }
}

/// 在同一文件对象上重开允许共享的句柄，保留身份或仅申请修复 DACL 所需的权限。
#[cfg(windows)]
fn reopen_for_security(file: &File, access: u32) -> io::Result<File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile},
    };
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// 权限匹配时无需 WRITE_DAC；需要恢复时只更改临时文件，无法精确保留就中止本次替换。
#[cfg(windows)]
pub(super) fn preserve_access(descriptor: &FileSecurity, file: &File) -> io::Result<()> {
    use std::{
        os::windows::io::AsRawHandle,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Security::{
            Authorization::{SE_FILE_OBJECT, SetSecurityInfo},
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
            PROTECTED_DACL_SECURITY_INFORMATION, UNPROTECTED_DACL_SECURITY_INFORMATION,
        },
        Storage::FileSystem::WRITE_DAC,
    };
    if descriptor.0.is_empty() {
        return Ok(());
    }
    let expected = FileAccess::from_descriptor(descriptor)?;
    let current = security_descriptor(file)?;
    let actual = FileAccess::from_descriptor(&current)?;
    if actual == expected {
        return Ok(());
    }
    if actual.owner != expected.owner || actual.group != expected.group {
        return Err(io::Error::other("临时文件的所有者或组与原件不同"));
    }
    let mut present = 0;
    let mut dacl = null_mut();
    let mut defaulted = 0;
    if unsafe {
        GetSecurityDescriptorDacl(
            descriptor.0.as_ptr().cast_mut().cast(),
            &mut present,
            &mut dacl,
            &mut defaulted,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if present == 0 {
        return Err(io::Error::other("文件安全描述符缺少 DACL"));
    }
    let protection = if expected.protected {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    };
    let writable = reopen_for_security(file, WRITE_DAC)?;
    // DACL 指针来自原件描述符；仅在原件本身使用空指针 DACL 时才允许同样的开放访问。
    let error = unsafe {
        SetSecurityInfo(
            writable.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | protection,
            null_mut(),
            null_mut(),
            dacl,
            null(),
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    if FileAccess::from_descriptor(&security_descriptor(file)?)? != expected {
        return Err(io::Error::other("无法保留原文件的 DACL 或继承状态"));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) struct SaveFileIdentities {
    original: same_file::Handle,
    temporary: same_file::Handle,
}

/// 创建受原件 DACL 限制的临时文件。返回的数据句柄关闭前，后续正文读写会被拒绝。
#[cfg(windows)]
fn create_output_guard(path: &Path, descriptor: &mut FileSecurity) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        READ_CONTROL,
    };
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.as_mut_ptr().cast(),
        bInheritHandle: 0,
    };
    let attributes = if descriptor.0.is_empty() {
        null()
    } else {
        &security
    };
    // Windows 的共享检查只计入数据或删除访问。请求读正文且不共享，直到完成首次 DACL 校验。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL,
            0,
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
}

/// 以原 ACL 安全创建临时文件并保留原件的命名数据流，返回可覆写默认数据流的句柄。
#[cfg(windows)]
pub(super) fn prepare_output(
    original: File,
    path: &Path,
    parent: &Path,
) -> io::Result<(File, TempPath, SaveFileIdentities)> {
    use std::fs::OpenOptions;
    use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, READ_CONTROL};
    let mut descriptor = security_descriptor(&original)?;
    let original_identity =
        same_file::Handle::from_file(reopen_for_security(&original, FILE_READ_ATTRIBUTES)?)?;
    drop(original);
    let temporary = tempfile::Builder::new()
        .prefix(".vast-")
        .make_in(parent, |name| create_output_guard(name, &mut descriptor))?;
    // 复制 NTFS 附加数据流、扩展属性和加密状态，再覆盖默认数据流。整个过程原件仍可读。
    let (guard, temp_path) = temporary.into_parts();
    let (output, temporary_identity) = (|| {
        preserve_access(&descriptor, &guard)?;
        // 先固定元数据句柄再释放排他数据句柄，随后 CopyFileEx 才能为同一临时文件打开写句柄。
        let shared_guard = reopen_for_security(&guard, FILE_READ_ATTRIBUTES | READ_CONTROL)?;
        drop(guard);
        std::fs::copy(path, &temp_path)?;
        let output = OpenOptions::new().read(true).write(true).open(&temp_path)?;
        let temporary_identity = same_file::Handle::from_file(shared_guard)?;
        if temporary_identity != same_file::Handle::from_file(output.try_clone()?)? {
            return Err(io::Error::other("The temporary save file was replaced"));
        }
        preserve_access(&descriptor, &output)?;
        output.set_len(0)?;
        Ok((output, temporary_identity))
    })()?;
    Ok((
        output,
        temp_path,
        SaveFileIdentities {
            original: original_identity,
            temporary: temporary_identity,
        },
    ))
}

#[cfg(windows)]
pub(super) fn replace(
    mut temporary: TempPath,
    destination: &Path,
    identities: SaveFileIdentities,
) -> io::Result<()> {
    let destination_file = same_file::Handle::from_file(File::open(destination)?)?;
    let ready_file = same_file::Handle::from_file(File::open(&temporary)?)?;
    if destination_file != identities.original || ready_file != identities.temporary {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "保存期间原文件或临时文件已被替换",
        ));
    }
    // ACL 变更通常不更新正文的修改时间；写入期间原件若收紧权限，不可提交旧授权的临时文件。
    let current = security_descriptor(destination_file.as_file())?;
    if !current.0.is_empty() {
        let ready = security_descriptor(ready_file.as_file())?;
        if FileAccess::from_descriptor(&current)? != FileAccess::from_descriptor(&ready)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "保存期间文件的访问权限已变化",
            ));
        }
    }
    // 源版本的读取句柄仍然有效。标准库在 Windows 上会按需采用允许替换已打开目标的重命名。
    std::fs::rename(&temporary, destination)?;
    temporary.disable_cleanup(true);
    Ok(())
}

#[cfg(all(windows, test))]
#[test]
fn temporary_file_blocks_data_opens_until_its_acl_is_verified() {
    use std::fs::{self, OpenOptions};
    use windows_sys::Win32::{
        Foundation::ERROR_SHARING_VIOLATION,
        Storage::FileSystem::{FILE_READ_ATTRIBUTES, READ_CONTROL},
    };

    let directory = tempfile::tempdir().unwrap();
    let original = tempfile::NamedTempFile::new_in(&directory).unwrap();
    let mut security = security_descriptor(original.as_file()).unwrap();
    let path = directory.path().join("临时文件");
    let guard = create_output_guard(&path, &mut security).unwrap();
    preserve_access(&security, &guard).unwrap();
    let metadata = reopen_for_security(&guard, FILE_READ_ATTRIBUTES | READ_CONTROL).unwrap();
    for open in [
        File::open(&path),
        OpenOptions::new().write(true).open(&path),
    ] {
        assert_eq!(
            open.unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
    }

    drop(guard);
    fs::write(&path, b"ready").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"ready");
    assert_eq!(metadata.metadata().unwrap().len(), 5);
}
