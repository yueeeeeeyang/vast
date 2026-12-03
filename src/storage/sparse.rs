//! Windows 对普通写入的全零缓冲仍分配磁盘空间。只对已标为稀疏的源跳过文件系统确认的空洞。
use super::Source;
use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    os::windows::{fs::MetadataExt, io::AsRawHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_FUNCTION, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED},
    Storage::FileSystem::FILE_ATTRIBUTE_SPARSE_FILE,
    System::{
        IO::DeviceIoControl,
        Ioctl::{FILE_ALLOCATED_RANGE_BUFFER, FSCTL_QUERY_ALLOCATED_RANGES, FSCTL_SET_SPARSE},
    },
};

fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|n| n as u32),
        Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)
    )
}

/// 目标卷不支持稀疏文件时返回 false，调用者仍可逐块复制。权限与设备错误原样返回。
pub(super) fn copy_if_sparse(
    source: &Source,
    writer: &mut BufWriter<&File>,
    block: &mut [u8],
) -> io::Result<bool> {
    if source.file.metadata()?.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE == 0 {
        return Ok(false);
    }
    let mut returned = 0;
    // 目标是本次保存独占的空临时文件，无输入缓冲即设置稀疏属性。
    let set = unsafe {
        DeviceIoControl(
            writer.get_ref().as_raw_handle(),
            FSCTL_SET_SPARSE,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if set == 0 {
        let error = io::Error::last_os_error();
        return if unsupported(&error) {
            Ok(false)
        } else {
            Err(error)
        };
    }
    let mut cursor = 0;
    let mut ranges = [FILE_ALLOCATED_RANGE_BUFFER::default(); 32];
    while cursor < source.length {
        let query = FILE_ALLOCATED_RANGE_BUFFER {
            FileOffset: cursor as i64,
            Length: (source.length - cursor) as i64,
        };
        // 查询打开时的源句柄；固定输出缓冲满时，从最后一个已复制的范围继续。
        let success = unsafe {
            DeviceIoControl(
                source.file.as_raw_handle(),
                FSCTL_QUERY_ALLOCATED_RANGES,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                ranges.as_mut_ptr().cast(),
                size_of_val(&ranges) as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if success == 0 {
            let error = io::Error::last_os_error();
            if unsupported(&error) {
                writer.seek(SeekFrom::Start(cursor))?;
                source.copy_range(cursor..source.length, writer, block)?;
                break;
            }
            if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) || returned == 0 {
                return Err(error);
            }
        }
        let returned = returned as usize;
        if returned > size_of_val(&ranges)
            || !returned.is_multiple_of(size_of::<FILE_ALLOCATED_RANGE_BUFFER>())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "稀疏文件的已分配范围列表不完整",
            ));
        }
        let count = returned / size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
        for range in &ranges[..count] {
            // 文件系统可向簇边界取整，不能让最后一段越过固定快照的 EOF。
            let start = cursor.max(range.FileOffset as u64);
            let end = source
                .length
                .min(range.FileOffset.saturating_add(range.Length) as u64);
            if range.FileOffset < 0 || range.Length <= 0 || start >= end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "稀疏文件的已分配范围未向前推进",
                ));
            }
            writer.seek(SeekFrom::Start(start))?;
            source.copy_range(start..end, writer, block)?;
            cursor = end;
        }
        if success != 0 {
            break;
        }
    }
    writer.flush()?;
    // 尾部或整个文件都可能是空洞，逻辑长度不能由最后一次写入决定。
    writer.get_ref().set_len(source.length)?;
    Ok(true)
}
