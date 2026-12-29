use anyhow::{bail, Context, Result};
use directories::ProjectDirs;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspacePreset {
    pub id: String,
    pub name: String,
    pub host_ids: Vec<String>,
}

impl WorkspacePreset {
    pub fn new(name: String, host_ids: Vec<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            host_ids,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub hosts: Vec<HostConfig>,
    #[serde(default)]
    pub presets: Vec<WorkspacePreset>,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_true")]
    pub confirm_dangerous_sync_cmd: bool,
    #[serde(default = "default_true")]
    pub confirm_multiline_paste: bool,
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
            presets: Vec::new(),
            font_size: default_font_size(),
            confirm_dangerous_sync_cmd: true,
            confirm_multiline_paste: true,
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
                .join(" → "),
            Ok(_) => "直连".to_string(),
            Err(e) => format!("链路异常: {e}"),
        }
    }

    /// Determine config file path.
    /// Portable mode: if `rust-mssh-config.json` exists next to the executable (or executable dir is writable on Windows),
    /// use that; otherwise fall back to standard OS config directory.
    pub fn default_config_path() -> PathBuf {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                let portable = exe_dir.join("rust-mssh-config.json");
                if portable.exists() {
                    return portable;
                }
                #[cfg(target_os = "windows")]
                {
                    // Prefer portable config next to the .exe on Windows Server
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
        let cfg: AppConfig = serde_json::from_str(&raw)
            .with_context(|| format!("解析配置文件失败: {}", path.display()))?;
        Ok(cfg)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let data = serde_json::to_string_pretty(self)?;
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
        assert_eq!(cfg.format_jump_path("3"), "bastion-a → bastion-b → prod-db");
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
}
