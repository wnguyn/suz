// omg its suz
mod app;
mod library;
mod media;
mod ui;

use app::commands;
use library::{db, model, persistence, subsonic};
use media::{artwork, audio, decoder, metadata_art, moodbar};
use ui::{assets, library_scroll, motion, theme, track_rows, waveform};

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use gpui::{
    App, AppContext as _, Application, Bounds, SharedString, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};

use crate::app::SuzApp;
use crate::artwork::{ArtworkStore, SharedClient};
use crate::assets::Assets;
use crate::db::Db;
use crate::theme::Theme;

// Direct launches (including cargo run) lack the app bundle's Finder icon.
#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let mtm = MainThreadMarker::new().expect("GPUI runs on the main thread");
    let data = NSData::with_bytes(include_bytes!("../assets/azumanga_music_icon.png"));
    if let Some(icon) = NSImage::initWithData(NSImage::alloc(), &data) {
        // SAFETY: The application receives a non-null image on the main thread.
        unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&icon)) };
    }
}

fn ui_font_family(available: &[String]) -> SharedString {
    const PREFERRED: &[&str] = &[
        "Segoe UI",
        "Selawik Light",
        "Selawik",
        "Source Sans 3",
        "SF Pro Display",
        "Inter",
        "Noto Sans",
        "Cantarell",
        "DejaVu Sans",
    ];
    PREFERRED
        .iter()
        .find(|name| available.iter().any(|candidate| candidate == *name))
        .map(|name| SharedString::from(*name))
        .unwrap_or_else(|| SharedString::from(".SystemUIFont"))
}

fn ui_mono_font(available: &[String]) -> SharedString {
    const PREFERRED: &[&str] = &[
        "Menlo",
        "JetBrains Mono",
        "Fira Code",
        "DejaVu Sans Mono",
        "Noto Sans Mono",
        "Liberation Mono",
        "monospace",
    ];
    PREFERRED
        .iter()
        .find(|name| available.iter().any(|candidate| candidate == *name))
        .map(|name| SharedString::from(*name))
        .unwrap_or_else(|| SharedString::from("monospace"))
}

fn main() -> anyhow::Result<()> {
    // arena allocator 4 crazy optimizations
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 3);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 256 * 1024);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,suz=info"))
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_name("suz-net")
        .enable_all()
        .build()
        .context("starting the network runtime")?;
    // free pages trapped between long-lived allocations after a burst of
    // downloads or decodes. 
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    runtime.spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let _ = tokio::task::spawn_blocking(|| {
                unsafe {
                    if libc::mallinfo2().fordblks >= 24 * 1024 * 1024 {
                        libc::malloc_trim(128 * 1024);
                    }
                }
            })
            .await;
        }
    });
    let tokio = runtime.handle().clone();
    let db = Db::open_default().context("opening the SQLite library")?;
    log::info!("library: {}", db.path().display());
    #[cfg(target_os = "linux")]
    if option_env!("SUZ_PACKAGED").is_none() {
        ui::desktop_icon::install();
    }
    let client: SharedClient = Arc::new(Mutex::new(None));

    Application::new()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            #[cfg(target_os = "macos")]
            if option_env!("SUZ_PACKAGED").is_none() {
                set_dock_icon();
            }
            let bundled_fonts: Vec<Cow<'static, [u8]>> = vec![
                Cow::Borrowed(include_bytes!("../assets/fonts/Selawik-Light.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/Selawik-Regular.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/Selawik-Semibold.ttf").as_slice()),
                Cow::Borrowed(include_bytes!("../assets/fonts/Selawik-Bold.ttf").as_slice()),
            ];
            if let Err(error) = cx.text_system().add_fonts(bundled_fonts) {
                log::warn!("could not load bundled Segoe UI-compatible fonts: {error}");
            }
            let available = cx.text_system().all_font_names();
            let font_family = ui_font_family(&available);
            let font_mono = ui_mono_font(&available);
            let japanese_font = [
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "Source Han Sans JP",
                "Hiragino Sans",
                "Yu Gothic",
                "Meiryo",
            ]
            .into_iter()
            .find(|name| available.iter().any(|family| family == name))
            .map(SharedString::from);
            if let Some(name) = &japanese_font {
                let mut face = gpui::font(name.clone());
                face.weight = gpui::FontWeight::LIGHT;
                cx.text_system().resolve_font(&face);
            }
            cx.set_global(Theme::dark(font_family, font_mono, japanese_font));
            let artwork =
                cx.new(|cx| ArtworkStore::new(db.clone(), tokio.clone(), client.clone(), cx));

            let bounds = Bounds::centered(None, size(px(1680.), px(1000.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("suz".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                window_min_size: Some(size(px(1080.), px(680.))),
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("dev.suz.player".into()),
                ..Default::default()
            };

            let opened = cx.open_window(options, |window, cx| {
                cx.new(|cx| {
                    SuzApp::new(
                        db.clone(),
                        tokio.clone(),
                        client.clone(),
                        artwork,
                        window,
                        cx,
                    )
                })
            });
            #[cfg(target_os = "linux")]
            if opened.is_ok() {
                ui::desktop_icon::set_x11_icon_if_needed();
            }
            if let Err(error) = opened {
                log::error!("could not open the main window: {error:#}");
                cx.quit();
                return;
            }
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });

    drop(runtime);
    Ok(())
}
