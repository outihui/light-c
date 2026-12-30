// ============================================================================
// 聊天记录迁移相关命令（微信 / QQ）
//
// 每个命令都把阻塞的文件系统操作丢进 spawn_blocking，并保证同一时刻只有一个
// 会改动目录结构的操作（迁移 / 迁回 / 修复映射）。复制与切换的进度通过
// `chat-migration:progress` 事件回传前端。
// ============================================================================

use crate::chat_migration::{
    self, begin_operation, request_cancellation, ChatDataRoot, ChatMigrationInfo,
    ChatMigrationOutcome, ChatMigrationRequest, PROGRESS_EVENT,
};
use log::{info, warn};
use tauri::{AppHandle, Emitter};

/// 扫描本机可迁移的微信 / QQ 聊天数据根（含是否已建立映射、占用大小）。
#[tauri::command]
pub async fn scan_chat_data_roots() -> Result<Vec<ChatDataRoot>, String> {
    tokio::task::spawn_blocking(chat_migration::scan_chat_data_roots)
        .await
        .map_err(|error| format!("扫描聊天数据目录任务失败: {}", error))?
}

/// 列出已登记（或曾经登记）的迁移映射，并实时给出每条映射当前的状态。
#[tauri::command]
pub async fn list_chat_migrations() -> Result<Vec<ChatMigrationInfo>, String> {
    tokio::task::spawn_blocking(chat_migration::list_chat_migrations)
        .await
        .map_err(|error| format!("读取聊天记录迁移记录任务失败: {}", error))?
}

/// 把指定数据根迁移到目标文件夹（新目录 = 目标文件夹 + 原目录名），
/// 原位置保留指向新目录的目录联接。
#[tauri::command]
pub async fn migrate_chat_data(
    app: AppHandle,
    request: ChatMigrationRequest,
) -> Result<ChatMigrationOutcome, String> {
    info!(
        "聊天记录迁移: 源 {} -> 目标文件夹 {}",
        request.source_path, request.target_parent
    );
    tokio::task::spawn_blocking(move || {
        let _guard = begin_operation()?;
        let emit_app = app.clone();
        chat_migration::migrate_chat_data(&request.source_path, &request.target_parent, move |progress| {
            if let Err(error) = emit_app.emit(PROGRESS_EVENT, progress) {
                warn!("发送聊天记录迁移进度失败: {}", error);
            }
        })
    })
    .await
    .map_err(|error| format!("聊天记录迁移任务失败: {}", error))?
}

/// 请求取消当前迁移 / 迁回：复制阶段会尽快停下并清理新目录，原数据保持不变。
#[tauri::command]
pub fn cancel_chat_migration() {
    request_cancellation();
}

/// 把已迁移的数据迁回原盘（删除原位置映射、把数据复制回原位置、清理新盘上的旧数据）。
#[tauri::command]
pub async fn restore_chat_migration(
    app: AppHandle,
    mapping_id: String,
) -> Result<ChatMigrationOutcome, String> {
    info!("聊天记录迁回原盘: {}", mapping_id);
    tokio::task::spawn_blocking(move || {
        let _guard = begin_operation()?;
        let emit_app = app.clone();
        chat_migration::restore_chat_migration(&mapping_id, move |progress| {
            if let Err(error) = emit_app.emit(PROGRESS_EVENT, progress) {
                warn!("发送聊天记录迁回进度失败: {}", error);
            }
        })
    })
    .await
    .map_err(|error| format!("聊天记录迁回任务失败: {}", error))?
}

/// 修复指向迁移后目录的映射（映射丢失或原位置只有空目录时重建）。
#[tauri::command]
pub async fn repair_chat_mapping(mapping_id: String) -> Result<(), String> {
    info!("修复聊天记录迁移映射: {}", mapping_id);
    tokio::task::spawn_blocking(move || {
        let _guard = begin_operation()?;
        chat_migration::repair_chat_mapping(&mapping_id)
    })
    .await
    .map_err(|error| format!("修复聊天记录迁移映射任务失败: {}", error))?
}
