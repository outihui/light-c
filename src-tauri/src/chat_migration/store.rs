// ============================================================================
// 聊天记录迁移映射存储
//
// 文件放在 LightC 数据目录下，随自定义数据目录一起迁移（见 data_dir.rs 白名单）。
// 一条记录 = 一个原位置（目录联接）→ 一个迁移后的真实目录。
// ============================================================================

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// 映射文件，与 `big_file_exclusions.json` 同级存放在数据目录。
const STORE_FILE_NAME: &str = "chat_migration_mappings.json";
const STORE_SCHEMA_VERSION: u32 = 1;

/// 串行化读改写，避免连续操作时两次写入互相覆盖。
static STORE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// 一次迁移的持久记录（原路径 → 新路径）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMigrationMapping {
    /// 由原路径归一化得到的稳定 ID，前后端用它定位记录。
    pub id: String,
    /// `wechat` / `qq`
    pub app: String,
    pub original_path: String,
    pub target_path: String,
    pub created_at: String,
    pub size_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default)]
    mappings: Vec<ChatMigrationMapping>,
}

fn default_schema_version() -> u32 {
    STORE_SCHEMA_VERSION
}

pub fn store_path() -> PathBuf {
    crate::data_dir::get_data_dir().join(STORE_FILE_NAME)
}

/// 读取全部映射。文件缺失视为空；内容损坏返回 Err，由调用方上报而不是悄悄覆盖。
pub fn load_mappings() -> Result<Vec<ChatMigrationMapping>, String> {
    load_from(&store_path())
}

/// 写入（或替换同 ID 的）一条映射。
pub fn save_mapping(mapping: ChatMigrationMapping) -> Result<(), String> {
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "聊天记录迁移映射锁定失败".to_string())?;
    let path = store_path();
    let mut mappings = load_from(&path)?;
    if let Some(existing) = mappings.iter_mut().find(|item| item.id == mapping.id) {
        *existing = mapping;
    } else {
        mappings.push(mapping);
    }
    save_to(&path, &mappings)
}

/// 移除一条映射记录（不会触碰任何目录）。
pub fn remove_mapping(id: &str) -> Result<(), String> {
    let _guard = STORE_LOCK
        .lock()
        .map_err(|_| "聊天记录迁移映射锁定失败".to_string())?;
    let path = store_path();
    let mut mappings = load_from(&path)?;
    let before = mappings.len();
    mappings.retain(|item| item.id != id);
    if mappings.len() != before {
        save_to(&path, &mappings)?;
    }
    Ok(())
}

/// 路径身份：统一分隔符、小写、去掉无意义的尾部 `\`（不碰文件系统）。
pub fn mapping_id(original_path: &str) -> String {
    let normalized = original_path.trim().replace('/', "\\").to_lowercase();
    let mut trimmed = normalized.as_str();
    while trimmed.len() > 3 && trimmed.ends_with('\\') {
        trimmed = &trimmed[..trimmed.len() - 1];
    }
    trimmed.to_string()
}

fn load_from(store_path: &Path) -> Result<Vec<ChatMigrationMapping>, String> {
    if !store_path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(store_path)
        .map_err(|error| format!("读取聊天记录迁移映射失败 {}: {}", store_path.display(), error))?;
    let file: StoreFile = serde_json::from_str(&content)
        .map_err(|error| format!("解析聊天记录迁移映射失败 {}: {}", store_path.display(), error))?;
    Ok(file.mappings)
}

fn save_to(store_path: &Path, mappings: &[ChatMigrationMapping]) -> Result<(), String> {
    let parent = store_path
        .parent()
        .ok_or_else(|| "聊天记录迁移映射存储路径无效".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("创建聊天记录迁移映射目录失败 {}: {}", parent.display(), error))?;
    let file = StoreFile {
        version: STORE_SCHEMA_VERSION,
        mappings: mappings.to_vec(),
    };
    let content = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("序列化聊天记录迁移映射失败: {}", error))?;
    fs::write(store_path, content)
        .map_err(|error| format!("保存聊天记录迁移映射失败 {}: {}", store_path.display(), error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(id: &str, original: &str, target: &str) -> ChatMigrationMapping {
        ChatMigrationMapping {
            id: id.to_string(),
            app: "wechat".to_string(),
            original_path: original.to_string(),
            target_path: target.to_string(),
            created_at: "2026-12-30T00:00:00Z".to_string(),
            size_bytes: 1024,
            file_count: 3,
        }
    }

    #[test]
    fn mapping_id_normalizes_separators_case_and_trailing_slash() {
        assert_eq!(
            mapping_id(r"C:/Users/Test/Documents/xwechat_files\"),
            r"c:\users\test\documents\xwechat_files"
        );
        assert_eq!(
            mapping_id(r"C:\Users\Test\Documents\xwechat_files"),
            r"c:\users\test\documents\xwechat_files"
        );
    }

    #[test]
    fn store_round_trip_and_replace() {
        let root = std::env::temp_dir().join(format!(
            "lightc-chat-migration-store-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let store = root.join(STORE_FILE_NAME);

        save_to(&store, &[mapping("a", r"C:\a", r"D:\a")]).expect("保存失败");
        let first = load_from(&store).expect("读取失败");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].target_path, r"D:\a");

        // 同 ID 替换而不是追加
        save_to(&store, &[mapping("a", r"C:\a", r"E:\a")]).expect("替换失败");
        let second = load_from(&store).expect("读取失败");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].target_path, r"E:\a");

        let _ = fs::remove_dir_all(root);
    }
}
