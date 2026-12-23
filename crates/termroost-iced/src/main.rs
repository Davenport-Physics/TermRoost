// Release builds on Windows should not open a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod agent_icon;
mod all_tasks;
mod app;
mod archive;
mod askpass;
mod badge;
mod bell;
mod branches;
mod busy;
mod close_sessions;
mod code_map;
mod color_picker;
mod connections;
mod context_menu;
#[cfg(target_os = "linux")]
mod desktop_entry;
mod dialogs;
mod dictation;
mod diff_lines;
mod dock_icon;
mod drag_pointer;
mod editor;
mod file_delete;
mod file_drag;
mod file_icons;
mod file_moves;
mod files;
mod folder_watch;
mod git_panel;
mod git_view;
mod gone_folders;
mod groups;
mod host_exe;
mod icons;
mod keymap;
mod languages;
mod layout_conv;
mod leave_room;
mod log_menus;
mod logging;
mod mcp;
mod meter;
mod mythos;
mod notes;
mod notify;
mod on_escape;
mod panes;
mod picture_view;
mod project_form;
mod recent;
#[cfg(windows)]
mod recycle_bin;
mod remote_helpers;
mod remotes;
mod reorder;
mod resizable;
mod reveal;
mod runs;
mod search;
mod settings;
mod side_panel;
mod sidebar;
mod standing;
mod tasks;
mod terminal_view;
mod theme;
mod themes;
mod toasts;
mod ui;
mod usages;
mod worktree;
mod worktree_remove;

use std::sync::Mutex;

use iced::{Point, Size, window};
use termroost_core::{Config, Core};

use crate::app::{App, Prefs};

/// Desktop application id (also the .desktop and AppStream file names).
pub const APP_ID: &str = "io.github.Davenport_Physics.TerminalRooster";
/// The app's name as people read it: window title, dialogs, notifications.
/// Folders, ids and environment variables keep `TerminalRooster`.
pub const DISPLAY_NAME: &str = "Terminal Rooster";
/// Run as an agent's MCP server: `terminalrooster mcp`.
pub const MCP_ARG: &str = "mcp";

/// The desktop id this build runs under. On Linux a build that wasn't
/// installed from a package uses a separate id (see `desktop_entry`).
#[cfg(target_os = "linux")]
pub use desktop_entry::app_id;
#[cfg(not(target_os = "linux"))]
pub fn app_id() -> &'static str {
    APP_ID
}

fn main() -> iced::Result {
    // Started by git or ssh to ask for a password: ask the running app, which
    // shows the question (see `askpass`), and say its answer.
    if let Some(code) = termroost_core::askpass::run_helper() {
        std::process::exit(code);
    }
    let data_dir = termroost_core::paths::default_data_dir().ok();
    // A terminal's helper process, or a window of its own (see `host_exe`),
    // not the app.
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Terminal Rooster's helper on a remote host, started over SSH (this
    // program copied there when no terminalrooster-remote was at hand).
    if args.first().is_some_and(|a| a == termroost_core::remote::REMOTE_ARG) {
        logging::init_stderr();
        let exe = termroost_core::remote::this_program().expect("this program");
        let helper =
            termroost_core::HostCommand { program: exe, args: vec![host_exe::HOST_ARG.to_owned()], env: Vec::new() };
        std::process::exit(termroost_core::remote::serve(helper));
    }
    if args.first().is_some_and(|a| a == host_exe::HOST_ARG) {
        let log_guard = logging::init_as(data_dir.as_deref(), "terminalrooster-host");
        let code = termroost_core::host::serve();
        drop(log_guard);
        std::process::exit(code);
    }
    if args.first().is_some_and(|a| a == host_exe::ATTACH_ARG) {
        let log_guard = logging::init_as(data_dir.as_deref(), "terminalrooster-window");
        let code = match (data_dir.as_deref(), args.get(1).and_then(|p| p.parse().ok())) {
            (Some(dir), Some(pane)) => {
                termroost_core::host::attach_console(dir, termroost_core::PaneId(pane), args.get(2).map(String::as_str))
            }
            _ => {
                eprintln!("usage: terminalrooster {} <terminal id> [window title]", host_exe::ATTACH_ARG);
                2
            }
        };
        drop(log_guard);
        std::process::exit(code);
    }
    // Started by a coding agent as its MCP server: talks with the agent on
    // standard input and output, and passes its tool calls to the app (see
    // `termroost_core::mcp`).
    if args.first().is_some_and(|a| a == MCP_ARG) {
        let log_guard = logging::init_as(data_dir.as_deref(), "terminalrooster-mcp");
        let code = termroost_core::mcp::serve_stdio(data_dir);
        drop(log_guard);
        std::process::exit(code);
    }
    // Flushes the logs when main returns.
    let log_guards = logging::init(data_dir.as_deref());
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "TerminalRooster starting");
    // Lets desktops show the icon for a build run without installing a package.
    #[cfg(target_os = "linux")]
    desktop_entry::ensure();
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        tracing::error!("no display: neither WAYLAND_DISPLAY nor DISPLAY is set");
        eprintln!("terminalrooster: no graphical session found (neither WAYLAND_DISPLAY nor DISPLAY is set)");
        drop(log_guards);
        std::process::exit(1);
    }

    // SAFETY: no other threads exist yet.
    unsafe { termroost_core::agent::clear_agent_env() };

    // git and ssh ask for passwords and passphrases in the app, by starting
    // this executable (see `askpass`). Before the core opens: it connects
    // to the hosts of remote projects right away, and ssh may have to ask.
    let prompts = match std::env::current_exe().and_then(termroost_core::askpass::enable) {
        Ok(prompts) => Some(prompts),
        Err(e) => {
            tracing::warn!(error = %e, "git can't ask for passwords in the app");
            None
        }
    };

    let config = Config { host: host_exe::command(data_dir.as_deref()), ..Config::default() };
    let core = match Core::open(config) {
        Ok(core) => core,
        Err(e) => {
            tracing::error!(error = %e, "could not open the core");
            let _ = rfd::MessageDialog::new()
                .set_title(DISPLAY_NAME)
                .set_description(e.to_string())
                .set_level(rfd::MessageLevel::Error)
                .show();
            drop(log_guards);
            std::process::exit(1);
        }
    };

    let prefs = Prefs::load(&core);
    let geom = prefs.window.unwrap_or_default();
    let size = if geom.width >= 640.0 && geom.height >= 400.0 {
        Size::new(geom.width, geom.height)
    } else {
        Size::new(1400.0, 860.0)
    };
    let position = match (geom.x, geom.y) {
        (Some(x), Some(y)) if x > -10_000.0 && y > -10_000.0 => window::Position::Specific(Point::new(x, y)),
        _ => window::Position::Default,
    };
    let window = window::Settings {
        size,
        position,
        min_size: Some(Size::new(640.0, 400.0)),
        exit_on_close_request: false,
        icon: window::icon::from_rgba(include_bytes!(concat!(env!("OUT_DIR"), "/icon-64.rgba")).to_vec(), 64, 64).ok(),
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific {
            // Matches the .desktop file name, so desktops show the right icon.
            application_id: app_id().to_owned(),
            ..Default::default()
        },
        ..window::Settings::default()
    };

    // `boot` is a `Fn`; hand the already-open core over exactly once.
    let core = Mutex::new(Some((core, prompts)));
    let mut application = iced::application(
        move || {
            let (core, prompts) = core.lock().unwrap().take().expect("boot runs once");
            App::new(core, prompts)
        },
        App::update,
        App::view,
    )
    .title(App::title)
    .subscription(App::subscription)
    .theme(App::theme)
    .window(window)
    .settings(iced::Settings { default_text_size: theme::TEXT.into(), ..iced::Settings::default() })
    .default_font(theme::UI)
    .antialiasing(true);
    for font in theme::FONTS {
        application = application.font(font);
    }
    let result = application.run();
    tracing::info!("TerminalRooster exited");
    result
}

/// Has a test's app handle `message`, and all that comes of it: what threads
/// read is waited for.
#[cfg(test)]
pub(crate) fn run_through(app: &mut App, message: app::Message) {
    let task = app.update(message);
    run_task(app, task);
}

/// Has a test's app handle all that comes of `task`.
#[cfg(test)]
pub(crate) fn run_task(app: &mut App, task: iced::Task<app::Message>) {
    use iced_test::futures::futures::{StreamExt, executor::block_on};
    use iced_test::runtime;

    let Some(mut actions) = runtime::task::into_stream(task) else { return };
    while let Some(action) = block_on(actions.next()) {
        if let runtime::Action::Output(message) = action {
            run_through(app, message);
        }
    }
}
