// ============================================================================
// 聊天记录迁移：可迁移数据根清单
//
// 目录从哪里找由 scanner::social_scanner 负责（与社交清理共用同一套溯源规则）；
// 这里只补迁移需要的信息：目录结构、大小、是否已经是映射、是否已登记过映射。
// ============================================================================

use super::junction;
use super::store;
use crate::scanner::SocialScanner;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 一个可供迁移的聊天数据根（微信数据根 / QQ 数据根 / nt_qq 数据根）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatDataRoot {
    /// `wechat` / `qq`
    pub app: String,
    pub path: String,
    /// `wechat_legacy` / `wechat_v4` / `wechat_mixed` / `qq_legacy` / `qq_nt` / `qq_mixed` / `unknown`
    pub structure: String,
    pub file_count: u64,
    pub total_size: u64,
    /// 原位置是否已经是重解析点（目录联接 / 符号链接）
    pub is_junction: bool,
    pub junction_target: Option<String>,
    /// 是否由 LightC 登记过的映射（扫描根与映射记录能对上）
    pub mapped: bool,
}

/// 扫描本机可迁移的微信 / QQ 聊天数据根。
///
/// 只做元数据遍历（不读文件内容）。已建立映射的路径与它指向的真实目录按
/// canonicalize 后的同一份数据去重，避免同一个目录在列表里出现两次。
pub fn scan_chat_data_roots() -> Result<Vec<ChatDataRoot>, String> {
    let scanner = SocialScanner::new();
    let candidates = scanner.detect_chat_data_root_candidates();
    let mappings = store::load_mappings()?;

    let mut seen = HashSet::new();
    let mut roots = Vec::new();

    for candidate in candidates {
        let path = candidate.path;
        if !path.is_dir() {
            continue;
        }
        let identity = data_identity(&path);
        if !seen.insert(identity) {
            continue;
        }

        let is_junction = junction::is_reparse_point(&path);
        let junction_target = if is_junction {
            junction::link_target(&path).map(|target| target.to_string_lossy().to_string())
        } else {
            None
        };
        let path_text = path.to_string_lossy().to_string();
        let mapped = mappings
            .iter()
            .any(|mapping| junction::paths_equal(Path::new(&mapping.original_path), &path));
        let (file_count, total_size) = measure_tree(&path);

        roots.push(ChatDataRoot {
            app: candidate.app.to_string(),
            structure: detect_structure(candidate.app, &path),
            path: path_text,
            file_count,
            total_size,
            is_junction,
            junction_target,
            mapped,
        });
    }

    Ok(roots)
}

/// 同一份数据的身份键：canonicalize 会解开路径上的目录联接，让原位置与真实目录归并。
fn data_identity(path: &Path) -> String {
    std::fs::canonicalize(path)
        .map(|resolved| junction::comparable_key(&resolved))
        .unwrap_or_else(|_| junction::comparable_key(path))
}

/// 遍历数据根时使用的真实起点：根路径本身是目录联接时先解析到目标，
/// 否则 walkdir 的 follow_links(false) 不会下钻根目录。
fn walk_root(path: &Path) -> PathBuf {
    if junction::is_reparse_point(path) {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

fn measure_tree(root: &Path) -> (u64, u64) {
    let mut files = 0u64;
    let mut bytes = 0u64;
    for entry in walkdir::WalkDir::new(walk_root(root)).follow_links(false) {
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        if entry.file_type().is_file() {
            files += 1;
            bytes += entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        }
    }
    (files, bytes)
}

/// 判断数据根里的客户端结构版本，只用于界面展示与迁移提示。
fn detect_structure(app: &str, root: &Path) -> String {
    match app {
        "wechat" => {
            let (legacy, v4) = inspect_dirs(root, |dir| {
                let v4 = dir.join("db_storage").is_dir();
                let legacy = dir.join("Msg").is_dir() || dir.join("FileStorage").is_dir();
                (legacy, v4)
            });
            match (legacy, v4) {
                (true, true) => "wechat_mixed".to_string(),
                (true, false) => "wechat_legacy".to_string(),
                (false, true) => "wechat_v4".to_string(),
                _ => "unknown".to_string(),
            }
        }
        "qq" => {
            let (legacy, nt) = inspect_dirs(root, |dir| {
                let nt = ["nt_data", "nt_db", "nt_msg"]
                    .iter()
                    .any(|name| dir.join(name).is_dir());
                let legacy = ["Msg", "Msg2", "FileRecv", "Image", "Database"]
                    .iter()
                    .any(|name| dir.join(name).is_dir());
                (legacy, nt)
            });
            // 数据根下挂着的 nt_qq 子目录也是新版结构
            let has_ntqq_child = root.join("nt_qq").is_dir();
            let named_ntqq = root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("nt_qq"));
            let nt = nt || has_ntqq_child || named_ntqq;
            match (legacy, nt) {
                (true, true) => "qq_mixed".to_string(),
                (true, false) => "qq_legacy".to_string(),
                (false, true) => "qq_nt".to_string(),
                _ => "unknown".to_string(),
            }
        }
        _ => "unknown".to_string(),
    }
}

/// 对数据根自身与其一级子目录应用判定（账号目录既可能是根，也可能是根下的子目录）。
fn inspect_dirs<F>(root: &Path, mut probe: F) -> (bool, bool)
where
    F: FnMut(&Path) -> (bool, bool),
{
    let mut legacy = false;
    let mut other = false;
    let mut apply = |dir: &Path| {
        let (dir_legacy, dir_other) = probe(dir);
        legacy |= dir_legacy;
        other |= dir_other;
    };
    apply(root);
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.filter_map(|item| item.ok()) {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                apply(&entry.path());
            }
        }
    }
    (legacy, other)
}
