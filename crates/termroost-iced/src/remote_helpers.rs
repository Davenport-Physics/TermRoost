//! The helpers Terminal Rooster copies to SSH hosts. One built from its
//! sources may have only its own system's: the others are built from here,
//! after installing what that takes, wherever a host turns out to need one,
//! or in Settings.

use iced::widget::{column, container, row, space, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::remote::RemoteStatus;
use termroost_core::remote::helpers::{self, Helper};

use crate::app::{App, Message};
use crate::theme::{self, MONO, TEXT, TEXT_SM, Tone};
use crate::ui;

/// What building them does on this computer.
const TAKES: &str = if cfg!(target_os = "linux") {
    "It is built from Terminal Rooster's sources, which takes a few minutes. Rust's targets for it are installed \
     first if they're missing."
} else {
    "It is built from Terminal Rooster's sources, which takes a few minutes. zig, cargo-zigbuild and Rust's targets \
     for other systems are installed first if they're missing."
};

#[derive(Debug, Default)]
pub struct Helpers {
    /// Which there are; `None` until looked at.
    known: Option<Vec<Helper>>,
    build: Build,
}

#[derive(Debug, Default)]
enum Build {
    #[default]
    Idle,
    /// Under way, and what it said last.
    Running(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum HelpersMsg {
    Look,
    Looked(Vec<Helper>),
    Build,
    Said(String),
    Built(Result<(), String>),
}

impl HelpersMsg {
    /// Whether to log it here: the core logs what a build says.
    pub fn loggable(&self) -> bool {
        !matches!(self, HelpersMsg::Said(_))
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
                if matches!(self.helpers.build, Build::Running(_)) {
                    return Task::none();
                }
                self.helpers.build = Build::Running(String::new());
                let (tx, rx) = async_channel::unbounded();
                std::thread::spawn(move || {
                    let built = helpers::build(&|line| {
                        let _ = tx.send_blocking(HelpersMsg::Said(line.to_owned()));
                    });
                    let _ = tx.send_blocking(HelpersMsg::Built(built));
                });
                return Task::run(rx, msg);
            }
            HelpersMsg::Said(line) => {
                if let Build::Running(last) = &mut self.helpers.build {
                    *last = line;
                }
            }
            HelpersMsg::Built(Ok(())) => {
                self.helpers.build = Build::Idle;
                return Task::batch([self.update_helpers(HelpersMsg::Look), self.connect_with_helper()]);
            }
            HelpersMsg::Built(Err(e)) => {
                tracing::warn!(error = %e, "building the helpers failed");
                self.helpers.build = Build::Failed(e);
            }
        }
        Task::none()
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
    /// one where that can be done.
    pub(crate) fn missing_helper<'a>(&'a self, host: &str) -> Option<Element<'a, Message>> {
        let RemoteStatus::NoHelper { system, why } = self.core.remote_status(host) else { return None };
        if !helpers::can_build(&system) {
            return Some(ui::note_text(Tone::Danger, why));
        }
        Some(self.helper_offer(self.host_label(host), &system))
    }

    /// The offer to build the helper `label` needs, and how that goes.
    fn helper_offer(&self, label: &str, system: &str) -> Element<'_, Message> {
        let body = match &self.helpers.build {
            Build::Running(line) => column![
                text("Building the helper… It connects when that's done.").size(TEXT),
                text(line).size(12).font(MONO).wrapping(text::Wrapping::None),
            ]
            .spacing(6),
            Build::Idle => column![
                text(format!("{label} runs {system}. Terminal Rooster needs a helper there, and has none for it yet."))
                    .size(TEXT),
                text(TAKES).size(TEXT_SM).style(ui::muted),
                build_button("Build the helper"),
            ]
            .spacing(8),
            Build::Failed(e) => {
                column![text(format!("The helper could not be built: {e}")).size(TEXT), build_button("Try again")]
                    .spacing(8)
            }
        };
        let tone = if matches!(self.helpers.build, Build::Failed(_)) { Tone::Danger } else { Tone::Warning };
        ui::note(tone, container(body).width(Length::Fill).clip(true))
    }

    /// What Settings says about the helpers, and its button to build them.
    pub(crate) fn helpers_setting(&self) -> (String, Element<'_, Message>) {
        let about = "Copied to another computer when you connect to it.";
        let nothing = || space::horizontal().width(0).into();
        if let Build::Running(line) = &self.helpers.build {
            return (format!("Building… {line}"), nothing());
        }
        let Some(known) = &self.helpers.known else { return (about.to_owned(), nothing()) };
        let missing = missing(known);
        if missing.is_empty() {
            return (about.to_owned(), ui::badge("Ready", Tone::Success));
        }
        let about = format!("{about} There is none for {missing} yet.");
        if !known.iter().any(|h| !h.here && h.can_build) {
            return (about, nothing());
        }
        match &self.helpers.build {
            Build::Failed(e) => {
                let note = container(ui::note_text(Tone::Danger, e)).max_width(320);
                (about, row![note, build_button("Try again")].spacing(12).align_y(Alignment::Center).into())
            }
            _ => (format!("{about} {TAKES}"), build_button("Build")),
        }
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
    use iced::widget::container;

    use super::*;
    use crate::connections::tests::{app_in, shot_of, shows, simulator_of};

    fn helper(os: &'static str, processor: &'static str, here: bool) -> Helper {
        Helper { os, processor, here, can_build: true }
    }

    #[test]
    fn a_missing_helper_is_offered_and_built() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let offer = |app: &App, name: &str, says: &[&str]| {
            let view = || container(app.helper_offer("Work box", "Linux x86_64")).width(520).padding(20).into();
            shot_of(app, view(), name);
            for says in says {
                assert!(simulator_of(view()).find(*says).is_ok(), "{name}: {says}");
            }
        };
        offer(&app, "offer", &["Build the helper"]);
        // (Set here: the message would start a build.)
        app.helpers.build = Build::Running(String::new());
        let said =
            "   Compiling libsqlite3-sys v0.35.0 (a line that goes on for longer than there is room in the dialog)";
        let _ = app.update(msg(HelpersMsg::Said(said.trim().into())));
        offer(&app, "building", &["Building the helper… It connects when that's done.", said.trim()]);
        // Asking again meanwhile starts no second one.
        let _ = app.update(msg(HelpersMsg::Build));
        assert!(matches!(&app.helpers.build, Build::Running(line) if line == said.trim()));
        let _ = app.update(msg(HelpersMsg::Built(Err("winget could not install zig".into()))));
        offer(&app, "build-failed", &["The helper could not be built: winget could not install zig", "Try again"]);
        let _ = app.update(msg(HelpersMsg::Built(Ok(()))));
        assert!(matches!(app.helpers.build, Build::Idle));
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
        let cannot = Helper { can_build: false, ..helper("macos", "x86_64", false) };
        let _ = app.update(msg(HelpersMsg::Looked(vec![cannot])));
        assert!(!shows(&app, "Build"), "nothing to build it from");
    }
}
