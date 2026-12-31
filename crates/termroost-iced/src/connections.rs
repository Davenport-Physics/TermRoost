//! The SSH connections: other computers to make projects on. The dialog
//! lists them with where each stands, adds, changes and removes them, and
//! starts a project on one.

use std::collections::BTreeSet;

use iced::widget::{Row, column, container, operation, row, text, tooltip};
use iced::{Alignment, Element, Length, Task};
use termroost_core::remote::RemoteStatus;
use termroost_core::remote::helpers::can_build;
use termroost_core::{Command, ConnectionId, SshConnection};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message};
use crate::dialogs::DialogParts;
use crate::icons::Icon;
use crate::project_form::ProjectForm;
use crate::sidebar::muted_text;
use crate::theme::{self, SEMIBOLD, Tone};
use crate::ui::{self, field, icon_button, icon_button_maybe, tip};

/// The first field of a connection being changed.
const EDIT_INPUT: &str = "connection-edit-input";

/// State of the Connections dialog.
#[derive(Clone, Debug, Default)]
pub struct ConnectionsForm {
    /// The hosts of `~/.ssh/config`, as it was when the dialog opened.
    configured: Vec<String>,
    /// The connection to add.
    host: String,
    name: String,
    editing: Option<Edit>,
    error: Option<String>,
    /// The new project it was opened from, which goes on with what is added.
    pub back: Option<ProjectForm>,
}

/// A connection being changed.
#[derive(Clone, Debug)]
struct Edit {
    id: ConnectionId,
    name: String,
    host: String,
}

#[derive(Clone, Debug)]
pub enum ConnectionsMsg {
    Open,
    Host(String),
    Name(String),
    Add,
    /// Add this host of `~/.ssh/config`.
    AddConfigured(String),
    Edit(ConnectionId),
    EditName(String),
    EditHost(String),
    SaveEdit,
    CancelEdit,
    Remove(ConnectionId),
    /// Pick a folder on it for a new project.
    NewProject(ConnectionId),
}

impl ConnectionsForm {
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }
}

fn msg(m: ConnectionsMsg) -> Message {
    Message::Connections(m)
}

impl App {
    fn connections_form(&mut self) -> Option<&mut ConnectionsForm> {
        match &mut self.dialog {
            Some(Dialog::Connections(f)) => Some(f),
            _ => None,
        }
    }

    /// Shows the connections, offering to add the hosts `configured`.
    /// `back`: the new project it goes back to.
    pub(crate) fn open_connections(&mut self, configured: Vec<String>, back: Option<ProjectForm>) -> Task<Message> {
        self.dialog =
            Some(Dialog::Connections(Box::new(ConnectionsForm { configured, back, ..ConnectionsForm::default() })));
        operation::focus(DIALOG_FIRST_INPUT)
    }

    pub(crate) fn update_connections(&mut self, m: ConnectionsMsg) -> Task<Message> {
        if let ConnectionsMsg::Open = m {
            return self.open_connections(termroost_core::remote::ssh_config_hosts(), None);
        }
        let Some(f) = self.connections_form() else { return Task::none() };
        // What went wrong is about what was tried last.
        f.error = None;
        match m {
            ConnectionsMsg::Open => {}
            ConnectionsMsg::Host(v) => f.host = v,
            ConnectionsMsg::Name(v) => f.name = v,
            ConnectionsMsg::Add => {
                let (name, host) = (f.name.clone(), f.host.trim().to_owned());
                if !host.is_empty() {
                    return self.add_connection(name, host);
                }
            }
            ConnectionsMsg::AddConfigured(host) => return self.add_connection(String::new(), host),
            ConnectionsMsg::Edit(id) => {
                let edit =
                    self.core.state().connection(id).map(|c| Edit { id, name: c.name.clone(), host: c.host.clone() });
                if let Some(f) = self.connections_form() {
                    f.editing = edit;
                }
                return operation::focus(EDIT_INPUT);
            }
            ConnectionsMsg::EditName(v) => {
                if let Some(edit) = &mut f.editing {
                    edit.name = v;
                }
            }
            ConnectionsMsg::EditHost(v) => {
                if let Some(edit) = &mut f.editing {
                    edit.host = v;
                }
            }
            ConnectionsMsg::SaveEdit => {
                let Some(Edit { id, name, host }) = f.editing.clone() else { return Task::none() };
                let was = self.core.state().connection(id).map(|c| c.host.clone());
                let saved =
                    self.core.dispatch(Command::EditConnection { connection: id, name, host: host.trim().to_owned() });
                let moved = was.as_deref() != Some(host.trim());
                if self.say_connection_error(saved) && moved {
                    self.core.connect(host.trim());
                }
            }
            ConnectionsMsg::CancelEdit => f.editing = None,
            ConnectionsMsg::Remove(id) => {
                let removed = self.core.dispatch(Command::RemoveConnection(id));
                self.say_connection_error(removed);
            }
            ConnectionsMsg::NewProject(id) => {
                let form = f.back.take().unwrap_or_default();
                let Some(host) = self.core.state().connection(id).map(|c| c.host.clone()) else {
                    return Task::none();
                };
                // Its folder was another computer's.
                return self.project_on(host, ProjectForm { dir: String::new(), ..form });
            }
        }
        Task::none()
    }

    /// Shows in the dialog why a change was refused, or stops the editing it
    /// was for. Returns whether it was made.
    fn say_connection_error<T>(&mut self, result: termroost_core::Result<T>) -> bool {
        let error = result.err().map(|e| e.to_string());
        let made = error.is_none();
        if let Some(f) = self.connections_form() {
            f.error = error;
            if made {
                f.editing = None;
            }
        }
        made
    }

    /// Adds a connection and connects at once: what is wrong with it shows
    /// now, and Terminal Rooster's helper gets there. A project waiting for
    /// it goes on.
    fn add_connection(&mut self, name: String, host: String) -> Task<Message> {
        let added = self.core.dispatch(Command::AddConnection { name, host: host.clone() });
        if !self.say_connection_error(added) {
            return Task::none();
        }
        let Some(f) = self.connections_form() else { return Task::none() };
        f.host.clear();
        f.name.clear();
        if let Some(form) = f.back.take() {
            return self.project_on(host, ProjectForm { dir: String::new(), ..form });
        }
        self.core.connect(&host);
        operation::focus(DIALOG_FIRST_INPUT)
    }

    pub(crate) fn view_connections<'a>(&'a self, f: &'a ConnectionsForm) -> DialogParts<'a> {
        let s = self.core.state();
        // Once, whichever of them wait for it.
        let build = self.helper_build().filter(|_| {
            let waits = |c: &SshConnection| {
                matches!(self.core.remote_status(&c.host), RemoteStatus::NoHelper { .. } | RemoteStatus::Connecting)
            };
            self.helpers.is_building() || s.connections.iter().any(waits)
        });
        let builds = build.is_some();
        let mut col = column![].spacing(18);
        if s.connections.is_empty() {
            col = col.push(muted_text("Connect to another computer over SSH to make projects on it."));
        } else {
            let rows = s.connections.iter().map(|c| match &f.editing {
                Some(edit) if edit.id == c.id => self.connection_edit(edit, c),
                _ => self.connection_row(c),
            });
            let list = ui::scroll(ui::framed(rows)).height(Length::Shrink);
            col = col.push(container(list).max_height(if builds { 160 } else { 340 }));
        }
        col = col.push(build);

        let mut add = column![
            text("Add a connection").size(13).font(SEMIBOLD),
            row![
                container(field(
                    "SSH host",
                    ui::input("droplet, or me@203.0.113.7", &f.host)
                        .id(DIALOG_FIRST_INPUT)
                        .on_input(|v| msg(ConnectionsMsg::Host(v)))
                        .on_submit(msg(ConnectionsMsg::Add)),
                ))
                .width(Length::FillPortion(3)),
                container(field(
                    "Name (optional)",
                    ui::input("", &f.name)
                        .on_input(|v| msg(ConnectionsMsg::Name(v)))
                        .on_submit(msg(ConnectionsMsg::Add)),
                ))
                .width(Length::FillPortion(2)),
            ]
            .spacing(10),
            muted_text("Ports, keys and jump hosts come from ~/.ssh/config.").size(12),
        ]
        .spacing(8);
        let taken: BTreeSet<&str> = s.connections.iter().map(|c| c.host.as_str()).collect();
        let offered: Vec<Element<'_, Message>> = f
            .configured
            .iter()
            .filter(|h| !taken.contains(h.as_str()))
            .map(|h| {
                ui::small(h.as_str(), theme::button_secondary)
                    .on_press(msg(ConnectionsMsg::AddConfigured(h.clone())))
                    .into()
            })
            .collect();
        if !offered.is_empty() {
            let hosts = container(ui::scroll(Row::with_children(offered).spacing(6).wrap()).height(Length::Shrink));
            add = add.push(field("In ~/.ssh/config", hosts.max_height(96)));
        }
        col = col.push(add);
        if let Some(e) = &f.error {
            col = col.push(ui::note_text(Tone::Danger, e));
        }
        let can_add = !f.host.trim().is_empty();
        let close = if f.back.is_some() { "Back" } else { "Close" };
        DialogParts::new("SSH connections", col)
            .with_build(builds && self.helpers.has_terminal())
            .button(ui::secondary(close).on_press(Message::DialogCancel))
            .button(ui::primary("Add connection").on_press_maybe(can_add.then(|| msg(ConnectionsMsg::Add))))
    }

    /// A connection: what it is called, where it stands, and what can be
    /// done with it.
    fn connection_row<'a>(&'a self, c: &'a SshConnection) -> Element<'a, Message> {
        let status = self.core.remote_status(&c.host);
        let mark = match &status {
            RemoteStatus::Idle => None,
            RemoteStatus::Connecting => Some(("Connecting…", Tone::Neutral)),
            RemoteStatus::Copying => Some(("Copying the helper…", Tone::Neutral)),
            RemoteStatus::Connected => Some(("Connected", Tone::Success)),
            RemoteStatus::Lost => Some(("Connection lost", Tone::Warning)),
            RemoteStatus::Failed(_) => Some(("Can't connect", Tone::Danger)),
            RemoteStatus::NoHelper { system, .. } if self.helpers.is_building() && can_build(system) => {
                Some(("Building the helper", Tone::Neutral))
            }
            RemoteStatus::NoHelper { .. } => Some(("Needs a helper", Tone::Warning)),
        };
        let mut name = row![text(c.label()).size(13).font(SEMIBOLD)].spacing(6).align_y(Alignment::Center);
        if let Some((label, tone)) = mark {
            name = name.push(ui::badge(label, tone));
        }
        let projects = self.core.state().projects_on(&c.host).count();
        let on_it = match projects {
            0 => "No projects".to_owned(),
            1 => "1 project".to_owned(),
            n => format!("{n} projects"),
        };
        let about = if c.name.is_empty() { on_it } else { format!("{} · {on_it}", c.host) };
        let about = muted_text(about).size(12).wrapping(text::Wrapping::None);
        let info = container(column![name, about].spacing(3)).width(Length::Fill).clip(true);
        let new = ui::small("New project", theme::button_secondary).on_press(msg(ConnectionsMsg::NewProject(c.id)));
        let edit = icon_button(Icon::Edit, msg(ConnectionsMsg::Edit(c.id)), "Edit");
        let free = projects == 0;
        let remove = icon_button_maybe(
            Icon::Trash,
            free.then(|| msg(ConnectionsMsg::Remove(c.id))),
            if free { "Remove" } else { "Its projects, archived ones too, have to be deleted first" },
        );
        let line = row![info, new, edit, remove].spacing(8).align_y(Alignment::Center);
        let trouble = match status {
            RemoteStatus::Failed(why) => {
                let again =
                    ui::small("Try again", theme::button_secondary).on_press(Message::ConnectHost(c.host.clone()));
                let note = container(ui::note_text(Tone::Danger, why)).width(Length::Fill);
                Some(row![note, again].spacing(8).align_y(Alignment::Center).into())
            }
            // Its build is under the list.
            RemoteStatus::NoHelper { system, .. } if self.helpers.has_build() && can_build(&system) => None,
            RemoteStatus::NoHelper { .. } => self.missing_helper(&c.host),
            _ => None,
        };
        container(column![line].push(trouble).spacing(8)).padding([8, 12]).width(Length::Fill).into()
    }

    /// The fields a connection is changed in.
    fn connection_edit<'a>(&'a self, edit: &'a Edit, c: &'a SshConnection) -> Element<'a, Message> {
        let used = self.core.state().projects_on(&c.host).next().is_some();
        let host = ui::input("SSH host", &edit.host).on_submit(msg(ConnectionsMsg::SaveEdit));
        let host: Element<'_, Message> = if used {
            tip(host, "Its projects stay on the computer they are on", tooltip::Position::Bottom)
        } else {
            host.on_input(|v| msg(ConnectionsMsg::EditHost(v))).into()
        };
        let can_save = !edit.host.trim().is_empty();
        let fields = row![
            ui::input("Name (optional)", &edit.name)
                .id(EDIT_INPUT)
                .on_input(|v| msg(ConnectionsMsg::EditName(v)))
                .on_submit(msg(ConnectionsMsg::SaveEdit)),
            host,
            ui::small("Cancel", theme::button_secondary).on_press(msg(ConnectionsMsg::CancelEdit)),
            ui::small("Save", theme::button_primary).on_press_maybe(can_save.then(|| msg(ConnectionsMsg::SaveEdit))),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        container(fields).padding([8, 12]).width(Length::Fill).into()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use termroost_core::files::{FolderList, SubFolder};
    use termroost_core::{Config, Core, HostCommand, remote::Transport};

    use super::*;
    use crate::project_form::{Computer, ProjectMsg};

    const WINDOW: iced::Size = iced::Size::new(1200.0, 800.0);

    /// An app whose hosts can't be connected to: what stands in for `ssh`
    /// says so and ends.
    pub(crate) fn app_in(dir: &std::path::Path) -> App {
        let agents = dir.join("agent-homes");
        let (program, args) = if cfg!(windows) {
            ("cmd", ["/c", "echo no route to it 1>&2& exit 255"])
        } else {
            ("sh", ["-c", "echo no route to it >&2; exit 255"])
        };
        let no_ssh = HostCommand { program: program.into(), args: args.map(String::from).to_vec(), env: Vec::new() };
        let config = Config {
            data_dir: Some(dir.join("data")),
            agent_homes: termroost_core::AgentHomes {
                claude: agents.join("claude"),
                codex: agents.join("codex"),
                grok: agents.join("grok"),
                antigravity: agents.join("antigravity"),
                vibe: agents.join("vibe"),
            },
            remote: Transport::Command(no_ssh),
            ..Default::default()
        };
        App::new(Core::open(config).unwrap(), None).0
    }

    fn send(app: &mut App, m: ConnectionsMsg) {
        let _ = app.update(msg(m));
    }

    fn simulator(app: &App) -> iced_test::Simulator<'_, Message> {
        simulator_of(app.view())
    }

    pub(crate) fn simulator_of(view: Element<'_, Message>) -> iced_test::Simulator<'_, Message> {
        let settings = iced::Settings {
            default_font: theme::UI,
            default_text_size: theme::TEXT.into(),
            fonts: theme::FONTS.iter().map(|f| (*f).into()).collect(),
            ..Default::default()
        };
        iced_test::Simulator::with_size(settings, WINDOW, view)
    }

    /// Clicks what says `label`, and lets the app handle what that sends.
    fn click(app: &mut App, label: &str) {
        let mut ui = simulator(app);
        ui.click(label).unwrap_or_else(|e| panic!("{label}: {e}"));
        for message in ui.into_messages().collect::<Vec<_>>() {
            let _ = app.update(message);
        }
    }

    pub(crate) fn shows(app: &App, label: &str) -> bool {
        simulator(app).find(label).is_ok()
    }

    /// Keeps a picture of the window, when `TR_SHOT_DIR` says where.
    pub(crate) fn shot(app: &App, name: &str) {
        shot_of(app, app.view(), name);
    }

    pub(crate) fn shot_of(app: &App, view: Element<'_, Message>, name: &str) {
        picture(app, view, None, name);
    }

    /// [`shot`] with the pointer there.
    pub(crate) fn shot_at(app: &App, pointer: iced::Point, name: &str) {
        picture(app, app.view(), Some(pointer), name);
    }

    fn picture(app: &App, view: Element<'_, Message>, pointer: Option<iced::Point>, name: &str) {
        let Ok(out) = std::env::var("TR_SHOT_DIR") else { return };
        let mut ui = simulator_of(view);
        if let Some(position) = pointer {
            ui.point_at(position);
            let _ = ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved { position })]);
        }
        let picture = ui.snapshot(&app.theme()).unwrap();
        assert!(picture.matches_image(PathBuf::from(out).join(name)).unwrap());
    }

    fn hosts(app: &App) -> Vec<&str> {
        app.core.state().connections.iter().map(|c| c.host.as_str()).collect()
    }

    fn wait_for_status(app: &App, host: &str, done: impl Fn(&RemoteStatus) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(&app.core.remote_status(host)) {
            assert!(Instant::now() < deadline, "{host}: {:?}", app.core.remote_status(host));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn form(app: &App) -> &ProjectForm {
        match &app.dialog {
            Some(Dialog::Project(f)) => f,
            other => panic!("{other:?}"),
        }
    }

    /// Answers the folder browser's question about `path`.
    fn list(app: &mut App, path: &str, dir: &str, folders: &[&str]) {
        let sub = |name: &&str| SubFolder {
            name: (*name).to_owned(),
            path: format!("{dir}/{name}").into(),
            hidden: name.starts_with('.'),
        };
        let parent = dir.rsplit_once('/').map(|(up, _)| PathBuf::from(if up.is_empty() { "/" } else { up }));
        let list = FolderList { dir: dir.into(), parent, folders: folders.iter().map(sub).collect() };
        let host = form(app).host.clone().unwrap();
        let _ = app.update(Message::Project(ProjectMsg::Listed { host, path: path.into(), result: Ok(list) }));
    }

    #[test]
    fn connections_are_added_changed_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        shot(&app, "sidebar");
        let _ = app.open_connections(vec!["droplet".into(), "buildbox".into()], None);
        shot(&app, "none");
        click(&mut app, "droplet");
        assert_eq!(hosts(&app), ["droplet"]);
        assert!(shows(&app, "buildbox"), "the other is offered still");
        // It connected at once, so what is wrong shows.
        wait_for_status(&app, "droplet", |s| matches!(s, RemoteStatus::Failed(_)));
        assert!(shows(&app, "Can't connect") && shows(&app, "Try again"));

        send(&mut app, ConnectionsMsg::Host(" me@203.0.113.7 ".into()));
        send(&mut app, ConnectionsMsg::Name("Work box".into()));
        click(&mut app, "Add connection");
        assert_eq!(hosts(&app), ["droplet", "me@203.0.113.7"]);
        shot(&app, "failed");
        // One for each host.
        send(&mut app, ConnectionsMsg::Host("droplet".into()));
        send(&mut app, ConnectionsMsg::Add);
        assert_eq!(hosts(&app).len(), 2);
        let refused = match &app.dialog {
            Some(Dialog::Connections(f)) => f.error.clone().unwrap(),
            other => panic!("{other:?}"),
        };
        assert!(refused.contains("a connection to droplet already"), "{refused}");
        assert!(shows(&app, &refused) && app.error.is_none(), "said in the dialog");

        let id = app.core.state().connection_to("droplet").unwrap().id;
        send(&mut app, ConnectionsMsg::Edit(id));
        send(&mut app, ConnectionsMsg::EditName("Drop".into()));
        send(&mut app, ConnectionsMsg::EditHost("droplet2".into()));
        shot(&app, "editing");
        let _ = app.update(Message::Escape);
        assert_eq!(hosts(&app)[0], "droplet", "not changed after all");
        assert!(matches!(&app.dialog, Some(Dialog::Connections(f)) if !f.is_editing()));
        send(&mut app, ConnectionsMsg::Edit(id));
        send(&mut app, ConnectionsMsg::EditHost("droplet2".into()));
        click(&mut app, "Save");
        assert_eq!(hosts(&app)[0], "droplet2");
        send(&mut app, ConnectionsMsg::Remove(id));
        assert_eq!(hosts(&app), ["me@203.0.113.7"]);
        click(&mut app, "Close");
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_project_is_made_from_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let add = Command::AddConnection { name: "Work box".into(), host: "droplet".into() };
        app.dispatch(add).unwrap();
        let _ = app.open_connections(Vec::new(), None);
        // (Not by its label: the list of projects under it has one too.)
        let id = app.core.state().connections[0].id;
        send(&mut app, ConnectionsMsg::NewProject(id));
        assert_eq!(form(&app).host.as_deref(), Some("droplet"));
        assert!(shows(&app, "Folder on Work box"), "its folder is picked first");
        shot(&app, "connecting");

        list(&mut app, "~", "/home/me", &[".config", "app", "notes"]);
        assert!(shows(&app, "app") && !shows(&app, ".config"));
        let _ = app.update(Message::Project(ProjectMsg::Hidden(true)));
        assert!(shows(&app, ".config"));
        shot(&app, "folders");
        click(&mut app, "app");
        // An answer to something else asked before is not taken for it.
        list(&mut app, "/home/me/notes", "/home/me/notes", &[]);
        let choose = |app: &mut App| app.update(Message::Project(ProjectMsg::Choose));
        let _ = choose(&mut app);
        assert!(form(&app).browser.is_some(), "not while it is being read");
        list(&mut app, "/home/me/app", "/home/me/app", &["src"]);
        click(&mut app, "Choose this folder");
        let f = form(&app);
        assert!(f.browser.is_none());
        assert_eq!((f.dir.as_str(), f.name.as_str()), ("/home/me/app", "app"));
        shot(&app, "form");

        // Another look, from there, then not after all.
        click(&mut app, "Browse…");
        list(&mut app, "/home/me/app", "/home/me/app", &["src"]);
        let _ = app.update(Message::Escape);
        assert!(form(&app).browser.is_none() && form(&app).dir == "/home/me/app");

        click(&mut app, "Create");
        assert!(form(&app).checking, "the host says whether it is there");
        let _ = app.update(Message::Project(ProjectMsg::Checked(Ok("/home/me/app".into()))));
        assert!(app.dialog.is_none());
        let p = &app.core.state().projects[0];
        assert_eq!((p.host.as_deref(), p.working_dir.to_str()), (Some("droplet"), Some("/home/me/app")));

        // Its connection stays while it does.
        let _ = app.open_connections(Vec::new(), None);
        send(&mut app, ConnectionsMsg::Remove(id));
        assert_eq!(hosts(&app), ["droplet"]);
        shot(&app, "in-use");
        let _ = app.update(Message::DialogCancel);

        // The header has room for all its buttons with their counts.
        let (project, pane) = (app.core.state().projects[0].id, *app.core.state().panes.keys().next().unwrap());
        for code in 1..=12 {
            app.inbox.push(pane, crate::notify::Notice::shell_exited(code), 0);
        }
        let _ = app.dispatch(Command::ArchiveProject(project));
        shot(&app, "full-header");
    }

    #[test]
    fn a_folder_that_cannot_be_listed_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let _ = app.project_on("droplet".into(), ProjectForm::default());
        let failed = |path: &str, why: &str| {
            let result = Err(why.to_owned());
            Message::Project(ProjectMsg::Listed { host: "droplet".into(), path: path.into(), result })
        };
        let _ = app.update(failed("~", "Could not connect to droplet: no route to it"));
        assert!(shows(&app, "Try again"));
        shot(&app, "browse-failed");
        click(&mut app, "Try again");
        list(&mut app, "~", "/home/me", &["app"]);
        // One typed that isn't there: the list stays.
        let _ = app.update(Message::Project(ProjectMsg::Path("/nope".into())));
        let _ = app.update(Message::Project(ProjectMsg::GoToPath));
        let _ = app.update(failed("/nope", "/nope does not exist"));
        assert!(shows(&app, "/nope does not exist") && shows(&app, "app"));
        // One typed and not gone to yet is meant, not the one still listed.
        let _ = app.update(Message::Project(ProjectMsg::Path("/srv/app".into())));
        click(&mut app, "Choose this folder");
        assert!(form(&app).browser.is_some() && form(&app).dir.is_empty());
        list(&mut app, "/srv/app", "/srv/app", &["src"]);
        click(&mut app, "Choose this folder");
        assert_eq!((form(&app).dir.as_str(), form(&app).name.as_str()), ("/srv/app", "app"));
        shot(&app, "browse-typo");
    }

    #[test]
    fn a_connection_is_added_for_a_new_project() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(dir.path());
        let _ = app.update(Message::NewProject);
        let _ = app.update(Message::Project(ProjectMsg::Name("mine".into())));
        shot(&app, "new-project");
        let back = form(&app).clone();
        let _ = app.open_connections(Vec::new(), Some(back.clone()));
        click(&mut app, "Back");
        assert_eq!((form(&app).name.as_str(), form(&app).host.as_deref()), ("mine", None));

        let _ = app.open_connections(vec!["droplet".into()], Some(back));
        click(&mut app, "droplet");
        assert_eq!((form(&app).name.as_str(), form(&app).host.as_deref()), ("mine", Some("droplet")));
        assert!(form(&app).browser.is_some());
        let _ = app.update(Message::DialogCancel);
        // Another computer has other folders.
        let _ = app.update(Message::Project(ProjectMsg::Dir("/srv/app".into())));
        let _ = app.update(Message::Project(ProjectMsg::Computer(Computer::Here)));
        assert_eq!((form(&app).host.as_deref(), form(&app).dir.as_str()), (None, ""));
    }
}
