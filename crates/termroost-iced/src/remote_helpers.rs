//! The helpers Terminal Rooster copies to SSH hosts. One built from its
//! sources may have only its own system's, and none of its version once it is
//! updated: the others are built from here as soon as a host turns out to need
//! one. Where something has to be installed for that, the user is asked first,
//! there or in Settings. The build runs in a terminal shown there.

use std::path::{Path, PathBuf};

use iced::widget::{column, container, operation, row, space, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::remote::RemoteStatus;
use termroost_core::remote::helpers::{self, Helper};
use termroost_core::session::shell::ShellCommand;
use termroost_core::{GridSize, PaneId, TerminalHandle};

use crate::app::{App, Message};
use crate::terminal_view::{self, TerminalView};
use crate::theme::{self, SEMIBOLD, TEXT, TEXT_SM, Tone};
use crate::ui;

/// How tall the build's terminal is.
const TERMINAL_HEIGHT: f32 = 260.0;
/// How wide a dialog is that has it: enough for cargo's lines.
pub(crate) const TERMINAL_DIALOG_WIDTH: f32 = 820.0;

/// What building them does on this computer.
const TAKES: &str = if cfg!(target_os = "linux") {
    "It is built from Terminal Rooster's sources, which takes a few minutes. Rust's targets for it are installed \
     first if they're missing."
} else {
    "It is built from Terminal Rooster's sources, which takes a few minutes. zig, cargo-zigbuild and Rust's targets \
     for other systems are installed first if they're missing."
};

/// What Settings says they are.
pub(crate) const HELPERS: &str = "Copied to another computer when you connect to it.";

#[derive(Debug)]
pub struct Helpers {
    /// Which there are; `None` until looked at.
    known: Option<Vec<Helper>>,
    build: Build,
    /// Building was tried since this program started: from then on, it is
    /// for the user to say when.
    tried: bool,
    /// What builds them ([`helpers::build_command`]; tests have another).
    command: fn(bool) -> Result<(ShellCommand, PathBuf), String>,
}

impl Default for Helpers {
    fn default() -> Helpers {
        Helpers { known: None, build: Build::Idle, tried: false, command: helpers::build_command }
    }
}

#[derive(Debug, Default)]
enum Build {
    #[default]
    Idle,
    /// Under way in this terminal, or what it made is being looked at.
    Running(TerminalHandle),
    /// Why, and the terminal, if it got as far as that.
    Failed(String, Option<TerminalHandle>),
}

#[derive(Clone, Debug)]
pub enum HelpersMsg {
    Look,
    Looked(Vec<Helper>),
    /// Builds them, again if that failed.
    Build,
    Built(Result<(), String>),
}

impl Helpers {
    /// Whether there is a build to show: one under way, or one that failed.
    pub fn has_build(&self) -> bool {
        !matches!(self.build, Build::Idle)
    }

    pub fn is_building(&self) -> bool {
        matches!(self.build, Build::Running(_))
    }

    /// Whether that build has a terminal, which needs room.
    pub fn has_terminal(&self) -> bool {
        matches!(self.build, Build::Running(_) | Build::Failed(_, Some(_)))
    }
}

fn msg(m: HelpersMsg) -> Message {
    Message::Helpers(m)
}

impl App {
    pub(crate) fn update_helpers(&mut self, m: HelpersMsg) -> Task<Message> {
        match m {
            HelpersMsg::Look => {
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let _ = tx.send_blocking(helpers::for_hosts());
                });
                return Task::perform(async move { rx.recv().await.unwrap_or_default() }, |found| {
                    msg(HelpersMsg::Looked(found))
                });
            }
            HelpersMsg::Looked(found) => self.helpers.known = Some(found),
            HelpersMsg::Build => {
                if self.helpers.is_building() {
                    return Task::none();
                }
                self.close_build();
                match (self.helpers.command)(true) {
                    Ok((command, dir)) => {
                        // It gets the keyboard: it may ask something as it installs.
                        return operation::focus(terminal_view::widget_id(self.run_build(command, &dir)));
                    }
                    Err(e) => self.helpers.build = Build::Failed(e, None),
                }
            }
            HelpersMsg::Built(Ok(())) => {
                self.close_build();
                return Task::batch([self.update_helpers(HelpersMsg::Look), self.connect_with_helper()]);
            }
            HelpersMsg::Built(Err(e)) => {
                tracing::warn!(error = %e, "building the helpers failed");
                let terminal = match std::mem::take(&mut self.helpers.build) {
                    Build::Running(terminal) => Some(terminal),
                    _ => None,
                };
                self.helpers.build = Build::Failed(e, terminal);
            }
        }
        Task::none()
    }

    /// A host that is `system` needs a helper this computer lacks: builds it,
    /// if it can be and that wasn't tried yet. Nothing is installed for it.
    pub(crate) fn build_missing(&mut self, system: &str) {
        if self.helpers.tried || !helpers::can_build(system) {
            return;
        }
        if let Ok((command, dir)) = (self.helpers.command)(false) {
            tracing::info!(system, "building the helpers for remote hosts");
            self.run_build(command, &dir);
        }
    }

    /// Runs `command` in `dir`, in a terminal.
    fn run_build(&mut self, command: ShellCommand, dir: &Path) -> PaneId {
        // One that can't start says why in its terminal, and ends (see `build_exited`).
        let terminal = self.core.open_program_terminal(dir, command, Vec::new(), GridSize::default());
        let pane = terminal.pane();
        self.helpers.build = Build::Running(terminal);
        self.helpers.tried = true;
        pane
    }

    /// Lets go of the last build, and its terminal.
    fn close_build(&mut self) {
        if let Build::Running(terminal) | Build::Failed(_, Some(terminal)) = std::mem::take(&mut self.helpers.build) {
            self.core.close_scratch_terminal(terminal.pane());
        }
    }

    /// `pane`'s program ended: if that was the build, sees what came of it.
    pub(crate) fn build_exited(&mut self, pane: PaneId, code: Option<i32>) -> Option<Task<Message>> {
        if !matches!(&self.helpers.build, Build::Running(terminal) if terminal.pane() == pane) {
            return None;
        }
        if code == Some(helpers::NOT_READY) {
            // Something has to be installed: that is offered.
            self.close_build();
            return Some(Task::none());
        }
        if code != Some(0) {
            // Its terminal says why.
            return Some(self.update_helpers(HelpersMsg::Built(Err("The build failed.".into()))));
        }
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(helpers::built());
        });
        Some(Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, |built| {
            msg(HelpersMsg::Built(built))
        }))
    }

    /// Connects to the hosts that lacked a helper.
    fn connect_with_helper(&mut self) -> Task<Message> {
        let waiting = |app: &App, host: &str| matches!(app.core.remote_status(host), RemoteStatus::NoHelper { .. });
        let hosts: Vec<String> = self.core.state().connections.iter().map(|c| c.host.clone()).collect();
        let hosts: Vec<String> = hosts.into_iter().filter(|h| waiting(self, h)).collect();
        // Picking a folder there connects by itself.
        let (asked, task) = self.resume_project_form();
        for host in hosts.iter().filter(|h| Some(*h) != asked.as_ref()) {
            self.core.connect(host);
        }
        task
    }

    /// For a host there is no helper for: says so, with a button to build
    /// one where that can be done, or the build.
    pub(crate) fn missing_helper<'a>(&'a self, host: &str) -> Option<Element<'a, Message>> {
        match self.core.remote_status(host) {
            RemoteStatus::NoHelper { system, .. } if helpers::can_build(&system) => {
                Some(self.helper_build().unwrap_or_else(|| self.helper_offer(self.host_label(host), &system)))
            }
            RemoteStatus::NoHelper { why, .. } => Some(ui::note_text(Tone::Danger, why)),
            // Hosts with projects are tried every so often, also meanwhile.
            RemoteStatus::Connecting => self.helper_build(),
            _ => None,
        }
    }

    /// The offer to build the helper `label` needs.
    fn helper_offer(&self, label: &str, system: &str) -> Element<'_, Message> {
        let offer = column![
            text(format!("{label} runs {system}. Terminal Rooster needs a helper there, and has none for it yet."))
                .size(TEXT),
            text(TAKES).size(TEXT_SM).style(ui::muted),
            build_button("Build the helper"),
        ]
        .spacing(8);
        ui::note(Tone::Warning, offer)
    }

    /// The build, if there is one to show: its terminal, and why it failed.
    /// It goes in one place at a time, as a terminal has one size.
    pub(crate) fn helper_build(&self) -> Option<Element<'_, Message>> {
        let (head, terminal): (Element<'_, Message>, _) = match &self.helpers.build {
            Build::Idle => return None,
            Build::Running(terminal) => {
                (text("Building the helpers").size(TEXT_SM).font(SEMIBOLD).style(ui::muted).into(), Some(terminal))
            }
            Build::Failed(why, terminal) => {
                let note = container(ui::note_text(Tone::Danger, why)).width(Length::Fill);
                (row![note, build_button("Try again")].spacing(8).align_y(Alignment::Center).into(), terminal.as_ref())
            }
        };
        let terminal = terminal.map(|terminal| {
            let view = TerminalView::new(
                terminal.clone(),
                self.keymap.clone(),
                self.keyboard_focus.clone(),
                !self.asks.open(),
                self.prefs.font_size,
                Message::Noop,
                msg(HelpersMsg::Build),
            );
            container(view.runs_command(true)).padding(1).height(TERMINAL_HEIGHT).style(theme::terminal_frame)
        });
        Some(column![head].push(terminal).spacing(8).into())
    }

    /// What Settings says about the helpers, and its button to build them.
    pub(crate) fn helpers_setting(&self) -> (String, Element<'_, Message>) {
        let about = HELPERS.to_owned();
        let nothing = || space::horizontal().width(0).into();
        if self.helpers.is_building() {
            return (about, ui::badge("Building", Tone::Neutral));
        }
        let Some(known) = &self.helpers.known else { return (about, nothing()) };
        let missing = missing(known);
        if missing.is_empty() {
            return (about, ui::badge("Ready", Tone::Success));
        }
        let about = format!("{about} There is none for {missing} yet.");
        if !known.iter().any(|h| !h.here && h.can_build) {
            return (about, nothing());
        }
        (format!("{about} {TAKES}"), build_button("Build"))
    }
}

/// The hosts there is no helper for, such as `macOS and Linux on aarch64`.
fn missing(known: &[Helper]) -> String {
    let mut names = Vec::new();
    for (os, name) in [("linux", "Linux"), ("macos", "macOS"), ("windows", "Windows")] {
        let (here, lacking): (Vec<&Helper>, Vec<&Helper>) = known.iter().filter(|h| h.os == os).partition(|h| h.here);
        match here.is_empty() {
            true if !lacking.is_empty() => names.push(name.to_owned()),
            _ => names.extend(lacking.iter().map(|h| format!("{name} on {}", h.processor))),
        }
    }
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, others)) => format!("{} and {last}", others.join(", ")),
        None => String::new(),
    }
}

fn build_button<'a>(label: &'a str) -> Element<'a, Message> {
    ui::small(label, theme::button_primary).on_press(msg(HelpersMsg::Build)).into()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use termroost_core::Event;

    use super::*;
    use crate::connections::tests::{app_in, shot, shot_of, shows, simulator_of};

    fn helper(os: &'static str, processor: &'static str, here: bool) -> Helper {
        Helper { os, processor, here, can_build: true }
    }

    /// Starts a build that does what `script` says, in place of the real one.
    fn build(app: &mut App, dir: &Path, script: &str) {
        let (program, flag) = if cfg!(windows) { ("cmd", "/c") } else { ("sh", "-c") };
        let command = ShellCommand { program: program.into(), args: vec![flag.into(), script.into()] };
        let _ = app.run_build(command, dir);
    }

    /// Hands the app what its terminals say, until `done`.
    fn wait_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let events = app.core.events();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(app) {
            assert!(Instant::now() < deadline, "{:?}", app.helpers.build);
            while let Ok(event) = events.try_recv() {
                let _ = app.update(Message::Core(event));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn says(app: &App, text: &str) -> bool {
        match &app.helpers.build {
            Build::Running(terminal) | Build::Failed(_, Some(terminal)) => {
                terminal.with_content(|c| c.text().contains(text))
            }
            _ => false,
        }
    }

    #[test]
    fn a_missing_helper_is_offered() {
        let dir = tempfile::tempdir().unwrap();
        let app = app_in(dir.path());
        let view = || container(app.helper_offer("Work box", "Linux x86_64")).width(520).padding(20).into();
        shot_of(&app, view(), "offer");
        assert!(simulator_of(view()).find("Build the helper").is_ok());
        assert!(app.helper_build().is_none());
    }

    #[test]
    fn a_helper_is_built_in_a_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let _ = app.open_connections(Vec::new(), None);
        // One that goes on until it is told something.
        let reads = if cfg!(windows) { "set /p told=" } else { "read told" };
        build(&mut app, dir.path(), &format!("echo Compiling something&& {reads}&& exit 3"));
        wait_until(&mut app, |app| says(app, "Compiling something"));
        assert!(shows(&app, "Building the helpers"));
        shot(&app, "building");
        // Asking again meanwhile starts no second one.
        let pane = |app: &App| match &app.helpers.build {
            Build::Running(terminal) | Build::Failed(_, Some(terminal)) => terminal.pane(),
            other => panic!("{other:?}"),
        };
        let first = pane(&app);
        let _ = app.update(msg(HelpersMsg::Build));
        assert_eq!(pane(&app), first);

        // It failed: what it said stays, and it can be tried again.
        if let Build::Running(terminal) = &app.helpers.build {
            terminal.write("\r");
        }
        wait_until(&mut app, |app| !app.helpers.is_building());
        assert!(says(&app, "Compiling something"));
        // (The host in question is still to be connected to.)
        let shown = |app: &App, text: &str| simulator_of(app.helper_build().unwrap()).find(text).is_ok();
        assert!(shown(&app, "The build failed.") && shown(&app, "Try again"));

        // Made, but by newer sources; then as it should be.
        build(&mut app, dir.path(), "echo Finished");
        assert_ne!(pane(&app), first);
        wait_until(&mut app, |app| says(app, "Finished"));
        let _ = app.update(msg(HelpersMsg::Built(Err("Build and start it again too.".into()))));
        assert!(shown(&app, "Build and start it again too.") && says(&app, "Finished"));
        let _ = app.update(msg(HelpersMsg::Built(Ok(()))));
        assert!(app.helper_build().is_none());

        let missing = ShellCommand { program: "no-such-program-here".into(), args: Vec::new() };
        let _ = app.run_build(missing, dir.path());
        // It starts in the background: its terminal says why it couldn't.
        wait_until(&mut app, |app| !app.helpers.is_building());
        assert!(matches!(&app.helpers.build, Build::Failed(why, Some(_)) if why == "The build failed."));
        assert!(says(&app, "failed to start no-such-program-here"));
    }

    /// What a host that needs a helper for `system` has the app do.
    fn needs_helper(app: &mut App, system: &str) {
        let status = RemoteStatus::NoHelper { system: system.into(), why: "none here".into() };
        let _ = app.update(Message::Core(Event::Remote { host: "box".into(), status }));
    }

    /// A build that goes on until it is told something, which it ends with.
    /// Asked for by the user, it says so.
    fn told(setup: bool) -> Result<(ShellCommand, PathBuf), String> {
        let line = match (cfg!(windows), setup) {
            (true, false) => "echo By itself&& set /p told=&& call exit %^told%",
            (true, true) => "echo Asked for&& set /p told=&& call exit %^told%",
            (false, false) => "echo By itself; read told; exit $told",
            (false, true) => "echo Asked for; read told; exit $told",
        };
        let (program, flag) = if cfg!(windows) { ("cmd", "/c") } else { ("sh", "-c") };
        Ok((ShellCommand { program: program.into(), args: vec![flag.into(), line.into()] }, std::env::temp_dir()))
    }

    fn tell(app: &App, code: i32) {
        let Build::Running(terminal) = &app.helpers.build else { panic!("{:?}", app.helpers.build) };
        terminal.write(format!("{code}\r"));
    }

    #[test]
    fn a_missing_helper_is_built_by_itself_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        app.helpers.command = told;
        needs_helper(&mut app, "Linux riscv64");
        assert!(!app.helpers.has_build(), "there is none for that");
        needs_helper(&mut app, "Linux x86_64");
        wait_until(&mut app, |app| says(app, "By itself"));
        // The host is tried again meanwhile, and lacks it still.
        needs_helper(&mut app, "Linux x86_64");
        assert!(says(&app, "By itself"));
        // What failed isn't built over and over: the user says when.
        tell(&app, 1);
        wait_until(&mut app, |app| !app.helpers.is_building());
        needs_helper(&mut app, "Linux x86_64");
        assert!(matches!(&app.helpers.build, Build::Failed(why, Some(_)) if why == "The build failed."));
        let _ = app.update(msg(HelpersMsg::Build));
        wait_until(&mut app, |app| says(app, "Asked for"));
    }

    #[test]
    fn nothing_is_installed_unasked() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        app.helpers.command = told;
        needs_helper(&mut app, "Linux x86_64");
        wait_until(&mut app, |app| says(app, "By itself"));
        tell(&app, helpers::NOT_READY);
        wait_until(&mut app, |app| !app.helpers.is_building());
        // Back to the offer, which says what is installed.
        assert!(app.helper_build().is_none());
        needs_helper(&mut app, "Linux x86_64");
        assert!(!app.helpers.has_build());
        let _ = app.update(msg(HelpersMsg::Build));
        wait_until(&mut app, |app| says(app, "Asked for"));
    }

    #[test]
    fn settings_say_which_helpers_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::SettingsSectionQuery("ssh".into()));
        let known = |mac: bool, arm: bool| {
            let linux = [helper("linux", "x86_64", true), helper("linux", "aarch64", arm)];
            linux
                .into_iter()
                .chain([helper("macos", "x86_64", mac), helper("macos", "aarch64", mac)])
                .collect::<Vec<_>>()
        };
        let _ = app.update(msg(HelpersMsg::Looked(known(true, true))));
        assert!(shows(&app, "Ready") && !shows(&app, "Build"));
        shot_of(&app, container(app.remote_section()).width(860).padding(20).into(), "settings-ready");
        let _ = app.update(msg(HelpersMsg::Looked(known(false, false))));
        assert!(shows(&app, "Build"));
        assert!(
            app.helpers_setting().0.contains("none for Linux on aarch64 and macOS yet"),
            "{}",
            app.helpers_setting().0
        );
        shot_of(&app, container(app.remote_section()).width(860).padding(20).into(), "settings-missing");
        build(&mut app, dir.path(), "echo Compiling something");
        wait_until(&mut app, |app| says(app, "Compiling something"));
        shot_of(&app, container(app.remote_section()).width(860).padding(20).into(), "settings-building");
        // A dialog over the settings has the terminal, not both.
        assert!(shows(&app, "Building the helpers") && !shows(&app, "Building"));
        let _ = app.open_connections(Vec::new(), None);
        assert!(shows(&app, "Building the helpers") && shows(&app, "Building"));
        let _ = app.update(Message::DialogCancel);
        let _ = app.update(msg(HelpersMsg::Built(Ok(()))));
        let cannot = Helper { can_build: false, ..helper("macos", "x86_64", false) };
        let _ = app.update(msg(HelpersMsg::Looked(vec![cannot])));
        assert!(!shows(&app, "Build"), "nothing to build it from");
    }
}
