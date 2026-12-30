// ============================================================================
// 聊天记录迁移 / 迁回 / 映射修复
//
// 迁移流程（先复制、再校验、后切换）：
//   1. 只接受扫描器认可的微信 / QQ 数据根，拒绝任意目录；
//   2. 复制到目标盘 → 逐项校验文件与大小；
//   3. 要求聊天软件已完全退出，把原目录改名备份，再在原位置建立目录联接；
//   4. 写入映射记录后删除备份。切换前的任何失败都只清理目标目录，原目录不动。
//
// 为什么要目录联接：微信 / QQ 的注册表与配置仍指向原路径，联接让原路径透明地
// 指向新盘，客户端无需改配置、无感知地继续读写，聊天记录照常可查看。
// ============================================================================

use super::junction;
use super::running;
use super::store::{self, ChatMigrationMapping};
use crate::scanner::SocialScanner;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

/// 迁移进度事件名（前端 listen 同名事件）。
pub const PROGRESS_EVENT: &str = "chat-migration:progress";
const PROGRESS_THROTTLE: Duration = Duration::from_millis(120);

static OPERATION_ACTIVE: AtomicBool = AtomicBool::new(false);
static CANCELLATION_REQUESTED: AtomicBool = AtomicBool::new(false);

// ============================================================================
// 并发保护 / 取消
// ============================================================================

/// 一次迁移 / 迁回 / 修复操作的占用凭据，Drop 时自动释放。
pub struct OperationGuard;

impl Drop for OperationGuard {
    fn drop(&mut self) {
        OPERATION_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// 同一时刻只允许一个会改目录结构的操作（迁移、迁回、修复映射）。
pub fn begin_operation() -> Result<OperationGuard, String> {
    OPERATION_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .map(|_| {
            CANCELLATION_REQUESTED.store(false, Ordering::SeqCst);
            OperationGuard
        })
        .map_err(|_| "已有聊天记录迁移任务正在进行，请等待完成后再试".to_string())
}

/// 请求取消当前操作：复制阶段会尽快停下并清理目标目录，原数据保持不变。
pub fn request_cancellation() {
    CANCELLATION_REQUESTED.store(true, Ordering::SeqCst);
}

fn cancellation_requested() -> bool {
    CANCELLATION_REQUESTED.load(Ordering::SeqCst)
}

// ============================================================================
// 对外数据结构
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMigrationRequest {
    /// 要迁移的数据根（必须是扫描器识别到的微信 / QQ 数据根）。
    pub source_path: String,
    /// 新位置所在的文件夹（真正的新目录 = 该文件夹 + 原目录名）。
    pub target_parent: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMigrationProgress {
    /// `migrate` / `restore`
    pub operation: String,
    /// `copying` / `verifying` / `switching` / `cleaning`
    pub phase: String,
    pub processed_bytes: u64,
    pub total_bytes: u64,
    pub processed_files: u64,
    pub total_files: u64,
    /// 当前正在处理的文件（相对数据根的路径）
    pub current_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMigrationOutcome {
    pub mapping: ChatMigrationMapping,
    /// 非致命提示：例如切换成功但原目录备份未能删净（仍会给出备份路径）。
    pub cleanup_warning: Option<String>,
    pub duration_ms: u64,
}

/// 映射记录列表项（存储字段 + 每次读取时实时计算的状态）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMigrationInfo {
    pub id: String,
    pub app: String,
    pub original_path: String,
    pub target_path: String,
    pub created_at: String,
    pub size_bytes: u64,
    pub file_count: u64,
    /// `active` / `broken` / `conflict` / `missing`
    pub status: String,
    pub status_detail: Option<String>,
}

// ============================================================================
// 进度上报
// ============================================================================

struct ProgressSink<'a> {
    emit: &'a dyn Fn(ChatMigrationProgress),
    operation: &'static str,
    phase: &'static str,
    total_bytes: u64,
    total_files: u64,
    processed_bytes: u64,
    processed_files: u64,
    current_path: String,
    last_emitted: Option<Instant>,
}

impl<'a> ProgressSink<'a> {
    fn new(
        emit: &'a dyn Fn(ChatMigrationProgress),
        operation: &'static str,
        total_bytes: u64,
        total_files: u64,
    ) -> Self {
        Self {
            emit,
            operation,
            phase: "copying",
            total_bytes,
            total_files,
            processed_bytes: 0,
            processed_files: 0,
            current_path: String::new(),
            last_emitted: None,
        }
    }

    /// 进入新阶段：每个阶段的进度从 0 重新计数（前端按阶段展示文案）。
    fn start_phase(&mut self, phase: &'static str) {
        self.phase = phase;
        self.processed_bytes = 0;
        self.processed_files = 0;
        self.current_path.clear();
        self.emit(true);
    }

    fn set_current(&mut self, relative: &Path) {
        self.current_path = relative.to_string_lossy().to_string();
        self.emit(false);
    }

    fn advance(&mut self, size: u64) {
        self.processed_bytes += size;
        self.processed_files += 1;
        self.emit(false);
    }

    fn emit(&mut self, force: bool) {
        if !force {
            if let Some(last) = self.last_emitted {
                if last.elapsed() < PROGRESS_THROTTLE {
                    return;
                }
            }
        }
        self.last_emitted = Some(Instant::now());
        (self.emit)(ChatMigrationProgress {
            operation: self.operation.to_string(),
            phase: self.phase.to_string(),
            processed_bytes: self.processed_bytes,
            total_bytes: self.total_bytes,
            processed_files: self.processed_files,
            total_files: self.total_files,
            current_path: self.current_path.clone(),
        });
    }

    fn ensure_not_cancelled(&self) -> Result<(), String> {
        if cancellation_requested() {
            return Err("操作已取消，原目录保持不变".to_string());
        }
        Ok(())
    }
}

// ============================================================================
// 迁移
// ============================================================================

/// 把微信 / QQ 数据根迁移到另一个磁盘，并在原位置建立指向新目录的目录联接。
pub fn migrate_chat_data<F: Fn(ChatMigrationProgress)>(
    source_path: &str,
    target_parent: &str,
    emit: F,
) -> Result<ChatMigrationOutcome, String> {
    let started = Instant::now();
    let source = normalize_input_dir(source_path)?;
    let target_parent_dir = normalize_input_dir(target_parent)?;
    let source_text = clean_display_path(&source);

    // 1. 源校验：只接受扫描器认可的聊天数据根；已是映射 / 已有记录的目录不允许重复迁移。
    if junction::is_reparse_point(&source) {
        return Err("该目录已经建立了映射（或本身是符号链接），无需再次迁移".to_string());
    }
    if let Some(existing) = store::load_mappings()?
        .into_iter()
        .find(|mapping| junction::paths_equal(Path::new(&mapping.original_path), &source))
    {
        return Err(format!(
            "该目录已有迁移记录（数据位于 {}），如需调整请先迁回原盘",
            existing.target_path
        ));
    }
    let app = detect_source_app(&source)?;

    // 2. 目标校验：不能重名、不能放进源目录内部、必须换一个磁盘。
    let source_name = source
        .file_name()
        .ok_or_else(|| "无法识别原数据目录名称".to_string())?
        .to_os_string();
    let target = target_parent_dir.join(&source_name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!(
            "目标位置已存在同名目录或文件: {}",
            target.display()
        ));
    }
    if is_same_or_under(&target_parent_dir, &source) {
        return Err("目标位置不能位于要迁移的目录内部".to_string());
    }
    let source_drive = drive_root_of(&source).ok_or_else(|| "无法识别原数据目录所在磁盘".to_string())?;
    let target_drive =
        drive_root_of(&target_parent_dir).ok_or_else(|| "无法识别目标位置所在磁盘".to_string())?;
    if source_drive.eq_ignore_ascii_case(&target_drive) {
        return Err("目标位置必须与原位置不在同一磁盘，否则无法释放原盘空间".to_string());
    }

    // 3. 软件必须已退出（数据库 + WAL 只有进程退出后才一致）。
    running::ensure_chat_apps_closed(app)?;

    // 4. 统计大小并检查目标盘空间。
    let plan = collect_tree(&source)?;
    let total_files = plan.entries.iter().filter(|entry| !entry.is_dir).count() as u64;
    let total_bytes: u64 = plan
        .entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    let free_bytes = free_space_bytes(&target_parent_dir)?;
    if free_bytes < total_bytes {
        return Err(format!(
            "目标磁盘可用空间不足：需要 {}，当前可用 {}",
            format_human_bytes(total_bytes),
            format_human_bytes(free_bytes)
        ));
    }

    let emit_dyn: &dyn Fn(ChatMigrationProgress) = &emit;
    let mut sink = ProgressSink::new(emit_dyn, "migrate", total_bytes, total_files);
    sink.emit(true);

    // 5. 复制 + 校验：这一段任何失败都只清理新建的目标目录，原目录完全不动。
    fs::create_dir(&target).map_err(|error| {
        format!(
            "创建目标目录失败（请确认该磁盘可写且没有同名目录） {}: {}",
            target.display(),
            error
        )
    })?;
    if let Err(error) = copy_and_verify(&plan, &target, &mut sink) {
        let _ = remove_tree_force(&target);
        return Err(error);
    }

    // 6. 复制期间用户可能又打开了聊天软件，切换前再确认一次。
    if let Err(error) = running::ensure_chat_apps_closed(app) {
        let _ = remove_tree_force(&target);
        return Err(error);
    }

    // 7. 切换：原目录改名备份 → 原位置建联接 → 写映射记录 → 删备份。
    sink.start_phase("switching");
    let backup = sibling_with_suffix(&source, "lightc-backup");
    if let Err(error) = fs::rename(&source, &backup) {
        let _ = remove_tree_force(&target);
        return Err(format!(
            "无法替换原目录（请确认聊天软件与资源管理器都已关闭占用）: {}",
            error
        ));
    }
    if let Err(error) = junction::create_junction(&source, &target) {
        // 挂载点可能已建出一部分，先清掉再恢复原目录
        let _ = remove_tree_force(&source);
        let rollback = fs::rename(&backup, &source);
        let _ = remove_tree_force(&target);
        return Err(match rollback {
            Ok(()) => format!("创建目录映射失败，已恢复原目录: {}", error),
            Err(rollback_error) => format!(
                "创建目录映射失败（{}），且原目录恢复失败（{}），原数据暂存于 {}",
                error,
                rollback_error,
                backup.display()
            ),
        });
    }

    let mapping = ChatMigrationMapping {
        id: store::mapping_id(&source_text),
        app: app.to_string(),
        original_path: source_text.clone(),
        target_path: clean_display_path(&target),
        created_at: Utc::now().to_rfc3339(),
        size_bytes: total_bytes,
        file_count: total_files,
    };
    if let Err(error) = store::save_mapping(mapping.clone()) {
        // 记录写不进去：撤销联接、恢复原目录，回到迁移前的状态。
        let restored = match junction::remove_link(&source) {
            Ok(()) => fs::rename(&backup, &source).map_err(|rename_error| rename_error.to_string()),
            Err(remove_error) => Err(remove_error),
        };
        let _ = remove_tree_force(&target);
        return Err(match restored {
            Ok(()) => format!("保存迁移映射失败，已恢复原目录: {}", error),
            Err(restore_error) => format!(
                "保存迁移映射失败（{}），且恢复原目录失败（{}），原数据暂存于 {}",
                error,
                restore_error,
                backup.display()
            ),
        });
    }

    sink.start_phase("cleaning");
    let cleanup_warning = match remove_tree_force(&backup) {
        Ok(()) => None,
        Err(error) => Some(format!(
            "迁移已完成，但原目录的备份未能完全删除（{}）：{}",
            backup.display(),
            error
        )),
    };

    Ok(ChatMigrationOutcome {
        mapping,
        cleanup_warning,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

// ============================================================================
// 迁回原盘
// ============================================================================

/// 把已经迁移的数据搬回原位置：删除目录联接、把数据复制回来、清理新盘上的旧数据。
pub fn restore_chat_migration<F: Fn(ChatMigrationProgress)>(
    mapping_id: &str,
    emit: F,
) -> Result<ChatMigrationOutcome, String> {
    let started = Instant::now();
    let mapping = store::load_mappings()?
        .into_iter()
        .find(|item| item.id == mapping_id)
        .ok_or_else(|| "找不到对应的迁移映射，可能已经迁回原盘".to_string())?;
    let original = PathBuf::from(&mapping.original_path);
    let target = PathBuf::from(&mapping.target_path);

    if !target.is_dir() {
        return Err("迁移后的数据目录不存在，无法迁回".to_string());
    }
    if junction::is_reparse_point(&target) {
        return Err("迁移后的数据目录本身是映射，无法作为迁回来源".to_string());
    }
    let original_points_to_target = junction::is_reparse_point(&original)
        && junction::link_target(&original)
            .is_some_and(|link| junction::paths_equal(&link, &target));
    if !original_points_to_target {
        return Err(
            "原位置已不是指向迁移目标的目录映射（可能被手动改动），已停止迁回以免覆盖数据".to_string(),
        );
    }
    running::ensure_chat_apps_closed(&mapping.app)?;

    let plan = collect_tree(&target)?;
    let total_files = plan.entries.iter().filter(|entry| !entry.is_dir).count() as u64;
    let total_bytes: u64 = plan
        .entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    let original_parent = original
        .parent()
        .ok_or_else(|| "原数据目录没有上级目录".to_string())?;
    let free_bytes = free_space_bytes(original_parent)?;
    if free_bytes < total_bytes {
        return Err(format!(
            "原磁盘可用空间不足，无法迁回：需要 {}，当前可用 {}",
            format_human_bytes(total_bytes),
            format_human_bytes(free_bytes)
        ));
    }

    let emit_dyn: &dyn Fn(ChatMigrationProgress) = &emit;
    let mut sink = ProgressSink::new(emit_dyn, "restore", total_bytes, total_files);
    sink.emit(true);

    // 先复制到原位置旁的暂存目录并校验；确认完整前不碰原位置的映射。
    let staging = sibling_with_suffix(&original, "lightc-restore");
    fs::create_dir(&staging).map_err(|error| {
        format!(
            "创建暂存目录失败（请确认原磁盘可写） {}: {}",
            staging.display(),
            error
        )
    })?;
    if let Err(error) = copy_and_verify(&plan, &staging, &mut sink) {
        let _ = remove_tree_force(&staging);
        return Err(error);
    }
    if let Err(error) = running::ensure_chat_apps_closed(&mapping.app) {
        let _ = remove_tree_force(&staging);
        return Err(error);
    }

    sink.start_phase("switching");
    if let Err(error) = junction::remove_link(&original) {
        let _ = remove_tree_force(&staging);
        return Err(error);
    }
    if let Err(error) = fs::rename(&staging, &original) {
        // 放回失败：恢复映射，数据仍可通过原路径访问。
        let _ = junction::create_junction(&original, &target);
        let _ = remove_tree_force(&staging);
        return Err(format!("把数据放回原位置失败（已恢复映射）: {}", error));
    }

    sink.start_phase("cleaning");
    let mut cleanup_warning = None;
    if let Err(error) = remove_tree_force(&target) {
        cleanup_warning = Some(format!(
            "数据已迁回原盘，但新盘上的旧数据未能完全删除（{}）：{}",
            target.display(),
            error
        ));
    }
    // 数据已经回到原位置，记录必须清掉（否则状态会被误判成"原位置又出现实际目录"）。
    if let Err(error) = store::remove_mapping(&mapping.id) {
        cleanup_warning = Some(match cleanup_warning {
            Some(existing) => format!("{}；{}", existing, error),
            None => error,
        });
    }

    Ok(ChatMigrationOutcome {
        mapping,
        cleanup_warning,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

// ============================================================================
// 修复映射
// ============================================================================

/// 修复指向迁移后目录的映射：
/// - 映射丢失（原位置不存在）→ 重新建立；
/// - 原位置只有空目录 → 清掉空目录后重建；
/// - 原位置是已存在的非空实际目录 → 拒绝（不能替用户合并 / 覆盖可能的新数据）。
pub fn repair_chat_mapping(mapping_id: &str) -> Result<(), String> {
    let mapping = store::load_mappings()?
        .into_iter()
        .find(|item| item.id == mapping_id)
        .ok_or_else(|| "找不到对应的迁移映射".to_string())?;
    let original = PathBuf::from(&mapping.original_path);
    let target = PathBuf::from(&mapping.target_path);
    if !target.is_dir() {
        return Err("迁移后的数据目录不存在，无法修复映射".to_string());
    }
    if junction::is_reparse_point(&target) {
        return Err("迁移后的数据目录本身是映射，无法作为映射目标".to_string());
    }
    running::ensure_chat_apps_closed(&mapping.app)?;

    let metadata = match fs::symlink_metadata(&original) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("检查原位置失败 {}: {}", original.display(), error)),
    };

    if junction::is_reparse_point(&original) {
        if junction::link_target(&original).is_some_and(|link| junction::paths_equal(&link, &target))
        {
            return Ok(());
        }
        junction::remove_link(&original)?;
        return junction::create_junction(&original, &target);
    }

    match metadata {
        None => junction::create_junction(&original, &target),
        Some(_) if original.is_dir() => {
            let is_empty = fs::read_dir(&original)
                .map_err(|error| format!("读取原目录失败 {}: {}", original.display(), error))?
                .next()
                .is_none();
            if !is_empty {
                return Err(
                    "原位置已存在非空目录，无法安全修复映射；请先备份其中的数据再手动处理"
                        .to_string(),
                );
            }
            fs::remove_dir(&original)
                .map_err(|error| format!("清理空的占位目录失败 {}: {}", original.display(), error))?;
            junction::create_junction(&original, &target)
        }
        Some(_) => Err("原位置不是目录，无法建立映射".to_string()),
    }
}

// ============================================================================
// 映射列表与状态
// ============================================================================

/// 读取映射记录并实时计算每条记录当前的状态。
pub fn list_chat_migrations() -> Result<Vec<ChatMigrationInfo>, String> {
    Ok(store::load_mappings()?
        .into_iter()
        .map(describe_mapping)
        .collect())
}

/// 判断一条映射当前是否仍然有效，纯看文件系统状态，不改动任何东西。
fn describe_mapping(mapping: ChatMigrationMapping) -> ChatMigrationInfo {
    let original = Path::new(&mapping.original_path);
    let target = Path::new(&mapping.target_path);
    let target_exists = target.is_dir();
    let original_is_link = junction::is_reparse_point(original);
    let original_exists = fs::symlink_metadata(original).is_ok();
    let link_matches = junction::link_target(original)
        .is_some_and(|link| junction::paths_equal(&link, target));

    let (status, status_detail) = if !target_exists {
        (
            "missing",
            Some("迁移后的数据目录不存在，可能已被移动或删除".to_string()),
        )
    } else if original_is_link && link_matches {
        ("active", None)
    } else if original_is_link {
        ("broken", Some("原位置的映射指向了其他位置".to_string()))
    } else if original_exists {
        (
            "conflict",
            Some(
                "原位置又出现了实际目录（聊天软件可能重新创建了数据），请先确认哪边是最新数据"
                    .to_string(),
            ),
        )
    } else {
        ("broken", Some("原位置的目录映射已丢失".to_string()))
    };

    ChatMigrationInfo {
        id: mapping.id,
        app: mapping.app,
        original_path: mapping.original_path,
        target_path: mapping.target_path,
        created_at: mapping.created_at,
        size_bytes: mapping.size_bytes,
        file_count: mapping.file_count,
        status: status.to_string(),
        status_detail,
    }
}

// ============================================================================
// 内部工具
// ============================================================================

struct TreeEntry {
    relative: PathBuf,
    is_dir: bool,
    size: u64,
}

struct TreePlan {
    /// 解析后的真实起点（目录联接根会先解到目标），复制与校验都从它读取。
    root: PathBuf,
    entries: Vec<TreeEntry>,
}

fn collect_tree(root: &Path) -> Result<TreePlan, String> {
    let absolute_root = fs::canonicalize(root)
        .map_err(|error| format!("无法解析目录路径 {}: {}", root.display(), error))?;
    let mut entries = Vec::new();

    for item in WalkDir::new(&absolute_root).follow_links(false) {
        let entry = item.map_err(|error| format!("遍历数据目录失败: {}", error))?;
        if entry.depth() == 0 {
            continue;
        }
        let path = entry.path();
        // 重解析点不能整棵复制：链接本身复制过去不会指向任何地方，跟随又可能丢目标或成环。
        if junction::is_reparse_point(path) {
            return Err(format!(
                "数据目录内包含符号链接或目录联接，无法安全迁移: {}",
                path.display()
            ));
        }
        let relative = path
            .strip_prefix(&absolute_root)
            .map_err(|error| format!("计算相对路径失败: {}", error))?
            .to_path_buf();
        let file_type = entry.file_type();
        if file_type.is_dir() {
            entries.push(TreeEntry {
                relative,
                is_dir: true,
                size: 0,
            });
        } else if file_type.is_file() {
            let size = entry
                .metadata()
                .map_err(|error| format!("读取文件信息失败 {}: {}", path.display(), error))?
                .len();
            entries.push(TreeEntry {
                relative,
                is_dir: false,
                size,
            });
        }
    }

    Ok(TreePlan {
        root: absolute_root,
        entries,
    })
}

fn copy_and_verify(
    plan: &TreePlan,
    destination_root: &Path,
    sink: &mut ProgressSink<'_>,
) -> Result<(), String> {
    copy_tree(&plan.root, destination_root, &plan.entries, sink)?;
    verify_tree(destination_root, &plan.entries, sink)
}

fn copy_tree(
    source_root: &Path,
    destination_root: &Path,
    entries: &[TreeEntry],
    sink: &mut ProgressSink<'_>,
) -> Result<(), String> {
    for entry in entries {
        sink.ensure_not_cancelled()?;
        let destination_path = destination_root.join(&entry.relative);
        if entry.is_dir {
            fs::create_dir_all(&destination_path).map_err(|error| {
                format!("创建目标子目录失败 {}: {}", entry.relative.display(), error)
            })?;
            continue;
        }
        sink.set_current(&entry.relative);
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("创建目标目录失败 {}: {}", parent.display(), error))?;
        }
        let source_path = source_root.join(&entry.relative);
        let copied = fs::copy(&source_path, &destination_path)
            .map_err(|error| format!("复制文件失败 {}: {}", source_path.display(), error))?;
        if copied != entry.size {
            return Err(format!(
                "复制期间文件发生变化，请关闭使用该文件的程序后重试: {}",
                entry.relative.display()
            ));
        }
        sink.advance(copied);
    }
    Ok(())
}

fn verify_tree(
    destination_root: &Path,
    entries: &[TreeEntry],
    sink: &mut ProgressSink<'_>,
) -> Result<(), String> {
    sink.start_phase("verifying");
    for entry in entries {
        sink.ensure_not_cancelled()?;
        let destination_path = destination_root.join(&entry.relative);
        let metadata = fs::symlink_metadata(&destination_path).map_err(|error| {
            format!(
                "校验失败：目标缺少 {}（{}）",
                entry.relative.display(),
                error
            )
        })?;
        if entry.is_dir {
            if !metadata.is_dir() {
                return Err(format!(
                    "校验失败：目标不是目录 {}",
                    entry.relative.display()
                ));
            }
        } else {
            if !metadata.is_file() {
                return Err(format!(
                    "校验失败：目标不是文件 {}",
                    entry.relative.display()
                ));
            }
            if metadata.len() != entry.size {
                return Err(format!(
                    "校验失败：文件大小不一致 {}",
                    entry.relative.display()
                ));
            }
            sink.advance(metadata.len());
        }
    }
    sink.emit(true);
    Ok(())
}

/// 删除目录树（用于清理备份 / 暂存目录）。
///
/// 遇到目录联接时只删链接本身，绝不进入目标目录；只读文件会先去掉只读属性再试一次。
fn remove_tree_force(root: &Path) -> Result<(), String> {
    match fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "读取目录信息失败 {}: {}",
                root.display(),
                error
            ))
        }
    }
    if junction::is_reparse_point(root) {
        return junction::remove_link(root);
    }

    let mut first_error: Option<String> = None;
    let mut record_error = |message: String| {
        if first_error.is_none() {
            first_error = Some(message);
        }
    };

    // contents_first：先产出子项再产出父目录，正好满足"先删子项、再删空目录"的顺序。
    for item in WalkDir::new(root).follow_links(false).contents_first(true) {
        let entry = match item {
            Ok(entry) => entry,
            Err(error) => {
                record_error(format!("删除时遍历目录失败（{}）: {}", root.display(), error));
                continue;
            }
        };
        let path = entry.path();
        if junction::is_reparse_point(path) {
            if let Err(error) = junction::remove_link(path) {
                record_error(error);
            }
            continue;
        }
        if entry.file_type().is_dir() {
            if let Err(error) = fs::remove_dir(path) {
                record_error(format!("删除目录失败 {}: {}", path.display(), error));
            }
        } else {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) => {
                    // 只读文件先去掉只读属性再试一次（聊天数据里的媒体文件可能带只读位）
                    let mut retry_error = Some(error);
                    if let Ok(metadata) = fs::metadata(path) {
                        let mut permissions = metadata.permissions();
                        if permissions.readonly() {
                            #[allow(clippy::permissions_set_readonly_false)]
                            permissions.set_readonly(false);
                            if fs::set_permissions(path, permissions).is_ok() {
                                retry_error = fs::remove_file(path).err();
                            }
                        }
                    }
                    if let Some(error) = retry_error {
                        record_error(format!("删除文件失败 {}: {}", path.display(), error));
                    }
                }
            }
        }
    }

    match first_error {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// 只接受扫描器识别到的微信 / QQ 数据根，防止前端传入任意目录被当成迁移源。
fn detect_source_app(source: &Path) -> Result<&'static str, String> {
    let scanner = SocialScanner::new();
    let source_key = canonical_key(source);
    for candidate in scanner.detect_chat_data_root_candidates() {
        if canonical_key(&candidate.path) == source_key {
            return Ok(candidate.app);
        }
    }
    Err("只能迁移 LightC 识别到的微信或 QQ 聊天数据目录".to_string())
}

fn canonical_key(path: &Path) -> String {
    fs::canonicalize(path)
        .map(|resolved| junction::comparable_key(&resolved))
        .unwrap_or_else(|_| junction::comparable_key(path))
}

fn normalize_input_dir(input: &str) -> Result<PathBuf, String> {
    let trimmed = input.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(format!("路径必须是绝对路径: {}", trimmed));
    }
    if !path.exists() {
        return Err(format!("路径不存在: {}", trimmed));
    }
    if !path.is_dir() {
        return Err(format!("路径不是目录: {}", trimmed));
    }
    Ok(path)
}

/// 展示与存储用的统一写法：统一分隔符、去掉多余尾部 `\`。
fn clean_display_path(path: &Path) -> String {
    let mut text = path.to_string_lossy().replace('/', "\\");
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text
}

fn drive_root_of(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy().replace('/', "\\");
    let text = raw.strip_prefix("\\\\?\\").unwrap_or(&raw);
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!("{}:\\", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

fn is_same_or_under(path: &Path, ancestor: &Path) -> bool {
    let path_key = junction::comparable_key(path);
    let ancestor_key = junction::comparable_key(ancestor);
    if path_key == ancestor_key {
        return true;
    }
    let prefix = if ancestor_key.ends_with('\\') {
        ancestor_key
    } else {
        format!("{}\\", ancestor_key)
    };
    path_key.starts_with(&prefix)
}

fn sibling_with_suffix(source: &Path, suffix: &str) -> PathBuf {
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let name = source
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "data".to_string());
    parent.join(format!(
        "{}.{}-{}",
        name,
        suffix,
        Utc::now().timestamp_millis()
    ))
}

fn format_human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GB", value / GB)
    } else if value >= MB {
        format!("{:.2} MB", value / MB)
    } else if value >= KB {
        format!("{:.2} KB", value / KB)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(target_os = "windows")]
fn free_space_bytes(path: &Path) -> Result<u64, String> {
    use winapi::um::fileapi::GetDiskFreeSpaceExW;
    use winapi::um::winnt::ULARGE_INTEGER;

    let drive = drive_root_of(path).ok_or_else(|| format!("无法识别所在磁盘: {}", path.display()))?;
    let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
    let mut available: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let mut total: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let mut total_free: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            &mut total,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(format!(
            "读取磁盘可用空间失败（{}）: {}",
            drive,
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { *available.QuadPart() })
}

#[cfg(not(target_os = "windows"))]
fn free_space_bytes(_path: &Path) -> Result<u64, String> {
    Ok(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取消标记是进程级静态量，复制相关用例串行执行，避免互相干扰。
    static COPY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn fixture(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lightc-chat-migration-{}-{}-{}",
            name,
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ))
    }

    #[test]
    fn copy_and_verify_detects_missing_and_changed_files() {
        let _guard = COPY_TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = fixture("copy");
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("a.txt"), b"hello").unwrap();
        std::fs::write(source.join("nested/b.bin"), vec![7u8; 4096]).unwrap();
        std::fs::create_dir(source.join("empty-dir")).unwrap();

        let plan = collect_tree(&source).expect("收集目录失败");
        std::fs::create_dir(&destination).unwrap();
        let emits = std::cell::RefCell::new(Vec::new());
        let emit = |progress: ChatMigrationProgress| emits.borrow_mut().push(progress);
        let mut sink = ProgressSink::new(&emit, "migrate", 4101, 2);

        copy_and_verify(&plan, &destination, &mut sink).expect("复制校验应通过");
        assert_eq!(std::fs::read(destination.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(destination.join("nested/b.bin")).unwrap().len(), 4096);
        assert!(destination.join("empty-dir").is_dir());

        // 目标文件被改大小后校验必须失败
        std::fs::write(destination.join("a.txt"), b"hello world").unwrap();
        let error = verify_tree(&destination, &plan.entries, &mut sink).unwrap_err();
        assert!(error.contains("大小不一致"), "实际错误: {}", error);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cancellation_cleans_destination_and_keeps_source() {
        let _guard = COPY_TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = fixture("cancel");
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("a.txt"), b"hello").unwrap();
        let plan = collect_tree(&source).unwrap();

        let emits = std::cell::RefCell::new(Vec::new());
        let emit = |progress: ChatMigrationProgress| emits.borrow_mut().push(progress);
        let mut sink = ProgressSink::new(&emit, "migrate", 5, 1);
        // 模拟用户点了取消
        CANCELLATION_REQUESTED.store(true, Ordering::SeqCst);
        let destination = root.join("destination");
        std::fs::create_dir(&destination).unwrap();
        let result = copy_tree(&plan.root, &destination, &plan.entries, &mut sink);
        CANCELLATION_REQUESTED.store(false, Ordering::SeqCst);

        assert!(result.is_err());
        let _ = remove_tree_force(&destination);
        // 原目录与数据保持完好
        assert_eq!(std::fs::read(source.join("a.txt")).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn drive_root_and_containment_helpers_work() {
        assert_eq!(drive_root_of(Path::new(r"D:\data\wechat")), Some(r"D:\".to_string()));
        assert_eq!(drive_root_of(Path::new(r"\\?\C:\data")), Some(r"C:\".to_string()));
        assert!(is_same_or_under(
            Path::new(r"C:\Users\Test\Documents\xwechat_files\backup"),
            Path::new(r"C:\Users\Test\Documents\xwechat_files")
        ));
        assert!(!is_same_or_under(
            Path::new(r"C:\Users\Test\Documents\xwechat_files2"),
            Path::new(r"C:\Users\Test\Documents\xwechat_files")
        ));
        assert!(!is_same_or_under(
            Path::new(r"D:\Other"),
            Path::new(r"C:\Users\Test\Documents\xwechat_files")
        ));
    }

    #[test]
    fn remove_tree_force_clears_readonly_files() {
        let root = fixture("readonly");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let file = root.join("sub/readonly.txt");
        std::fs::write(&file, b"x").unwrap();
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions).unwrap();

        remove_tree_force(&root).expect("应能清掉只读文件");
        assert!(!root.exists());
    }
}
