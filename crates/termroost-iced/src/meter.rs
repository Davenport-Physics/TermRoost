//! The meter in the bar over the terminals: how busy the computer of the
//! session on screen is, its processors and its memory. That is this
//! computer, or the one the session's project is on, which Terminal
//! Rooster's helper there tells. It shows once it is turned on (Settings →
//! Appearance), and the computer is asked every few seconds while it does.

use std::time::{Duration, Instant};

use iced::widget::{row, text, tooltip};
use iced::{Alignment, Element, Task};
use termroost_core::{Machine, Utilization};

use crate::app::{App, Message};
use crate::theme::{self, MONO, TEXT_SM, Tone};
use crate::ui::{self, tip};

/// How often the computer is asked.
pub const POLL: Duration = Duration::from_secs(2);
/// An answer that takes longer than this isn't waited for: the computer
/// is asked again.
const GIVE_UP: Duration = Duration::from_secs(15);
/// From this much in use, in percent, a figure shows as a warning.
const HIGH: f32 = 90.0;

#[derive(Clone, Debug)]
pub enum MeterMsg {
    /// The setting was switched.
    Show(bool),
    /// Time to ask again.
    Poll,
    /// What the computer on `host` (`None`: this one) said, if anything.
    Read { host: Option<String>, said: Option<Utilization> },
}

/// What the meter shows, as last read.
#[derive(Default)]
pub struct Meter {
    /// The computer it was read of (`None`: this one), and what it said.
    latest: Option<(Option<String>, Utilization)>,
    /// A computer is being asked, since then.
    asked: Option<Instant>,
}

/// A whole percentage for a share of 0 to 100.
fn percent(share: f32) -> u32 {
    share.clamp(0.0, 100.0).round() as u32
}

/// Bytes as gigabytes with one decimal (`7.8`).
fn gigabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / f64::from(1u32 << 30))
}

/// What the meter's figures stand for, in words: for its tooltip.
fn about(host: Option<&str>, said: &Utilization) -> String {
    let processors =
        if said.processors == 1 { "1 processor".to_owned() } else { format!("{} processors", said.processors) };
    format!(
        "{}\n{processors} · {} of {} GB memory in use",
        host.unwrap_or("This computer"),
        gigabytes(said.memory_used),
        gigabytes(said.memory)
    )
}

/// One figure of the meter: what it is of, and how much of that is in use.
/// The number keeps its width as it changes.
fn figure<'a>(of: &'a str, share: f32) -> Element<'a, Message> {
    let tone = if share >= HIGH { Tone::Danger } else { Tone::Neutral };
    let number = text(format!("{:>3}%", percent(share))).size(TEXT_SM).font(MONO);
    let number = if tone == Tone::Neutral { number } else { number.style(theme::tone_text_style(tone)) };
    row![text(of).size(TEXT_SM).style(ui::muted), number].spacing(2).align_y(Alignment::Center).into()
}

impl App {
    /// Whether the meter shows: it is turned on, and a session is on screen,
    /// whose bar it is in.
    pub(crate) fn meter_shows(&self) -> bool {
        self.prefs.show_meter && self.settings.is_none() && self.core.state().active_tab().is_some()
    }

    pub(crate) fn update_meter(&mut self, msg: MeterMsg) -> Task<Message> {
        match msg {
            MeterMsg::Show(on) => {
                self.prefs.show_meter = on;
                self.mark_prefs();
                if on {
                    return self.read_meter();
                }
                self.meter = Meter::default();
            }
            MeterMsg::Poll => return self.read_meter(),
            MeterMsg::Read { host, said } => {
                self.meter.asked = None;
                // A computer that says nothing (a host that isn't
                // connected) shows nothing.
                self.meter.latest = said.map(|said| (host, said));
            }
        }
        Task::none()
    }

    /// Asks the computer of the session on screen how busy it is, unless
    /// one is being asked still. The thread starts with the task: one never
    /// run asks nothing.
    fn read_meter(&mut self) -> Task<Message> {
        if self.meter.asked.is_some_and(|since| since.elapsed() < GIVE_UP) {
            return Task::none();
        }
        let Some(tab) = self.core.state().active_tab() else { return Task::none() };
        let machine = self.core.tab_machine(tab.id);
        self.meter.asked = Some(Instant::now());
        let host = machine.host().map(str::to_owned);
        let read = async move {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(machine.utilization());
            });
            rx.recv().await.ok().flatten()
        };
        Task::perform(read, move |said| Message::Meter(MeterMsg::Read { host: host.clone(), said }))
    }

    /// The meter, for the bar of a session on `machine`: nothing while it
    /// is turned off, or until that computer has said how busy it is.
    pub(crate) fn view_meter(&self, machine: &Machine) -> Option<Element<'_, Message>> {
        if !self.prefs.show_meter {
            return None;
        }
        let (host, said) = self.meter.latest.as_ref().filter(|(host, _)| host.as_deref() == machine.host())?;
        let figures =
            row![figure("CPU", said.cpu), figure("Mem", said.memory_percent())].spacing(10).align_y(Alignment::Center);
        Some(tip(figures, about(host.as_deref(), said), tooltip::Position::Bottom))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn the_tooltip_says_what_the_figures_are_of() {
        let said = Utilization { cpu: 12.4, processors: 8, memory: 16 * GB, memory_used: 6 * GB + GB / 4 };
        assert_eq!(about(None, &said), "This computer\n8 processors · 6.2 of 16.0 GB memory in use");
        let one = Utilization { processors: 1, ..said };
        assert_eq!(about(Some("droplet"), &one), "droplet\n1 processor · 6.2 of 16.0 GB memory in use");
    }

    #[test]
    fn figures_are_whole_percentages() {
        assert_eq!((percent(0.4), percent(12.5), percent(99.6), percent(250.0), percent(-3.0)), (0, 13, 100, 100, 0));
    }

    /// An app with data of its own in `dir`, and no project.
    fn app_in(dir: &std::path::Path) -> App {
        let agents = dir.join("agent-homes");
        let config = termroost_core::Config {
            data_dir: Some(dir.join("data")),
            agent_homes: termroost_core::AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            ..Default::default()
        };
        App::new(termroost_core::Core::open(config).unwrap(), None).0
    }

    #[test]
    fn only_the_computer_on_screen_shows() {
        let said = Utilization { cpu: 50.0, processors: 4, memory: 8 * GB, memory_used: 2 * GB };
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let here = Machine::Local;
        assert!(app.view_meter(&here).is_none(), "turned off");
        let _ = app.update_meter(MeterMsg::Show(true));
        assert!(app.prefs.show_meter);
        assert!(app.view_meter(&here).is_none(), "not read yet");
        let _ = app.update_meter(MeterMsg::Read { host: None, said: Some(said) });
        assert!(app.view_meter(&here).is_some());
        // Another computer's figures are not this one's.
        let _ = app.update_meter(MeterMsg::Read { host: Some("droplet".into()), said: Some(said) });
        assert!(app.view_meter(&here).is_none());
        // One that says nothing shows nothing.
        let _ = app.update_meter(MeterMsg::Read { host: None, said: Some(said) });
        let _ = app.update_meter(MeterMsg::Read { host: None, said: None });
        assert!(app.view_meter(&here).is_none());
        let _ = app.update_meter(MeterMsg::Show(false));
        assert!(!app.prefs.show_meter && app.meter.latest.is_none());
    }
}
