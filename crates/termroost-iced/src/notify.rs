//! Notifications about terminals: failed commands and coding agents that
//! finished or need the user, as quiet or as loud as chosen in Settings.
//! A task an agent added to a project's list is told the same way (it has
//! no terminal to mark), and so is a session an agent opened (its terminal
//! has nothing to look at yet).
//!
//! The core turns what programs send into [`Alert`]s; this decides how to
//! show them. Every alert for a terminal the user isn't looking at leaves a
//! mark on the terminal, its session and its project until the user looks at
//! it ("subtle"). "Prominent" alerts also pop up inside the window when the
//! terminal is out of view, and become desktop notifications with a flashing
//! taskbar entry when TerminalRooster is in the background. Either way they
//! go in the list under the bell (an [`Inbox`]), for catching up later; how
//! many are new is also on the app's icon in the taskbar ([`crate::badge`]).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use termroost_core::{AgentEvent, Alert, PaneId, ProjectId, TaskId};

/// What a notification is about, which pressing it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum About {
    /// A terminal.
    Pane(PaneId),
    /// A task an agent added to a project's list, or checked off there
    /// (`None`: one it removed): the project's tasks.
    Task { project: ProjectId, task: Option<TaskId> },
}

/// What an agent did to a task of a project's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskChange {
    Added,
    CheckedOff,
    /// Put back to do.
    Unchecked,
    Removed,
}

impl From<PaneId> for About {
    fn from(pane: PaneId) -> About {
        About::Pane(pane)
    }
}

/// How loudly to tell the user about one kind of alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off,
    Subtle,
    Prominent,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Off, Level::Subtle, Level::Prominent];

    pub fn label(self) -> &'static str {
        match self {
            Level::Off => "Off",
            Level::Subtle => "Subtle",
            Level::Prominent => "Prominent",
        }
    }
}

/// The two kinds of alerts, each with its own [`Level`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// A command (or a terminal's shell) exited with an error.
    Error,
    /// A coding agent finished or needs the user; or a program asked for a notification.
    Agent,
}

/// Alerts of one category closer together than this, in one terminal, are
/// one event (an agent may report its turn's end in several ways at once).
const REPEAT: Duration = Duration::from_secs(5);

/// Pop-ups inside the window go away on their own after this.
pub const TOAST_LIFETIME: Duration = Duration::from_secs(10);

/// An alert the user has not looked at yet.
#[derive(Clone, Debug)]
pub struct Notice {
    pub category: Category,
    /// What happened, e.g. "Codex finished" or "cargo test failed".
    pub headline: String,
    /// More about it: the exit status, or what the agent said.
    pub detail: Option<String>,
    pub at: Instant,
}

/// Shortens a command line for a headline.
fn short(s: &str, max: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

impl Notice {
    pub fn from_alert(alert: &Alert) -> Notice {
        let (category, headline, detail) = match alert {
            Alert::CommandFailed { code, command } => (
                Category::Error,
                match command {
                    Some(c) => format!("{} failed", short(c, 48)),
                    None => "A command failed".to_owned(),
                },
                Some(format!("Exit status {code}")),
            ),
            Alert::Agent { agent, event, message } => {
                let name = agent.map(|a| a.label()).unwrap_or("The agent");
                let headline = match event {
                    AgentEvent::Done => format!("{name} is waiting for you"),
                    AgentEvent::WaitingOnSubagents => format!("{name} is waiting for its sub-agents"),
                    AgentEvent::Failed => format!("{name} stopped with an error"),
                    AgentEvent::Approval => format!("{name} needs your approval"),
                    AgentEvent::Question => format!("{name} has a question"),
                    AgentEvent::SignIn => format!("{name} needs you to sign in"),
                };
                (Category::Agent, headline, message.clone())
            }
            Alert::Notification { title, body } => match title {
                Some(t) => (Category::Agent, t.clone(), Some(body.clone()).filter(|b| !b.is_empty())),
                None => (Category::Agent, short(body, 80), None),
            },
        };
        Notice { category, headline, detail, at: Instant::now() }
    }

    /// An agent (`agent`: its name, when known) added a task to a project's
    /// list, or changed one there; `task` is the task's text.
    pub fn task_changed(agent: Option<&str>, change: TaskChange, task: &str) -> Notice {
        let did = match change {
            TaskChange::Added => "added",
            TaskChange::CheckedOff => "checked off",
            TaskChange::Unchecked => "unchecked",
            TaskChange::Removed => "removed",
        };
        Notice {
            category: Category::Agent,
            headline: format!("{} {did} a task", agent.unwrap_or("An agent")),
            detail: Some(task.to_owned()),
            at: Instant::now(),
        }
    }

    /// An agent (`agent`: its name, when known) opened a session in the
    /// worktree folder `folder`.
    pub fn session_opened(agent: Option<&str>, folder: &str) -> Notice {
        Notice {
            category: Category::Agent,
            headline: format!("{} opened a session", agent.unwrap_or("An agent")),
            detail: Some(format!("In {folder}")),
            at: Instant::now(),
        }
    }

    /// A command run in a session of its own (`headline`: "… failed") ended
    /// with `code`.
    pub fn run_failed(headline: String, code: i32) -> Notice {
        Notice { category: Category::Error, headline, detail: Some(format!("Exit status {code}")), at: Instant::now() }
    }

    /// The terminal's shell itself exited with an error.
    pub fn shell_exited(code: i32) -> Notice {
        Notice {
            category: Category::Error,
            headline: "The shell exited with an error".into(),
            detail: Some(format!("Exit status {code} · press Enter in the terminal to restart it")),
            at: Instant::now(),
        }
    }

    pub fn glyph(&self) -> &'static str {
        match self.category {
            Category::Error => "✗",
            Category::Agent => "✓",
        }
    }
}

/// The unseen notices of one terminal: the latest of each category.
#[derive(Clone, Debug, Default)]
pub struct PaneNotices {
    pub error: Option<Notice>,
    pub agent: Option<Notice>,
}

impl PaneNotices {
    /// Records a notice. Returns `false` when it only repeats the previous
    /// one of its category (which then takes over any new detail).
    pub fn add(&mut self, notice: Notice) -> bool {
        let slot = match notice.category {
            Category::Error => &mut self.error,
            Category::Agent => &mut self.agent,
        };
        if let Some(old) = slot.as_mut().filter(|n| n.at.elapsed() < REPEAT && n.category == Category::Agent) {
            if notice.detail.is_some() {
                old.detail = notice.detail;
            }
            return false;
        }
        *slot = Some(notice);
        true
    }

    /// The notice to show first: errors before agents.
    pub fn first(&self) -> Option<&Notice> {
        self.error.as_ref().or(self.agent.as_ref())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Notice> {
        self.error.iter().chain(self.agent.iter())
    }
}

/// How many notifications the list under the bell keeps; older ones drop off.
const INBOX_MAX: usize = 100;

/// A notification in the list under the bell.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub about: About,
    pub notice: Notice,
    /// When it came, in seconds since the Unix epoch.
    pub time: i64,
    /// The user has seen it some other way: looked at its terminal since,
    /// dismissed its pop-up, or had it shown.
    pub seen: bool,
}

/// Every notification until the user clears them, for catching up on what
/// happened while away. The bell counts the ones that came since it was last
/// opened, leaving out those the user has seen some other way.
#[derive(Debug, Default)]
pub struct Inbox {
    /// Oldest first.
    entries: VecDeque<Entry>,
    last_id: u64,
    /// The newest entry when the list was last open: later ones are new.
    read: u64,
    open: bool,
}

impl Inbox {
    /// Adds a notification; returns its id.
    pub fn push(&mut self, about: impl Into<About>, notice: Notice, time: i64) -> u64 {
        self.last_id += 1;
        if self.open {
            self.read = self.last_id;
        }
        self.entries.push_back(Entry { id: self.last_id, about: about.into(), notice, time, seen: false });
        if self.entries.len() > INBOX_MAX {
            self.entries.pop_front();
        }
        self.last_id
    }

    /// A notice repeated the terminal's latest of its category (see
    /// [`PaneNotices::add`]): that one's detail is now `detail`.
    pub fn repeat(&mut self, pane: PaneId, category: Category, detail: Option<String>) {
        let latest =
            self.entries.iter_mut().rev().find(|e| e.about == About::Pane(pane) && e.notice.category == category);
        if let Some(e) = latest {
            e.notice.detail = detail;
        }
    }

    /// The user looked at the terminal.
    pub fn seen_pane(&mut self, pane: PaneId) {
        self.seen_about(About::Pane(pane));
    }

    /// The user looked at what these notifications are about.
    pub fn seen_about(&mut self, about: About) {
        self.entries.iter_mut().filter(|e| e.about == about).for_each(|e| e.seen = true);
    }

    /// The user dismissed the notification's pop-up.
    pub fn seen(&mut self, id: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.seen = true;
        }
    }

    /// How many notifications came since the list was last open, not
    /// counting those seen some other way.
    pub fn unread(&self) -> usize {
        self.entries.iter().filter(|e| e.id > self.read && !e.seen).count()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens or closes the list. Opening it, or closing it after it was
    /// open, reads all there is; closing a closed list reads nothing.
    pub fn set_open(&mut self, open: bool) {
        if open || self.open {
            self.read = self.last_id;
        }
        self.open = open;
    }

    /// Newest first.
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().rev()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn retain(&mut self, keep: impl FnMut(&Entry) -> bool) {
        self.entries.retain(keep);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// A pop-up inside the window about a terminal that is out of view, or a
/// task an agent added.
#[derive(Clone, Debug)]
pub struct Toast {
    pub about: About,
    /// Its notification in the [`Inbox`].
    pub entry: u64,
    pub notice: Notice,
    /// Where it is: "Session 2 · my-service", "Tasks · my-service".
    pub place: String,
    pub shown: Instant,
}

/// Shows a desktop notification. `clicked` gets what it is `about` when the
/// user clicks it. Runs on its own thread: the system calls can block.
pub fn desktop(title: String, body: String, about: About, clicked: async_channel::Sender<About>) {
    // Tests make apps on the desk of whoever runs them: nothing shows there.
    if cfg!(test) {
        return;
    }
    std::thread::Builder::new()
        .name("terminalrooster-notification".into())
        .spawn(move || {
            if let Err(e) = platform::show(&title, &body, about, clicked) {
                tracing::warn!(error = %e, "desktop notification failed");
            }
        })
        .ok();
}

/// Prepares desktop notifications (on Windows: registers the app's name and icon).
pub fn init(data_dir: &std::path::Path) {
    // Tests make apps in folders that are gone afterwards; the registration
    // is the user's, and would show no icon.
    if cfg!(test) {
        return;
    }
    let data_dir = data_dir.to_path_buf();
    std::thread::spawn(move || {
        if let Err(e) = platform::init(&data_dir) {
            tracing::warn!(error = %e, "could not set up desktop notifications");
        }
    });
}

#[cfg(windows)]
mod platform {
    use std::path::Path;

    use tauri_winrt_notification::Toast;

    use super::About;

    const ICON: &[u8] = include_bytes!("../../../packaging/icons/terminalrooster-256.png");

    /// Windows shows toasts of an app that isn't packaged only when its id is
    /// registered (`HKCU\Software\Classes\AppUserModelId\<id>`), with the name
    /// and icon to show. The uninstaller removes the key again.
    pub fn init(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let icon = data_dir.join("notification-icon.png");
        if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
            std::fs::write(&icon, ICON)?;
        }
        let key =
            windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{}", crate::APP_ID))?;
        key.set_string("DisplayName", crate::DISPLAY_NAME)?;
        key.set_string("IconUri", icon.display().to_string())?;
        Ok(())
    }

    pub fn show(
        title: &str,
        body: &str,
        about: About,
        clicked: async_channel::Sender<About>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        Toast::new(crate::APP_ID)
            .title(title)
            .text1(body)
            .on_activated(move |_| {
                let _ = clicked.send_blocking(about);
                Ok(())
            })
            .show()?;
        Ok(())
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    use notify_rust::Notification;

    use super::About;

    pub fn init(_data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }

    pub fn show(
        title: &str,
        body: &str,
        about: About,
        clicked: async_channel::Sender<About>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut notification = Notification::new();
        notification
            .appname(crate::DISPLAY_NAME)
            .summary(title)
            .body(body)
            .icon(crate::app_id())
            .action("default", "Show");
        // The .desktop file, for its icon; macOS notifications take no hints
        // (they show the icon of the app that sends them).
        #[cfg(not(target_os = "macos"))]
        notification.hint(notify_rust::Hint::DesktopEntry(crate::app_id().to_owned()));
        let handle = notification.show()?;
        // Blocks this notification's thread until it is clicked or closed.
        handle.wait_for_action(|action| {
            if action == "default" {
                let _ = clicked.send_blocking(about);
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::AgentKind;

    use super::*;

    #[test]
    fn headlines() {
        let n = Notice::from_alert(&Alert::CommandFailed { code: 101, command: Some("cargo test".into()) });
        assert_eq!(
            (n.category, n.headline.as_str(), n.detail.as_deref()),
            (Category::Error, "cargo test failed", Some("Exit status 101"))
        );
        let n = Notice::from_alert(&Alert::Agent {
            agent: Some(AgentKind::Codex),
            event: AgentEvent::Approval,
            message: None,
        });
        assert_eq!((n.category, n.headline.as_str()), (Category::Agent, "Codex needs your approval"));
        let n = Notice::from_alert(&Alert::Agent {
            agent: Some(AgentKind::Claude),
            event: AgentEvent::WaitingOnSubagents,
            message: None,
        });
        assert_eq!((n.category, n.headline.as_str()), (Category::Agent, "Claude Code is waiting for its sub-agents"));
    }

    #[test]
    fn repeats_merge() {
        let mut p = PaneNotices::default();
        let done = |message: Option<&str>| {
            Notice::from_alert(&Alert::Agent {
                agent: Some(AgentKind::Codex),
                event: AgentEvent::Done,
                message: message.map(Into::into),
            })
        };
        assert!(p.add(done(None)));
        assert!(!p.add(done(Some("All tests pass"))), "the bell after the state change");
        assert_eq!(p.agent.as_ref().unwrap().detail.as_deref(), Some("All tests pass"));
        // Errors are each worth telling: two failing commands in a row.
        let fail = || Notice::from_alert(&Alert::CommandFailed { code: 1, command: None });
        assert!(p.add(fail()));
        assert!(p.add(fail()));
        assert_eq!(p.first().unwrap().category, Category::Error);
    }

    fn failed() -> Notice {
        Notice::from_alert(&Alert::CommandFailed { code: 1, command: None })
    }

    #[test]
    fn bell_counts_what_came_since_it_was_opened() {
        let mut inbox = Inbox::default();
        inbox.push(PaneId(1), failed(), 0);
        inbox.push(PaneId(2), failed(), 0);
        assert_eq!(inbox.unread(), 2);
        inbox.set_open(true);
        assert_eq!(inbox.unread(), 0);
        // One that comes while the list is open is read at once.
        inbox.push(PaneId(1), failed(), 0);
        assert_eq!(inbox.unread(), 0);
        inbox.set_open(false);
        inbox.push(PaneId(3), failed(), 0);
        assert_eq!(inbox.unread(), 1);
        // Showing a terminal closes the list even when it isn't open.
        inbox.set_open(false);
        assert_eq!(inbox.unread(), 1, "closing a closed list reads nothing");
        // Read or not, the list keeps them all, newest first.
        let about: Vec<About> = inbox.entries().map(|e| e.about).collect();
        assert_eq!(about, [PaneId(3), PaneId(1), PaneId(2), PaneId(1)].map(About::Pane));
    }

    #[test]
    fn bell_leaves_out_what_was_seen() {
        let mut inbox = Inbox::default();
        let first = inbox.push(PaneId(1), failed(), 0);
        inbox.push(PaneId(1), failed(), 0);
        inbox.push(PaneId(2), failed(), 0);
        inbox.seen(first);
        assert_eq!(inbox.unread(), 2, "its pop-up was dismissed");
        inbox.seen_pane(PaneId(1));
        assert_eq!(inbox.unread(), 1, "its terminal was looked at");
        assert!(inbox.entries().all(|e| e.seen == (e.about == About::Pane(PaneId(1)))));
        inbox.retain(|e| e.about != About::Pane(PaneId(2)));
        assert_eq!(inbox.unread(), 0, "its terminal closed");
    }

    #[test]
    fn bell_list_keeps_the_newest() {
        let mut inbox = Inbox::default();
        for i in 0..INBOX_MAX + 5 {
            inbox.push(PaneId(i as i64), failed(), 0);
        }
        assert_eq!(inbox.entries().count(), INBOX_MAX);
        assert_eq!(inbox.entries().last().map(|e| e.about), Some(About::Pane(PaneId(5))));
        assert_eq!(inbox.unread(), INBOX_MAX);
    }

    #[test]
    fn repeats_update_the_latest_entry() {
        let mut inbox = Inbox::default();
        let done = || {
            Notice::from_alert(&Alert::Agent { agent: Some(AgentKind::Codex), event: AgentEvent::Done, message: None })
        };
        inbox.push(PaneId(1), done(), 0);
        inbox.push(PaneId(1), done(), 0);
        inbox.push(PaneId(1), failed(), 0);
        inbox.repeat(PaneId(1), Category::Agent, Some("All tests pass".into()));
        let details: Vec<Option<&str>> = inbox.entries().map(|e| e.notice.detail.as_deref()).collect();
        assert_eq!(details, [Some("Exit status 1"), Some("All tests pass"), None]);
    }

    #[test]
    fn a_task_an_agent_added_is_told_as_what_agents_do() {
        let n = Notice::task_changed(Some("Claude Code"), TaskChange::Added, "Fix the build");
        assert_eq!(
            (n.category, n.headline.as_str(), n.detail.as_deref()),
            (Category::Agent, "Claude Code added a task", Some("Fix the build"))
        );
        let said = |change| Notice::task_changed(None, change, "Fix the build").headline;
        assert_eq!(said(TaskChange::Added), "An agent added a task");
        assert_eq!(said(TaskChange::CheckedOff), "An agent checked off a task");
        assert_eq!(said(TaskChange::Unchecked), "An agent unchecked a task");
        assert_eq!(said(TaskChange::Removed), "An agent removed a task");

        // In the list it is no terminal's: one looked at leaves it new.
        let mut inbox = Inbox::default();
        let task = About::Task { project: ProjectId(7), task: Some(TaskId(9)) };
        inbox.push(task, n, 0);
        inbox.push(PaneId(1), failed(), 0);
        inbox.seen_pane(PaneId(1));
        assert_eq!(inbox.unread(), 1);
        inbox.seen_about(task);
        assert_eq!(inbox.unread(), 0);
        assert_eq!(inbox.entries().last().map(|e| e.about), Some(task), "the older of the two");
    }
}
