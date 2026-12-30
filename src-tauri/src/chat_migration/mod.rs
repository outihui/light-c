// ============================================================================
// 聊天记录迁移（微信 / QQ）
//
// 把聊天数据整体搬到别的磁盘，并在原位置保留一个指向新目录的目录联接（junction）：
// QQ / 微信仍从原路径读写，聊天记录照常查看，原盘空间随之释放。
//
// 模块边界：
//   - detect：复用社交扫描器的数据根发现，补充结构 / 大小 / 映射状态；
//   - junction：Windows 目录联接的建立、读取与移除（只操作链接本身）；
//   - running：迁移前确认聊天软件已退出；
//   - store：迁移映射的持久记录（随 LightC 数据目录迁移）；
//   - migrate：迁移 / 迁回 / 修复的流程编排与进度上报。
// ============================================================================

mod detect;
mod junction;
mod migrate;
mod running;
mod store;

pub use detect::{scan_chat_data_roots, ChatDataRoot};
pub use migrate::{
    begin_operation, list_chat_migrations, migrate_chat_data, repair_chat_mapping,
    request_cancellation, restore_chat_migration, ChatMigrationInfo, ChatMigrationOutcome,
    ChatMigrationRequest, PROGRESS_EVENT,
};
