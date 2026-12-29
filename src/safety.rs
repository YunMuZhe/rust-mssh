/// Safety guards for multi-screen synchronized input.
/// Detects high-risk commands and multi-line pastes before broadcasting.

const DANGEROUS_PATTERNS: &[(&str, &str)] = &[
    ("rm -rf", "递归强制删除 (rm -rf)"),
    ("rm -fr", "递归强制删除 (rm -fr)"),
    ("mkfs", "格式化磁盘 (mkfs)"),
    ("dd if=", "底层磁盘写入 (dd)"),
    ("shutdown", "关机命令 (shutdown)"),
    ("reboot", "重启命令 (reboot)"),
    ("poweroff", "断电关机 (poweroff)"),
    ("init 0", "关机运行级 (init 0)"),
    ("init 6", "重启运行级 (init 6)"),
    ("halt", "停机命令 (halt)"),
    (":(){:|:&};:", "Fork 炸弹"),
    ("chmod -r 777 /", "根目录危险权限变更"),
    ("chown -r", "递归变更所有者 (chown -R)"),
];

/// Check if a command line being submitted in Sync Mode matches a high-risk pattern.
/// Returns a human-readable warning reason if dangerous.
pub fn detect_dangerous_command(line: &str) -> Option<&'static str> {
    let normalized = line
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    if normalized.is_empty() {
        return None;
    }

    for (pattern, reason) in DANGEROUS_PATTERNS {
        if normalized.contains(pattern) {
            return Some(reason);
        }
    }
    None
}

/// Check whether pasted text contains multiple lines (could execute commands immediately on paste).
pub fn is_multiline_paste(text: &str) -> bool {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    text.contains('\n') || text.contains('\r') && !trimmed.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dangerous_command_detection() {
        assert!(detect_dangerous_command("rm -rf /var/log/*").is_some());
        assert!(detect_dangerous_command("sudo   REBOOT").is_some());
        assert!(detect_dangerous_command("systemctl status nginx").is_none());
        assert!(detect_dangerous_command("tail -f /var/log/syslog").is_none());
    }

    #[test]
    fn test_multiline_paste_detection() {
        assert!(!is_multiline_paste("ls -la"));
        assert!(is_multiline_paste("cd /tmp\nls -la"));
        assert!(is_multiline_paste("echo hi\n"));
    }
}
