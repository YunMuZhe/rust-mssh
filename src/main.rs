#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod layout;
mod safety;
mod ssh;
mod terminal;

use app::RustMsshApp;
use egui::{FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};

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

fn build_native_options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_title("rust-mssh — 轻量便携多屏 SSH 终端")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 520.0]),
        ..Default::default()
    }
}

fn run_with_renderer(
    renderer: eframe::Renderer,
    rt_handle: tokio::runtime::Handle,
) -> eframe::Result<()> {
    let options = build_native_options(renderer);
    eframe::run_native(
        "rust-mssh",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(RustMsshApp::new(rt_handle)))
        }),
    )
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

    // Prefer Wgpu (DX12 + Windows WARP software fallback on Windows Server / RDP),
    // and automatically fall back to Glow (OpenGL) if Wgpu initialization fails.
    if let Err(wgpu_err) = run_with_renderer(eframe::Renderer::Wgpu, rt.handle().clone()) {
        tracing::warn!("Wgpu renderer failed ({wgpu_err}), falling back to Glow...");
        if let Err(glow_err) = run_with_renderer(eframe::Renderer::Glow, rt.handle().clone()) {
            report_fatal_error(
                "rust-mssh 图形界面初始化失败",
                &format!(
                    "Wgpu (DX12/软件渲染) 启动失败:\n{wgpu_err}\n\nGlow (OpenGL) 兜底启动也失败:\n{glow_err}"
                ),
            );
        }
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
                    .insert("cjk_fallback".to_owned(), FontData::from_owned(bytes));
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
