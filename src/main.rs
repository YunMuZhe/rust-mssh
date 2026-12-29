#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod import_export;
mod layout;
mod safety;
mod ssh;
mod terminal;

use app::RustMsshApp;
use egui::{vec2, FontData, FontDefinitions, FontFamily};
use egui_software_backend::SoftwareBackendAppConfiguration;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

    // Pure CPU software renderer (softbuffer -> Windows GDI), requiring ZERO GPU/DX12/OpenGL.
    let settings = SoftwareBackendAppConfiguration::new()
        .inner_size(Some(vec2(1280.0, 800.0)))
        .title(Some("rust-mssh — 轻量便携多屏 SSH 终端".to_string()));

    if let Err(err) = egui_software_backend::run_app_with_software_backend(settings, move |ctx| {
        configure_fonts(&ctx);
        ctx.set_visuals(egui::Visuals::dark());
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
