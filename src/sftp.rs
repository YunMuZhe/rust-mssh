use crate::config::HostConfig;
use crate::ssh::{connect_jump_chain, disconnect_handles};
use anyhow::{anyhow, Context, Result};
use russh_sftp::client::SftpSession;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct SftpEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug)]
pub enum SftpCommand {
    ListDir(String),
    Upload {
        local_path: PathBuf,
        remote_dir: String,
        overwrite: bool,
    },
    Download {
        remote_path: String,
        local_path: PathBuf,
    },
    MakeDir {
        parent_dir: String,
        name: String,
    },
    Delete {
        remote_path: String,
        is_dir: bool,
        parent_dir: String,
    },
    Disconnect,
}

#[derive(Debug)]
pub enum SftpEvent {
    Status(String),
    DirListing {
        path: String,
        entries: Vec<SftpEntry>,
    },
    TransferProgress {
        label: String,
        done_bytes: u64,
        total_bytes: u64,
    },
    TransferDone(String),
    OverwriteRequired {
        local_path: PathBuf,
        remote_dir: String,
        file_name: String,
    },
    Error(String),
}

pub fn spawn_sftp_session(
    rt: &tokio::runtime::Handle,
    chain: Vec<HostConfig>,
    repaint_ctx: egui::Context,
) -> (
    mpsc::UnboundedSender<SftpCommand>,
    mpsc::UnboundedReceiver<SftpEvent>,
) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = mpsc::unbounded_channel();

    rt.spawn(async move {
        if let Err(err) = run_sftp(chain, cmd_rx, &evt_tx, &repaint_ctx).await {
            let _ = evt_tx.send(SftpEvent::Error(format!("{err:#}")));
            repaint_ctx.request_repaint();
        }
    });

    (cmd_tx, evt_rx)
}

fn join_remote(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

async fn list_directory(sftp: &SftpSession, path: &str) -> Result<(String, Vec<SftpEntry>)> {
    let canonical = sftp
        .canonicalize(path)
        .await
        .with_context(|| format!("无法解析远程目录: {path}"))?;

    let read_dir = sftp
        .read_dir(&canonical)
        .await
        .with_context(|| format!("读取远程目录失败: {canonical}"))?;

    let mut entries = Vec::new();
    for entry in read_dir {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let meta = entry.metadata();
        let is_dir = meta.is_dir();
        let size = meta.size.unwrap_or(0);
        let full_path = join_remote(&canonical, &name);
        entries.push(SftpEntry {
            name,
            path: full_path,
            is_dir,
            size,
        });
    }

    // Directories first, then alphabetical
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok((canonical, entries))
}

async fn run_sftp(
    chain: Vec<HostConfig>,
    mut cmd_rx: mpsc::UnboundedReceiver<SftpCommand>,
    evt_tx: &mpsc::UnboundedSender<SftpEvent>,
    repaint_ctx: &egui::Context,
) -> Result<()> {
    let handles = connect_jump_chain(&chain, |msg| {
        let _ = evt_tx.send(SftpEvent::Status(format!("SFTP: {msg}")));
        repaint_ctx.request_repaint();
    })
    .await?;

    let target = handles
        .last()
        .ok_or_else(|| anyhow!("内部错误: SFTP 目标连接不存在"))?;

    let channel = target
        .channel_open_session()
        .await
        .context("打开 SFTP 会话通道失败")?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .context("启动远端 SFTP 子系统失败")?;

    let sftp = SftpSession::new(channel.into_stream())
        .await
        .context("初始化 SFTP 会话失败")?;

    // Initial directory listing
    let (home, entries) = list_directory(&sftp, ".").await?;
    let _ = evt_tx.send(SftpEvent::DirListing {
        path: home,
        entries,
    });
    repaint_ctx.request_repaint();

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            SftpCommand::ListDir(path) => match list_directory(&sftp, &path).await {
                Ok((real_path, entries)) => {
                    let _ = evt_tx.send(SftpEvent::DirListing {
                        path: real_path,
                        entries,
                    });
                }
                Err(err) => {
                    let _ = evt_tx.send(SftpEvent::Error(format!("{err:#}")));
                }
            },
            SftpCommand::Upload {
                local_path,
                remote_dir,
                overwrite,
            } => {
                let res = upload_file(&sftp, &local_path, &remote_dir, overwrite, evt_tx, repaint_ctx).await;
                if let Err(err) = res {
                    let _ = evt_tx.send(SftpEvent::Error(format!("上传失败: {err:#}")));
                }
            }
            SftpCommand::Download {
                remote_path,
                local_path,
            } => {
                let res = download_file(&sftp, &remote_path, &local_path, evt_tx, repaint_ctx).await;
                if let Err(err) = res {
                    let _ = evt_tx.send(SftpEvent::Error(format!("下载失败: {err:#}")));
                }
            }
            SftpCommand::MakeDir { parent_dir, name } => {
                let target_dir = join_remote(&parent_dir, name.trim());
                match sftp.create_dir(&target_dir).await {
                    Ok(()) => {
                        let _ = evt_tx.send(SftpEvent::TransferDone(format!("已创建目录: {target_dir}")));
                        if let Ok((p, entries)) = list_directory(&sftp, &parent_dir).await {
                            let _ = evt_tx.send(SftpEvent::DirListing { path: p, entries });
                        }
                    }
                    Err(err) => {
                        let _ = evt_tx.send(SftpEvent::Error(format!("创建目录失败: {err}")));
                    }
                }
            }
            SftpCommand::Delete {
                remote_path,
                is_dir,
                parent_dir,
            } => {
                let del_res = if is_dir {
                    sftp.remove_dir(&remote_path).await
                } else {
                    sftp.remove_file(&remote_path).await
                };
                match del_res {
                    Ok(()) => {
                        let _ = evt_tx.send(SftpEvent::TransferDone(format!("已删除: {remote_path}")));
                        if let Ok((p, entries)) = list_directory(&sftp, &parent_dir).await {
                            let _ = evt_tx.send(SftpEvent::DirListing { path: p, entries });
                        }
                    }
                    Err(err) => {
                        let _ = evt_tx.send(SftpEvent::Error(format!(
                            "删除失败（若为非空目录请先清空）: {err}"
                        )));
                    }
                }
            }
            SftpCommand::Disconnect => break,
        }
        repaint_ctx.request_repaint();
    }

    let _ = sftp.close().await;
    disconnect_handles(handles).await;
    Ok(())
}

async fn upload_file(
    sftp: &SftpSession,
    local_path: &PathBuf,
    remote_dir: &str,
    overwrite: bool,
    evt_tx: &mpsc::UnboundedSender<SftpEvent>,
    repaint_ctx: &egui::Context,
) -> Result<()> {
    let file_name = local_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("无效的本地文件名"))?
        .to_string();

    let remote_path = join_remote(remote_dir, &file_name);
    if !overwrite && sftp.try_exists(&remote_path).await.unwrap_or(false) {
        let _ = evt_tx.send(SftpEvent::OverwriteRequired {
            local_path: local_path.clone(),
            remote_dir: remote_dir.to_string(),
            file_name,
        });
        repaint_ctx.request_repaint();
        return Ok(());
    }

    let meta = tokio::fs::metadata(local_path)
        .await
        .with_context(|| format!("读取本地文件失败: {}", local_path.display()))?;
    let total_bytes = meta.len();

    let mut local_file = tokio::fs::File::open(local_path).await?;
    let mut remote_file = sftp
        .create(&remote_path)
        .await
        .with_context(|| format!("创建远程文件失败: {remote_path}"))?;

    let mut buf = vec![0u8; 64 * 1024];
    let mut done_bytes = 0u64;
    let label = format!("上传 {file_name}");

    loop {
        let n = local_file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        remote_file.write_all(&buf[..n]).await?;
        done_bytes += n as u64;
        let _ = evt_tx.send(SftpEvent::TransferProgress {
            label: label.clone(),
            done_bytes,
            total_bytes,
        });
        repaint_ctx.request_repaint();
    }
    remote_file.flush().await?;
    drop(remote_file);

    let _ = evt_tx.send(SftpEvent::TransferDone(format!(
        "上传完成: {file_name} ({})",
        format_bytes(done_bytes)
    )));
    if let Ok((p, entries)) = list_directory(sftp, remote_dir).await {
        let _ = evt_tx.send(SftpEvent::DirListing { path: p, entries });
    }
    repaint_ctx.request_repaint();
    Ok(())
}

async fn download_file(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &PathBuf,
    evt_tx: &mpsc::UnboundedSender<SftpEvent>,
    repaint_ctx: &egui::Context,
) -> Result<()> {
    let remote_meta = sftp.metadata(remote_path).await.ok();
    let total_bytes = remote_meta.and_then(|m| m.size).unwrap_or(0);

    let mut remote_file = sftp
        .open(remote_path)
        .await
        .with_context(|| format!("打开远程文件失败: {remote_path}"))?;
    let mut local_file = tokio::fs::File::create(local_path)
        .await
        .with_context(|| format!("创建本地文件失败: {}", local_path.display()))?;

    let file_name = remote_path
        .rsplit('/')
        .next()
        .unwrap_or(remote_path)
        .to_string();
    let label = format!("下载 {file_name}");

    let mut buf = vec![0u8; 64 * 1024];
    let mut done_bytes = 0u64;

    loop {
        let n = remote_file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        local_file.write_all(&buf[..n]).await?;
        done_bytes += n as u64;
        let _ = evt_tx.send(SftpEvent::TransferProgress {
            label: label.clone(),
            done_bytes,
            total_bytes,
        });
        repaint_ctx.request_repaint();
    }
    local_file.flush().await?;

    let _ = evt_tx.send(SftpEvent::TransferDone(format!(
        "下载完成: {} ({})",
        local_path.display(),
        format_bytes(done_bytes)
    )));
    repaint_ctx.request_repaint();
    Ok(())
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
