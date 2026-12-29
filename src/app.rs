use crate::config::{
    shortcut_matches, AppConfig, AuthMethod, HostConfig, KeybindingsConfig, RightClickAction,
};
use crate::import_export::{export_excel_template, import_hosts_from_file};
use crate::layout::compute_grid;
use crate::safety::{detect_dangerous_command, is_multiline_paste};
use crate::sftp::{format_bytes, spawn_sftp_session, SftpCommand, SftpEntry, SftpEvent};
use crate::ssh::{spawn_ssh_session, SessionCommand, SessionEvent};
use crate::terminal::{translate_egui_event, TerminalEmulator, TranslatedInput};
use egui::{
    vec2, Color32, CornerRadius, Event, Frame, Key, Margin, RichText, Sense, Stroke, TextWrapMode,
    Vec2,
};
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

enum TabCloseAction {
    Current(usize),
    LeftOf(usize),
    RightOf(usize),
    Others(usize),
    All,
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
    fn new(host: &HostConfig, init_cols: u16, init_rows: u16) -> Self {
        Self {
            pane_id: Uuid::new_v4().to_string(),
            host_id: host.id.clone(),
            title: host.display_label(),
            subtitle: format!("{}@{}:{}", host.username, host.host, host.port),
            status: PaneStatus::Connecting("初始化连接...".to_string()),
            participates_in_sync: true,
            emulator: TerminalEmulator::new(init_cols, init_rows),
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

struct SftpWindowState {
    host_title: String,
    current_dir: String,
    path_input: String,
    entries: Vec<SftpEntry>,
    status_text: String,
    progress: Option<(String, u64, u64)>,
    new_dir_name: String,
    pending_overwrite: Option<(PathBuf, String, String)>,
    pending_delete: Option<(String, bool)>,
    cmd_tx: mpsc::UnboundedSender<SftpCommand>,
    evt_rx: mpsc::UnboundedReceiver<SftpEvent>,
}

impl SftpWindowState {
    fn poll_events(&mut self) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                SftpEvent::Status(s) => self.status_text = s,
                SftpEvent::DirListing { path, entries } => {
                    self.current_dir = path.clone();
                    self.path_input = path;
                    self.entries = entries;
                    self.status_text = format!("共 {} 项", self.entries.len());
                }
                SftpEvent::TransferProgress {
                    label,
                    done_bytes,
                    total_bytes,
                } => {
                    self.progress = Some((label, done_bytes, total_bytes));
                }
                SftpEvent::TransferDone(msg) => {
                    self.progress = None;
                    self.status_text = msg;
                }
                SftpEvent::OverwriteRequired {
                    local_path,
                    remote_dir,
                    file_name,
                } => {
                    self.pending_overwrite = Some((local_path, remote_dir, file_name));
                }
                SftpEvent::Error(err) => {
                    self.progress = None;
                    self.status_text = format!("错误: {err}");
                }
            }
        }
    }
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
    last_workspace_size: Vec2,

    // Modals
    host_editor: Option<HostEditorState>,
    sftp_window: Option<SftpWindowState>,
    show_settings_modal: bool,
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
            last_workspace_size: vec2(1020.0, 720.0),
            host_editor: None,
            sftp_window: None,
            show_settings_modal: false,
            pending_confirm: None,
        }
    }

    fn save_config(&mut self) {
        if let Err(err) = self.config.save_to(&self.config_path) {
            self.status_toast = Some(format!("保存配置失败: {err:#}"));
        }
    }

    /// Estimate consistent initial `(cols, rows)` for newly launched panes based on
    /// current workspace size & target view mode, avoiding mismatched MOTD scroll offsets.
    fn estimate_initial_terminal_size(&self, total_after_launch: usize) -> (u16, u16) {
        let font_size = self.config.font_size;
        let cell_w = (font_size * 0.6).max(6.0);
        let cell_h = (font_size * 1.32).ceil();
        let (grid_cols, grid_rows) = if self.view_mode == ViewMode::Grid {
            compute_grid(total_after_launch.max(1))
        } else {
            (1, 1)
        };
        let pane_w = (self.last_workspace_size.x / grid_cols as f32) - 24.0;
        let pane_h = (self.last_workspace_size.y / grid_rows as f32) - 48.0;
        let cols = ((pane_w / cell_w).floor() as i32).clamp(40, 240) as u16;
        let rows = ((pane_h / cell_h).floor() as i32).clamp(16, 100) as u16;
        (cols, rows)
    }

    fn launch_hosts(&mut self, host_ids: &[String], ctx: &egui::Context) {
        let total_after = self.panes.len() + host_ids.len();
        let (init_cols, init_rows) = self.estimate_initial_terminal_size(total_after);

        let mut launched = 0usize;
        let mut last_pane_id = None;
        for id in host_ids {
            if let Some(host) = self.config.hosts.iter().find(|h| &h.id == id).cloned() {
                let mut pane = TerminalPane::new(&host, init_cols, init_rows);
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

    fn copy_text_to_clipboard(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
            Ok(()) => {
                let char_count = text.chars().count();
                self.status_toast = Some(format!("已复制 {char_count} 个字符到剪贴板"));
            }
            Err(err) => {
                self.status_toast = Some(format!("复制失败: {err}"));
            }
        }
    }

    fn read_clipboard_text(&mut self) -> Option<String> {
        match arboard::Clipboard::new().and_then(|mut cb| cb.get_text()) {
            Ok(text) if !text.is_empty() => Some(text.replace("\r\n", "\n")),
            Ok(_) => None,
            Err(err) => {
                self.status_toast = Some(format!("读取剪贴板失败: {err}"));
                None
            }
        }
    }

    fn trigger_paste(&mut self, text: String) {
        let sync_active = self.is_sync_effective();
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

    fn copy_focused_selection(&mut self, clear_after: bool) -> bool {
        let Some(fid) = self.focused_pane_id.clone() else {
            return false;
        };
        let selected = self
            .panes
            .iter_mut()
            .find(|p| p.pane_id == fid)
            .and_then(|p| {
                let txt = p.emulator.selected_text();
                if clear_after && txt.is_some() {
                    p.emulator.clear_selection();
                }
                txt
            });

        if let Some(text) = selected {
            self.copy_text_to_clipboard(&text);
            true
        } else {
            false
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        if self.panes.len() <= 1 {
            return;
        }
        let cur = self
            .focused_pane_id
            .as_ref()
            .and_then(|fid| self.panes.iter().position(|p| &p.pane_id == fid))
            .unwrap_or(0);
        let len = self.panes.len() as isize;
        let next = ((cur as isize + delta).rem_euclid(len)) as usize;
        self.focused_pane_id = Some(self.panes[next].pane_id.clone());
        if self.zoomed_pane_id.is_some() {
            self.zoomed_pane_id = Some(self.panes[next].pane_id.clone());
        }
        self.request_terminal_focus = true;
    }

    fn apply_tab_close_action(&mut self, action: TabCloseAction) {
        let indices_to_close: Vec<usize> = match action {
            TabCloseAction::Current(idx) => {
                if idx < self.panes.len() {
                    vec![idx]
                } else {
                    vec![]
                }
            }
            TabCloseAction::LeftOf(idx) => (0..idx.min(self.panes.len())).collect(),
            TabCloseAction::RightOf(idx) => ((idx + 1).min(self.panes.len())..self.panes.len()).collect(),
            TabCloseAction::Others(idx) => (0..self.panes.len()).filter(|&i| i != idx).collect(),
            TabCloseAction::All => (0..self.panes.len()).collect(),
        };

        if indices_to_close.is_empty() {
            return;
        }

        // Disconnect and remove in reverse index order
        for &idx in indices_to_close.iter().rev() {
            if idx < self.panes.len() {
                self.panes[idx].disconnect();
                self.panes.remove(idx);
            }
        }

        // Repair focus / zoom / sync states
        if self.focused_pane_id.as_ref().map_or(true, |fid| {
            !self.panes.iter().any(|p| &p.pane_id == fid)
        }) {
            self.focused_pane_id = self.panes.first().map(|p| p.pane_id.clone());
        }
        if self.zoomed_pane_id.as_ref().map_or(false, |zid| {
            !self.panes.iter().any(|p| &p.pane_id == zid)
        }) {
            self.zoomed_pane_id = None;
        }
        if self.panes.len() <= 1 {
            self.sync_mode = false;
        }
        if self.panes.is_empty() {
            self.view_mode = ViewMode::Tabs;
        } else {
            self.request_terminal_focus = true;
        }
    }

    fn open_sftp_for_host(&mut self, host_id: &str, ctx: &egui::Context) {
        if let Some(old) = self.sftp_window.take() {
            let _ = old.cmd_tx.send(SftpCommand::Disconnect);
        }
        let host_title = self
            .config
            .hosts
            .iter()
            .find(|h| h.id == host_id)
            .map(|h| h.display_label())
            .unwrap_or_else(|| host_id.to_string());

        match self.config.resolve_jump_chain(host_id) {
            Ok(chain) => {
                let (cmd_tx, evt_rx) = spawn_sftp_session(&self.rt, chain, ctx.clone());
                self.sftp_window = Some(SftpWindowState {
                    host_title,
                    current_dir: ".".to_string(),
                    path_input: ".".to_string(),
                    entries: Vec::new(),
                    status_text: "正在连接 SFTP...".to_string(),
                    progress: None,
                    new_dir_name: String::new(),
                    pending_overwrite: None,
                    pending_delete: None,
                    cmd_tx,
                    evt_rx,
                });
            }
            Err(err) => {
                self.status_toast = Some(format!("打开 SFTP 失败: {err:#}"));
            }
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
                        msg.push_str(&format!(
                            "（{} 条提示：{}）",
                            summary.warnings.len(),
                            summary.warnings[0]
                        ));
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

    /// Process global app shortcuts & terminal keyboard input.
    fn handle_terminal_input(&mut self, ctx: &egui::Context) {
        if self.host_editor.is_some()
            || self.sftp_window.is_some()
            || self.show_settings_modal
            || self.pending_confirm.is_some()
            || self.panes.is_empty()
        {
            return;
        }

        let terminal_has_focus = self
            .focused_pane_id
            .as_ref()
            .map(|pid| ctx.memory(|m| m.has_focus(terminal_focus_id(pid))))
            .unwrap_or(false);

        let events: Vec<Event> = ctx.input(|i| i.events.clone());
        let kb = self.config.keybindings.clone();
        let sync_active = self.is_sync_effective();

        for ev in events {
            // 1. Check global app shortcuts first (work even if focus is slightly off, unless a TextEdit is active)
            if let Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = ev
            {
                let text_edit_active = !terminal_has_focus && ctx.egui_wants_keyboard_input();
                if !text_edit_active {
                    if shortcut_matches(&kb.next_tab, key, modifiers) {
                        self.cycle_tab(1);
                        continue;
                    }
                    if shortcut_matches(&kb.prev_tab, key, modifiers) {
                        self.cycle_tab(-1);
                        continue;
                    }
                    if shortcut_matches(&kb.close_tab, key, modifiers) {
                        if let Some(fid) = &self.focused_pane_id {
                            if let Some(idx) = self.panes.iter().position(|p| &p.pane_id == fid) {
                                self.apply_tab_close_action(TabCloseAction::Current(idx));
                            }
                        }
                        continue;
                    }
                    if shortcut_matches(&kb.toggle_grid, key, modifiers) {
                        self.toggle_view_mode();
                        continue;
                    }
                    if shortcut_matches(&kb.toggle_sync, key, modifiers)
                        && self.view_mode == ViewMode::Grid
                        && self.panes.len() > 1
                    {
                        self.sync_mode = !self.sync_mode;
                        self.sync_line_buffer.clear();
                        self.request_terminal_focus = true;
                        continue;
                    }
                    if shortcut_matches(&kb.toggle_zoom, key, modifiers)
                        && self.view_mode == ViewMode::Grid
                    {
                        if self.zoomed_pane_id.is_some() {
                            self.zoomed_pane_id = None;
                        } else {
                            self.zoomed_pane_id = self.focused_pane_id.clone();
                        }
                        self.request_terminal_focus = true;
                        continue;
                    }
                    if shortcut_matches(&kb.font_increase, key, modifiers) {
                        self.config.font_size = (self.config.font_size + 1.0).min(24.0);
                        self.save_config();
                        continue;
                    }
                    if shortcut_matches(&kb.font_decrease, key, modifiers) {
                        self.config.font_size = (self.config.font_size - 1.0).max(10.0);
                        self.save_config();
                        continue;
                    }
                    // Copy shortcut (custom + standard Ctrl+Insert)
                    if shortcut_matches(&kb.copy, key, modifiers)
                        || (key == Key::Insert && (modifiers.ctrl || modifiers.command) && !modifiers.shift)
                    {
                        self.copy_focused_selection(false);
                        continue;
                    }
                    // Paste shortcut (custom + standard Shift+Insert)
                    if shortcut_matches(&kb.paste, key, modifiers)
                        || (key == Key::Insert && modifiers.shift && !modifiers.ctrl)
                    {
                        if let Some(text) = self.read_clipboard_text() {
                            self.trigger_paste(text);
                        }
                        continue;
                    }
                }
            }

            if !terminal_has_focus {
                continue;
            }

            // 2. Translate regular terminal input
            let Some(translated) = translate_egui_event(&ev) else {
                continue;
            };

            match translated {
                TranslatedInput::CopyOrInterrupt => {
                    if self.config.ctrl_c_copies_when_selected
                        && self.copy_focused_selection(true)
                    {
                        continue;
                    }
                    if sync_active {
                        self.sync_line_buffer.clear();
                    }
                    self.send_bytes_to_targets(&[0x03], None);
                }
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
                    self.trigger_paste(text);
                }
            }
        }
    }

    fn toggle_view_mode(&mut self) {
        match self.view_mode {
            ViewMode::Tabs => {
                self.view_mode = ViewMode::Grid;
                self.zoomed_pane_id = None;
                self.request_terminal_focus = true;
            }
            ViewMode::Grid => {
                self.view_mode = ViewMode::Tabs;
                self.sync_mode = false;
                self.sync_line_buffer.clear();
                self.zoomed_pane_id = None;
                self.request_terminal_focus = true;
            }
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let sync_active = self.is_sync_effective();
        let top_bg = if sync_active {
            Color32::from_rgb(100, 20, 28)
        } else {
            Color32::from_rgb(18, 23, 33)
        };

        egui::Panel::top("top_toolbar")
            .frame(
                Frame::NONE
                    .fill(top_bg)
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(33, 42, 58)))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    // Sidebar toggle
                    let side_btn = egui::Button::new(
                        RichText::new(if self.show_sidebar { "隐藏主机栏" } else { "显示主机栏" })
                            .size(12.5),
                    );
                    if ui.add(side_btn).clicked() {
                        self.show_sidebar = !self.show_sidebar;
                    }

                    ui.add_space(8.0);

                    // Toggle Switch 1: 一屏多窗口 (OFF = Tabs, ON = Multi-Screen Grid)
                    let mut is_grid = self.view_mode == ViewMode::Grid;
                    let grid_enabled = !self.panes.is_empty();
                    let grid_label = if self.panes.is_empty() {
                        "一屏多窗口".to_string()
                    } else {
                        format!("一屏多窗口 ({})", self.panes.len())
                    };
                    Frame::NONE
                        .fill(Color32::from_rgb(22, 29, 41))
                        .stroke(Stroke::new(
                            1.0_f32,
                            if is_grid {
                                Color32::from_rgb(59, 130, 246)
                            } else {
                                Color32::from_rgb(40, 50, 70)
                            },
                        ))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.add_enabled_ui(grid_enabled, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                    ui.label(
                                        RichText::new(grid_label)
                                            .size(12.5)
                                            .color(Color32::from_rgb(226, 232, 240)),
                                    );
                                    if toggle_switch(
                                        ui,
                                        &mut is_grid,
                                        Color32::from_rgb(37, 99, 235),
                                    )
                                    .on_hover_text(format!(
                                        "开启后所有终端一屏平铺，关闭切回标签页 ({})",
                                        self.config.keybindings.toggle_grid
                                    ))
                                    .changed()
                                    {
                                        self.toggle_view_mode();
                                    }
                                    ui.label(
                                        RichText::new(if is_grid { "ON" } else { "OFF" })
                                            .size(11.5)
                                            .strong()
                                            .color(if is_grid {
                                                Color32::from_rgb(96, 165, 250)
                                            } else {
                                                Color32::from_rgb(100, 116, 139)
                                            }),
                                    );
                                });
                            });
                        });

                    // Toggle Switch 2: 多屏同步输入 ON/OFF (in Grid mode with >= 2 panes)
                    if self.view_mode == ViewMode::Grid && self.panes.len() > 1 {
                        ui.add_space(6.0);
                        let sync_targets =
                            self.panes.iter().filter(|p| p.participates_in_sync).count();
                        let mut sync_on = self.sync_mode;
                        Frame::NONE
                            .fill(if sync_on {
                                Color32::from_rgb(127, 29, 29)
                            } else {
                                Color32::from_rgb(22, 29, 41)
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if sync_on {
                                    Color32::from_rgb(248, 113, 113)
                                } else {
                                    Color32::from_rgb(40, 50, 70)
                                },
                            ))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(9, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                    ui.label(
                                        RichText::new("多屏同步输入:")
                                            .size(12.5)
                                            .color(if sync_on {
                                                Color32::WHITE
                                            } else {
                                                Color32::from_rgb(226, 232, 240)
                                            }),
                                    );
                                    if toggle_switch(
                                        ui,
                                        &mut sync_on,
                                        Color32::from_rgb(220, 38, 38),
                                    )
                                    .on_hover_text(format!(
                                        "开启后向所有勾选「同步」的分屏群发命令 ({})",
                                        self.config.keybindings.toggle_sync
                                    ))
                                    .changed()
                                    {
                                        self.sync_mode = sync_on;
                                        self.sync_line_buffer.clear();
                                        self.request_terminal_focus = true;
                                    }
                                    let state_txt = if sync_on {
                                        format!("ON ({sync_targets}台)")
                                    } else {
                                        "OFF".to_string()
                                    };
                                    ui.label(
                                        RichText::new(state_txt)
                                            .size(11.5)
                                            .strong()
                                            .color(if sync_on {
                                                Color32::from_rgb(254, 202, 202)
                                            } else {
                                                Color32::from_rgb(100, 116, 139)
                                            }),
                                    );
                                });
                            });
                    }

                    if self.view_mode == ViewMode::Grid && self.zoomed_pane_id.is_some() {
                        if ui
                            .button(
                                RichText::new("还原多屏网格")
                                    .size(12.5)
                                    .strong()
                                    .color(Color32::from_rgb(250, 204, 21)),
                            )
                            .clicked()
                        {
                            self.zoomed_pane_id = None;
                            self.request_terminal_focus = true;
                        }
                    }

                    // Right action rail
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("设置").size(12.5))
                            .on_hover_text("配置复制粘贴逻辑与自定义快捷键")
                            .clicked()
                        {
                            self.show_settings_modal = true;
                        }

                        let focused_host_id = self
                            .focused_pane_id
                            .as_ref()
                            .and_then(|fid| self.panes.iter().find(|p| &p.pane_id == fid))
                            .map(|p| p.host_id.clone());

                        let sftp_btn = egui::Button::new(
                            RichText::new("SFTP 传文件")
                                .size(12.5)
                                .color(Color32::from_rgb(186, 230, 253)),
                        )
                        .fill(Color32::from_rgb(24, 48, 74));
                        if ui
                            .add_enabled(focused_host_id.is_some(), sftp_btn)
                            .on_hover_text("打开当前主机的类 Xftp 文件传输窗口（自动走跳板机）")
                            .clicked()
                        {
                            if let Some(hid) = focused_host_id {
                                self.open_sftp_for_host(&hid, ctx);
                            }
                        }

                        if ui
                            .add_enabled(
                                !self.panes.is_empty(),
                                egui::Button::new(RichText::new("全部关闭").size(12.5)),
                            )
                            .clicked()
                        {
                            self.apply_tab_close_action(TabCloseAction::All);
                        }

                        if ui
                            .add_enabled(
                                !self.panes.is_empty(),
                                egui::Button::new(RichText::new("全部重连").size(12.5)),
                            )
                            .clicked()
                        {
                            for p in &mut self.panes {
                                p.connect(&self.rt, &self.config, ctx);
                            }
                            self.request_terminal_focus = true;
                        }

                        ui.add_space(4.0);

                        if ui.button(RichText::new("A+").size(12.0)).clicked() {
                            self.config.font_size = (self.config.font_size + 1.0).min(24.0);
                            self.save_config();
                        }
                        ui.label(
                            RichText::new(format!("{:.0}px", self.config.font_size))
                                .size(12.0)
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                        if ui.button(RichText::new("A-").size(12.0)).clicked() {
                            self.config.font_size = (self.config.font_size - 1.0).max(10.0);
                            self.save_config();
                        }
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
            .default_size(275.0)
            .min_size(230.0)
            .max_size(420.0)
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(17, 22, 31))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(31, 41, 55)))
                    .inner_margin(Margin::same(12)),
            )
            .show_inside(ui, |ui| {
                // Header row
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("主机管理")
                            .size(15.5)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let new_btn = egui::Button::new(
                            RichText::new("+ 新建主机")
                                .size(12.0)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(37, 99, 235))
                        .stroke(Stroke::NONE);
                        if ui.add(new_btn).clicked() {
                            self.host_editor = Some(HostEditorState {
                                is_new: true,
                                draft: HostConfig::new_empty(),
                                error_msg: None,
                            });
                        }
                    });
                });

                ui.add_space(8.0);

                // Batch import & template row (equal width)
                ui.columns(2, |cols| {
                    if cols[0]
                        .add_sized(
                            vec2(cols[0].available_width(), 26.0),
                            egui::Button::new(RichText::new("批量导入").size(12.0)),
                        )
                        .on_hover_text("支持 Excel (.xlsx/.xls) 或 CSV，密码支持英文逗号")
                        .clicked()
                    {
                        self.handle_import_hosts();
                    }
                    if cols[1]
                        .add_sized(
                            vec2(cols[1].available_width(), 26.0),
                            egui::Button::new(RichText::new("导出模板").size(12.0)),
                        )
                        .on_hover_text("导出标准 Excel (.xlsx) 示例模板")
                        .clicked()
                    {
                        self.handle_export_template();
                    }
                });

                ui.add_space(8.0);

                ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text("搜索主机名称 / IP / 分组...")
                        .desired_width(f32::INFINITY),
                );

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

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
                            ui.add_space(20.0);
                            ui.label(
                                RichText::new(
                                    "暂无主机。\n可点右上角「+ 新建主机」，或先点「导出模板」填写 Excel 后「批量导入」。",
                                )
                                .size(12.5)
                                .color(Color32::from_rgb(130, 145, 168)),
                            );
                        }

                        for (group_name, hosts) in grouped {
                            let group_ids: Vec<String> =
                                hosts.iter().map(|h| h.id.clone()).collect();

                            egui::CollapsingHeader::new(
                                RichText::new(format!("{group_name} ({})", hosts.len()))
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::from_rgb(147, 197, 253)),
                            )
                            .default_open(true)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let open_grp_btn = egui::Button::new(
                                        RichText::new("打开本组全部")
                                            .size(11.5)
                                            .color(Color32::from_rgb(191, 219, 254)),
                                    )
                                    .fill(Color32::from_rgb(26, 40, 66));
                                    if ui
                                        .add(open_grp_btn)
                                        .on_hover_text("一键连接该分组下的所有主机")
                                        .clicked()
                                    {
                                        group_connect = Some(group_ids.clone());
                                    }
                                });
                                ui.add_space(3.0);

                                for host in hosts {
                                    let jump_tag = if host.jump_host_id.is_some() {
                                        " [跳]"
                                    } else {
                                        ""
                                    };
                                    let display_text =
                                        format!("{}{}", host.display_label(), jump_tag);
                                    let hover_tip = format!(
                                        "{}@{}:{}\n路径: {}\n双击直接连接",
                                        host.username,
                                        host.host,
                                        host.port,
                                        self.config.format_jump_path(&host.id)
                                    );

                                    // Fixed-width truncated label + right action rail (zero overlap!)
                                    Frame::NONE
                                        .fill(Color32::from_rgb(22, 29, 41))
                                        .corner_radius(CornerRadius::same(5))
                                        .inner_margin(Margin::symmetric(6, 4))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let actions_w = 68.0;
                                                let name_w =
                                                    (ui.available_width() - actions_w).max(60.0);

                                                ui.allocate_ui_with_layout(
                                                    vec2(name_w, 20.0),
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.style_mut().wrap_mode =
                                                            Some(TextWrapMode::Truncate);
                                                        let lbl = ui
                                                            .add(
                                                                egui::Label::new(
                                                                    RichText::new(&display_text)
                                                                        .size(12.5)
                                                                        .color(Color32::from_rgb(
                                                                            226, 232, 240,
                                                                        )),
                                                                )
                                                                .sense(Sense::click()),
                                                            )
                                                            .on_hover_text(&hover_tip);
                                                        if lbl.double_clicked() {
                                                            single_connect = Some(host.id.clone());
                                                        }
                                                    },
                                                );

                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing =
                                                            vec2(3.0, 0.0);
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("×").size(11.0),
                                                                )
                                                                .min_size(vec2(18.0, 18.0)),
                                                            )
                                                            .on_hover_text("删除主机")
                                                            .clicked()
                                                        {
                                                            delete_target = Some(host.id.clone());
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("改").size(10.5),
                                                                )
                                                                .min_size(vec2(20.0, 18.0)),
                                                            )
                                                            .on_hover_text("编辑主机")
                                                            .clicked()
                                                        {
                                                            edit_target = Some(host.clone());
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("连")
                                                                        .size(10.5)
                                                                        .color(Color32::from_rgb(
                                                                            134, 239, 172,
                                                                        )),
                                                                )
                                                                .min_size(vec2(20.0, 18.0)),
                                                            )
                                                            .on_hover_text("打开连接")
                                                            .clicked()
                                                        {
                                                            single_connect = Some(host.id.clone());
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(3.0);
                                }
                            });
                            ui.add_space(4.0);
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
            Stroke::new(2.5_f32, Color32::from_rgb(239, 68, 68))
        } else {
            Stroke::NONE
        };

        egui::CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(Color32::from_rgb(10, 13, 19))
                    .stroke(outer_stroke)
                    .inner_margin(Margin::same(8)),
            )
            .show_inside(ui, |ui| {
                self.last_workspace_size = ui.available_size();

                if self.panes.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(70.0);
                            ui.label(
                                RichText::new("rust-mssh")
                                    .size(28.0)
                                    .strong()
                                    .color(Color32::from_rgb(147, 197, 253)),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("轻量、便携、零依赖的多屏 SSH 终端")
                                    .size(14.0)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                            ui.add_space(18.0);
                            Frame::NONE
                                .fill(Color32::from_rgb(17, 22, 31))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(35, 45, 65)))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(18))
                                .show(ui, |ui| {
                                    ui.set_max_width(480.0);
                                    ui.label(
                                        RichText::new(
                                            "1. 左侧点击「+ 新建主机」或「导出模板 -> 批量导入」录入服务器\n\
                                             2. 双击主机或点「打开本组全部」，默认顶部标签页切换（支持 Ctrl+Tab）\n\
                                             3. 需要同屏查看/群控时，点击顶部「一屏多窗口」一键平铺并开启同步\n\
                                             4. 终端支持鼠标拖拽选区复制、右键菜单/智能粘贴，右上角「设置」可自定义快捷键",
                                        )
                                        .size(13.0)
                                        .color(Color32::from_rgb(203, 213, 225)),
                                    );
                                });
                            ui.add_space(18.0);
                            ui.horizontal(|ui| {
                                ui.add_space((ui.available_width() - 240.0).max(0.0) * 0.5);
                                let add_btn = egui::Button::new(
                                    RichText::new("+ 新建主机")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(37, 99, 235));
                                if ui.add(add_btn).clicked() {
                                    self.host_editor = Some(HostEditorState {
                                        is_new: true,
                                        draft: HostConfig::new_empty(),
                                        error_msg: None,
                                    });
                                }
                                if ui.button("从 Excel 批量导入").clicked() {
                                    self.handle_import_hosts();
                                }
                            });
                        });
                    });
                    return;
                }

                if self.focused_pane_id.as_ref().map_or(true, |fid| {
                    !self.panes.iter().any(|p| &p.pane_id == fid)
                }) {
                    self.focused_pane_id = self.panes.first().map(|p| p.pane_id.clone());
                }

                let mut tab_close_action: Option<TabCloseAction> = None;
                let mut reconnect_idx: Option<usize> = None;
                let mut toggle_zoom_id: Option<String> = None;
                let mut pending_sftp_host: Option<String> = None;
                let mut pending_copy_text: Option<String> = None;
                let mut pending_paste_trigger = false;
                let mut pending_clear_pane: Option<usize> = None;
                let mut pending_interrupt_pane: Option<usize> = None;

                // Sleek Top Tab Bar in Tabs mode (with Right-Click context menu!)
                if self.view_mode == ViewMode::Tabs {
                    Frame::NONE
                        .fill(Color32::from_rgb(16, 20, 29))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 38, 54)))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(5, 4))
                        .show(ui, |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("terminal_tabs_scroll")
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                                        let pane_count = self.panes.len();
                                        for (idx, pane) in self.panes.iter().enumerate() {
                                            let is_active = self.focused_pane_id.as_deref()
                                                == Some(pane.pane_id.as_str());
                                            let tab_bg = if is_active {
                                                Color32::from_rgb(31, 46, 74)
                                            } else {
                                                Color32::from_rgb(22, 27, 38)
                                            };
                                            let tab_border = if is_active {
                                                Color32::from_rgb(59, 130, 246)
                                            } else {
                                                Color32::from_rgb(36, 45, 62)
                                            };
                                            let dot_color = status_dot_color(&pane.status);

                                            let frame_resp = Frame::NONE
                                                .fill(tab_bg)
                                                .stroke(Stroke::new(1.0_f32, tab_border))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::symmetric(9, 4))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new("●")
                                                                .color(dot_color)
                                                                .size(10.0),
                                                        );
                                                        let tab_lbl = ui
                                                            .add(
                                                                egui::Label::new(
                                                                    RichText::new(&pane.title)
                                                                        .size(12.5)
                                                                        .strong()
                                                                        .color(if is_active {
                                                                            Color32::WHITE
                                                                        } else {
                                                                            Color32::from_rgb(
                                                                                180, 192, 210,
                                                                            )
                                                                        }),
                                                                )
                                                                .sense(Sense::click()),
                                                            )
                                                            .on_hover_text(format!(
                                                                "{}\n右键标签可批量关闭",
                                                                pane.subtitle
                                                            ));
                                                        if tab_lbl.clicked() {
                                                            self.focused_pane_id =
                                                                Some(pane.pane_id.clone());
                                                            self.request_terminal_focus = true;
                                                        }

                                                        tab_lbl.context_menu(|ui| {
                                                            if ui.button("关闭当前标签").clicked() {
                                                                tab_close_action = Some(
                                                                    TabCloseAction::Current(idx),
                                                                );
                                                                ui.close();
                                                            }
                                                            if ui
                                                                .add_enabled(
                                                                    idx > 0,
                                                                    egui::Button::new("关闭左侧标签"),
                                                                )
                                                                .clicked()
                                                            {
                                                                tab_close_action = Some(
                                                                    TabCloseAction::LeftOf(idx),
                                                                );
                                                                ui.close();
                                                            }
                                                            if ui
                                                                .add_enabled(
                                                                    idx + 1 < pane_count,
                                                                    egui::Button::new("关闭右侧标签"),
                                                                )
                                                                .clicked()
                                                            {
                                                                tab_close_action = Some(
                                                                    TabCloseAction::RightOf(idx),
                                                                );
                                                                ui.close();
                                                            }
                                                            if ui
                                                                .add_enabled(
                                                                    pane_count > 1,
                                                                    egui::Button::new("关闭其他标签"),
                                                                )
                                                                .clicked()
                                                            {
                                                                tab_close_action = Some(
                                                                    TabCloseAction::Others(idx),
                                                                );
                                                                ui.close();
                                                            }
                                                            if ui.button("关闭所有标签").clicked() {
                                                                tab_close_action =
                                                                    Some(TabCloseAction::All);
                                                                ui.close();
                                                            }
                                                            ui.separator();
                                                            if ui.button("打开 SFTP 文件传输").clicked() {
                                                                let hid = pane.host_id.clone();
                                                                // Defer via reconnect or direct open below
                                                                self.status_toast = Some(format!("打开 SFTP: {}", pane.title));
                                                                pending_sftp_host = Some(hid);
                                                                ui.close();
                                                            }
                                                            if ui.button("重新连接").clicked() {
                                                                reconnect_idx = Some(idx);
                                                                ui.close();
                                                            }
                                                        });

                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("×")
                                                                        .size(11.0)
                                                                        .color(Color32::from_rgb(
                                                                            148, 163, 184,
                                                                        )),
                                                                )
                                                                .frame(false),
                                                            )
                                                            .on_hover_text("关闭标签")
                                                            .clicked()
                                                        {
                                                            tab_close_action =
                                                                Some(TabCloseAction::Current(idx));
                                                        }
                                                    });
                                                });

                                            // Also allow right-clicking the tab frame background
                                            frame_resp.response.context_menu(|ui| {
                                                if ui.button("关闭当前标签").clicked() {
                                                    tab_close_action =
                                                        Some(TabCloseAction::Current(idx));
                                                    ui.close();
                                                }
                                                if ui
                                                    .add_enabled(
                                                        idx > 0,
                                                        egui::Button::new("关闭左侧标签"),
                                                    )
                                                    .clicked()
                                                {
                                                    tab_close_action =
                                                        Some(TabCloseAction::LeftOf(idx));
                                                    ui.close();
                                                }
                                                if ui
                                                    .add_enabled(
                                                        idx + 1 < pane_count,
                                                        egui::Button::new("关闭右侧标签"),
                                                    )
                                                    .clicked()
                                                {
                                                    tab_close_action =
                                                        Some(TabCloseAction::RightOf(idx));
                                                    ui.close();
                                                }
                                                if ui
                                                    .add_enabled(
                                                        pane_count > 1,
                                                        egui::Button::new("关闭其他标签"),
                                                    )
                                                    .clicked()
                                                {
                                                    tab_close_action =
                                                        Some(TabCloseAction::Others(idx));
                                                    ui.close();
                                                }
                                                if ui.button("关闭所有标签").clicked() {
                                                    tab_close_action = Some(TabCloseAction::All);
                                                    ui.close();
                                                }
                                                ui.separator();
                                                if ui.button("重新连接").clicked() {
                                                    reconnect_idx = Some(idx);
                                                    ui.close();
                                                }
                                            });
                                        }
                                    });
                                });
                        });
                    ui.add_space(6.0);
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
                let gap = 7.0;
                let pane_w =
                    ((avail.x - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(160.0);
                let pane_h =
                    ((avail.y - gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(110.0);

                let font_size = self.config.font_size;
                let show_pane_header = self.view_mode == ViewMode::Grid;
                let select_to_copy = self.config.select_to_copy;
                let right_click_action = self.config.right_click_action;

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
                                Color32::from_rgb(38, 48, 66)
                            };

                            let border_width = if is_sync_active || is_focused {
                                1.8_f32
                            } else {
                                1.0_f32
                            };

                            Frame::NONE
                                .fill(Color32::from_rgb(13, 17, 23))
                                .stroke(Stroke::new(border_width, border_color))
                                .corner_radius(CornerRadius::same(7))
                                .show(ui, |ui| {
                                    ui.set_min_size(Vec2::new(pane_w, pane_h));
                                    ui.set_max_size(Vec2::new(pane_w, pane_h));

                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                                        let mut header_used = 0.0;
                                        if show_pane_header {
                                            let header_bg = if is_sync_active {
                                                Color32::from_rgb(70, 20, 26)
                                            } else if is_focused {
                                                Color32::from_rgb(23, 35, 56)
                                            } else {
                                                Color32::from_rgb(20, 25, 34)
                                            };

                                            let header_height = 28.0;
                                            header_used = header_height + 4.0;
                                            Frame::NONE
                                                .fill(header_bg)
                                                .inner_margin(Margin::symmetric(8, 3))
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
                                                                .size(10.0),
                                                        )
                                                        .on_hover_text(status_tip);

                                                        let title_w =
                                                            (pane_w - 165.0).max(50.0);
                                                        ui.allocate_ui_with_layout(
                                                            vec2(title_w, 20.0),
                                                            egui::Layout::left_to_right(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                ui.style_mut().wrap_mode =
                                                                    Some(TextWrapMode::Truncate);
                                                                ui.label(
                                                                    RichText::new(&pane.title)
                                                                        .strong()
                                                                        .size(12.0)
                                                                        .color(Color32::WHITE),
                                                                )
                                                                .on_hover_text(&pane.subtitle);
                                                            },
                                                        );

                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                egui::Align::Center,
                                                            ),
                                                            |ui| {
                                                                ui.spacing_mut().item_spacing =
                                                                    vec2(3.0, 0.0);
                                                                if ui
                                                                    .small_button("×")
                                                                    .on_hover_text("关闭终端")
                                                                    .clicked()
                                                                {
                                                                    tab_close_action = Some(
                                                                        TabCloseAction::Current(
                                                                            pane_idx,
                                                                        ),
                                                                    );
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
                                                                        "还原"
                                                                    } else {
                                                                        "放大"
                                                                    })
                                                                    .on_hover_text("临时全屏放大/还原")
                                                                    .clicked()
                                                                {
                                                                    toggle_zoom_id =
                                                                        Some(pane_id.clone());
                                                                }
                                                                ui.checkbox(
                                                                    &mut pane.participates_in_sync,
                                                                    RichText::new("同步")
                                                                        .size(11.0),
                                                                )
                                                                .on_hover_text(
                                                                    "勾选后在同步输入模式下接收群发命令",
                                                                );
                                                            },
                                                        );
                                                    });
                                                });
                                        }

                                        // Terminal canvas with dedicated focus + drag selection + right-click
                                        let term_size = Vec2::new(
                                            pane_w - 2.0,
                                            (pane_h - header_used - 2.0).max(60.0),
                                        );
                                        let (rect, _) =
                                            ui.allocate_exact_size(term_size, Sense::hover());
                                        let focus_id = terminal_focus_id(&pane_id);
                                        let resp = ui.interact(
                                            rect,
                                            focus_id,
                                            Sense::click_and_drag(),
                                        );

                                        if resp.clicked()
                                            || resp.drag_started()
                                            || resp.secondary_clicked()
                                        {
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

                                        let painter = ui.painter_at(rect);
                                        let metrics = self.panes[pane_idx].emulator.render(
                                            &painter,
                                            rect,
                                            font_size,
                                            is_keyboard_focused,
                                        );

                                        // Mouse text selection (supports cross-screen auto-scroll & wheel-scroll while dragging!)
                                        if resp.double_clicked() {
                                            if let Some(pos) = resp.interact_pointer_pos() {
                                                let (vr, vc) = metrics.pos_to_viewport_cell(pos);
                                                self.panes[pane_idx]
                                                    .emulator
                                                    .select_word_at(vr, vc);
                                                if select_to_copy {
                                                    pending_copy_text = self.panes[pane_idx]
                                                        .emulator
                                                        .selected_text();
                                                }
                                            }
                                        } else if resp.drag_started_by(egui::PointerButton::Primary)
                                        {
                                            if let Some(pos) = resp.interact_pointer_pos() {
                                                let (vr, vc) = metrics.pos_to_viewport_cell(pos);
                                                self.panes[pane_idx]
                                                    .emulator
                                                    .start_selection(vr, vc);
                                            }
                                        } else if resp.dragged_by(egui::PointerButton::Primary) {
                                            if let Some(pos) = ctx.pointer_interact_pos() {
                                                // Auto-scroll smoothly when dragging past top/bottom edge
                                                if pos.y < rect.top() + 8.0 {
                                                    let speed = ((rect.top() + 8.0 - pos.y) / 14.0)
                                                        .ceil()
                                                        .clamp(1.0, 5.0)
                                                        as isize;
                                                    self.panes[pane_idx].emulator.scroll_by(speed);
                                                    ctx.request_repaint();
                                                } else if pos.y > rect.bottom() - 8.0 {
                                                    let speed = ((pos.y - (rect.bottom() - 8.0))
                                                        / 14.0)
                                                        .ceil()
                                                        .clamp(1.0, 5.0)
                                                        as isize;
                                                    self.panes[pane_idx].emulator.scroll_by(-speed);
                                                    ctx.request_repaint();
                                                }

                                                // Also allow mouse wheel scrolling while holding left mouse button!
                                                let wheel_y = ctx.input(|i| i.smooth_scroll_delta.y);
                                                if wheel_y.abs() > 1.0 {
                                                    let lines = (wheel_y / 18.0).round() as isize;
                                                    if lines != 0 {
                                                        self.panes[pane_idx]
                                                            .emulator
                                                            .scroll_by(lines);
                                                    }
                                                }

                                                let (vr, vc) = metrics.pos_to_viewport_cell(pos);
                                                self.panes[pane_idx]
                                                    .emulator
                                                    .update_selection(vr, vc);
                                            }
                                        } else if resp.drag_stopped_by(egui::PointerButton::Primary)
                                        {
                                            if select_to_copy {
                                                pending_copy_text = self.panes[pane_idx]
                                                    .emulator
                                                    .selected_text();
                                            }
                                        } else if resp.clicked_by(egui::PointerButton::Primary) {
                                            self.panes[pane_idx].emulator.clear_selection();
                                        }

                                        // Right-click behavior: SmartCopyPaste vs ContextMenu
                                        match right_click_action {
                                            RightClickAction::SmartCopyPaste => {
                                                if resp.secondary_clicked() {
                                                    if let Some(txt) = self.panes[pane_idx]
                                                        .emulator
                                                        .selected_text()
                                                    {
                                                        pending_copy_text = Some(txt);
                                                        self.panes[pane_idx]
                                                            .emulator
                                                            .clear_selection();
                                                    } else {
                                                        pending_paste_trigger = true;
                                                    }
                                                }
                                            }
                                            RightClickAction::ContextMenu => {
                                                let has_sel = self.panes[pane_idx]
                                                    .emulator
                                                    .has_non_empty_selection();
                                                resp.context_menu(|ui| {
                                                    if ui
                                                        .add_enabled(
                                                            has_sel,
                                                            egui::Button::new("复制选中文本"),
                                                        )
                                                        .clicked()
                                                    {
                                                        pending_copy_text = self.panes[pane_idx]
                                                            .emulator
                                                            .selected_text();
                                                        ui.close();
                                                    }
                                                    if ui.button("粘贴").clicked() {
                                                        pending_paste_trigger = true;
                                                        ui.close();
                                                    }
                                                    ui.separator();
                                                    if ui.button("清屏 (Ctrl+L)").clicked() {
                                                        pending_clear_pane = Some(pane_idx);
                                                        ui.close();
                                                    }
                                                    if ui.button("发送中断 (Ctrl+C)").clicked() {
                                                        pending_interrupt_pane = Some(pane_idx);
                                                        ui.close();
                                                    }
                                                    ui.separator();
                                                    if ui.button("重新连接").clicked() {
                                                        reconnect_idx = Some(pane_idx);
                                                        ui.close();
                                                    }
                                                });
                                            }
                                        }

                                        // Mouse wheel scrollback (when not actively dragging)
                                        if resp.hovered() && !resp.dragged_by(egui::PointerButton::Primary) {
                                            let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
                                            if scroll_y.abs() > 1.0 {
                                                let lines = (scroll_y / 20.0).round() as isize;
                                                if lines != 0 {
                                                    self.panes[pane_idx].emulator.scroll_by(lines);
                                                }
                                            }
                                        }

                                        // Dynamic PTY resize
                                        if self.panes[pane_idx]
                                            .emulator
                                            .resize_if_needed(metrics.fit_cols, metrics.fit_rows)
                                        {
                                            if let Some(tx) = &self.panes[pane_idx].cmd_tx {
                                                let _ = tx.send(SessionCommand::Resize {
                                                    cols: metrics.fit_cols,
                                                    rows: metrics.fit_rows,
                                                });
                                            }
                                        }
                                    });
                                });
                        }
                    });
                    ui.add_space(gap);
                }

                // Deferred actions
                if let Some(txt) = pending_copy_text {
                    self.copy_text_to_clipboard(&txt);
                }
                if pending_paste_trigger {
                    if let Some(text) = self.read_clipboard_text() {
                        self.trigger_paste(text);
                    }
                    self.request_terminal_focus = true;
                }
                if let Some(idx) = pending_clear_pane {
                    if let Some(p) = self.panes.get_mut(idx) {
                        p.send_input(vec![0x0c]);
                    }
                    self.request_terminal_focus = true;
                }
                if let Some(idx) = pending_interrupt_pane {
                    if let Some(p) = self.panes.get_mut(idx) {
                        p.send_input(vec![0x03]);
                    }
                    self.request_terminal_focus = true;
                }
                if let Some(idx) = reconnect_idx {
                    if let Some(pane) = self.panes.get_mut(idx) {
                        pane.connect(&self.rt, &self.config, ctx);
                    }
                    self.request_terminal_focus = true;
                }
                if let Some(zid) = toggle_zoom_id {
                    if self.zoomed_pane_id.as_deref() == Some(zid.as_str()) {
                        self.zoomed_pane_id = None;
                    } else {
                        self.zoomed_pane_id = Some(zid);
                    }
                    self.request_terminal_focus = true;
                }
                if let Some(hid) = pending_sftp_host {
                    self.open_sftp_for_host(&hid, ctx);
                }
                if let Some(action) = tab_close_action {
                    self.apply_tab_close_action(action);
                }
            });
    }

    fn render_sftp_window(&mut self, ctx: &egui::Context) {
        let Some(mut sftp) = self.sftp_window.take() else {
            return;
        };
        sftp.poll_events();

        let mut open = true;
        let title = format!("SFTP 文件传输 — {}", sftp.host_title);

        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(720.0, 520.0))
            .min_size(vec2(560.0, 380.0))
            .show(ctx, |ui| {
                // Path navigation bar
                ui.horizontal(|ui| {
                    if ui.button("上级 ..").clicked() {
                        let parent = parent_remote_dir(&sftp.current_dir);
                        let _ = sftp.cmd_tx.send(SftpCommand::ListDir(parent));
                    }
                    if ui.button("刷新").clicked() {
                        let _ = sftp
                            .cmd_tx
                            .send(SftpCommand::ListDir(sftp.current_dir.clone()));
                    }
                    let path_resp = ui.add(
                        egui::TextEdit::singleline(&mut sftp.path_input)
                            .desired_width(ui.available_width() - 60.0),
                    );
                    if (path_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                        || ui.button("前往").clicked()
                    {
                        let target = sftp.path_input.trim().to_string();
                        if !target.is_empty() {
                            let _ = sftp.cmd_tx.send(SftpCommand::ListDir(target));
                        }
                    }
                });

                ui.add_space(6.0);

                // Upload & Mkdir toolbar
                ui.horizontal(|ui| {
                    let up_btn = egui::Button::new(
                        RichText::new("+ 上传文件 (支持多选)")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(37, 99, 235));
                    if ui.add(up_btn).clicked() {
                        if let Some(files) = rfd::FileDialog::new().pick_files() {
                            for file in files {
                                let _ = sftp.cmd_tx.send(SftpCommand::Upload {
                                    local_path: file,
                                    remote_dir: sftp.current_dir.clone(),
                                    overwrite: false,
                                });
                            }
                        }
                    }

                    ui.separator();
                    ui.add(
                        egui::TextEdit::singleline(&mut sftp.new_dir_name)
                            .hint_text("新文件夹名称...")
                            .desired_width(160.0),
                    );
                    if ui
                        .add_enabled(
                            !sftp.new_dir_name.trim().is_empty(),
                            egui::Button::new("新建目录"),
                        )
                        .clicked()
                    {
                        let name = sftp.new_dir_name.trim().to_string();
                        sftp.new_dir_name.clear();
                        let _ = sftp.cmd_tx.send(SftpCommand::MakeDir {
                            parent_dir: sftp.current_dir.clone(),
                            name,
                        });
                    }
                });

                // Live transfer progress bar
                if let Some((label, done, total)) = &sftp.progress {
                    ui.add_space(6.0);
                    let frac = if *total > 0 {
                        (*done as f32 / *total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let text = format!(
                        "{label}: {} / {} ({:.0}%)",
                        format_bytes(*done),
                        format_bytes(*total),
                        frac * 100.0
                    );
                    ui.add(egui::ProgressBar::new(frac).text(text));
                }

                // Inline overwrite confirmation banner
                if let Some((local_path, remote_dir, file_name)) = sftp.pending_overwrite.clone() {
                    ui.add_space(6.0);
                    Frame::NONE
                        .fill(Color32::from_rgb(90, 35, 20))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "远程目录已存在同名文件 '{file_name}'，确认覆盖？"
                                    ))
                                    .color(Color32::from_rgb(254, 215, 170)),
                                );
                                if ui.button("确认覆盖").clicked() {
                                    let _ = sftp.cmd_tx.send(SftpCommand::Upload {
                                        local_path,
                                        remote_dir,
                                        overwrite: true,
                                    });
                                    sftp.pending_overwrite = None;
                                }
                                if ui.button("取消").clicked() {
                                    sftp.pending_overwrite = None;
                                }
                            });
                        });
                }

                // Inline delete confirmation banner
                if let Some((remote_path, is_dir)) = sftp.pending_delete.clone() {
                    ui.add_space(6.0);
                    Frame::NONE
                        .fill(Color32::from_rgb(100, 24, 28))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("确认删除远程路径: {remote_path} ？"))
                                        .color(Color32::from_rgb(254, 202, 202)),
                                );
                                if ui.button("确认删除").clicked() {
                                    let _ = sftp.cmd_tx.send(SftpCommand::Delete {
                                        remote_path,
                                        is_dir,
                                        parent_dir: sftp.current_dir.clone(),
                                    });
                                    sftp.pending_delete = None;
                                }
                                if ui.button("取消").clicked() {
                                    sftp.pending_delete = None;
                                }
                            });
                        });
                }

                ui.add_space(6.0);
                ui.separator();

                // File list table
                let mut nav_to: Option<String> = None;
                let mut dl_entry: Option<SftpEntry> = None;
                let mut del_entry: Option<(String, bool)> = None;

                egui::ScrollArea::vertical()
                    .id_salt("sftp_entries_scroll")
                    .max_height(ui.available_height() - 28.0)
                    .show(ui, |ui| {
                        for entry in &sftp.entries {
                            Frame::NONE
                                .fill(Color32::from_rgb(20, 26, 36))
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (tag, tag_color) = if entry.is_dir {
                                            ("[DIR] ", Color32::from_rgb(96, 165, 250))
                                        } else {
                                            ("[FILE]", Color32::from_rgb(148, 163, 184))
                                        };
                                        ui.label(RichText::new(tag).monospace().color(tag_color));

                                        let name_w = (ui.available_width() - 210.0).max(120.0);
                                        ui.allocate_ui_with_layout(
                                            vec2(name_w, 18.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.style_mut().wrap_mode =
                                                    Some(TextWrapMode::Truncate);
                                                let resp = ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&entry.name).color(
                                                            if entry.is_dir {
                                                                Color32::from_rgb(191, 219, 254)
                                                            } else {
                                                                Color32::from_rgb(226, 232, 240)
                                                            },
                                                        ),
                                                    )
                                                    .sense(Sense::click()),
                                                );
                                                if entry.is_dir && resp.double_clicked() {
                                                    nav_to = Some(entry.path.clone());
                                                }
                                            },
                                        );

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("删除").clicked() {
                                                    del_entry =
                                                        Some((entry.path.clone(), entry.is_dir));
                                                }
                                                if entry.is_dir {
                                                    if ui.small_button("进入").clicked() {
                                                        nav_to = Some(entry.path.clone());
                                                    }
                                                } else if ui.small_button("下载").clicked() {
                                                    dl_entry = Some(entry.clone());
                                                }
                                                ui.add_space(6.0);
                                                let sz = if entry.is_dir {
                                                    "-".to_string()
                                                } else {
                                                    format_bytes(entry.size)
                                                };
                                                ui.label(
                                                    RichText::new(sz)
                                                        .small()
                                                        .monospace()
                                                        .color(Color32::from_rgb(148, 163, 184)),
                                                );
                                            },
                                        );
                                    });
                                });
                            ui.add_space(2.0);
                        }
                    });

                if let Some(dir) = nav_to {
                    let _ = sftp.cmd_tx.send(SftpCommand::ListDir(dir));
                }
                if let Some(entry) = dl_entry {
                    if let Some(save_path) = rfd::FileDialog::new()
                        .set_file_name(&entry.name)
                        .save_file()
                    {
                        let _ = sftp.cmd_tx.send(SftpCommand::Download {
                            remote_path: entry.path,
                            local_path: save_path,
                        });
                    }
                }
                if let Some(del) = del_entry {
                    sftp.pending_delete = Some(del);
                }

                ui.separator();
                ui.label(
                    RichText::new(&sftp.status_text)
                        .small()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
            });

        if open {
            self.sftp_window = Some(sftp);
        } else {
            let _ = sftp.cmd_tx.send(SftpCommand::Disconnect);
            self.request_terminal_focus = true;
        }
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context) {
        if !self.show_settings_modal {
            return;
        }

        let mut open = true;
        let mut close_clicked = false;
        let mut changed = false;

        egui::Window::new("快捷键与交互设置")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(490.0, 0.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("复制粘贴与鼠标交互")
                        .strong()
                        .size(14.0)
                        .color(Color32::from_rgb(147, 197, 253)),
                );
                ui.add_space(4.0);

                if ui
                    .checkbox(
                        &mut self.config.select_to_copy,
                        "鼠标选中文本后自动复制（Xshell / PuTTY 风格）",
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.ctrl_c_copies_when_selected,
                        "有选区时 Ctrl+C 复制，无选区时发送中断信号（Windows Terminal 风格）",
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.confirm_dangerous_sync_cmd,
                        "同步模式高危命令拦截（rm -rf / reboot / shutdown 等）",
                    )
                    .changed()
                {
                    changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.confirm_multiline_paste,
                        "粘贴多行文本前弹窗确认",
                    )
                    .changed()
                {
                    changed = true;
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("终端右键行为:");
                    if ui
                        .radio_value(
                            &mut self.config.right_click_action,
                            RightClickAction::ContextMenu,
                            "弹出右键菜单",
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .radio_value(
                            &mut self.config.right_click_action,
                            RightClickAction::SmartCopyPaste,
                            "有选区复制 / 无选区直接粘贴",
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("自定义快捷键")
                            .strong()
                            .size(14.0)
                            .color(Color32::from_rgb(147, 197, 253)),
                    );
                    ui.label(
                        RichText::new("（格式如 Ctrl+Tab、Ctrl+Shift+C、Alt+Right）")
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                });
                ui.add_space(6.0);

                egui::Grid::new("keybindings_grid")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        let kb = &mut self.config.keybindings;
                        let rows: [(&str, &mut String); 10] = [
                            ("切换下一个标签页:", &mut kb.next_tab),
                            ("切换上一个标签页:", &mut kb.prev_tab),
                            ("关闭当前标签页:", &mut kb.close_tab),
                            ("切换 标签页 / 一屏多窗口:", &mut kb.toggle_grid),
                            ("开关同步输入（多屏模式）:", &mut kb.toggle_sync),
                            ("临时放大 / 还原单屏:", &mut kb.toggle_zoom),
                            ("复制选中文本（另支持 Ctrl+Insert）:", &mut kb.copy),
                            ("粘贴（另支持 Ctrl+V / Shift+Insert）:", &mut kb.paste),
                            ("放大终端字号:", &mut kb.font_increase),
                            ("缩小终端字号:", &mut kb.font_decrease),
                        ];
                        for (label, val) in rows {
                            ui.label(label);
                            if ui
                                .add(egui::TextEdit::singleline(val).desired_width(180.0))
                                .changed()
                            {
                                changed = true;
                            }
                            ui.end_row();
                        }
                    });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("恢复默认快捷键").clicked() {
                        self.config.keybindings = KeybindingsConfig::default();
                        changed = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let done_btn = egui::Button::new(
                            RichText::new("完成").strong().color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(37, 99, 235));
                        if ui.add(done_btn).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        if changed {
            self.save_config();
        }
        if !open || close_clicked {
            self.show_settings_modal = false;
            self.request_terminal_focus = true;
        }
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
            .fixed_size(Vec2::new(440.0, 0.0))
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

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let save_btn = egui::Button::new(
                        RichText::new("保存").strong().color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(37, 99, 235));
                    if ui.add(save_btn).clicked() {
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
                egui::Window::new("高危同步命令拦截")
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
                egui::Window::new("多行粘贴确认")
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
            self.request_terminal_focus = true;
        } else if keep {
            self.pending_confirm = Some(confirm);
        } else {
            self.request_terminal_focus = true;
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
                    .fill(Color32::from_rgb(16, 20, 29))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 38, 54)))
                    .inner_margin(Margin::symmetric(12, 4)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    let msg = self.status_toast.as_deref().unwrap_or(
                        "Ctrl+Tab 切标签 | 拖拽选中自动复制 | 右键终端复制/粘贴 | 右键标签批量关闭",
                    );
                    ui.label(
                        RichText::new(msg)
                            .size(11.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("配置: {}", self.config_path.display()))
                                .size(11.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    });
                });
            });

        self.render_sidebar(ui, &ctx);
        self.render_terminal_workspace(ui, &ctx);
        self.render_host_editor_modal(&ctx);
        self.render_sftp_window(&ctx);
        self.render_settings_modal(&ctx);
        self.render_confirmation_modal(&ctx);

        self.handle_terminal_input(&ctx);
    }
}

/// Modern smooth pill toggle switch (iOS / Linear style).
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool, active_color: Color32) -> egui::Response {
    let desired_size = vec2(34.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = 0.5 * rect.height();
        let bg_fill = if *on {
            active_color
        } else if response.hovered() {
            Color32::from_rgb(64, 78, 100)
        } else {
            Color32::from_rgb(51, 65, 85)
        };
        let border = if *on {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, Color32::from_rgb(71, 85, 105))
        };

        ui.painter()
            .rect(rect, radius, bg_fill, border, egui::StrokeKind::Inside);

        let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let center = egui::pos2(circle_x, rect.center().y);
        ui.painter()
            .circle_filled(center, 0.72 * radius, Color32::WHITE);
    }

    response
}

fn parent_remote_dir(dir: &str) -> String {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
        None => "/".to_string(),
    }
}

fn terminal_focus_id(pane_id: &str) -> egui::Id {
    egui::Id::new(("terminal_canvas", pane_id))
}

fn status_dot_color(status: &PaneStatus) -> Color32 {
    match status {
        PaneStatus::Connected => Color32::from_rgb(52, 211, 153),
        PaneStatus::Connecting(_) => Color32::from_rgb(251, 191, 36),
        PaneStatus::Error(_) => Color32::from_rgb(248, 113, 113),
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
            0x03 | 0x15 => buf.clear(),
            0x7f | 0x08 => {
                buf.pop();
            }
            0x20..=0x7e => buf.push(b as char),
            _ => {}
        }
    }
}
