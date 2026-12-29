use crate::config::{AppConfig, AuthMethod, HostConfig};
use anyhow::{bail, Context, Result};
use calamine::{open_workbook_auto, Data, Reader};
use rust_xlsxwriter::{Format, Workbook};
use std::collections::HashMap;
use std::path::Path;
use uuid::Uuid;

pub struct ImportSummary {
    pub added: usize,
    pub updated: usize,
    pub warnings: Vec<String>,
}

const HEADERS: &[&str] = &[
    "名称",
    "分组",
    "主机地址",
    "端口",
    "用户名",
    "认证方式(password/key)",
    "密码",
    "私钥路径",
    "私钥口令",
    "上级跳板机名称",
    "备注",
];

/// Generate a ready-to-edit Excel (.xlsx) template with example rows (including jump host & comma password).
pub fn export_excel_template(path: &Path) -> Result<()> {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.set_name("Hosts")?;

    let header_fmt = Format::new().set_bold();

    for (col, title) in HEADERS.iter().enumerate() {
        sheet.write_string_with_format(0, col as u16, *title, &header_fmt)?;
        let width = match col {
            0 | 1 | 2 | 6 | 9 => 18.0,
            7 | 10 => 24.0,
            5 => 22.0,
            _ => 12.0,
        };
        sheet.set_column_width(col as u16, width)?;
    }

    let examples: &[&[&str]] = &[
        &[
            "跳板机-A",
            "跳板机",
            "1.2.3.4",
            "22",
            "ops",
            "password",
            "Jump,Pass#123",
            "",
            "",
            "",
            "外网入口跳板机（演示密码可含英文逗号）",
        ],
        &[
            "生产Web-01",
            "生产集群",
            "10.0.0.11",
            "22",
            "root",
            "password",
            "Prod@2026",
            "",
            "",
            "跳板机-A",
            "通过跳板机-A连接",
        ],
        &[
            "生产Web-02",
            "生产集群",
            "10.0.0.12",
            "22",
            "root",
            "key",
            "",
            "C:\\Users\\admin\\.ssh\\id_ed25519",
            "",
            "跳板机-A",
            "私钥认证示例",
        ],
    ];

    for (r_idx, row) in examples.iter().enumerate() {
        for (c_idx, val) in row.iter().enumerate() {
            sheet.write_string((r_idx + 1) as u32, c_idx as u16, *val)?;
        }
    }

    workbook
        .save(path)
        .with_context(|| format!("导出 Excel 模板失败: {}", path.display()))?;
    Ok(())
}

struct RawRow {
    row_num: usize,
    name: String,
    group: String,
    host: String,
    port: u16,
    username: String,
    auth: AuthMethod,
    jump_host_name: String,
    note: String,
}

/// Import hosts from `.xlsx`, `.xls`, or `.csv` into `config`.
/// Resolves `上级跳板机名称` in a second pass so multi-hop chains work regardless of row order.
pub fn import_hosts_from_file(path: &Path, config: &mut AppConfig) -> Result<ImportSummary> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    let table: Vec<Vec<String>> = match ext.as_str() {
        "xlsx" | "xls" | "xlsm" | "ods" => read_excel_rows(path)?,
        "csv" => read_csv_rows(path)?,
        _ => bail!("不支持的文件格式: .{ext}（请使用 .xlsx 或 .csv）"),
    };

    if table.is_empty() {
        bail!("文件为空");
    }

    let mut warnings = Vec::new();
    let mut parsed_rows = Vec::new();

    // Detect whether first row is a header row
    let start_idx = if looks_like_header(&table[0]) { 1 } else { 0 };

    for (offset, cols) in table.iter().skip(start_idx).enumerate() {
        let row_num = start_idx + offset + 1;
        let get = |i: usize| cols.get(i).map(|s| s.trim()).unwrap_or("");

        // Skip completely empty rows
        if cols.iter().all(|c| c.trim().is_empty()) {
            continue;
        }

        let host = get(2).to_string();
        if host.is_empty() {
            warnings.push(format!("第 {row_num} 行缺少主机地址，已跳过"));
            continue;
        }

        let username = {
            let u = get(4);
            if u.is_empty() {
                "root".to_string()
            } else {
                u.to_string()
            }
        };

        let port: u16 = {
            let p = get(3);
            if p.is_empty() {
                22
            } else {
                match p.parse::<u16>() {
                    Ok(v) if v > 0 => v,
                    _ => {
                        warnings.push(format!("第 {row_num} 行端口 '{p}' 无效，已默认使用 22"));
                        22
                    }
                }
            }
        };

        let name = {
            let n = get(0);
            if n.is_empty() {
                format!("{username}@{host}")
            } else {
                n.to_string()
            }
        };

        let group = {
            let g = get(1);
            if g.is_empty() {
                "默认分组".to_string()
            } else {
                g.to_string()
            }
        };

        let auth_raw = get(5).to_lowercase();
        let password = cols.get(6).cloned().unwrap_or_default(); // preserve exact password whitespace!
        let key_path = get(7).to_string();
        let passphrase = cols.get(8).cloned().unwrap_or_default();

        let auth = if auth_raw.contains("key") || auth_raw.contains("私钥") {
            AuthMethod::PrivateKey {
                path: key_path,
                passphrase,
            }
        } else {
            AuthMethod::Password { password }
        };

        let jump_host_name = get(9).to_string();
        let note = get(10).to_string();

        parsed_rows.push(RawRow {
            row_num,
            name,
            group,
            host,
            port,
            username,
            auth,
            jump_host_name,
            note,
        });
    }

    // Pass 1: upsert hosts (match existing by name)
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut pending_jumps: Vec<(String, String, usize)> = Vec::new(); // (host_id, jump_name, row_num)

    for row in parsed_rows {
        let existing_idx = config
            .hosts
            .iter()
            .position(|h| !h.name.is_empty() && h.name == row.name);

        let host_id = if let Some(idx) = existing_idx {
            let id = config.hosts[idx].id.clone();
            config.hosts[idx].group = row.group;
            config.hosts[idx].host = row.host;
            config.hosts[idx].port = row.port;
            config.hosts[idx].username = row.username;
            config.hosts[idx].auth = row.auth;
            config.hosts[idx].note = row.note;
            config.hosts[idx].jump_host_id = None;
            updated += 1;
            id
        } else {
            let id = Uuid::new_v4().to_string();
            config.hosts.push(HostConfig {
                id: id.clone(),
                name: row.name,
                group: row.group,
                host: row.host,
                port: row.port,
                username: row.username,
                auth: row.auth,
                jump_host_id: None,
                note: row.note,
            });
            added += 1;
            id
        };

        if !row.jump_host_name.is_empty() {
            pending_jumps.push((host_id, row.jump_host_name, row.row_num));
        }
    }

    // Pass 2: resolve jump_host_name -> jump_host_id
    let name_to_id: HashMap<String, String> = config
        .hosts
        .iter()
        .map(|h| (h.name.clone(), h.id.clone()))
        .collect();

    for (host_id, jump_name, row_num) in pending_jumps {
        if let Some(jump_id) = name_to_id.get(&jump_name) {
            if jump_id == &host_id {
                warnings.push(format!("第 {row_num} 行跳板机不能指向自己，已忽略"));
                continue;
            }
            if let Some(h) = config.hosts.iter_mut().find(|h| h.id == host_id) {
                h.jump_host_id = Some(jump_id.clone());
            }
        } else {
            warnings.push(format!(
                "第 {row_num} 行找不到跳板机 '{jump_name}'，已按直连导入"
            ));
        }
    }

    // Validate no jump cycles were introduced
    let ids: Vec<String> = config.hosts.iter().map(|h| h.id.clone()).collect();
    for id in ids {
        if let Err(err) = config.resolve_jump_chain(&id) {
            if let Some(h) = config.hosts.iter_mut().find(|h| h.id == id) {
                warnings.push(format!("主机 '{}' 跳板机链路异常（{err}），已重置为直连", h.name));
                h.jump_host_id = None;
            }
        }
    }

    Ok(ImportSummary {
        added,
        updated,
        warnings,
    })
}

fn looks_like_header(first_row: &[String]) -> bool {
    let joined = first_row.join(" ").to_lowercase();
    joined.contains("主机") || joined.contains("host") || joined.contains("名称") || joined.contains("ip")
}

fn read_excel_rows(path: &Path) -> Result<Vec<Vec<String>>> {
    let mut workbook = open_workbook_auto(path)
        .with_context(|| format!("无法打开 Excel 文件: {}", path.display()))?;
    let sheet_name = workbook
        .sheet_names()
        .first()
        .cloned()
        .context("Excel 文件中没有工作表")?;
    let range = workbook
        .worksheet_range(&sheet_name)
        .with_context(|| format!("读取工作表 '{sheet_name}' 失败"))?;

    let mut rows = Vec::new();
    for r in range.rows() {
        let cells: Vec<String> = r.iter().map(cell_to_string).collect();
        rows.push(cells);
    }
    Ok(rows)
}

fn cell_to_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => {
            if f.fract() == 0.0 {
                format!("{:.0}", f)
            } else {
                f.to_string()
            }
        }
        Data::Bool(b) => b.to_string(),
        Data::DateTime(dt) => dt.to_string(),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(_) => String::new(),
    }
}

fn read_csv_rows(path: &Path) -> Result<Vec<Vec<String>>> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_path(path)
        .with_context(|| format!("无法打开 CSV 文件: {}", path.display()))?;

    let mut rows = Vec::new();
    for rec in rdr.records() {
        let rec = rec.context("解析 CSV 行失败")?;
        rows.push(rec.iter().map(|s| s.to_string()).collect());
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_excel_template_roundtrip_with_comma_password_and_jump_host() {
        let tmp = std::env::temp_dir().join(format!("rust-mssh-test-{}.xlsx", Uuid::new_v4()));
        export_excel_template(&tmp).expect("export template");

        let mut cfg = AppConfig::default();
        let summary = import_hosts_from_file(&tmp, &mut cfg).expect("import template");
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(summary.added, 3);
        assert_eq!(summary.updated, 0);
        assert!(summary.warnings.is_empty());

        let bastion = cfg.hosts.iter().find(|h| h.name == "跳板机-A").unwrap();
        assert_eq!(
            bastion.auth,
            AuthMethod::Password {
                password: "Jump,Pass#123".to_string()
            }
        );

        let web1 = cfg.hosts.iter().find(|h| h.name == "生产Web-01").unwrap();
        assert_eq!(web1.jump_host_id.as_deref(), Some(bastion.id.as_str()));
        assert_eq!(cfg.format_jump_path(&web1.id), "跳板机-A -> 生产Web-01");
    }
}
