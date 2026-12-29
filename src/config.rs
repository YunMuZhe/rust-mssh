use crate::crypto::{decrypt_secret, encrypt_secret, is_encrypted};
use anyhow::{bail, Context, Result};
use directories::ProjectDirs;
use egui::{Key, Modifiers};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthMethod {
    Password {
        password: String,
    },
    PrivateKey {
        path: String,
        #[serde(default)]
        passphrase: String,
    },
}

impl Default for AuthMethod {
    fn default() -> Self {
        AuthMethod::Password {
            password: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_group")]
    pub group: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_user")]
    pub username: String,
    #[serde(default)]
    pub auth: AuthMethod,
    #[serde(default)]
    pub jump_host_id: Option<String>,
    #[serde(default)]
    pub note: String,
}

fn default_group() -> String {
    "默认分组".to_string()
}

fn default_port() -> u16 {
    22
}

fn default_user() -> String {
    "root".to_string()
}

impl HostConfig {
    pub fn new_empty() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: String::new(),
            group: default_group(),
            host: String::new(),
            port: default_port(),
            username: default_user(),
            auth: AuthMethod::default(),
            jump_host_id: None,
            note: String::new(),
        }
    }

    pub fn display_label(&self) -> String {
        if self.name.trim().is_empty() {
            format!("{}@{}:{}", self.username, self.host, self.port)
        } else {
            self.name.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RightClickAction {
    /// Show context menu (Copy / Paste / Clear / Interrupt / Reconnect)
    #[default]
    ContextMenu,
    /// Xshell / PuTTY style: copy if text is selected, otherwise paste directly
    SmartCopyPaste,
}

/// Customizable keyboard shortcut, e.g. "Ctrl+Shift+C", "Ctrl+Tab", "Alt+Right".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeybindingsConfig {
    #[serde(default = "kb_next_tab")]
    pub next_tab: String,
    #[serde(default = "kb_prev_tab")]
    pub prev_tab: String,
    #[serde(default = "kb_close_tab")]
    pub close_tab: String,
    #[serde(default = "kb_toggle_grid")]
    pub toggle_grid: String,
    #[serde(default = "kb_toggle_sync")]
    pub toggle_sync: String,
    #[serde(default = "kb_toggle_zoom")]
    pub toggle_zoom: String,
    #[serde(default = "kb_copy")]
    pub copy: String,
    #[serde(default = "kb_paste")]
    pub paste: String,
    #[serde(default = "kb_font_inc")]
    pub font_increase: String,
    #[serde(default = "kb_font_dec")]
    pub font_decrease: String,
}

fn kb_next_tab() -> String {
    "Ctrl+Tab".to_string()
}
fn kb_prev_tab() -> String {
    "Ctrl+Shift+Tab".to_string()
}
fn kb_close_tab() -> String {
    "Ctrl+Shift+W".to_string()
}
fn kb_toggle_grid() -> String {
    "Ctrl+Shift+G".to_string()
}
fn kb_toggle_sync() -> String {
    "Ctrl+Shift+S".to_string()
}
fn kb_toggle_zoom() -> String {
    "Ctrl+Shift+Z".to_string()
}
fn kb_copy() -> String {
    "Ctrl+Shift+C".to_string()
}
fn kb_paste() -> String {
    "Ctrl+Shift+V".to_string()
}
fn kb_font_inc() -> String {
    "Ctrl+Equals".to_string()
}
fn kb_font_dec() -> String {
    "Ctrl+Minus".to_string()
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            next_tab: kb_next_tab(),
            prev_tab: kb_prev_tab(),
            close_tab: kb_close_tab(),
            toggle_grid: kb_toggle_grid(),
            toggle_sync: kb_toggle_sync(),
            toggle_zoom: kb_toggle_zoom(),
            copy: kb_copy(),
            paste: kb_paste(),
            font_increase: kb_font_inc(),
            font_decrease: kb_font_dec(),
        }
    }
}

/// Parse a human-readable shortcut string like "Ctrl+Shift+C" or "Ctrl+Tab"
/// and check if it matches an `egui` key press + modifiers.
pub fn shortcut_matches(spec: &str, key: Key, modifiers: Modifiers) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut want_ctrl = false;
    let mut want_shift = false;
    let mut want_alt = false;
    let mut target_key: Option<Key> = None;

    for part in trimmed.split('+') {
        let p = part.trim().to_lowercase();
        match p.as_str() {
            "ctrl" | "control" | "cmd" => want_ctrl = true,
            "shift" => want_shift = true,
            "alt" | "option" => want_alt = true,
            k => {
                target_key = parse_key_name(k);
            }
        }
    }

    let Some(expected_key) = target_key else {
        return false;
    };

    let has_ctrl = modifiers.ctrl || modifiers.command;
    expected_key == key
        && has_ctrl == want_ctrl
        && modifiers.shift == want_shift
        && modifiers.alt == want_alt
}

fn parse_key_name(name: &str) -> Option<Key> {
    let k = match name {
        "tab" => Key::Tab,
        "enter" | "return" => Key::Enter,
        "esc" | "escape" => Key::Escape,
        "space" => Key::Space,
        "insert" | "ins" => Key::Insert,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "up" | "arrowup" => Key::ArrowUp,
        "down" | "arrowdown" => Key::ArrowDown,
        "left" | "arrowleft" => Key::ArrowLeft,
        "right" | "arrowright" => Key::ArrowRight,
        "equals" | "=" | "+" | "plus" => Key::Equals,
        "minus" | "-" => Key::Minus,
        "a" => Key::A,
        "b" => Key::B,
        "c" => Key::C,
        "d" => Key::D,
        "e" => Key::E,
        "f" => Key::F,
        "g" => Key::G,
        "h" => Key::H,
        "i" => Key::I,
        "j" => Key::J,
        "k" => Key::K,
        "l" => Key::L,
        "m" => Key::M,
        "n" => Key::N,
        "o" => Key::O,
        "p" => Key::P,
        "q" => Key::Q,
        "r" => Key::R,
        "s" => Key::S,
        "t" => Key::T,
        "u" => Key::U,
        "v" => Key::V,
        "w" => Key::W,
        "x" => Key::X,
        "y" => Key::Y,
        "z" => Key::Z,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        _ => return None,
    };
    Some(k)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_true")]
    pub confirm_dangerous_sync_cmd: bool,
    #[serde(default = "default_true")]
    pub confirm_multiline_paste: bool,
    #[serde(default = "default_true")]
    pub select_to_copy: bool,
    #[serde(default = "default_true")]
    pub ctrl_c_copies_when_selected: bool,
    #[serde(default)]
    pub right_click_action: RightClickAction,
    #[serde(default)]
    pub keybindings: KeybindingsConfig,
}

fn default_font_size() -> f32 {
    14.0
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            font_size: default_font_size(),
            confirm_dangerous_sync_cmd: true,
            confirm_multiline_paste: true,
            select_to_copy: true,
            ctrl_c_copies_when_selected: true,
            right_click_action: RightClickAction::ContextMenu,
            keybindings: KeybindingsConfig::default(),
        }
    }
}

impl AppConfig {
    /// Resolve the ordered connection chain from the outermost jump host to the target host.
    /// Example: if C -> jump B -> jump A, returns [A, B, C].
    /// Detects cycles and missing jump host references.
    pub fn resolve_jump_chain(&self, target_host_id: &str) -> Result<Vec<HostConfig>> {
        let by_id: HashMap<&str, &HostConfig> =
            self.hosts.iter().map(|h| (h.id.as_str(), h)).collect();

        let mut chain_rev = Vec::new();
        let mut visited = HashSet::new();
        let mut current_id = Some(target_host_id);

        while let Some(id) = current_id {
            if !visited.insert(id) {
                bail!("检测到跳板机循环引用（请检查跳板机链路配置）");
            }
            let host = by_id
                .get(id)
                .copied()
                .with_context(|| format!("找不到主机配置: {id}"))?;
            chain_rev.push(host.clone());
            current_id = host.jump_host_id.as_deref().filter(|s| !s.is_empty());
        }

        chain_rev.reverse();
        Ok(chain_rev)
    }

    pub fn format_jump_path(&self, target_host_id: &str) -> String {
        match self.resolve_jump_chain(target_host_id) {
            Ok(chain) if chain.len() > 1 => chain
                .iter()
                .map(|h| h.display_label())
                .collect::<Vec<_>>()
                .join(" -> "),
            Ok(_) => "直连".to_string(),
            Err(e) => format!("链路异常: {e}"),
        }
    }

    /// Determine config file path.
    /// Portable mode: prefers `rust-mssh-config.json` next to the executable on Windows.
    pub fn default_config_path() -> PathBuf {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                let portable = exe_dir.join("rust-mssh-config.json");
                if portable.exists() {
                    return portable;
                }
                #[cfg(target_os = "windows")]
                {
                    let probe = exe_dir.join(".rust-mssh-write-test");
                    if fs::write(&probe, b"").is_ok() {
                        let _ = fs::remove_file(&probe);
                        return portable;
                    }
                }
            }
        }

        if let Some(proj_dirs) = ProjectDirs::from("com", "rust-mssh", "rust-mssh") {
            let dir = proj_dirs.config_dir();
            let _ = fs::create_dir_all(dir);
            return dir.join("rust-mssh-config.json");
        }

        PathBuf::from("rust-mssh-config.json")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
        let mut cfg: AppConfig = serde_json::from_str(&raw)
            .with_context(|| format!("解析配置文件失败: {}", path.display()))?;

        let mut had_plaintext = false;
        for host in &mut cfg.hosts {
            match &mut host.auth {
                AuthMethod::Password { password } => {
                    if !password.is_empty() && !is_encrypted(password) {
                        had_plaintext = true;
                    }
                    if let Ok(plain) = decrypt_secret(password) {
                        *password = plain;
                    }
                }
                AuthMethod::PrivateKey { passphrase, .. } => {
                    if !passphrase.is_empty() && !is_encrypted(passphrase) {
                        had_plaintext = true;
                    }
                    if let Ok(plain) = decrypt_secret(passphrase) {
                        *passphrase = plain;
                    }
                }
            }
        }

        // Automatically migrate legacy plaintext credentials on disk to encrypted form
        if had_plaintext {
            let _ = cfg.save_to(path);
        }

        Ok(cfg)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let mut to_save = self.clone();
        for host in &mut to_save.hosts {
            match &mut host.auth {
                AuthMethod::Password { password } => {
                    if !password.is_empty() {
                        *password = encrypt_secret(password)?;
                    }
                }
                AuthMethod::PrivateKey { passphrase, .. } => {
                    if !passphrase.is_empty() {
                        *passphrase = encrypt_secret(passphrase)?;
                    }
                }
            }
        }

        let data = serde_json::to_string_pretty(&to_save)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, data)
            .with_context(|| format!("写入临时配置失败: {}", tmp.display()))?;
        fs::rename(&tmp, path)
            .with_context(|| format!("替换配置文件失败: {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_host(id: &str, name: &str, jump: Option<&str>) -> HostConfig {
        HostConfig {
            id: id.to_string(),
            name: name.to_string(),
            group: "prod".to_string(),
            host: format!("10.0.0.{}", id),
            port: 22,
            username: "root".to_string(),
            auth: AuthMethod::Password {
                password: "secret".to_string(),
            },
            jump_host_id: jump.map(|s| s.to_string()),
            note: String::new(),
        }
    }

    #[test]
    fn test_resolve_multi_hop_jump_chain() {
        let cfg = AppConfig {
            hosts: vec![
                make_host("1", "bastion-a", None),
                make_host("2", "bastion-b", Some("1")),
                make_host("3", "prod-db", Some("2")),
            ],
            ..Default::default()
        };

        let chain = cfg.resolve_jump_chain("3").expect("should resolve");
        let names: Vec<&str> = chain.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, vec!["bastion-a", "bastion-b", "prod-db"]);
        assert_eq!(cfg.format_jump_path("3"), "bastion-a -> bastion-b -> prod-db");
    }

    #[test]
    fn test_resolve_jump_chain_detects_cycle() {
        let cfg = AppConfig {
            hosts: vec![
                make_host("1", "a", Some("2")),
                make_host("2", "b", Some("1")),
            ],
            ..Default::default()
        };

        let err = cfg.resolve_jump_chain("1").unwrap_err();
        assert!(err.to_string().contains("循环引用"));
    }

    #[test]
    fn test_resolve_jump_chain_missing_hop() {
        let cfg = AppConfig {
            hosts: vec![make_host("1", "target", Some("999"))],
            ..Default::default()
        };

        let err = cfg.resolve_jump_chain("1").unwrap_err();
        assert!(err.to_string().contains("找不到主机配置"));
    }

    #[test]
    fn test_shortcut_matcher() {
        assert!(shortcut_matches("Ctrl+Tab", Key::Tab, Modifiers::CTRL));
        assert!(!shortcut_matches(
            "Ctrl+Tab",
            Key::Tab,
            Modifiers::CTRL | Modifiers::SHIFT
        ));
        assert!(shortcut_matches(
            "Ctrl+Shift+Tab",
            Key::Tab,
            Modifiers::CTRL | Modifiers::SHIFT
        ));
        assert!(shortcut_matches(
            "Ctrl+Shift+C",
            Key::C,
            Modifiers::CTRL | Modifiers::SHIFT
        ));
    }
}
