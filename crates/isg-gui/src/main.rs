#[cfg(any(target_os = "linux", test))]
mod app;
#[cfg(any(test, all(target_os = "linux", feature = "desktop-notifications")))]
mod notify;
#[cfg(any(target_os = "linux", test))]
mod theme;

#[cfg(any(target_os = "linux", test))]
use clap::Parser;
use std::process::ExitCode;
#[cfg(any(target_os = "linux", test))]
use std::{num::NonZeroU32, path::PathBuf};

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Parser)]
#[command(
    name = "isg-gui",
    version,
    about = "Monitor and tune GPUs through the ISG daemon"
)]
struct Options {
    /// Connect to this isgd Unix socket.
    #[arg(long, value_name = "PATH", default_value = isg_protocol::DEFAULT_SOCKET)]
    socket: PathBuf,
    /// Disable writes in this desktop session.
    #[arg(long)]
    readonly: bool,
    /// Open a local JSONL recording offline, without connecting to isgd.
    #[arg(long, value_name = "FILE")]
    replay: Option<PathBuf>,
    /// Disable desktop notifications for this session.
    #[arg(long)]
    no_notifications: bool,
    /// Choose the appearance of the workspace.
    #[arg(long, value_enum, default_value = "system")]
    theme: theme::Appearance,
    /// Close after N rendered frames and print the renderer and connection as JSON.
    #[arg(long, value_name = "N")]
    smoke_frames: Option<NonZeroU32>,
}

#[cfg(any(target_os = "linux", test))]
fn ordinary_credentials(uid: u32, euid: u32, gid: u32, egid: u32) -> bool {
    uid != 0 && uid == euid && gid == egid
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use eframe::glow::{self, HasContext};
    use nix::unistd::{getegid, geteuid, getgid, getuid};
    use std::{cell::Cell, rc::Rc, sync::Arc};

    if !ordinary_credentials(
        getuid().as_raw(),
        geteuid().as_raw(),
        getgid().as_raw(),
        getegid().as_raw(),
    ) {
        eprintln!("isg-gui refuses root, setuid and setgid sessions. Start it as your ordinary desktop user.");
        return ExitCode::FAILURE;
    }

    let options = Options::parse();
    let requested = options.smoke_frames;
    let observed = Rc::new(Cell::new(0));
    let progress = Rc::clone(&observed);
    let icon = Arc::new(theme::window_icon());
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ISG GPU Control")
            .with_app_id("isg-gui")
            .with_icon(Arc::clone(&icon))
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([540.0, 400.0])
            .with_clamp_size_to_monitor_size(true),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let result = eframe::run_native(
        "ISG GPU Control",
        native,
        Box::new(move |cc| {
            let smoke = if let Some(frames) = requested {
                let gl = cc
                    .gl
                    .as_ref()
                    .ok_or("ISG smoke mode requires a current OpenGL context")?;
                // SAFETY: eframe made this context current on the window thread. GL_RENDERER is a string query.
                let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
                Some(app::Smoke::new(frames, renderer, progress))
            } else {
                None
            };
            let brand = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            Ok(Box::new(app::Desktop::new(
                &cc.egui_ctx,
                options,
                brand,
                smoke,
            )))
        }),
    );
    if let Err(error) = result {
        eprintln!("isg-gui could not run its Linux desktop window: {error}");
        return ExitCode::FAILURE;
    }
    if let Some(frames) = requested.filter(|n| observed.get() < n.get()) {
        eprintln!(
            "isg-gui smoke window closed after {} of {frames} frames",
            observed.get()
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("isg-gui requires a Linux desktop session.");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_root_and_mismatched_credentials() {
        assert!(ordinary_credentials(1000, 1000, 100, 100));
        for ids in [
            (0, 0, 0, 0),
            (0, 1000, 100, 100),
            (1000, 0, 100, 100),
            (1000, 1001, 100, 100),
            (1000, 1000, 100, 101),
        ] {
            assert!(!ordinary_credentials(ids.0, ids.1, ids.2, ids.3));
        }
    }

    #[test]
    fn accepts_only_a_positive_frame_count_and_known_themes() {
        let args = Options::try_parse_from([
            "isg-gui",
            "--theme",
            "light",
            "--smoke-frames",
            "3",
            "--readonly",
            "--socket",
            "/run/example.sock",
        ])
        .unwrap();
        assert_eq!(args.theme, theme::Appearance::Light);
        assert_eq!(args.socket, PathBuf::from("/run/example.sock"));
        assert_eq!(args.smoke_frames.unwrap().get(), 3);
        assert!(args.readonly);
        assert!(Options::try_parse_from(["isg-gui", "--smoke-frames", "0"]).is_err());
        assert!(Options::try_parse_from(["isg-gui", "--theme", "sepia"]).is_err());
    }

    #[test]
    fn accepts_offline_replay_and_optional_notifications() {
        let args = Options::try_parse_from([
            "isg-gui",
            "--replay",
            "my session.jsonl",
            "--no-notifications",
        ])
        .unwrap();
        assert_eq!(args.replay, Some(PathBuf::from("my session.jsonl")));
        assert!(args.no_notifications);
        assert!(Options::try_parse_from(["isg-gui", "--replay"]).is_err());
    }
}
