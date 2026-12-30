// ============================================================================
// 目录联接（junction）读写
//
// 为什么用目录联接而不是符号链接：junction 由文件系统在本地路径层透明重定向，
// 不需要管理员权限、不依赖开发者模式；QQ / 微信仍按原路径读写，感知不到数据已经
// 搬到别的磁盘，注册表里的数据目录也不需要改动。
// 映射建立在原位置，指向迁移后的新目录。
// ============================================================================

use std::path::{Path, PathBuf};

/// FILE_ATTRIBUTE_REPARSE_POINT：重解析点标记，junction / 符号链接 / 云占位文件都带它。
#[cfg(target_os = "windows")]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 路径本身是否带重解析点（目录联接、符号链接等）。
pub fn is_reparse_point(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .map(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
    }
}

/// 读取目录联接 / 符号链接指向的目标；普通目录、读取失败都返回 None。
pub fn link_target(path: &Path) -> Option<PathBuf> {
    if !is_reparse_point(path) {
        return None;
    }
    std::fs::read_link(path).ok()
}

/// 两个路径是否指向同一位置：统一分隔符、去掉 verbatim 前缀与尾部 `\` 后忽略大小写比较。
pub fn paths_equal(left: &Path, right: &Path) -> bool {
    comparable_key(left) == comparable_key(right)
}

/// 路径比较用的归一化键（导出给映射状态判断、去重使用）。
pub fn comparable_key(path: &Path) -> String {
    let replaced = path.to_string_lossy().replace('/', "\\");
    let stripped = if let Some(rest) = replaced.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{}", rest)
    } else if let Some(rest) = replaced.strip_prefix("\\\\?\\") {
        rest.to_string()
    } else if let Some(rest) = replaced.strip_prefix("\\??\\") {
        rest.to_string()
    } else {
        replaced
    };
    let mut normalized = stripped.to_lowercase();
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    normalized
}

/// 在原位置建立指向新目录的目录联接。
///
/// `link` 必须是调用方新建的空目录（或调用方刚移走的原位置），本函数不负责创建它。
#[cfg(target_os = "windows")]
pub fn create_junction(link: &Path, target: &Path) -> Result<(), String> {
    windows_impl::create(link, target)
}

#[cfg(not(target_os = "windows"))]
pub fn create_junction(link: &Path, target: &Path) -> Result<(), String> {
    let _ = (link, target);
    Err("目录映射仅支持 Windows 系统".to_string())
}

/// 只移除映射本身，不触碰映射指向的数据。
pub fn remove_link(link: &Path) -> Result<(), String> {
    if !is_reparse_point(link) {
        return Err(format!("不是目录映射，拒绝按链接移除: {}", link.display()));
    }
    #[cfg(target_os = "windows")]
    {
        // RemoveDirectoryW 对 junction 只删除重解析点本身，不会进入目标目录删数据。
        std::fs::remove_dir(link)
            .map_err(|error| format!("移除目录映射失败 {}: {}", link.display(), error))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::fs::remove_dir(link)
            .or_else(|_| std::fs::remove_file(link))
            .map_err(|error| format!("移除目录映射失败 {}: {}", link.display(), error))
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::{is_reparse_point, link_target, paths_equal};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use winapi::um::fileapi::{CreateFileW, OPEN_EXISTING};
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::ioapiset::DeviceIoControl;
    use winapi::um::winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    use winapi::um::winnt::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_WRITE,
    };

    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA0000003;
    /// CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41, METHOD_BUFFERED, FILE_ANY_ACCESS)
    const FSCTL_SET_REPARSE_POINT: u32 = 0x000900A4;
    /// REPARSE_DATA_BUFFER 公共头：ReparseTag + ReparseDataLength + Reserved。
    const REPARSE_HEADER_BYTES: usize = 8;
    /// 挂载点重解析数据固定头：替换名偏移/长度、打印名偏移/长度（4 个 u16）。
    const MOUNT_POINT_HEADER_BYTES: usize = 8;

    fn wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn create(link: &Path, target: &Path) -> Result<(), String> {
        if is_reparse_point(link) {
            return Err(format!("原位置已经是重解析点: {}", link.display()));
        }
        // 目标是数据真正所在位置：必须是已存在的目录，否则映射会指向空处。
        if !target.is_dir() {
            return Err(format!("映射目标不存在或不是目录: {}", target.display()));
        }
        // 原目录已移走（迁移）或被清理（修复）时，由本函数创建空的挂载点目录。
        if !link.exists() {
            std::fs::create_dir(link)
                .map_err(|error| format!("创建映射挂载点失败 {}: {}", link.display(), error))?;
        } else if !link.is_dir() {
            return Err(format!("映射挂载点已存在但不是目录: {}", link.display()));
        }

        // 替换名必须使用 NT 对象路径形式 \??\X:\...；打印名用普通路径供资源管理器展示。
        let target_text = target.to_string_lossy();
        let substitute: Vec<u16> = OsStr::new(&format!("\\??\\{}", target_text))
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let print_name: Vec<u16> = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let substitute_bytes = substitute.len() * 2;
        let print_bytes = print_name.len() * 2;
        let data_length = MOUNT_POINT_HEADER_BYTES + substitute_bytes + print_bytes;
        if data_length > u16::MAX as usize {
            return Err("目录路径过长，无法建立映射".to_string());
        }
        let total_length = REPARSE_HEADER_BYTES + data_length;
        let mut buffer = vec![0u8; total_length];

        // REPARSE_DATA_BUFFER: ReparseTag(4) + ReparseDataLength(2) + Reserved(2)
        buffer[0..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buffer[4..6].copy_from_slice(&(data_length as u16).to_le_bytes());
        // 6..8 保留为 0
        // MountPointReparseBuffer: SubstituteNameOffset(2) / Length(2) / PrintNameOffset(2) / Length(2)
        buffer[8..10].copy_from_slice(&0u16.to_le_bytes());
        buffer[10..12].copy_from_slice(&(substitute_bytes as u16).to_le_bytes());
        buffer[12..14].copy_from_slice(&(substitute_bytes as u16).to_le_bytes());
        buffer[14..16].copy_from_slice(&(print_bytes as u16).to_le_bytes());

        let mut offset = REPARSE_HEADER_BYTES + MOUNT_POINT_HEADER_BYTES;
        for unit in substitute.iter().chain(print_name.iter()) {
            buffer[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
            offset += 2;
        }

        let link_wide = wide_null(link.as_os_str());
        let mut returned = 0u32;
        // SAFETY: 两段缓冲区在调用期间均有效；link_wide 以 NUL 结尾，句柄在返回前关闭。
        unsafe {
            let handle = CreateFileW(
                link_wide.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(format!(
                    "打开映射目录失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let succeeded = DeviceIoControl(
                handle,
                FSCTL_SET_REPARSE_POINT,
                buffer.as_mut_ptr() as *mut _,
                buffer.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let error = std::io::Error::last_os_error();
            CloseHandle(handle);
            if succeeded == 0 {
                return Err(format!("写入目录映射失败: {}", error));
            }
        }

        // 建立后再读回校验，避免"写入成功但指向不对"留下半成品映射。
        match link_target(link) {
            Some(actual) if paths_equal(&actual, target) => Ok(()),
            _ => Err("目录映射已写入但读回校验失败".to_string()),
        }
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn creates_reads_and_removes_junction_without_touching_target() {
        let root = std::env::temp_dir().join(format!(
            "lightc-junction-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let target = root.join("target");
        let link = root.join("link");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("data.txt"), b"hello").unwrap();
        fs::create_dir(&link).unwrap();

        create_junction(&link, &target).expect("创建目录联接失败");
        assert!(is_reparse_point(&link));
        assert!(paths_equal(&link_target(&link).expect("读取联接目标失败"), &target));
        // 通过联接读取数据
        assert_eq!(fs::read(link.join("data.txt")).unwrap(), b"hello");

        // 再建一次应被拒绝（原位置已经是重解析点）
        assert!(create_junction(&link, &target).is_err());

        remove_link(&link).expect("移除目录联接失败");
        assert!(!link.exists());
        // 目标数据必须完好
        assert_eq!(fs::read(target.join("data.txt")).unwrap(), b"hello");
        // 普通目录拒绝按链接移除
        assert!(remove_link(&target).is_err());

        let _ = fs::remove_dir_all(root);
    }
}
