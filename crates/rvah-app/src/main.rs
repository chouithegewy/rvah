//! `rvah-app` — the RVAH desktop application (Phase 2 MVP UX).

mod bootstrap;
mod embedded_video;
#[cfg(target_os = "linux")]
mod xdisplay;

use bootstrap::{bootstrap_with_player, default_data_dir, player_launch, wants_mpv_window};
use embedded_video::EmbeddedVideo;
use rvah_ui::RvahApp;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data_dir = args
        .iter()
        .position(|a| a == "--data-dir")
        .and_then(|i| args.get(i + 1))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_data_dir);
    if args.iter().any(|a| a == "--debug") {
        rvah_core::debug::set_enabled(true);
    }
    let mpv_window = wants_mpv_window(&args);

    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_title("RVAH"),
        ..Default::default()
    };
    // A Wayland session whose launcher did not pass `DISPLAY` on usually
    // runs Xwayland all the same: name it, before anything else runs, for
    // the window and for the player that is started later.
    #[cfg(target_os = "linux")]
    if let Some(display) = xdisplay::choose(
        std::env::var_os("DISPLAY").as_deref(),
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
            || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind == "wayland"),
        &xdisplay::sockets(),
        xdisplay::opens,
    ) {
        std::env::set_var("DISPLAY", display);
    }
    // mpv's native `--wid` embedding works with an X11 child window. Force
    // eframe onto X11 when Xwayland/X11 is available, even inside a Wayland
    // desktop session.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some_and(|name| !name.is_empty()) {
        use winit::platform::x11::EventLoopBuilderExtX11;
        options.event_loop_builder = Some(Box::new(|builder| {
            builder.with_x11();
        }));
    }

    eframe::run_native(
        "rvah",
        options,
        Box::new(move |cc| {
            let video = EmbeddedVideo::create(cc);
            let embedded = video
                .as_ref()
                .map(EmbeddedVideo::window_id)
                .map_err(Clone::clone);
            let booted = bootstrap_with_player(&data_dir, player_launch(embedded, mpv_window))?;
            let mut app = RvahApp::new(booted.handle);
            app.backend_note = booted.backend_note;
            if let Ok(video) = video {
                app.set_video_surface(Box::new(video));
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}
