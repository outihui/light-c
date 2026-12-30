// ============================================================================
// 聊天记录迁移：可整体迁移的数据根发现
//
// 复用社交扫描器现有的路径溯源规则（注册表、默认目录、安装目录旁、全盘浅搜），
// 避免“能扫到的目录”和“能迁移的目录”两套判断各自漂移。
// 这里只产出整棵可以搬迁/映射的数据根，不是 msg / file 之类的清理分类。
// ============================================================================

use super::core::SocialScanner;
use std::path::PathBuf;

/// 支持的聊天软件标识（前端文案映射与迁移映射存储共用）。
pub const CHAT_APP_WECHAT: &str = "wechat";
pub const CHAT_APP_QQ: &str = "qq";

/// 聊天数据根候选：一整棵可迁移的微信 / QQ 数据目录。
#[derive(Debug, Clone)]
pub struct ChatDataRootCandidate {
    pub app: &'static str,
    pub path: PathBuf,
}

impl SocialScanner {
    /// 检测本机所有可以整体迁移的微信 / QQ 聊天数据根。
    pub fn detect_chat_data_root_candidates(&self) -> Vec<ChatDataRootCandidate> {
        let mut candidates: Vec<ChatDataRootCandidate> = Vec::new();

        for path in self.wechat_root_candidates() {
            Self::push_chat_root_candidate(&mut candidates, CHAT_APP_WECHAT, path);
        }
        for path in self
            .qq_root_candidates()
            .into_iter()
            .chain(self.ntqq_root_candidates())
        {
            Self::push_chat_root_candidate(&mut candidates, CHAT_APP_QQ, path);
        }

        candidates
    }

    /// 纳入候选，并折叠嵌套关系。
    ///
    /// 嵌套候选只保留最外层：例如 QQ 的 `data` 根与其下的 `data\nt_qq` 同时被识别时，
    /// 迁移整棵 `data` 已覆盖后者，再把内层也列出来会误导用户。
    fn push_chat_root_candidate(
        candidates: &mut Vec<ChatDataRootCandidate>,
        app: &'static str,
        path: PathBuf,
    ) {
        if !path.is_dir() {
            return;
        }
        let key = Self::normalize_path_key(&path);

        // 同应用已有候选包含新候选（或与之相同）：新候选是冗余内层，跳过。
        let covered = candidates.iter().any(|existing| {
            existing.app == app
                && Self::path_is_same_or_ancestor(&Self::normalize_path_key(&existing.path), &key)
        });
        if covered {
            return;
        }

        // 新候选比已有候选更外层：移除被它覆盖的同应用内层候选。
        candidates.retain(|existing| {
            !(existing.app == app
                && Self::path_is_same_or_ancestor(&key, &Self::normalize_path_key(&existing.path)))
        });
        candidates.push(ChatDataRootCandidate { app, path });
    }

    /// `ancestor` 是否等于 `candidate` 或它的祖先（按路径段边界判断）。
    fn path_is_same_or_ancestor(ancestor: &str, candidate: &str) -> bool {
        if ancestor == candidate {
            return true;
        }
        candidate
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('\\'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn ancestor_matching_respects_segment_boundaries() {
        assert!(SocialScanner::path_is_same_or_ancestor(
            r"d:\tencent files",
            r"d:\tencent files\nt_qq"
        ));
        assert!(SocialScanner::path_is_same_or_ancestor(
            r"d:\tencent files",
            r"d:\tencent files"
        ));
        // 名字前缀相同的兄弟目录不能被当成子目录
        assert!(!SocialScanner::path_is_same_or_ancestor(
            r"d:\tencent files",
            r"d:\tencent files2"
        ));
        assert!(!SocialScanner::path_is_same_or_ancestor(
            r"d:\tencent files\nt_qq",
            r"d:\tencent files"
        ));
    }

    #[test]
    fn nested_candidates_collapse_to_outermost_root() {
        let root = std::env::temp_dir().join(format!(
            "lightc-chat-roots-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let outer = root.join("Tencent Files");
        let inner = outer.join("nt_qq");
        std::fs::create_dir_all(inner.join("global")).unwrap();

        let mut candidates: Vec<ChatDataRootCandidate> = Vec::new();
        SocialScanner::push_chat_root_candidate(&mut candidates, CHAT_APP_QQ, inner);
        SocialScanner::push_chat_root_candidate(&mut candidates, CHAT_APP_QQ, outer.clone());

        assert_eq!(candidates.len(), 1, "内层候选应被外层覆盖");
        assert_eq!(candidates[0].path, outer);
        // 外层先入列时，后来的内层不应再被加入
        SocialScanner::push_chat_root_candidate(&mut candidates, CHAT_APP_QQ, candidates[0].path.join("nt_qq"));
        assert_eq!(candidates.len(), 1);

        let _ = std::fs::remove_dir_all(Path::new(&root));
    }
}
