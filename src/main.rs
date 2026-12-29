#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod crypto;
mod import_export;
mod layout;
mod safety;
mod sftp;
mod ssh;
mod terminal;

use app::RustMsshApp;
use egui::{vec2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, IconData, Stroke};
use egui_software_backend::SoftwareBackendAppConfiguration;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");

fn error_log_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("rust-mssh-error.log");
        }
    }
    std::env::temp_dir().join("rust-mssh-error.log")
}

fn report_fatal_error(title: &str, details: &str) {
    let log_path = error_log_path();
    let _ = std::fs::write(&log_path, details);
    eprintln!("[{title}] {details}");
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(format!(
            "{details}\n\n错误日志已保存至:\n{}",
            log_path.display()
        ))
        .show();
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("rust-mssh 发生未捕获异常:\n{info}");
        report_fatal_error("rust-mssh 启动/运行异常", &msg);
    }));
}

fn apply_modern_theme(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();
    style.spacing.button_padding = vec2(9.0, 5.0);
    style.spacing.item_spacing = vec2(6.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(14);

    let mut v = egui::Visuals::dark();
    v.panel_fill = Color32::from_rgb(13, 17, 23);
    v.window_fill = Color32::from_rgb(20, 25, 35);
    v.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(45, 58, 82));
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = Color32::from_rgb(11, 15, 22);
    v.faint_bg_color = Color32::from_rgb(22, 28, 40);

    // Refined button/widget surfaces
    v.widgets.noninteractive.bg_fill = Color32::from_rgb(20, 26, 36);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(176, 189, 210));
    v.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    v.widgets.inactive.bg_fill = Color32::from_rgb(28, 36, 50);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(28, 36, 50);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(44, 55, 74));
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(220, 228, 240));
    v.widgets.inactive.corner_radius = CornerRadius::same(6);

    v.widgets.hovered.bg_fill = Color32::from_rgb(38, 49, 68);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(38, 49, 68);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(75, 118, 195));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);

    v.widgets.active.bg_fill = Color32::from_rgb(37, 99, 235);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(37, 99, 235);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(96, 165, 250));
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.corner_radius = CornerRadius::same(6);

    v.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    v.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(147, 197, 253));

    style.visuals = v;
    ctx.set_global_style(style);
}

fn main() {
    install_panic_hook();
    tracing_subscriber::fmt::init();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            report_fatal_error("rust-mssh 初始化失败", &format!("无法创建异步运行时: {err}"));
            return;
        }
    };
    let rt_handle = rt.handle().clone();

    let mut settings = SoftwareBackendAppConfiguration::new()
        .inner_size(Some(vec2(1340.0, 840.0)))
        .title(Some("rust-mssh — 轻量便携多屏 SSH 终端".to_string()));
    settings.viewport_builder = settings.viewport_builder.with_icon(Arc::new(IconData {
        rgba: APP_ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    }));

    if let Err(err) = egui_software_backend::run_app_with_software_backend(settings, move |ctx| {
        configure_fonts(&ctx);
        apply_modern_theme(&ctx);
        RustMsshApp::new(rt_handle.clone())
    }) {
        report_fatal_error(
            "rust-mssh 窗口初始化失败",
            &format!("纯软件渲染窗口创建失败:\n{err:?}"),
        );
    }
}

/// Load system CJK fonts on Windows/macOS/Linux so Chinese UI and terminal output render properly.
fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let candidate_paths: &[&str] = &[
        // Windows Server / Windows 10 / 11
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ];

    for path in candidate_paths {
        if Path::new(path).exists() {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("cjk_fallback".to_owned(), Arc::new(FontData::from_owned(bytes)));
                fonts
                    .families
                    .entry(FontFamily::Proportional)
                    .or_default()
                    .push("cjk_fallback".to_owned());
                fonts
                    .families
                    .entry(FontFamily::Monospace)
                    .or_default()
                    .push("cjk_fallback".to_owned());
                break;
            }
        }
    }

    ctx.set_fonts(fonts);
}
