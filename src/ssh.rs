use crate::config::{AuthMethod, HostConfig};
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use russh::client::{self, Handle};
use russh::ChannelMsg;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum SessionCommand {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Disconnect,
}

#[derive(Debug)]
pub enum SessionEvent {
    Status(String),
    Connected,
    Output(Vec<u8>),
    Error(String),
    Disconnected(String),
}

pub(crate) struct ClientHandler;

#[async_trait]
impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh_keys::ssh_key::PublicKey,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

fn make_ssh_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        inactivity_timeout: Some(Duration::from_secs(300)),
        ..Default::default()
    })
}

async fn authenticate_handle(handle: &mut Handle<ClientHandler>, host: &HostConfig) -> Result<()> {
    match &host.auth {
        AuthMethod::Password { password } => {
            let ok = handle
                .authenticate_password(&host.username, password)
                .await
                .with_context(|| format!("密码认证请求失败 ({})", host.display_label()))?;
            if !ok {
                bail!("密码认证被拒绝: {}@{}", host.username, host.host);
            }
        }
        AuthMethod::PrivateKey { path, passphrase } => {
            let pass = if passphrase.is_empty() {
                None
            } else {
                Some(passphrase.as_str())
            };
            let key_pair = russh_keys::load_secret_key(path, pass)
                .with_context(|| format!("加载私钥失败: {path}"))?;
            let ok = handle
                .authenticate_publickey(&host.username, Arc::new(key_pair))
                .await
                .with_context(|| format!("私钥认证请求失败 ({})", host.display_label()))?;
            if !ok {
                bail!("私钥认证被拒绝: {}@{}", host.username, host.host);
            }
        }
    }
    Ok(())
}

/// Connect through an arbitrary-length jump host chain (0, 1, or N hops).
/// Returns all open handles in order (keep them all alive until the session finishes).
pub(crate) async fn connect_jump_chain<F>(
    chain: &[HostConfig],
    mut on_status: F,
) -> Result<Vec<Handle<ClientHandler>>>
where
    F: FnMut(String),
{
    if chain.is_empty() {
        bail!("主机连接链为空");
    }

    let mut handles: Vec<Handle<ClientHandler>> = Vec::with_capacity(chain.len());

    for (idx, hop) in chain.iter().enumerate() {
        let step_msg = if chain.len() == 1 {
            format!("正在连接 {} ({}:{})...", hop.display_label(), hop.host, hop.port)
        } else {
            format!(
                "正在连接第 {}/{} 跳: {} ({}:{})...",
                idx + 1,
                chain.len(),
                hop.display_label(),
                hop.host,
                hop.port
            )
        };
        on_status(step_msg);

        let ssh_cfg = make_ssh_config();
        let mut handle = if idx == 0 {
            let addr = (hop.host.as_str(), hop.port);
            tokio::time::timeout(
                Duration::from_secs(15),
                client::connect(ssh_cfg, addr, ClientHandler),
            )
            .await
            .map_err(|_| anyhow!("连接超时: {}:{}", hop.host, hop.port))?
            .with_context(|| format!("无法连接到 {}:{}", hop.host, hop.port))?
        } else {
            let prev = handles
                .last()
                .ok_or_else(|| anyhow!("内部错误: 缺少上一跳句柄"))?;
            let direct_chan = tokio::time::timeout(
                Duration::from_secs(15),
                prev.channel_open_direct_tcpip(&hop.host, hop.port as u32, "127.0.0.1", 0),
            )
            .await
            .map_err(|_| anyhow!("跳板机转发超时: {}:{}", hop.host, hop.port))?
            .with_context(|| format!("跳板机打开到 {}:{} 的隧道失败", hop.host, hop.port))?;

            let stream = direct_chan.into_stream();
            tokio::time::timeout(
                Duration::from_secs(15),
                client::connect_stream(ssh_cfg, stream, ClientHandler),
            )
            .await
            .map_err(|_| anyhow!("经由跳板机握手超时: {}:{}", hop.host, hop.port))?
            .with_context(|| format!("经由跳板机连接 {}:{} 失败", hop.host, hop.port))?
        };

        authenticate_handle(&mut handle, hop).await?;
        handles.push(handle);
    }

    Ok(handles)
}

pub(crate) async fn disconnect_handles(mut handles: Vec<Handle<ClientHandler>>) {
    while let Some(h) = handles.pop() {
        let _ = h
            .disconnect(russh::Disconnect::ByApplication, "closed", "en")
            .await;
    }
}

/// Spawn an async SSH session task (supporting 0, 1, or N jump hops) and return command/event channels.
pub fn spawn_ssh_session(
    rt: &tokio::runtime::Handle,
    chain: Vec<HostConfig>,
    initial_cols: u16,
    initial_rows: u16,
    repaint_ctx: egui::Context,
) -> (
    mpsc::UnboundedSender<SessionCommand>,
    mpsc::UnboundedReceiver<SessionEvent>,
) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = mpsc::unbounded_channel();

    rt.spawn(async move {
        if let Err(err) =
            run_session(chain, initial_cols, initial_rows, cmd_rx, &evt_tx, &repaint_ctx).await
        {
            let _ = evt_tx.send(SessionEvent::Error(format!("{err:#}")));
            repaint_ctx.request_repaint();
        }
    });

    (cmd_tx, evt_rx)
}

async fn run_session(
    chain: Vec<HostConfig>,
    initial_cols: u16,
    initial_rows: u16,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    evt_tx: &mpsc::UnboundedSender<SessionEvent>,
    repaint_ctx: &egui::Context,
) -> Result<()> {
    let handles = connect_jump_chain(&chain, |msg| {
        let _ = evt_tx.send(SessionEvent::Status(msg));
        repaint_ctx.request_repaint();
    })
    .await?;

    let target = handles
        .last()
        .ok_or_else(|| anyhow!("内部错误: 目标连接不存在"))?;

    let mut channel = target
        .channel_open_session()
        .await
        .context("打开 SSH 会话通道失败")?;

    channel
        .request_pty(
            false,
            "xterm-256color",
            initial_cols.max(20) as u32,
            initial_rows.max(5) as u32,
            0,
            0,
            &[],
        )
        .await
        .context("申请 PTY 终端失败")?;

    channel
        .request_shell(false)
        .await
        .context("启动远端 Shell 失败")?;

    let _ = evt_tx.send(SessionEvent::Connected);
    repaint_ctx.request_repaint();

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(SessionCommand::Input(bytes)) => {
                        if !bytes.is_empty() {
                            channel.data(bytes.as_slice()).await.context("发送输入失败")?;
                        }
                    }
                    Some(SessionCommand::Resize { cols, rows }) => {
                        let _ = channel
                            .window_change(cols.max(10) as u32, rows.max(4) as u32, 0, 0)
                            .await;
                    }
                    Some(SessionCommand::Disconnect) | None => {
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        let _ = evt_tx.send(SessionEvent::Disconnected("已主动断开连接".to_string()));
                        repaint_ctx.request_repaint();
                        break;
                    }
                }
            }
            maybe_msg = channel.wait() => {
                match maybe_msg {
                    Some(ChannelMsg::Data { data }) => {
                        let _ = evt_tx.send(SessionEvent::Output(data.to_vec()));
                        repaint_ctx.request_repaint();
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let _ = evt_tx.send(SessionEvent::Output(data.to_vec()));
                        repaint_ctx.request_repaint();
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        let _ = evt_tx.send(SessionEvent::Disconnected(format!(
                            "远端会话已退出 (exit code: {exit_status})"
                        )));
                        repaint_ctx.request_repaint();
                        break;
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        let _ = evt_tx.send(SessionEvent::Disconnected("连接已关闭".to_string()));
                        repaint_ctx.request_repaint();
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    disconnect_handles(handles).await;
    Ok(())
}
