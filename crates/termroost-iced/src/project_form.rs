//! The dialog for a new project, and for changing one: its name, the
//! computer and folder it is in, and its shell. A folder on another computer
//! is picked in the dialog itself, from what that computer lists; this
//! computer's in the system's own window.

use std::path::{Path, PathBuf};

use iced::widget::{button, column, container, operation, pick_list, row, space, text};
use iced::{Alignment, Element, Length, Task};
use termroost_core::files::FolderList;
use termroost_core::remote::RemoteStatus;
use termroost_core::session::shell;
use termroost_core::{Command, ProjectId, SshConnection};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message, expand_home};
use crate::dialogs::DialogParts;
use crate::icons::{Icon, icon};
use crate::sidebar::muted_text;
use crate::theme::{self, TEXT, Tone};
use crate::ui::{self, field};

/// How tall the list of folders is, whatever is in it.
const LIST_HEIGHT: f32 = 300.0;

/// State of the project dialog.
#[derive(Clone, Debug, Default)]
pub struct ProjectForm {
    /// The project being changed; `None`: a new one.
    pub editing: Option<ProjectId>,
    pub name: String,
    pub dir: String,
    pub shell: String,
    /// The SSH host the project is on (`None`: this computer).
    pub host: Option<String>,
    /// The host is being asked whether the folder is there.
    pub checking: bool,
    pub error: Option<String>,
    /// Picking the folder on the host, shown in place of the form.
    pub browser: Option<FolderBrowser>,
}

/// Picking a folder on an SSH host.
#[derive(Clone, Debug, Default)]
pub struct FolderBrowser {
    /// The folder shown, or the path typed over it.
    path: String,
    /// What the host listed last.
    listed: Option<FolderList>,
    /// The folder it is asked for now.
    reading: Option<PathBuf>,
    error: Option<String>,
    /// Show folders its system hides, too.
    hidden: bool,
}

#[derive(Clone, Debug)]
pub enum ProjectMsg {
    Name(String),
    Dir(String),
    Shell(String),
    Computer(Computer),
    /// The host said where the folder is, or why not.
    Checked(Result<PathBuf, String>),
    /// Pick the folder instead of typing it.
    Browse,
    /// The system's window closed, with a folder of this computer.
    Picked(Option<PathBuf>),
    /// In the folder browser: a path is typed, or submitted.
    Path(String),
    GoToPath,
    GoTo(PathBuf),
    Listed {
        host: String,
        path: PathBuf,
        result: Result<FolderList, String>,
    },
    Hidden(bool),
    /// Take the folder shown.
    Choose,
}

impl ProjectMsg {
    /// Whether the log may show it: not what folders people have.
    pub fn loggable(&self) -> bool {
        !matches!(self, ProjectMsg::Listed { .. })
    }
}

/// A choice of the Computer dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Computer {
    Here,
    /// The one a connection is to.
    There {
        label: String,
        host: String,
    },
    /// Add a connection, then come back with it.
    Add,
}

impl Computer {
    fn of(c: &SshConnection) -> Computer {
        Computer::There { label: c.label().to_owned(), host: c.host.clone() }
    }
}

impl std::fmt::Display for Computer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Computer::Here => f.write_str("This computer"),
            Computer::There { label, host } if label == host => f.write_str(host),
            Computer::There { label, host } => write!(f, "{label} ({host})"),
            Computer::Add => f.write_str("Add connection…"),
        }
    }
}

fn msg(m: ProjectMsg) -> Message {
    Message::Project(m)
}

impl App {
    fn project_form(&mut self) -> Option<&mut ProjectForm> {
        match &mut self.dialog {
            Some(Dialog::Project(f)) => Some(f),
            _ => None,
        }
    }

    fn folder_browser(&mut self) -> Option<&mut FolderBrowser> {
        self.project_form()?.browser.as_mut()
    }

    /// Shows the dialog for a new project, on this computer unless told otherwise.
    pub(crate) fn new_project(&mut self) -> Task<Message> {
        self.dialog = Some(Dialog::Project(Box::default()));
        operation::focus(DIALOG_FIRST_INPUT)
    }

    /// Shows the dialog for a project on `host`, with what `form` had, and
    /// picks its folder there first.
    pub(crate) fn project_on(&mut self, host: String, form: ProjectForm) -> Task<Message> {
        self.dialog = Some(Dialog::Project(Box::new(ProjectForm { host: Some(host), error: None, ..form })));
        self.browse_host()
    }

    pub(crate) fn edit_project(&mut self, id: ProjectId) -> Task<Message> {
        let Some(p) = self.core.state().project(id) else { return Task::none() };
        self.dialog = Some(Dialog::Project(Box::new(ProjectForm {
            editing: Some(id),
            name: p.name.clone(),
            dir: p.working_dir.display().to_string(),
            shell: p.shell.clone().unwrap_or_default(),
            host: p.host.clone(),
            ..ProjectForm::default()
        })));
        operation::focus(DIALOG_FIRST_INPUT)
    }

    pub(crate) fn update_project_form(&mut self, m: ProjectMsg) -> Task<Message> {
        let Some(f) = self.project_form() else { return Task::none() };
        match m {
            ProjectMsg::Name(v) => f.name = v,
            ProjectMsg::Dir(v) => f.dir = v,
            ProjectMsg::Shell(v) => f.shell = v,
            // A project stays on the computer it was made on.
            ProjectMsg::Computer(_) if f.editing.is_some() || f.checking => {}
            ProjectMsg::Computer(Computer::Add) => {
                let form = f.clone();
                return self.open_connections(termroost_core::remote::ssh_config_hosts(), Some(form));
            }
            ProjectMsg::Computer(picked) => {
                let host = match picked {
                    Computer::There { host, .. } => Some(host),
                    _ => None,
                };
                if f.host != host {
                    f.host = host;
                    // A folder of another computer.
                    f.dir.clear();
                    f.error = None;
                }
            }
            ProjectMsg::Checked(result) => {
                // Unless it was closed, and maybe opened again, meanwhile.
                if !std::mem::take(&mut f.checking) {
                    return Task::none();
                }
                match result {
                    Ok(path) => {
                        let form = std::mem::take(f);
                        self.dialog = None;
                        return self.save_project(form, path);
                    }
                    Err(e) => f.error = Some(e),
                }
            }
            ProjectMsg::Browse if f.host.is_some() => return self.browse_host(),
            ProjectMsg::Browse => return browse_here(&f.dir),
            ProjectMsg::Picked(path) => {
                if let Some(path) = path.filter(|_| f.host.is_none()) {
                    f.take_folder(&path);
                }
            }
            ProjectMsg::Path(v) => {
                if let Some(b) = &mut f.browser {
                    b.path = v;
                }
            }
            ProjectMsg::GoToPath => {
                let typed = f.browser.as_ref().map(|b| b.path.trim().to_owned()).unwrap_or_default();
                return self.list_folder(if typed.is_empty() { "~".into() } else { typed.into() });
            }
            ProjectMsg::GoTo(path) => return self.list_folder(path),
            ProjectMsg::Listed { host, path, result } => {
                let asked = f.host.as_ref() == Some(&host);
                let Some(b) = f.browser.as_mut().filter(|b| asked && b.reading.as_ref() == Some(&path)) else {
                    return Task::none();
                };
                b.reading = None;
                match result {
                    Ok(list) => {
                        b.path = list.dir.display().to_string();
                        b.listed = Some(list);
                        // From its top, not where the one before was scrolled to.
                        return operation::snap_to(FOLDER_LIST, operation::RelativeOffset::START);
                    }
                    Err(e) => b.error = Some(e),
                }
            }
            ProjectMsg::Hidden(on) => {
                if let Some(b) = &mut f.browser {
                    b.hidden = on;
                }
            }
            ProjectMsg::Choose => {
                let Some(b) = f.browser.as_ref().filter(|b| b.reading.is_none()) else { return Task::none() };
                let Some(list) = &b.listed else { return Task::none() };
                let dir = list.dir.clone();
                // Another one is typed, and not shown yet: that one is meant.
                if b.path.trim() != dir.display().to_string() {
                    return self.update_project_form(ProjectMsg::GoToPath);
                }
                f.browser = None;
                f.take_folder(&dir);
                return operation::focus(DIALOG_FIRST_INPUT);
            }
        }
        Task::none()
    }

    /// Picks the folder on the form's host, from the one typed so far.
    fn browse_host(&mut self) -> Task<Message> {
        let Some(f) = self.project_form() else { return Task::none() };
        let start = if f.dir.trim().is_empty() { "~".to_owned() } else { f.dir.trim().to_owned() };
        f.error = None;
        f.browser = Some(FolderBrowser { path: start.clone(), ..FolderBrowser::default() });
        self.list_folder(start.into())
    }

    /// Asks the host for the folders in `path`, on a thread: it may have to
    /// be connected to first.
    fn list_folder(&mut self, path: PathBuf) -> Task<Message> {
        let Some(host) = self.project_form().and_then(|f| f.host.clone()) else { return Task::none() };
        let Some(b) = self.folder_browser() else { return Task::none() };
        b.reading = Some(path.clone());
        b.error = None;
        let machine = self.core.machine(Some(&host));
        let (tx, rx) = async_channel::bounded(1);
        let asked = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(machine.browse(&asked));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|e| Err(e.to_string())) }, move |result| {
            msg(ProjectMsg::Listed { host: host.clone(), path: path.clone(), result })
        })
    }

    /// The form's host can be connected to now, which it couldn't be: goes
    /// on where that stopped it. Returns the host, if that connects to it.
    pub(crate) fn resume_project_form(&mut self) -> (Option<String>, Task<Message>) {
        let Some(f) = self.project_form() else { return (None, Task::none()) };
        f.error = None;
        match &f.browser {
            Some(b) if b.error.is_some() => (f.host.clone(), self.update_project_form(ProjectMsg::GoToPath)),
            _ => (None, Task::none()),
        }
    }

    /// Takes the folder picked, or checks the form and makes its project.
    pub(crate) fn submit_project(&mut self, mut form: Box<ProjectForm>) -> Task<Message> {
        if form.checking || form.browser.is_some() {
            let picking = form.browser.is_some();
            self.dialog = Some(Dialog::Project(form));
            return if picking { self.update_project_form(ProjectMsg::Choose) } else { Task::none() };
        }
        let dir = form.dir.trim().to_owned();
        let path = expand_home(&dir);
        let problem = if form.name.trim().is_empty() {
            Some("Give the project a name.")
        } else if dir.is_empty() {
            Some("Choose a working directory.")
        } else if form.host.is_none() && !path.is_dir() {
            Some("That directory does not exist.")
        } else {
            None
        };
        form.error = problem.map(str::to_owned);
        if problem.is_some() {
            self.dialog = Some(Dialog::Project(form));
            return Task::none();
        }
        let Some(host) = form.host.clone() else { return self.save_project(*form, path) };
        // The host says whether the folder is there (`~` is its home there).
        form.checking = true;
        self.dialog = Some(Dialog::Project(form));
        let machine = self.core.machine(Some(&host));
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(machine.resolve_dir(Path::new(&dir)));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("checking stopped".into())) }, |result| {
            msg(ProjectMsg::Checked(result))
        })
    }

    /// Creates the form's project in `path`, or saves the one it changes.
    fn save_project(&mut self, form: ProjectForm, path: PathBuf) -> Task<Message> {
        let ProjectForm { editing, name, shell, host, .. } = form;
        let shell = Some(shell).filter(|s| !s.trim().is_empty());
        match editing {
            None => {
                self.dispatch(Command::CreateProject { name, working_dir: path, shell, host });
                self.after_select()
            }
            Some(project) => {
                self.dispatch(Command::RenameProject { project, name });
                self.dispatch(Command::SetProjectDir { project, working_dir: path });
                self.dispatch(Command::SetProjectShell { project, shell });
                Task::none()
            }
        }
    }

    /// What `host` is called: its connection's name, else the host itself.
    pub(crate) fn host_label<'a>(&'a self, host: &'a str) -> &'a str {
        self.core.state().connection_to(host).map_or(host, SshConnection::label)
    }

    pub(crate) fn view_project_form<'a>(&'a self, f: &'a ProjectForm) -> DialogParts<'a> {
        if let (Some(b), Some(host)) = (&f.browser, &f.host) {
            return self.view_folder_browser(b, host);
        }
        let s = self.core.state();
        let remote = f.host.is_some();
        let default_shell = if remote {
            "the login shell there".to_owned()
        } else {
            s.settings.default_shell.clone().unwrap_or_else(|| {
                let sh = shell::default_shell();
                std::iter::once(sh.program).chain(sh.args).collect::<Vec<_>>().join(" ")
            })
        };
        let picked = match &f.host {
            None => Computer::Here,
            Some(host) => s
                .connection_to(host)
                .map_or_else(|| Computer::There { label: host.clone(), host: host.clone() }, Computer::of),
        };
        // A project stays on the computer it was made on.
        let computer: Element<'_, Message> = if f.editing.is_some() {
            text(picked.to_string()).size(TEXT).into()
        } else {
            let choices: Vec<Computer> = std::iter::once(Computer::Here)
                .chain(s.connections.iter().map(Computer::of))
                .chain([Computer::Add])
                .collect();
            pick_list(choices, Some(picked), |c| msg(ProjectMsg::Computer(c)))
                .text_size(TEXT)
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::dropdown)
                .menu_style(theme::dropdown_menu)
                .into()
        };
        let mut col = column![
            field(
                "Name",
                ui::input("my-service", &f.name)
                    .id(DIALOG_FIRST_INPUT)
                    .on_input(|v| msg(ProjectMsg::Name(v)))
                    .on_submit(Message::DialogSubmit),
            ),
            field("Computer", computer),
            field(
                "Working directory",
                row![
                    ui::input(if remote { "~/project, or /srv/project" } else { "/path/to/project" }, &f.dir)
                        .on_input(|v| msg(ProjectMsg::Dir(v)))
                        .on_submit(Message::DialogSubmit),
                    ui::secondary("Browse…").on_press_maybe((!f.checking).then(|| msg(ProjectMsg::Browse))),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ),
            field(
                "Shell (optional)",
                row![
                    ui::input(&format!("default: {default_shell}"), &f.shell)
                        .on_input(|v| msg(ProjectMsg::Shell(v)))
                        .on_submit(Message::DialogSubmit),
                ]
                // Empty means "the default", so nothing is shown as picked.
                // This computer's shells are no use on another.
                .push(
                    (!remote).then(|| self.shell_picker(&f.shell, "", |o| msg(ProjectMsg::Shell(o.command)))).flatten()
                )
                .spacing(8)
                .align_y(Alignment::Center),
            ),
        ]
        .spacing(16);
        if let Some(host) = f.host.as_deref().filter(|_| f.checking) {
            col = col.push(muted_text(self.asking(host)));
        }
        let mut builds = false;
        if let Some(e) = &f.error {
            col = col.push(match f.host.as_deref().and_then(|host| self.missing_helper(host)) {
                Some(missing) => {
                    builds = self.helpers.has_terminal();
                    missing
                }
                None => ui::note_text(Tone::Danger, e),
            });
        }
        let title = if f.editing.is_some() { "Edit project" } else { "New project" };
        let confirm = if f.editing.is_some() { "Save" } else { "Create" };
        DialogParts::new(title, col)
            .with_build(builds)
            .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
            .button(ui::primary(confirm).on_press_maybe((!f.checking).then_some(Message::DialogSubmit)))
    }

    /// What asking `host` something waits for now.
    fn asking(&self, host: &str) -> String {
        let label = self.host_label(host);
        match self.core.remote_status(host) {
            RemoteStatus::Connected => format!("Asking {label}…"),
            RemoteStatus::Copying => format!("Copying Terminal Rooster's helper to {label}…"),
            _ => format!("Connecting to {label}…"),
        }
    }

    /// The folders of a host, to go into one and take it.
    fn view_folder_browser<'a>(&'a self, b: &'a FolderBrowser, host: &'a str) -> DialogParts<'a> {
        let go = |label, to: Option<PathBuf>| {
            ui::small(label, theme::button_secondary).on_press_maybe(to.map(|to| msg(ProjectMsg::GoTo(to))))
        };
        let up = b.listed.as_ref().and_then(|l| l.parent.clone());
        let bar = row![
            go("Up", up),
            go("Home", b.listed.is_some().then(|| "~".into())),
            space::horizontal(),
            ui::check(b.hidden).label("Hidden folders").on_toggle(|on| msg(ProjectMsg::Hidden(on))),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let path = ui::input("/srv/project", &b.path)
            .id(DIALOG_FIRST_INPUT)
            .on_input(|v| msg(ProjectMsg::Path(v)))
            .on_submit(msg(ProjectMsg::GoToPath));

        let said = |line: String| container(muted_text(line)).padding([10, 12]).into();
        let list: Element<'_, Message> = match &b.listed {
            None if b.reading.is_some() => said(self.asking(host)),
            None => space().into(),
            Some(list) => {
                let shown = || list.folders.iter().filter(|f| b.hidden || !f.hidden);
                let folder = |f: &'a termroost_core::files::SubFolder| -> Element<'a, Message> {
                    let name = text(&f.name).size(TEXT).wrapping(text::Wrapping::None);
                    button(row![icon(Icon::Folder, 14.0, theme::muted), name].spacing(8).align_y(Alignment::Center))
                        .width(Length::Fill)
                        .padding([5, 10])
                        .style(theme::row_button)
                        .on_press(msg(ProjectMsg::GoTo(f.path.clone())))
                        .into()
                };
                if shown().next().is_none() {
                    said("No folders in here.".to_owned())
                } else {
                    let rows = column(shown().map(folder)).padding(4);
                    ui::scroll(rows).id(FOLDER_LIST).width(Length::Fill).height(Length::Fill).into()
                }
            }
        };
        let list = container(list).width(Length::Fill).height(LIST_HEIGHT).style(theme::list_box);
        let mut col = column![path, bar].spacing(10);
        // Why there is no list, in its place; or that what was typed isn't
        // there, over the one that is.
        let mut builds = false;
        if let Some(e) = &b.error {
            let missing = self.missing_helper(host);
            builds = missing.is_some() && self.helpers.has_terminal();
            col = col.push(missing.unwrap_or_else(|| {
                let again = b
                    .listed
                    .is_none()
                    .then(|| ui::small("Try again", theme::button_secondary).on_press(msg(ProjectMsg::GoToPath)));
                let note = container(ui::note_text(Tone::Danger, e)).width(Length::Fill);
                row![note].push(again).spacing(8).align_y(Alignment::Center).into()
            }));
        }
        if b.listed.is_some() || b.error.is_none() {
            col = col.push(list);
        }
        let ready = b.listed.is_some() && b.reading.is_none();
        DialogParts::new(format!("Folder on {}", self.host_label(host)), col)
            .with_build(builds)
            .button(ui::secondary("Back").on_press(Message::DialogCancel))
            .button(ui::primary("Choose this folder").on_press_maybe(ready.then(|| msg(ProjectMsg::Choose))))
    }
}

/// The scrolled list of folders.
const FOLDER_LIST: &str = "folder-list";

impl ProjectForm {
    /// Puts `dir` in, which was picked.
    fn take_folder(&mut self, dir: &Path) {
        self.dir = dir.display().to_string();
        fill_name_from_dir(&mut self.name, &self.dir);
    }
}

/// Picks a folder of this computer in the system's window, from `dir`.
fn browse_here(dir: &str) -> Task<Message> {
    let start = match dir {
        "" => directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()),
        dir => Some(PathBuf::from(dir)),
    };
    Task::perform(
        async move {
            let mut dlg = rfd::AsyncFileDialog::new().set_title("Project working directory");
            if let Some(start) = start {
                dlg = dlg.set_directory(start);
            }
            dlg.pick_folder().await.map(|h| h.path().to_path_buf())
        },
        |path| msg(ProjectMsg::Picked(path)),
    )
}

/// Suggests the folder name as project name while the name is still empty.
fn fill_name_from_dir(name: &mut String, dir: &str) {
    if name.trim().is_empty()
        && let Some(base) = PathBuf::from(dir.trim_end_matches(['/', '\\'])).file_name()
    {
        *name = base.to_string_lossy().into_owned();
    }
}
