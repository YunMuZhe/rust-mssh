use crate::config::{AppConfig, AuthMethod, HostConfig};
use crate::import_export::{export_excel_template, import_hosts_from_file};
use crate::layout::compute_grid;
use crate::safety::{detect_dangerous_command, is_multiline_paste};
use crate::ssh::{spawn_ssh_session, SessionCommand, SessionEvent};
use crate::terminal::{translate_egui_event, TerminalEmulator, TranslatedInput};
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Vec2};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Tabs,
    Grid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PaneStatus {
    Connecting(String),
    Connected,
    Error(String),
    Disconnected(String),
}

struct TerminalPane {
    pane_id: String,
    host_id: String,
    title: String,
    subtitle: String,
    status: PaneStatus,
    participates_in_sync: bool,
    emulator: TerminalEmulator,
    cmd_tx: Option<mpsc::UnboundedSender<SessionCommand>>,
    evt_rx: Option<mpsc::UnboundedReceiver<SessionEvent>>,
}

impl TerminalPane {
    fn new(host: &HostConfig) -> Self {
        Self {
            pane_id: Uuid::new_v4().to_string(),
            host_id: host.id.clone(),
            title: host.display_label(),
            subtitle: format!("{}@{}:{}", host.username, host.host, host.port),
            status: PaneStatus::Connecting("初始化连接...".to_string()),
            participates_in_sync: true,
            emulator: TerminalEmulator::new(80, 24),
            cmd_tx: None,
            evt_rx: None,
        }
    }

    fn connect(
        &mut self,
        rt: &tokio::runtime::Handle,
        config: &AppConfig,
        ctx: &egui::Context,
    ) {
        self.disconnect();
        match config.resolve_jump_chain(&self.host_id) {
            Ok(chain) => {
                let jump_info = config.format_jump_path(&self.host_id);
                self.status = PaneStatus::Connecting(format!("连接中 ({jump_info})..."));
                self.emulator
                    .write_local_line(&format!("开始连接 {} [{}]", self.title, jump_info));
                let (tx, rx) = spawn_ssh_session(
                    rt,
                    chain,
                    self.emulator.cols,
                    self.emulator.rows,
                    ctx.clone(),
                );
                self.cmd_tx = Some(tx);
                self.evt_rx = Some(rx);
            }
            Err(err) => {
                let msg = format!("{err:#}");
                self.status = PaneStatus::Error(msg.clone());
                self.emulator.write_error_line(&msg);
            }
        }
    }

    fn disconnect(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(SessionCommand::Disconnect);
        }
        self.evt_rx = None;
    }

    fn send_input(&mut self, bytes: Vec<u8>) {
        self.emulator.reset_scroll();
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(SessionCommand::Input(bytes));
        }
    }

    fn poll_events(&mut self) {
        let Some(rx) = &mut self.evt_rx else {
            return;
        };
        while let Ok(evt) = rx.try_recv() {
            match evt {
                SessionEvent::Status(msg) => {
                    self.status = PaneStatus::Connecting(msg.clone());
                    self.emulator.write_local_line(&msg);
                }
                SessionEvent::Connected => {
                    self.status = PaneStatus::Connected;
                }
                SessionEvent::Output(bytes) => {
                    self.emulator.process(&bytes);
                }
                SessionEvent::Error(err) => {
                    self.status = PaneStatus::Error(err.clone());
                    self.emulator.write_error_line(&err);
                }
                SessionEvent::Disconnected(reason) => {
                    self.status = PaneStatus::Disconnected(reason.clone());
                    self.emulator.write_local_line(&reason);
                }
            }
        }
    }
}

struct HostEditorState {
    is_new: bool,
    draft: HostConfig,
    error_msg: Option<String>,
}

enum PendingConfirmation {
    DangerousSyncCommand {
        command_preview: String,
        reason: String,
        target_count: usize,
    },
    MultilinePaste {
        text: String,
        target_count: usize,
        is_sync: bool,
    },
}

pub struct RustMsshApp {
    rt: tokio::runtime::Handle,
    config_path: PathBuf,
    config: AppConfig,
    status_toast: Option<String>,

    // Sidebar state
    show_sidebar: bool,
    search_query: String,

    // Terminal view state
    view_mode: ViewMode,
    panes: Vec<TerminalPane>,
    focused_pane_id: Option<String>,
    zoomed_pane_id: Option<String>,
    request_terminal_focus: bool,
    sync_mode: bool,
    sync_line_buffer: String,

    // Modals
    host_editor: Option<HostEditorState>,
    pending_confirm: Option<PendingConfirmation>,
}

impl RustMsshApp {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let config_path = AppConfig::default_config_path();
        let config = AppConfig::load_from(&config_path).unwrap_or_default();

        Self {
            rt,
            config_path,
            config,
            status_toast: None,
            show_sidebar: true,
            search_query: String::new(),
            view_mode: ViewMode::Tabs,
            panes: Vec::new(),
            focused_pane_id: None,
            zoomed_pane_id: None,
            request_terminal_focus: false,
            sync_mode: false,
            sync_line_buffer: String::new(),
            host_editor: None,
            pending_confirm: None,
        }
    }

    fn save_config(&mut self) {
        if let Err(err) = self.config.save_to(&self.config_path) {
            self.status_toast = Some(format!("保存配置失败: {err:#}"));
        }
    }

    fn launch_hosts(&mut self, host_ids: &[String], ctx: &egui::Context) {
        let mut launched = 0usize;
        let mut last_pane_id = None;
        for id in host_ids {
            if let Some(host) = self.config.hosts.iter().find(|h| &h.id == id).cloned() {
                let mut pane = TerminalPane::new(&host);
                pane.connect(&self.rt, &self.config, ctx);
                let pane_id = pane.pane_id.clone();
                self.panes.push(pane);
                last_pane_id = Some(pane_id);
                launched += 1;
            }
        }
        if let Some(pid) = last_pane_id {
            self.focused_pane_id = Some(pid);
            self.zoomed_pane_id = None;
            self.request_terminal_focus = true;
            self.status_toast = Some(format!("已打开 {launched} 个终端"));
        }
    }

    fn handle_export_template(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("rust-mssh-hosts-template.xlsx")
            .add_filter("Excel 文件", &["xlsx"])
            .save_file()
        {
            match export_excel_template(&path) {
                Ok(()) => {
                    self.status_toast = Some(format!("Excel 模板已导出至: {}", path.display()));
                }
                Err(err) => {
                    self.status_toast = Some(format!("导出模板失败: {err:#}"));
                }
            }
        }
    }

    fn handle_import_hosts(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("主机表格 (Excel / CSV)", &["xlsx", "xls", "csv"])
            .pick_file()
        {
            match import_hosts_from_file(&path, &mut self.config) {
                Ok(summary) => {
                    self.save_config();
                    let mut msg = format!(
                        "导入完成：新增 {} 台，更新 {} 台",
                        summary.added, summary.updated
                    );
                    if !summary.warnings.is_empty() {
                        msg.push_str(&format!("（{} 条提示：{}）", summary.warnings.len(), summary.warnings[0]));
                    }
                    self.status_toast = Some(msg);
                }
                Err(err) => {
                    self.status_toast = Some(format!("导入失败: {err:#}"));
                }
            }
        }
    }

    fn is_sync_effective(&self) -> bool {
        self.view_mode == ViewMode::Grid && self.sync_mode && self.panes.len() > 1
    }

    fn active_sync_count(&self) -> usize {
        self.panes
            .iter()
            .filter(|p| p.participates_in_sync && matches!(p.status, PaneStatus::Connected))
            .count()
    }

    fn send_bytes_to_targets(&mut self, bytes: &[u8], force_sync: Option<bool>) {
        let use_sync = force_sync.unwrap_or_else(|| self.is_sync_effective());
        if use_sync {
            for pane in &mut self.panes {
                if pane.participates_in_sync {
                    pane.send_input(bytes.to_vec());
                }
            }
        } else if let Some(fid) = &self.focused_pane_id {
            if let Some(pane) = self.panes.iter_mut().find(|p| &p.pane_id == fid) {
                pane.send_input(bytes.to_vec());
            }
        }
    }

    fn handle_terminal_input(&mut self, ctx: &egui::Context) {
        if self.host_editor.is_some() || self.pending_confirm.is_some() || self.panes.is_empty() {
            return;
        }

        let terminal_has_focus = self
            .focused_pane_id
            .as_ref()
            .map(|pid| ctx.memory(|m| m.has_focus(terminal_focus_id(pid))))
            .unwrap_or(false);

        if !terminal_has_focus {
            return;
        }

        let sync_active = self.is_sync_effective();
        let events: Vec<egui::Event> = ctx.input(|i| i.events.clone());
        for ev in events {
            let Some(translated) = translate_egui_event(&ev) else {
                continue;
            };

            match translated {
                TranslatedInput::Bytes(bytes) => {
                    if sync_active {
                        update_line_buffer(&mut self.sync_line_buffer, &bytes);
                    }
                    self.send_bytes_to_targets(&bytes, None);
                }
                TranslatedInput::Enter => {
                    if sync_active && self.config.confirm_dangerous_sync_cmd {
                        let target_count = self.active_sync_count().max(
                            self.panes.iter().filter(|p| p.participates_in_sync).count(),
                        );
                        if target_count > 1 {
                            if let Some(reason) = detect_dangerous_command(&self.sync_line_buffer) {
                                self.pending_confirm =
                                    Some(PendingConfirmation::DangerousSyncCommand {
                                        command_preview: self.sync_line_buffer.clone(),
                                        reason: reason.to_string(),
                                        target_count,
                                    });
                                continue;
                            }
                        }
                    }
                    self.sync_line_buffer.clear();
                    self.send_bytes_to_targets(b"\r", None);
                }
                TranslatedInput::Paste(text) => {
                    let target_count = if sync_active {
                        self.panes.iter().filter(|p| p.participates_in_sync).count()
                    } else {
                        1
                    };
                    if self.config.confirm_multiline_paste && is_multiline_paste(&text) {
                        self.pending_confirm = Some(PendingConfirmation::MultilinePaste {
                            text,
                            target_count,
                            is_sync: sync_active,
                        });
                    } else {
                        if sync_active {
                            self.sync_line_buffer.push_str(&text);
                        }
                        self.send_bytes_to_targets(text.as_bytes(), None);
                    }
                }
            }
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let sync_active = self.is_sync_effective();
        let sync_bar_bg = if sync_active {
            Color32::from_rgb(110, 22, 28)
        } else {
            Color32::from_rgb(26, 30, 38)
        };

        egui::Panel::top("top_toolbar")
            .frame(
                Frame::NONE
                    .fill(sync_bar_bg)
                    .inner_margin(Margin::symmetric(10, 6)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if self.show_sidebar {
                            "◀ 隐藏主机栏"
                        } else {
                            "▶ 主机栏"
                        })
                        .clicked()
                    {
                        self.show_sidebar = !self.show_sidebar;
                    }

                    ui.separator();

                    // Clear, intuitive View Mode toggle: Tabs <-> Multi-Screen Grid
                    let mode_btn = match self.view_mode {
                        ViewMode::Tabs => egui::Button::new(
                            RichText::new(format!("⊞ 一屏多窗口 ({})", self.panes.len()))
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(if self.panes.len() >= 2 {
                            Color32::from_rgb(37, 99, 235)
                        } else {
                            Color32::from_rgb(55, 65, 81)
                        }),
                        ViewMode::Grid => egui::Button::new(
                            RichText::new("❐ 切回标签页")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(16, 124, 65)),
                    };

                    if ui
                        .add_enabled(!self.panes.is_empty(), mode_btn)
                        .on_hover_text("在「顶部标签页单屏」和「所有终端一屏平铺」之间一键切换")
                        .clicked()
                    {
                        match self.view_mode {
                            ViewMode::Tabs => {
                                self.view_mode = ViewMode::Grid;
                                self.zoomed_pane_id = None;
                                self.request_terminal_focus = true;
                            }
                            ViewMode::Grid => {
                                self.view_mode = ViewMode::Tabs;
                                // Auto-disable sync when leaving Grid mode to prevent blind broadcasts
                                self.sync_mode = false;
                                self.sync_line_buffer.clear();
                                self.zoomed_pane_id = None;
                                self.request_terminal_focus = true;
                            }
                        }
                    }

                    // Sync Input toggle (available in Grid mode with >= 2 panes)
                    if self.view_mode == ViewMode::Grid && self.panes.len() > 1 {
                        ui.separator();
                        let sync_targets =
                            self.panes.iter().filter(|p| p.participates_in_sync).count();
                        let sync_btn = if self.sync_mode {
                            egui::Button::new(
                                RichText::new(format!(
                                    "🔴 同步输入中 ({sync_targets} 台) — 点击关闭"
                                ))
                                .strong()
                                .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(220, 38, 38))
                        } else {
                            egui::Button::new(
                                RichText::new("🟢 单屏操作 — 点击开启同步输入")
                                    .color(Color32::from_rgb(220, 230, 240)),
                            )
                            .fill(Color32::from_rgb(45, 55, 72))
                        };

                        if ui.add(sync_btn).clicked() {
                            self.sync_mode = !self.sync_mode;
                            self.sync_line_buffer.clear();
                            self.request_terminal_focus = true;
                        }
                    }

                    if self.view_mode == ViewMode::Grid && self.zoomed_pane_id.is_some() {
                        if ui
                            .button(
                                RichText::new("⤡ 还原多屏网格")
                                    .strong()
                                    .color(Color32::from_rgb(250, 204, 21)),
                            )
                            .clicked()
                        {
                            self.zoomed_pane_id = None;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!self.panes.is_empty(), egui::Button::new("全部关闭"))
                            .clicked()
                        {
                            for p in &mut self.panes {
                                p.disconnect();
                            }
                            self.panes.clear();
                            self.focused_pane_id = None;
                            self.zoomed_pane_id = None;
                            self.sync_mode = false;
                            self.view_mode = ViewMode::Tabs;
                        }

                        if ui
                            .add_enabled(!self.panes.is_empty(), egui::Button::new("全部重连"))
                            .clicked()
                        {
                            for p in &mut self.panes {
                                p.connect(&self.rt, &self.config, ctx);
                            }
                        }

                        ui.separator();

                        if ui.button("A+").clicked() {
                            self.config.font_size = (self.config.font_size + 1.0).min(24.0);
                            self.save_config();
                        }
                        if ui.button("A-").clicked() {
                            self.config.font_size = (self.config.font_size - 1.0).max(10.0);
                            self.save_config();
                        }
                        ui.label(
                            RichText::new(format!(
                                "终端: {} | 字号 {:.0}",
                                self.panes.len(),
                                self.config.font_size
                            ))
                            .small()
                            .color(Color32::from_rgb(180, 190, 205)),
                        );
                    });
                });
            });
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if !self.show_sidebar {
            return;
        }

        egui::Panel::left("host_sidebar")
            .resizable(true)
            .default_size(270.0)
            .min_size(220.0)
            .max_size(420.0)
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(22, 25, 33))
                    .inner_margin(Margin::same(10)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(RichText::new("主机管理").color(Color32::WHITE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("+ 新建").clicked() {
                            self.host_editor = Some(HostEditorState {
                                is_new: true,
                                draft: HostConfig::new_empty(),
                                error_msg: None,
                            });
                        }
                    });
                });

                ui.add_space(6.0);
                // Batch import / template export buttons
                ui.horizontal(|ui| {
                    if ui
                        .button("📥 批量导入")
                        .on_hover_text("支持 Excel (.xlsx/.xls) 或 CSV，密码可含英文逗号")
                        .clicked()
                    {
                        self.handle_import_hosts();
                    }
                    if ui
                        .button("📄 导出模板")
                        .on_hover_text("导出标准 Excel (.xlsx) 示例模板，填好后一键导入")
                        .clicked()
                    {
                        self.handle_export_template();
                    }
                });

                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text("搜索名称 / IP / 分组...")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.config.confirm_dangerous_sync_cmd, "同步高危拦截")
                        .on_hover_text("同步模式下拦截 rm -rf / reboot / shutdown 等高危命令");
                    ui.checkbox(&mut self.config.confirm_multiline_paste, "多行粘贴确认")
                        .on_hover_text("粘贴包含换行符的文本前弹窗确认");
                });

                ui.separator();

                // Group hosts by group name
                let query = self.search_query.trim().to_lowercase();
                let mut grouped: BTreeMap<String, Vec<HostConfig>> = BTreeMap::new();
                for host in &self.config.hosts {
                    if !query.is_empty() {
                        let hay = format!(
                            "{} {} {} {}",
                            host.name, host.host, host.group, host.username
                        )
                        .to_lowercase();
                        if !hay.contains(&query) {
                            continue;
                        }
                    }
                    grouped
                        .entry(host.group.clone())
                        .or_default()
                        .push(host.clone());
                }

                let mut edit_target: Option<HostConfig> = None;
                let mut delete_target: Option<String> = None;
                let mut single_connect: Option<String> = None;
                let mut group_connect: Option<Vec<String>> = None;

                egui::ScrollArea::vertical()
                    .id_salt("host_list_scroll")
                    .show(ui, |ui| {
                        if grouped.is_empty() {
                            ui.add_space(16.0);
                            ui.label(
                                RichText::new("暂无主机。\n可点「+ 新建」或「导出模板」填写 Excel 后「批量导入」。")
                                    .color(Color32::GRAY),
                            );
                        }

                        for (group_name, hosts) in grouped {
                            let group_ids: Vec<String> =
                                hosts.iter().map(|h| h.id.clone()).collect();

                            egui::CollapsingHeader::new(
                                RichText::new(format!("{group_name} ({})", hosts.len()))
                                    .strong()
                                    .color(Color32::from_rgb(160, 195, 255)),
                            )
                            .default_open(true)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if ui
                                        .small_button("▶ 打开本组全部")
                                        .on_hover_text("一键打开该分组下所有主机")
                                        .clicked()
                                    {
                                        group_connect = Some(group_ids.clone());
                                    }
                                });

                                for host in hosts {
                                    ui.add_space(2.0);
                                    let jump_tag = if host.jump_host_id.is_some() {
                                        " [跳]"
                                    } else {
                                        ""
                                    };

                                    ui.horizontal(|ui| {
                                        let label_resp = ui
                                            .selectable_label(
                                                false,
                                                RichText::new(format!(
                                                    "{}{}",
                                                    host.display_label(),
                                                    jump_tag
                                                ))
                                                .color(Color32::from_rgb(226, 232, 240)),
                                            )
                                            .on_hover_text(format!(
                                                "{}@{}:{}\n路径: {}\n双击打开",
                                                host.username,
                                                host.host,
                                                host.port,
                                                self.config.format_jump_path(&host.id)
                                            ));

                                        if label_resp.double_clicked() {
                                            single_connect = Some(host.id.clone());
                                        }

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button("×")
                                                    .on_hover_text("删除")
                                                    .clicked()
                                                {
                                                    delete_target = Some(host.id.clone());
                                                }
                                                if ui
                                                    .small_button("✎")
                                                    .on_hover_text("编辑")
                                                    .clicked()
                                                {
                                                    edit_target = Some(host.clone());
                                                }
                                                if ui
                                                    .small_button("▶")
                                                    .on_hover_text("打开此主机")
                                                    .clicked()
                                                {
                                                    single_connect = Some(host.id.clone());
                                                }
                                            },
                                        );
                                    });
                                }
                            });
                        }
                    });

                if let Some(h) = edit_target {
                    self.host_editor = Some(HostEditorState {
                        is_new: false,
                        draft: h,
                        error_msg: None,
                    });
                }
                if let Some(id) = delete_target {
                    self.config.hosts.retain(|h| h.id != id);
                    for h in &mut self.config.hosts {
                        if h.jump_host_id.as_deref() == Some(id.as_str()) {
                            h.jump_host_id = None;
                        }
                    }
                    self.save_config();
                }
                if let Some(id) = single_connect {
                    self.launch_hosts(&[id], ctx);
                }
                if let Some(ids) = group_connect {
                    self.launch_hosts(&ids, ctx);
                }
            });
    }

    fn render_terminal_workspace(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let sync_active = self.is_sync_effective();
        let outer_stroke = if sync_active {
            Stroke::new(3.0_f32, Color32::from_rgb(239, 68, 68))
        } else {
            Stroke::NONE
        };

        egui::CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(12, 14, 19))
                    .stroke(outer_stroke)
                    .inner_margin(Margin::same(6)),
            )
            .show_inside(ui, |ui| {
                if self.panes.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(60.0);
                            ui.heading(
                                RichText::new("rust-mssh 多屏 SSH 终端")
                                    .size(22.0)
                                    .color(Color32::from_rgb(210, 220, 235)),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(
                                    "1. 左侧「+ 新建」或「导出模板 → 批量导入」添加主机（支持密码 / 私钥 / 多级跳板机）\n\
                                     2. 双击主机或点「打开本组全部」，默认在顶部 Tab 标签页切换\n\
                                     3. 需要同时看/操作多台时，点左上角「⊞ 一屏多窗口」即可一键平铺并开启同步输入",
                                )
                                .color(Color32::from_rgb(148, 163, 184)),
                            );
                            ui.add_space(16.0);
                            ui.horizontal(|ui| {
                                ui.add_space(ui.available_width() * 0.35);
                                if ui.button("+ 新建主机").clicked() {
                                    self.host_editor = Some(HostEditorState {
                                        is_new: true,
                                        draft: HostConfig::new_empty(),
                                        error_msg: None,
                                    });
                                }
                                if ui.button("📥 从 Excel 批量导入").clicked() {
                                    self.handle_import_hosts();
                                }
                            });
                        });
                    });
                    return;
                }

                // Ensure focused_pane_id always points to an existing pane
                if self.focused_pane_id.as_ref().map_or(true, |fid| {
                    !self.panes.iter().any(|p| &p.pane_id == fid)
                }) {
                    self.focused_pane_id = self.panes.first().map(|p| p.pane_id.clone());
                }

                let mut close_idx: Option<usize> = None;
                let mut reconnect_idx: Option<usize> = None;
                let mut toggle_zoom_id: Option<String> = None;

                // Top Tab Bar in Tabs mode
                if self.view_mode == ViewMode::Tabs {
                    Frame::NONE
                        .fill(Color32::from_rgb(20, 24, 32))
                        .inner_margin(Margin::symmetric(4, 3))
                        .show(ui, |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("terminal_tabs_scroll")
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        for (idx, pane) in self.panes.iter().enumerate() {
                                            let is_active = self.focused_pane_id.as_deref()
                                                == Some(pane.pane_id.as_str());
                                            let tab_bg = if is_active {
                                                Color32::from_rgb(37, 52, 82)
                                            } else {
                                                Color32::from_rgb(28, 32, 42)
                                            };
                                            let dot_color = status_dot_color(&pane.status);

                                            Frame::NONE
                                                .fill(tab_bg)
                                                .corner_radius(CornerRadius::same(4))
                                                .inner_margin(Margin::symmetric(8, 4))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new("●")
                                                                .color(dot_color)
                                                                .small(),
                                                        );
                                                        if ui
                                                            .selectable_label(
                                                                is_active,
                                                                RichText::new(&pane.title)
                                                                    .color(Color32::WHITE),
                                                            )
                                                            .on_hover_text(&pane.subtitle)
                                                            .clicked()
                                                        {
                                                            self.focused_pane_id =
                                                                Some(pane.pane_id.clone());
                                                            self.request_terminal_focus = true;
                                                        }
                                                        if ui
                                                            .small_button("↻")
                                                            .on_hover_text("重连")
                                                            .clicked()
                                                        {
                                                            reconnect_idx = Some(idx);
                                                        }
                                                        if ui
                                                            .small_button("×")
                                                            .on_hover_text("关闭标签")
                                                            .clicked()
                                                        {
                                                            close_idx = Some(idx);
                                                        }
                                                    });
                                                });
                                        }
                                    });
                                });
                        });
                    ui.add_space(4.0);
                }

                let visible_indices: Vec<usize> = match self.view_mode {
                    ViewMode::Tabs => self
                        .panes
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| {
                            self.focused_pane_id.as_deref() == Some(p.pane_id.as_str())
                        })
                        .map(|(i, _)| i)
                        .collect(),
                    ViewMode::Grid => {
                        if let Some(ref zid) = self.zoomed_pane_id {
                            self.panes
                                .iter()
                                .enumerate()
                                .filter(|(_, p)| &p.pane_id == zid)
                                .map(|(i, _)| i)
                                .collect()
                        } else {
                            (0..self.panes.len()).collect()
                        }
                    }
                };

                let (cols, rows) = compute_grid(visible_indices.len());
                let avail = ui.available_size();
                let gap = 6.0;
                let pane_w =
                    ((avail.x - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(160.0);
                let pane_h =
                    ((avail.y - gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(110.0);

                let font_size = self.config.font_size;
                let show_pane_header = self.view_mode == ViewMode::Grid;

                for row in 0..rows {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::splat(gap);
                        for col in 0..cols {
                            let slot = row * cols + col;
                            let Some(&pane_idx) = visible_indices.get(slot) else {
                                break;
                            };

                            let pane_id = self.panes[pane_idx].pane_id.clone();
                            let is_focused =
                                self.focused_pane_id.as_deref() == Some(pane_id.as_str());
                            let is_sync_active =
                                sync_active && self.panes[pane_idx].participates_in_sync;
                            let is_zoomed =
                                self.zoomed_pane_id.as_deref() == Some(pane_id.as_str());

                            let border_color = if is_sync_active {
                                Color32::from_rgb(239, 68, 68)
                            } else if is_focused {
                                Color32::from_rgb(59, 130, 246)
                            } else {
                                Color32::from_rgb(45, 52, 66)
                            };

                            let border_width = if is_sync_active || is_focused {
                                2.0_f32
                            } else {
                                1.0_f32
                            };

                            Frame::NONE
                                .fill(Color32::from_rgb(18, 20, 26))
                                .stroke(Stroke::new(border_width, border_color))
                                .corner_radius(CornerRadius::same(4))
                                .show(ui, |ui| {
                                    ui.set_min_size(Vec2::new(pane_w, pane_h));
                                    ui.set_max_size(Vec2::new(pane_w, pane_h));

                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                                        let mut header_used = 0.0;
                                        if show_pane_header {
                                            let header_bg = if is_sync_active {
                                                Color32::from_rgb(75, 22, 28)
                                            } else if is_focused {
                                                Color32::from_rgb(28, 42, 68)
                                            } else {
                                                Color32::from_rgb(26, 30, 38)
                                            };

                                            let header_height = 24.0;
                                            header_used = header_height + 4.0;
                                            Frame::NONE
                                                .fill(header_bg)
                                                .inner_margin(Margin::symmetric(6, 2))
                                                .show(ui, |ui| {
                                                    ui.set_height(header_height);
                                                    ui.horizontal(|ui| {
                                                        let pane = &mut self.panes[pane_idx];
                                                        let dot_color =
                                                            status_dot_color(&pane.status);
                                                        let status_tip =
                                                            status_tooltip(&pane.status);

                                                        ui.label(
                                                            RichText::new("●")
                                                                .color(dot_color)
                                                                .small(),
                                                        )
                                                        .on_hover_text(status_tip);

                                                        ui.label(
                                                            RichText::new(&pane.title)
                                                                .strong()
                                                                .small()
                                                                .color(Color32::WHITE),
                                                        )
                                                        .on_hover_text(&pane.subtitle);

                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                if ui
                                                                    .small_button("×")
                                                                    .on_hover_text("关闭终端")
                                                                    .clicked()
                                                                {
                                                                    close_idx = Some(pane_idx);
                                                                }
                                                                if ui
                                                                    .small_button("↻")
                                                                    .on_hover_text("重新连接")
                                                                    .clicked()
                                                                {
                                                                    reconnect_idx = Some(pane_idx);
                                                                }
                                                                if ui
                                                                    .small_button(if is_zoomed {
                                                                        "⤡"
                                                                    } else {
                                                                        "⤢"
                                                                    })
                                                                    .on_hover_text(if is_zoomed {
                                                                        "还原多屏"
                                                                    } else {
                                                                        "临时全屏放大"
                                                                    })
                                                                    .clicked()
                                                                {
                                                                    toggle_zoom_id =
                                                                        Some(pane_id.clone());
                                                                }
                                                                ui.checkbox(
                                                                    &mut pane.participates_in_sync,
                                                                    RichText::new("同步").small(),
                                                                )
                                                                .on_hover_text(
                                                                    "勾选后在同步输入模式下接收群发命令",
                                                                );
                                                            },
                                                        );
                                                    });
                                                });
                                        }

                                        // Terminal canvas with dedicated focusable ID + focus lock filter
                                        let term_size = Vec2::new(
                                            pane_w - 2.0,
                                            (pane_h - header_used - 2.0).max(60.0),
                                        );
                                        let (rect, _) =
                                            ui.allocate_exact_size(term_size, Sense::hover());
                                        let focus_id = terminal_focus_id(&pane_id);
                                        let resp = ui.interact(rect, focus_id, Sense::click());

                                        if resp.clicked() {
                                            self.focused_pane_id = Some(pane_id.clone());
                                            resp.request_focus();
                                        } else if is_focused && self.request_terminal_focus {
                                            resp.request_focus();
                                            self.request_terminal_focus = false;
                                        }

                                        if resp.has_focus() {
                                            ctx.memory_mut(|m| {
                                                m.set_focus_lock_filter(
                                                    focus_id,
                                                    egui::EventFilter {
                                                        tab: true,
                                                        horizontal_arrows: true,
                                                        vertical_arrows: true,
                                                        escape: true,
                                                    },
                                                );
                                            });
                                        }

                                        let is_keyboard_focused = is_focused && resp.has_focus();

                                        if resp.hovered() {
                                            let scroll_y =
                                                ctx.input(|i| i.smooth_scroll_delta.y);
                                            if scroll_y.abs() > 1.0 {
                                                let lines = (scroll_y / 20.0).round() as isize;
                                                if lines != 0 {
                                                    self.panes[pane_idx].emulator.scroll_by(lines);
                                                }
                                            }
                                        }

                                        let painter = ui.painter_at(rect);
                                        let (fit_cols, fit_rows) = self.panes[pane_idx]
                                            .emulator
                                            .render(&painter, rect, font_size, is_keyboard_focused);

                                        if self.panes[pane_idx]
                                            .emulator
                                            .resize_if_needed(fit_cols, fit_rows)
                                        {
                                            if let Some(tx) = &self.panes[pane_idx].cmd_tx {
                                                let _ = tx.send(SessionCommand::Resize {
                                                    cols: fit_cols,
                                                    rows: fit_rows,
                                                });
                                            }
                                        }
                                    });
                                });
                        }
                    });
                    ui.add_space(gap);
                }

                if let Some(idx) = reconnect_idx {
                    if let Some(pane) = self.panes.get_mut(idx) {
                        pane.connect(&self.rt, &self.config, ctx);
                    }
                }
                if let Some(zid) = toggle_zoom_id {
                    if self.zoomed_pane_id.as_deref() == Some(zid.as_str()) {
                        self.zoomed_pane_id = None;
                    } else {
                        self.zoomed_pane_id = Some(zid);
                    }
                }
                if let Some(idx) = close_idx {
                    if idx < self.panes.len() {
                        let removed_id = self.panes[idx].pane_id.clone();
                        self.panes[idx].disconnect();
                        self.panes.remove(idx);
                        if self.focused_pane_id.as_deref() == Some(removed_id.as_str()) {
                            self.focused_pane_id = self.panes.first().map(|p| p.pane_id.clone());
                        }
                        if self.zoomed_pane_id.as_deref() == Some(removed_id.as_str()) {
                            self.zoomed_pane_id = None;
                        }
                        if self.panes.len() <= 1 {
                            self.sync_mode = false;
                        }
                        if self.panes.is_empty() {
                            self.view_mode = ViewMode::Tabs;
                        }
                    }
                }
            });
    }

    fn render_host_editor_modal(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.host_editor.take() else {
            return;
        };

        let mut keep_open = true;
        let mut save_requested = false;

        let title = if editor.is_new {
            "新建 SSH 主机"
        } else {
            "编辑 SSH 主机"
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(430.0, 0.0))
            .show(ctx, |ui| {
                egui::Grid::new("host_editor_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("显示名称:");
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.draft.name)
                                .hint_text("如: 生产Web-01 / 跳板机A")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        ui.label("分组:");
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.draft.group)
                                .hint_text("如: 生产环境 / 跳板机")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        ui.label("主机地址 (IP/域名):");
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.draft.host)
                                .hint_text("10.0.0.11")
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        ui.label("端口:");
                        ui.add(egui::DragValue::new(&mut editor.draft.port).range(1..=65535));
                        ui.end_row();

                        ui.label("用户名:");
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.draft.username)
                                .desired_width(280.0),
                        );
                        ui.end_row();

                        ui.label("认证方式:");
                        let is_pwd = matches!(editor.draft.auth, AuthMethod::Password { .. });
                        ui.horizontal(|ui| {
                            if ui.radio(is_pwd, "密码").clicked() && !is_pwd {
                                editor.draft.auth = AuthMethod::Password {
                                    password: String::new(),
                                };
                            }
                            if ui.radio(!is_pwd, "私钥文件").clicked() && is_pwd {
                                editor.draft.auth = AuthMethod::PrivateKey {
                                    path: String::new(),
                                    passphrase: String::new(),
                                };
                            }
                        });
                        ui.end_row();

                        match &mut editor.draft.auth {
                            AuthMethod::Password { password } => {
                                ui.label("密码:");
                                ui.add(
                                    egui::TextEdit::singleline(password)
                                        .password(true)
                                        .desired_width(280.0),
                                );
                                ui.end_row();
                            }
                            AuthMethod::PrivateKey { path, passphrase } => {
                                ui.label("私钥路径:");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(path)
                                            .hint_text("选择 id_rsa / id_ed25519")
                                            .desired_width(215.0),
                                    );
                                    if ui.button("浏览...").clicked() {
                                        if let Some(file) = rfd::FileDialog::new().pick_file() {
                                            *path = file.display().to_string();
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label("私钥口令 (可选):");
                                ui.add(
                                    egui::TextEdit::singleline(passphrase)
                                        .password(true)
                                        .desired_width(280.0),
                                );
                                ui.end_row();
                            }
                        }

                        ui.label("上级跳板机 (支持多级):");
                        let current_jump_label = editor
                            .draft
                            .jump_host_id
                            .as_ref()
                            .and_then(|jid| self.config.hosts.iter().find(|h| &h.id == jid))
                            .map(|h| h.display_label())
                            .unwrap_or_else(|| "无 (直连)".to_string());

                        egui::ComboBox::from_id_salt("jump_host_combo")
                            .width(280.0)
                            .selected_text(current_jump_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut editor.draft.jump_host_id,
                                    None,
                                    "无 (直连)",
                                );
                                for candidate in &self.config.hosts {
                                    if candidate.id == editor.draft.id {
                                        continue;
                                    }
                                    ui.selectable_value(
                                        &mut editor.draft.jump_host_id,
                                        Some(candidate.id.clone()),
                                        format!(
                                            "{} ({})",
                                            candidate.display_label(),
                                            candidate.host
                                        ),
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label("备注:");
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.draft.note).desired_width(280.0),
                        );
                        ui.end_row();
                    });

                if let Some(err) = &editor.error_msg {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(Color32::from_rgb(248, 113, 113)));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        if editor.draft.host.trim().is_empty() {
                            editor.error_msg = Some("主机地址不能为空".to_string());
                        } else if editor.draft.username.trim().is_empty() {
                            editor.error_msg = Some("用户名不能为空".to_string());
                        } else {
                            save_requested = true;
                            keep_open = false;
                        }
                    }
                    if ui.button("取消").clicked() {
                        keep_open = false;
                    }
                });
            });

        if save_requested {
            if editor.draft.group.trim().is_empty() {
                editor.draft.group = "默认分组".to_string();
            }
            let mut trial = self.config.clone();
            if editor.is_new {
                trial.hosts.push(editor.draft.clone());
            } else if let Some(existing) = trial.hosts.iter_mut().find(|h| h.id == editor.draft.id)
            {
                *existing = editor.draft.clone();
            }

            if let Err(err) = trial.resolve_jump_chain(&editor.draft.id) {
                editor.error_msg = Some(format!("{err:#}"));
                self.host_editor = Some(editor);
            } else {
                self.config = trial;
                self.save_config();
            }
        } else if keep_open {
            self.host_editor = Some(editor);
        }
    }

    fn render_confirmation_modal(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.pending_confirm.take() else {
            return;
        };

        let mut keep = true;
        let mut execute_action: Option<(Vec<u8>, Option<bool>)> = None;

        match &confirm {
            PendingConfirmation::DangerousSyncCommand {
                command_preview,
                reason,
                target_count,
            } => {
                egui::Window::new("⚠ 高危同步命令拦截")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "检测到高危操作：{reason}\n即将同步发送到 {target_count} 台服务器！"
                            ))
                            .strong()
                            .color(Color32::from_rgb(248, 113, 113)),
                        );
                        ui.add_space(6.0);
                        ui.code(command_preview);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui
                                .button(
                                    RichText::new("确认仍要群发执行")
                                        .color(Color32::from_rgb(248, 113, 113)),
                                )
                                .clicked()
                            {
                                execute_action = Some((b"\r".to_vec(), Some(true)));
                                self.sync_line_buffer.clear();
                                keep = false;
                            }
                            if ui.button("取消 (推荐)").clicked() {
                                keep = false;
                            }
                        });
                    });
            }
            PendingConfirmation::MultilinePaste {
                text,
                target_count,
                is_sync,
            } => {
                egui::Window::new("⚠ 多行粘贴确认")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        let scope = if *is_sync {
                            format!("同步发送到 {target_count} 台服务器")
                        } else {
                            "发送到当前终端".to_string()
                        };
                        ui.label(format!("剪贴板包含换行符，确认{scope}？"));
                        ui.add_space(6.0);
                        let preview: String = text.chars().take(300).collect();
                        ui.code(preview);
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if ui.button("确认粘贴").clicked() {
                                execute_action = Some((text.as_bytes().to_vec(), Some(*is_sync)));
                                keep = false;
                            }
                            if ui.button("取消").clicked() {
                                keep = false;
                            }
                        });
                    });
            }
        }

        if let Some((bytes, force_sync)) = execute_action {
            self.send_bytes_to_targets(&bytes, force_sync);
        } else if keep {
            self.pending_confirm = Some(confirm);
        }
    }
}

impl egui_software_backend::App for RustMsshApp {
    fn ui(
        &mut self,
        ui: &mut egui::Ui,
        _software_backend: &mut egui_software_backend::SoftwareBackend,
    ) {
        let ctx = ui.ctx().clone();

        for pane in &mut self.panes {
            pane.poll_events();
        }

        self.render_top_bar(ui, &ctx);

        egui::Panel::bottom("status_footer")
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(20, 23, 30))
                    .inner_margin(Margin::symmetric(10, 3)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    let msg = self.status_toast.as_deref().unwrap_or(
                        "提示: 默认顶部标签页切换 | 点击左上角「一屏多窗口」平铺所有终端 | 支持 Ctrl+C 中断 / Ctrl+V 粘贴",
                    );
                    ui.label(
                        RichText::new(msg)
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("配置: {}", self.config_path.display()))
                                .small()
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    });
                });
            });

        self.render_sidebar(ui, &ctx);
        self.render_terminal_workspace(ui, &ctx);
        self.render_host_editor_modal(&ctx);
        self.render_confirmation_modal(&ctx);

        self.handle_terminal_input(&ctx);
    }
}

fn terminal_focus_id(pane_id: &str) -> egui::Id {
    egui::Id::new(("terminal_canvas", pane_id))
}

fn status_dot_color(status: &PaneStatus) -> Color32 {
    match status {
        PaneStatus::Connected => Color32::from_rgb(34, 197, 94),
        PaneStatus::Connecting(_) => Color32::from_rgb(234, 179, 8),
        PaneStatus::Error(_) => Color32::from_rgb(239, 68, 68),
        PaneStatus::Disconnected(_) => Color32::from_rgb(148, 163, 184),
    }
}

fn status_tooltip(status: &PaneStatus) -> String {
    match status {
        PaneStatus::Connected => "已连接".to_string(),
        PaneStatus::Connecting(s) => s.clone(),
        PaneStatus::Error(e) => e.clone(),
        PaneStatus::Disconnected(d) => d.clone(),
    }
}

fn update_line_buffer(buf: &mut String, bytes: &[u8]) {
    for &b in bytes {
        match b {
            0x03 | 0x15 => buf.clear(), // Ctrl+C or Ctrl+U clears line
            0x7f | 0x08 => {
                buf.pop();
            }
            0x20..=0x7e => buf.push(b as char),
            _ => {}
        }
    }
}
