//! Binary entry point for TTL Smart Companion (`ttl-app`).
//!
//! Parses CLI flags (`--data-dir`), initializes `tracing`, boots an isolated
//! multi-threaded `tokio` runtime for `ttl-core`, and runs the native `eframe`
//! (`glow` OpenGL default, optional `wgpu`) UI loop on the main OS thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(any(feature = "glow", feature = "wgpu")))]
compile_error!("Enable either the `glow` (default) or `wgpu` Cargo feature on `ttl-app`.");

mod app;
mod bridge;
mod i18n;
mod layout;
mod panels_m4;
mod panels_m5;
mod theme;
mod ui;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::Parser;
use tracing_subscriber::EnvFilter;
use ttl_core::CoreKernel;
use ttl_storage::{DataPaths, StorageOpenOptions};

use crate::app::TtlApp;
use crate::bridge::{UiSharedState, spawn_ui_bridge};

/// TTL Smart Companion — Native zero-browser TikTok Live workstation.
#[derive(Debug, Parser)]
#[command(name = "ttl-app", version, about)]
struct CliArgs {
    /// Override the portable `./data/` directory path.
    #[arg(long, value_name = "PATH")]
    data_dir: Option<PathBuf>,

    /// Simulate a dirty/read-only filesystem mount at startup for testing
    /// `StorageMode::ReadOnlyDegraded`.
    #[arg(long, default_value_t = false)]
    simulate_dirty_mount: bool,
}

fn main() -> Result<()> {
    init_tracing();

    let args = CliArgs::parse();
    let paths = DataPaths::resolve(args.data_dir)
        .context("failed to resolve portable ./data/ directory")?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ttl-core-worker")
        .build()
        .context("failed to initialize Tokio runtime")?;

    let storage_options = StorageOpenOptions {
        simulate_dirty_mount: args.simulate_dirty_mount,
    };

    let kernel = rt
        .block_on(async { CoreKernel::start(paths, storage_options) })
        .context("failed to boot ttl-core microkernel")?;

    let core_handle = kernel.handle();
    let config = kernel.config().clone();
    let shared_state = Arc::new(Mutex::new(UiSharedState::default()));
    if let Ok(mut guard) = shared_state.lock() {
        guard.seed_startup_alerts(core_handle.startup_alerts());
    }

    let native_options = eframe::NativeOptions {
        renderer: selected_renderer(),
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        viewport: egui::ViewportBuilder::default()
            .with_title("TTL Smart Companion")
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([840.0, 520.0]),
        ..Default::default()
    };

    let rt_handle = rt.handle().clone();
    let app_core = core_handle;
    let app_shared = Arc::clone(&shared_state);

    let run_result = eframe::run_native(
        "TTL Smart Companion",
        native_options,
        Box::new(move |cc| {
            spawn_ui_bridge(&rt_handle, &app_core, Arc::clone(&app_shared), cc.egui_ctx.clone());
            Ok(Box::new(TtlApp::new(
                app_core,
                rt_handle,
                app_shared,
                config,
                cc,
            )))
        }),
    );

    // Cooperatively drain JoinSet tasks and close the SQLite writer actor on exit.
    rt.block_on(kernel.shutdown());

    if let Err(err) = run_result {
        return Err(anyhow::anyhow!("eframe UI error: {err}"));
    }

    Ok(())
}

fn selected_renderer() -> eframe::Renderer {
    #[cfg(feature = "glow")]
    {
        eframe::Renderer::Glow
    }
    #[cfg(all(not(feature = "glow"), feature = "wgpu"))]
    {
        eframe::Renderer::Wgpu
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,naga=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}
