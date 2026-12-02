//! 在工作进程内还原用户选中的类及同目录的内部类。

use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::Arc,
};

use jcdc_classfile::{ParsedAttribute, parse_classfile, parse_specialized_attribute};
use jcdc_decompiler::{ClassOptions, ClassPool, PoolClass, decompile_class};

const MAX_CLASS_BYTES: usize = 16 * 1024 * 1024;
const MAX_FAMILY_BYTES: usize = 32 * 1024 * 1024;
const MAX_COMPANIONS: usize = 256;
pub(super) const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;

/// 将字节码还原为 UTF-8 Java 源码写入输出。缺失的内部类允许单独分发；文件损坏、超限或写出失败时返回错误。
pub(super) fn render(path: &Path, mut out: impl Write) -> io::Result<()> {
    let pool = ClassPool::new();
    let mut remaining = MAX_FAMILY_BYTES;
    // 通过别处的符号链接打开时，关联文件仍属于真实字节码所在的目录。
    let path = path.canonicalize()?;
    let root = load_class(&path, None, &pool, &mut remaining)?;
    let prefix = format!("{}$", root.internal_name);
    let mut visited = HashSet::new();
    let mut pending = Vec::new();
    collect_members(&root, &prefix, &mut visited, &mut pending)?;
    let mut missing = 0;
    while let Some(name) = pending.pop() {
        let filename = name.rsplit('/').next().unwrap_or(&name);
        let sibling = path.with_file_name(format!("{filename}.class"));
        match load_class(&sibling, Some(&name), &pool, &mut remaining) {
            Ok(class) => collect_members(&class, &prefix, &mut visited, &mut pending)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing += 1,
            Err(error) => return Err(error),
        }
    }
    let source = decompile_class(&root, &pool, &ClassOptions::default())
        .map_err(|error| io::Error::other(format!("无法还原 Java 源码：{error}")))?;
    let note = if missing > 0 {
        format!("// 缺少 {missing} 个内部类文件，仅显示可还原的源码。\n")
    } else {
        String::new()
    };
    if source.len().saturating_add(note.len()) > MAX_SOURCE_BYTES {
        return Err(io::Error::other("反编译结果超过 32 MiB 上限"));
    }
    out.write_all(note.as_bytes())?;
    out.write_all(source.as_bytes())
}

/// 仅读取普通文件。用户指定的路径可为链接，从不允许字节码指定的同伴文件跟随链接。
fn open_class(path: &Path, companion: bool) -> io::Result<(File, u64)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "macos")]
        let (nonblock, nofollow) = (libc::O_NONBLOCK, libc::O_NOFOLLOW);
        #[cfg(target_os = "linux")]
        let (nonblock, nofollow) = (
            rustix::fs::OFlags::NONBLOCK.bits() as i32,
            rustix::fs::OFlags::NOFOLLOW.bits() as i32,
        );
        // 先阻止 FIFO 在打开阶段等待，再用同一个描述符核对文件类型。
        options.custom_flags(nonblock | if companion { nofollow } else { 0 });
    }
    #[cfg(windows)]
    if companion {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(windows)]
    if companion {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("内部类文件不能是重解析点"));
        }
    }
    if !metadata.is_file() {
        return Err(io::Error::other("只支持普通 Java 类文件"));
    }
    Ok((file, metadata.len()))
}

/// 校验完整文件与常量池中的类名后再放入当前类池，防止误用同名的其他类。
fn load_class(
    path: &Path,
    expected: Option<&str>,
    pool: &ClassPool,
    remaining: &mut usize,
) -> io::Result<Arc<PoolClass>> {
    let (file, len) = open_class(path, expected.is_some())?;
    let limit = MAX_CLASS_BYTES.min(*remaining);
    let size_error = || io::Error::other("单个类超过 16 MiB 或关联类总大小超过 32 MiB");
    if len > limit as u64 {
        return Err(size_error());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(size_error());
    }
    *remaining -= bytes.len();
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    if !bytes.starts_with(&[0xCA, 0xFE, 0xBA, 0xBE]) {
        return Err(invalid("文件缺少 Java class 魔数 CAFEBABE"));
    }
    let (trailing, parsed) = parse_classfile(&bytes).map_err(|_| invalid("类文件损坏或已截断"))?;
    if !trailing.is_empty() || parsed.major_version < 45 {
        return Err(invalid("类文件版本或结构无效"));
    }
    let name = parsed
        .this_class_name()
        .ok_or_else(|| invalid("类名索引无效"))?;
    if expected.is_some_and(|expected| expected != name) {
        return Err(invalid("内部类文件与其声明的类名不符"));
    }
    let name = name.to_owned();
    drop(parsed);
    pool.insert_bytes(&name, &bytes)
        .map_err(|_| invalid("无法解析类文件"))
}

/// 只从嵌套属性收集选中类的后代，避免按包名遍历磁盘或加载正文中引用的第三方类。
fn collect_members(
    class: &PoolClass,
    prefix: &str,
    visited: &mut HashSet<String>,
    pending: &mut Vec<String>,
) -> io::Result<()> {
    let mut visit = |index| -> io::Result<()> {
        let name = class.class_name(index).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "内部类属性中的类名索引无效")
        })?;
        let Some(suffix) = name.strip_prefix(prefix) else {
            return Ok(());
        };
        if suffix.contains('/') {
            return Ok(());
        }
        let filename = name.rsplit('/').next().unwrap_or(name);
        if suffix.is_empty()
            || filename
                .chars()
                .any(|c| c.is_control() || ".;[\\:<>|\"?*".contains(c))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "内部类文件名无效",
            ));
        }
        if visited.insert(name.to_owned()) {
            if visited.len() > MAX_COMPANIONS {
                return Err(io::Error::other("关联内部类超过 256 个上限"));
            }
            pending.push(name.to_owned());
        }
        Ok(())
    };
    for attribute in &class.cf.attributes {
        if !matches!(
            class.utf8(attribute.attribute_name_index),
            Some("NestMembers" | "InnerClasses")
        ) {
            continue;
        }
        match parse_specialized_attribute(attribute, &class.cf.constant_pool) {
            ParsedAttribute::NestMembers(members) => {
                for index in members.classes {
                    visit(index)?;
                }
            }
            ParsedAttribute::InnerClasses(inner) => {
                for member in inner.classes {
                    visit(member.inner_class_info_index)?;
                }
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "内部类属性损坏")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const OUTER: &[u8] = include_bytes!("../../tests/fixtures/java_class/Threshold.class");
    const INNER: &[u8] = include_bytes!("../../tests/fixtures/java_class/Threshold$Label.class");

    #[test]
    fn loads_declared_siblings_and_reports_missing_ones() {
        let directory = tempfile::tempdir().unwrap();
        let outer = directory.path().join("renamed.CLASS");
        let inner = directory.path().join("Threshold$Label.class");
        fs::write(&outer, OUTER).unwrap();
        fs::write(&inner, INNER).unwrap();
        fs::write(
            directory.path().join("Threshold$Unrelated.class"),
            b"invalid",
        )
        .unwrap();
        let preview = |path: &Path| {
            let mut source = Vec::new();
            render(path, &mut source).unwrap();
            String::from_utf8(source).unwrap()
        };
        let source = preview(&outer);
        assert!(source.contains("class Label") && source.contains("合格"));
        assert!(preview(&inner).contains("合格"));
        fs::remove_file(&inner).unwrap();
        let incomplete = preview(&outer);
        assert!(incomplete.contains("缺少 1 个内部类文件"));
        assert!(incomplete.contains("atLeast") && !incomplete.contains("class Label"));
    }

    #[test]
    fn rejects_invalid_truncated_trailing_and_mismatched_classes_without_source() {
        let directory = tempfile::tempdir().unwrap();
        let outer = directory.path().join("Threshold.class");
        for bytes in [
            b"unrelated".to_vec(),
            OUTER[..12].to_vec(),
            [OUTER, &[0]].concat(),
        ] {
            fs::write(&outer, bytes).unwrap();
            let mut output = Vec::new();
            assert_eq!(
                render(&outer, &mut output).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(output.is_empty());
        }
        fs::write(&outer, OUTER).unwrap();
        fs::write(directory.path().join("Threshold$Label.class"), OUTER).unwrap();
        assert_eq!(
            render(&outer, io::sink()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn rejects_oversize_inputs_before_parsing_and_propagates_write_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Class.class");
        File::create(&path)
            .unwrap()
            .set_len(MAX_CLASS_BYTES as u64 + 1)
            .unwrap();
        assert!(
            render(&path, io::sink())
                .unwrap_err()
                .to_string()
                .contains("16 MiB")
        );
        fs::write(&path, INNER).unwrap();
        assert!(load_class(&path, None, &ClassPool::new(), &mut (INNER.len() - 1)).is_err());
        assert_eq!(
            render(&path, &mut [0_u8; 1][..]).unwrap_err().kind(),
            io::ErrorKind::WriteZero
        );
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_symlink_resolves_members_next_to_the_real_class() {
        let directory = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        let outer = directory.path().join("Threshold.class");
        fs::write(&outer, OUTER).unwrap();
        fs::write(directory.path().join("Threshold$Label.class"), INNER).unwrap();
        let link = links.path().join("link.CLASS");
        std::os::unix::fs::symlink(outer, &link).unwrap();
        let mut output = Vec::new();
        render(&link, &mut output).unwrap();
        assert!(String::from_utf8(output).unwrap().contains("class Label"));
    }

    #[cfg(unix)]
    #[test]
    fn metadata_cannot_follow_a_sibling_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outer = directory.path().join("Threshold.class");
        let target = outside.path().join("Threshold$Label.class");
        fs::write(&outer, OUTER).unwrap();
        fs::write(&target, INNER).unwrap();
        std::os::unix::fs::symlink(target, directory.path().join("Threshold$Label.class")).unwrap();
        assert!(render(&outer, io::sink()).is_err());
    }
}
