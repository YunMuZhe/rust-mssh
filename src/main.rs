#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod layout;
mod safety;
mod ssh;
mod terminal;

use app::RustMsshApp;
use eframe::egui_wgpu::{wgpu, WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use egui::{FontData, FontDefinitions, FontFamily};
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

fn make_wgpu_config() -> WgpuConfiguration {
    let mut setup = WgpuSetupCreateNew::default();
    setup.instance_descriptor.backends = wgpu::Backends::all();
    setup.power_preference = wgpu::PowerPreference::LowPower;

    // Allow selecting Windows WARP / Microsoft Basic Render Driver (DeviceType::Cpu)
    // when no hardware GPU is available (e.g., Windows Server over RDP).
    setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        let mut candidates: Vec<(u8, &wgpu::Adapter)> = adapters
            .iter()
            .filter(|a| surface.map_or(true, |s| a.is_surface_supported(s)))
            .map(|a| {
                let info = a.get_info();
                let priority = match info.device_type {
                    wgpu::DeviceType::DiscreteGpu => 0,
                    wgpu::DeviceType::IntegratedGpu => 1,
                    wgpu::DeviceType::VirtualGpu => 2,
                    wgpu::DeviceType::Cpu => 3,
                    wgpu::DeviceType::Other => 4,
                };
                (priority, a)
            })
            .collect();

        candidates.sort_by_key(|(prio, _)| *prio);

        if let Some((_, best)) = candidates.first() {
            let info = best.get_info();
            tracing::info!(
                "Selected wgpu adapter: {} ({:?}, {:?})",
                info.name,
                info.device_type,
                info.backend
            );
            Ok((*best).clone())
        } else {
            let summary: Vec<String> = adapters
                .iter()
                .map(|a| {
                    let i = a.get_info();
                    format!("{} ({:?}/{:?})", i.name, i.device_type, i.backend)
                })
                .collect();
            Err(format!(
                "未找到兼容窗口表面的图形适配器 (共枚举到 {} 个: [{}])",
                adapters.len(),
                summary.join(", ")
            ))
        }
    }));

    setup.device_descriptor = Arc::new(|adapter| {
        let limits = wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits());
        wgpu::DeviceDescriptor {
            label: Some("rust-mssh wgpu device"),
            required_features: wgpu::Features::default(),
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
        }
    });

    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

fn build_native_options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    eframe::NativeOptions {
        renderer,
        wgpu_options: make_wgpu_config(),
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

    // Prefer Wgpu (supports DX12 + Windows WARP software adapter on Windows Server / RDP),
    // and automatically fall back to Glow (OpenGL) if Wgpu initialization fails.
    if let Err(wgpu_err) = run_with_renderer(eframe::Renderer::Wgpu, rt.handle().clone()) {
        tracing::warn!("Wgpu renderer failed ({wgpu_err}), falling back to Glow...");
        if let Err(glow_err) = run_with_renderer(eframe::Renderer::Glow, rt.handle().clone()) {
            report_fatal_error(
                "rust-mssh 图形界面初始化失败",
                &format!(
                    "Wgpu (DX12/WARP软件渲染) 启动失败:\n{wgpu_err}\n\nGlow (OpenGL) 兜底启动也失败:\n{glow_err}"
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
