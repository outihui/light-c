// ============================================================================
// 聊天软件运行状态检查
//
// 微信 / QQ 的消息数据库（含 WAL）只在进程完全退出后才处于一致状态；
// 进程还在运行时复制，可能得到半写入的数据库，导致迁移后打不开聊天记录。
// 迁移、迁回、修复映射前都必须确认对应软件已退出。
// ============================================================================

/// 指定聊天软件正在运行的主进程名；读取不到进程列表时返回 Err（宁可停下也不盲搬）。
pub fn running_chat_processes(app: &str) -> Result<Vec<String>, String> {
    let expected: &[&str] = match app {
        "wechat" => &["wechat.exe", "weixin.exe"],
        "qq" => &["qq.exe"],
        _ => return Ok(Vec::new()),
    };
    let names = list_process_names()?;
    Ok(names
        .into_iter()
        .filter(|name| {
            expected
                .iter()
                .any(|target| name.eq_ignore_ascii_case(target))
        })
        .collect())
}

/// 要求聊天软件已经完全退出，否则返回带进程名的错误，由前端提示用户先退出。
pub fn ensure_chat_apps_closed(app: &str) -> Result<(), String> {
    let running = running_chat_processes(app)?;
    if running.is_empty() {
        return Ok(());
    }
    let app_label = match app {
        "wechat" => "微信",
        "qq" => "QQ",
        _ => "聊天软件",
    };
    Err(format!(
        "检测到{}仍在运行（{}）。请先从托盘完全退出，再重新操作。",
        app_label,
        running.join("、")
    ))
}

fn list_process_names() -> Result<Vec<String>, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        // CREATE_NO_WINDOW：后台调用 tasklist，不弹出控制台窗口。
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let output = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|error| format!("读取进程列表失败: {}", error))?;
        if !output.status.success() {
            return Err("读取进程列表失败，无法确认聊天软件是否已退出".to_string());
        }
        // tasklist 的 CSV 输出每行形如 "QQ.exe","1234","Console","1","120,000 K"。
        // 进程名只含 ASCII，不受系统代码页影响；取第一列引号内文本即可。
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut names = Vec::new();
        for line in stdout.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix('"') else {
                continue;
            };
            let Some(end) = rest.find('"') else {
                continue;
            };
            names.push(rest[..end].to_string());
        }
        Ok(names)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(Vec::new())
    }
}
