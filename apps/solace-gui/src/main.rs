//! `solace-client`: desktop GUI (Windows / macOS / Linux).
//!
//! No console window on Windows release builds; use `solace-cli` for
//! command-line work.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod capture;
mod dialogs;
mod font_catalog;
mod fonts;
mod message_log;
mod tab;
mod theme;
mod widgets;

use std::path::PathBuf;

use clap::Parser;

/// 256 px entry of `assets/icon.ico` (see `assets/README.md`).
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon-256.png");

#[derive(Debug, Clone, Parser)]
#[command(name = "solace-client", version, about = "Solace PubSub+ desktop client")]
pub struct Options {
    /// Path of connectioninfo.json.
    #[arg(long, short = 'c', env = "SOLACE_CONFIG")]
    pub config: Option<PathBuf>,
    /// Path of aliases.yaml.
    #[arg(long)]
    pub aliases: Option<PathBuf>,
    /// libsolclient file (.dll/.so/.dylib) or the folder that contains it.
    #[arg(long, env = "SOLCLIENT_LIB")]
    pub lib: Option<PathBuf>,
    /// Use the in-process mock broker.
    #[arg(long)]
    pub mock: bool,
    /// Open a tab for this profile alias at startup (repeatable).
    #[arg(long, value_name = "ALIAS")]
    pub open: Vec<String>,
    /// Start mode of tabs opened with --open.
    #[arg(long, value_enum, default_value_t = StartMode::Exchange)]
    pub mode: StartMode,
    /// With --open: Browse these topics (comma separated, wildcards * >)
    /// instead of the profile queue; implies --mode browse.
    #[arg(long, value_name = "TOPICS")]
    pub topics: Option<String>,
    /// With --open: start these collector presets from connectioninfo.json (repeatable).
    #[arg(long, value_name = "NAME")]
    pub collect: Vec<String>,
    /// UI language code (en, ko); overrides View > Language. Default: the
    /// saved choice, else the system language (SOLACE_LANG overrides it).
    #[arg(long, value_name = "CODE")]
    pub lang: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum StartMode {
    Exchange,
    Browse,
}

fn main() -> eframe::Result {
    let options = Options::parse();
    let _log_guard = init_logging();

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Solace Client")
        .with_app_id("solace-client")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([760.0, 480.0]);
    // Window / taskbar / dock icon on every OS (the Windows .exe icon is
    // embedded by build.rs). Same icon as the .NET SolaceClient.
    match eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(std::sync::Arc::new(icon)),
        Err(e) => tracing::warn!(error = %e, "cannot decode the application icon"),
    }
    let mut native = eframe::NativeOptions { viewport, ..Default::default() };
    // Screenshot runs (SOLACE_GUI_SCREENSHOT) must not touch the user's saved
    // app state (theme, language, fonts, view choices).
    if std::env::var_os("SOLACE_GUI_SCREENSHOT").is_some() {
        native.persistence_path = Some(std::env::temp_dir().join(format!("solace-client-capture-{}", std::process::id())));
    }
    let renderer = choose_renderer();
    native.renderer = renderer;
    tracing::info!(?renderer, "renderer");
    let result = run(native.clone(), options.clone());
    // wgpu could not start (no usable GPU adapter): retry with OpenGL.
    #[cfg(target_os = "macos")]
    if let (Err(e), eframe::Renderer::Wgpu) = (&result, renderer) {
        tracing::warn!(error = %e, "wgpu renderer failed, retrying with OpenGL");
        native.renderer = eframe::Renderer::Glow;
        return run(native, options);
    }
    result
}

fn run(native: eframe::NativeOptions, options: Options) -> eframe::Result {
    eframe::run_native(
        "Solace Client",
        native,
        Box::new(move |cc| Ok(Box::new(app::SolaceApp::new(cc, options)))),
    )
}

/// Renderer: `SOLACE_GUI_RENDERER=glow|wgpu` when set (and built in), else
/// wgpu (Metal) on macOS and OpenGL elsewhere.
fn choose_renderer() -> eframe::Renderer {
    let wanted = std::env::var("SOLACE_GUI_RENDERER").unwrap_or_default().to_ascii_lowercase();
    #[cfg(target_os = "macos")]
    {
        if wanted != "glow" {
            return eframe::Renderer::Wgpu;
        }
    }
    #[cfg(not(target_os = "macos"))]
    if wanted == "wgpu" {
        tracing::warn!("this build has no wgpu renderer; using OpenGL");
    }
    eframe::Renderer::Glow
}

/// Daily rolling log file in the per-user data directory (non-blocking writer).
fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let dir = solace_core::paths::log_dir();
    std::fs::create_dir_all(&dir).ok()?;
    solace_core::paths::restrict_dir(&dir);
    let appender = tracing_appender::rolling::daily(&dir, "solace-client.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = tracing_subscriber::EnvFilter::try_from_env("SOLACE_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // Log lines end with the OS line ending.
    let make_writer = move || solace_core::content::OsNewlineWriter(writer.clone());
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(make_writer).with_ansi(false).init();
    tracing::info!(dir = %dir.display(), "logging started");
    Some(guard)
}

#[cfg(test)]
mod tests {
    #[test]
    fn app_icon_decodes() {
        let icon = eframe::icon_data::from_png_bytes(super::APP_ICON_PNG).unwrap();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}
