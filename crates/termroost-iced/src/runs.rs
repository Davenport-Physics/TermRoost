//! Running commands: the right panel's Run tab lists the commands a
//! project keeps and the configurations of the session folder's
//! `.vscode/launch.json`; each runs in a session of its own (see
//! `termroost_core::run`), which looks like one in the sessions list and in
//! its terminal's bar.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use iced::widget::{Column, column, container, pick_list, row, space, text, tooltip};
use iced::{Alignment, Element, Length, Task};
use termroost_core::run::{self, ChoiceOption, Options, Runnable, Source};
use termroost_core::{Command, Outcome, PaneId, ProjectId, ReloadState, RunCommandId, RunSpec, TabId};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message};
use crate::context_menu::context_menu;
use crate::dialogs::DialogParts;
use crate::icons::{Icon, icon};
use crate::sidebar::{menu, muted_text};
use crate::theme::{self, TEXT, Tone};
use crate::ui::{self, ICON_BUTTON_WIDTH, icon_button, tip};

/// What a folder's launch.json lists, or why it can't be read; `None` when
/// there is none.
type LaunchJson = Option<Result<Vec<Runnable>, String>>;

/// What the Run tab has read and listed.
#[derive(Default)]
pub struct Runs {
    /// Each folder's launch.json, as last read.
    launch: HashMap<PathBuf, LaunchJson>,
    /// The folders whose launch.json is being read, and whether it is to be
    /// read again after that: it may have changed since.
    launch_reads: HashMap<PathBuf, bool>,
    /// What was listed to choose from, by project and choice.
    listed: HashMap<(ProjectId, String), Listing>,
    /// The own command whose menu is open.
    pub menu: Option<RunCommandId>,
    /// The project and folder the Run tab showed last; `None` while hidden.
    place: Option<(ProjectId, PathBuf)>,
}

/// What a choice's lister found.
#[derive(Clone, Debug)]
enum Listing {
    Reading,
    Found(Vec<ChoiceOption>),
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum RunsMsg {
    /// Read the folder's launch.json again.
    Refresh,
    /// What the launch.json of a folder says.
    LaunchRead(PathBuf, LaunchJson),
    /// Run the command with this key (see [`RunSpec::key`]).
    Run(String),
    Stop(PaneId),
    /// A choice was made: its key, and the value.
    Pick(String, String),
    /// List what a choice offers again.
    List(String),
    Listed(ProjectId, String, Result<Vec<ChoiceOption>, String>),
    /// Open the menu of an own command (`None`: close it).
    Menu(Option<RunCommandId>),
    Add,
    Edit(RunCommandId),
    Delete(RunCommandId),
    DialogName(String),
    DialogLine(String),
    DialogFolder(String),
}

impl RunsMsg {
    /// Whether the message can be logged: not the text of a command, which
    /// may hold a password.
    pub fn loggable(&self) -> bool {
        !matches!(self, RunsMsg::DialogLine(_) | RunsMsg::Pick(..) | RunsMsg::LaunchRead(..))
    }
}

/// The dialog that adds a command or changes one.
#[derive(Clone, Debug)]
pub struct CommandForm {
    pub editing: Option<RunCommandId>,
    pub name: String,
    pub line: String,
    pub folder: String,
}

/// How a command's run stands, for showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Reloading,
    ReloadFailed,
    Stopping,
    Stopped,
    Done,
    Failed(i32),
}

impl RunState {
    pub fn label(self) -> String {
        match self {
            RunState::Running => "Running".into(),
            RunState::Reloading => "Reloading…".into(),
            RunState::ReloadFailed => "Reload failed".into(),
            RunState::Stopping => "Stopping…".into(),
            RunState::Stopped => "Stopped".into(),
            RunState::Done => "Done".into(),
            RunState::Failed(code) => format!("Exited {code}"),
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            RunState::Running | RunState::Reloading => Tone::Accent,
            RunState::ReloadFailed | RunState::Failed(_) => Tone::Danger,
            RunState::Stopping | RunState::Stopped | RunState::Done => Tone::Neutral,
        }
    }

    pub fn running(self) -> bool {
        matches!(self, RunState::Running | RunState::Reloading | RunState::ReloadFailed | RunState::Stopping)
    }
}

/// Exit codes that mean it was stopped (Ctrl+C), not that it failed.
fn interrupted(code: i32) -> bool {
    code == 130 || code == 0xC000_013A_u32 as i32
}

impl App {
    /// How the command `pane` runs stands; `None` for a pane that runs none.
    pub(crate) fn run_state(&self, pane: PaneId) -> Option<RunState> {
        self.core.state().pane(pane)?.run.as_ref()?;
        let status = self.core.run_status(pane).unwrap_or_default();
        let Some(handle) = self.core.terminal(pane) else { return Some(RunState::Stopped) };
        if handle.is_running() {
            return Some(match status.reload {
                _ if status.stopped => RunState::Stopping,
                Some(ReloadState::Reloading) => RunState::Reloading,
                Some(ReloadState::Failed) => RunState::ReloadFailed,
                _ => RunState::Running,
            });
        }
        Some(match handle.exit_status().flatten() {
            _ if status.stopped => RunState::Stopped,
            Some(0) => RunState::Done,
            Some(code) if !interrupted(code) => RunState::Failed(code),
            _ => RunState::Stopped,
        })
    }

    /// The selected project, its session on screen and that session's
    /// folder: where commands run from.
    fn run_place(&self) -> Option<(ProjectId, TabId, PathBuf)> {
        let s = self.core.state();
        let tab = s.active_tab()?;
        Some((tab.project, tab.id, s.tab_working_dir(tab)))
    }

    /// The session of `project` that runs the command `key` in `folder`.
    fn run_session(&self, project: ProjectId, folder: &Path, key: &str) -> Option<(TabId, PaneId)> {
        let s = self.core.state();
        s.tabs_of(project).filter(|t| s.tab_working_dir(t) == folder).find_map(|t| {
            let runs_it = |p: &PaneId| s.pane(*p).and_then(|p| p.run.as_ref()).is_some_and(|r| r.key == key);
            let pane = t.layout.panes().into_iter().find(runs_it)?;
            Some((t.id, pane))
        })
    }

    /// What a choice of the project's was set to.
    fn picked(&self, project: ProjectId, key: &str) -> Option<&String> {
        self.prefs.run_choices.get(&project)?.get(key)
    }

    /// Reads what the Run tab lists when it comes on screen, or another
    /// project or folder does under it.
    pub(crate) fn follow_run_place(&mut self) -> Task<Message> {
        let place = self.run_tab_shown().then(|| self.run_place()).flatten().map(|(p, _, f)| (p, f));
        if place == self.runs.place {
            return Task::none();
        }
        self.runs.place = place;
        Task::batch([self.read_launch_json(false), self.list_choices(false)])
    }

    /// Reads the launch.json of the folder commands run from, if it wasn't
    /// read yet (or `again`), while the Run tab shows. On a thread: what was
    /// read before shows until then.
    pub(crate) fn read_launch_json(&mut self, again: bool) -> Task<Message> {
        if !self.run_tab_shown() {
            return Task::none();
        }
        let Some((project, _, folder)) = self.run_place() else { return Task::none() };
        // A folder on another computer isn't read here.
        if self.core.state().project(project).is_some_and(|p| p.host.is_some())
            || (!again && self.runs.launch.contains_key(&folder))
        {
            return Task::none();
        }
        if let Some(once_more) = self.runs.launch_reads.get_mut(&folder) {
            *once_more |= again;
            return Task::none();
        }
        self.read_launch_json_of(folder)
    }

    fn read_launch_json_of(&mut self, folder: PathBuf) -> Task<Message> {
        self.runs.launch_reads.insert(folder.clone(), false);
        let (tx, rx) = async_channel::bounded(1);
        let dir = folder.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(run::vscode::read(&dir));
        });
        Task::perform(
            async move { rx.recv().await.unwrap_or_else(|_| Some(Err("reading it stopped".into()))) },
            move |read| Message::Runs(RunsMsg::LaunchRead(folder.clone(), read)),
        )
    }

    fn run_tab_shown(&self) -> bool {
        self.prefs.panel_open && self.shown_side_tab() == crate::side_panel::SideTab::Run
    }

    /// The commands the Run tab lists, the project's own first.
    fn runnables(&self, project: ProjectId, folder: &Path) -> Vec<Runnable> {
        let own = self.core.state().commands_of(project).map(|c| run::own(c, folder));
        let launch = self.runs.launch.get(folder).and_then(|l| l.as_ref()).and_then(|l| l.as_ref().ok());
        own.chain(launch.into_iter().flatten().cloned()).collect()
    }

    pub(crate) fn update_runs(&mut self, msg: RunsMsg) -> Task<Message> {
        match msg {
            RunsMsg::Refresh => {
                return Task::batch([self.read_launch_json(true), self.list_choices(true)]);
            }
            RunsMsg::LaunchRead(folder, read) => {
                let once_more = self.runs.launch_reads.remove(&folder) == Some(true);
                self.runs.launch.insert(folder.clone(), read);
                if once_more {
                    return self.read_launch_json_of(folder);
                }
                // Its commands may have something to choose.
                return self.list_choices(false);
            }
            RunsMsg::Run(key) => return self.run_command(&key),
            RunsMsg::Stop(pane) => {
                self.dispatch(Command::StopRun(pane));
            }
            RunsMsg::Pick(key, value) => {
                if let Some(project) = self.core.state().selected_project {
                    self.prefs.run_choices.entry(project).or_default().insert(key, value);
                    self.mark_prefs();
                }
            }
            RunsMsg::List(key) => {
                if let Some(project) = self.core.state().selected_project {
                    self.runs.listed.remove(&(project, key));
                }
                return self.list_choices(false);
            }
            RunsMsg::Listed(project, key, found) => {
                let listing = match found {
                    Ok(options) => Listing::Found(options),
                    Err(e) => Listing::Failed(e),
                };
                self.runs.listed.insert((project, key), listing);
            }
            RunsMsg::Menu(menu) => {
                // The ⋯ button that opened it closes it.
                self.runs.menu = if menu.is_some() && menu == self.runs.menu { None } else { menu };
            }
            RunsMsg::Add => {
                self.dialog = Some(Dialog::Command(Box::new(CommandForm {
                    editing: None,
                    name: String::new(),
                    line: String::new(),
                    folder: String::new(),
                })));
                return iced::widget::operation::focus(DIALOG_FIRST_INPUT);
            }
            RunsMsg::Edit(id) => {
                self.runs.menu = None;
                if let Some(c) = self.core.state().command(id) {
                    self.dialog = Some(Dialog::Command(Box::new(CommandForm {
                        editing: Some(id),
                        name: c.name.clone(),
                        line: c.line.clone(),
                        folder: c.folder.as_ref().map(|f| f.display().to_string()).unwrap_or_default(),
                    })));
                    return iced::widget::operation::focus(DIALOG_FIRST_INPUT);
                }
            }
            RunsMsg::Delete(id) => {
                self.runs.menu = None;
                self.dispatch(Command::DeleteCommand(id));
            }
            RunsMsg::DialogName(v) => self.command_form(|f| f.name = v),
            RunsMsg::DialogLine(v) => self.command_form(|f| f.line = v),
            RunsMsg::DialogFolder(v) => self.command_form(|f| f.folder = v),
        }
        Task::none()
    }

    fn command_form(&mut self, change: impl FnOnce(&mut CommandForm)) {
        if let Some(Dialog::Command(form)) = &mut self.dialog {
            change(form);
        }
    }

    /// Saves the command the dialog adds or changes. Keeps the dialog open,
    /// saying why, when it can't.
    pub(crate) fn submit_command(&mut self, form: Box<CommandForm>) -> Task<Message> {
        let Some(project) = self.core.state().selected_project else { return Task::none() };
        let folder = Some(PathBuf::from(form.folder.trim())).filter(|f| !f.as_os_str().is_empty());
        let (name, line) = (form.name.clone(), form.line.clone());
        let cmd = match form.editing {
            Some(command) => Command::EditCommand { command, name, line, folder },
            None => Command::CreateCommand { project, name, line, folder },
        };
        match self.core.dispatch(cmd) {
            Ok(_) => self.focus_active(),
            Err(e) => {
                self.dialog = Some(Dialog::Command(form));
                self.error = Some(e.to_string());
                Task::none()
            }
        }
    }

    /// Runs the command with this key from the session on screen, in its
    /// session, which then shows.
    fn run_command(&mut self, key: &str) -> Task<Message> {
        let Some((project, tab, folder)) = self.run_place() else { return Task::none() };
        let Some(runnable) = self.runnables(project, &folder).into_iter().find(|r| run_key(r) == Some(key)) else {
            return Task::none();
        };
        let spec = match &runnable.plan {
            Ok(plan) => plan.resolve(|k| self.picked(project, k).cloned()),
            Err(why) => Err(why.clone()),
        };
        let spec = match spec {
            Ok(spec) => spec,
            Err(e) => {
                self.error = Some(format!("Can't run {}: {e}.", runnable.name));
                return Task::none();
            }
        };
        tracing::info!(%project, key, "running a command");
        if let Some(Outcome::Tab(_)) = self.dispatch(Command::Run { project, from: Some(tab), spec: Box::new(spec) }) {
            return self.after_select();
        }
        Task::none()
    }

    /// Lists what the choices of the commands shown offer, those not listed
    /// yet (or all, `again`), each on a thread.
    pub(crate) fn list_choices(&mut self, again: bool) -> Task<Message> {
        if !self.run_tab_shown() {
            return Task::none();
        }
        let Some((project, _, folder)) = self.run_place() else { return Task::none() };
        let mut tasks = Vec::new();
        let mut seen = Vec::new();
        for runnable in self.runnables(project, &folder) {
            let Ok(plan) = &runnable.plan else { continue };
            for choice in &plan.choices {
                let Options::Listed(lister) = &choice.options else { continue };
                let at = (project, choice.key.clone());
                if seen.contains(&choice.key)
                    || (!again && self.runs.listed.contains_key(&at))
                    || matches!(self.runs.listed.get(&at), Some(Listing::Reading))
                {
                    continue;
                }
                seen.push(choice.key.clone());
                self.runs.listed.insert(at, Listing::Reading);
                let (lister, shell, cwd, key) =
                    (lister.clone(), self.core.project_shell(project), plan.spec.cwd.clone(), choice.key.clone());
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let cwd = if cwd.is_dir() { cwd } else { std::env::temp_dir() };
                    let _ = tx.send_blocking(run::list(&lister, &shell, &cwd));
                });
                tasks.push(Task::perform(
                    async move { rx.recv().await.unwrap_or_else(|_| Err("listing stopped".into())) },
                    move |found| Message::Runs(RunsMsg::Listed(project, key.clone(), found)),
                ));
            }
        }
        Task::batch(tasks)
    }

    /// The Run tab of the right panel.
    pub(crate) fn view_runs(&self) -> Element<'_, Message> {
        let s = self.core.state();
        let Some((project, _, folder)) = self.run_place() else { return muted_text("No session.").into() };
        if s.project(project).is_some_and(|p| p.host.is_some()) {
            return muted_text("Only for projects on this computer, for now.").into();
        }
        let runnables = self.runnables(project, &folder);
        let mut list = Column::new().spacing(14);

        // What has to be chosen, once for all the commands that need it.
        let mut choices: Vec<run::Choice> = Vec::new();
        for c in runnables.iter().filter_map(|r| r.plan.as_ref().ok()).flat_map(|p| &p.choices) {
            if !choices.iter().any(|x| x.key == c.key) {
                choices.push(c.clone());
            }
        }
        if !choices.is_empty() {
            list = list.push(column(choices.into_iter().map(|c| self.choice_row(project, c))).spacing(6));
        }

        let own: Vec<Runnable> = runnables.into_iter().filter(|r| matches!(r.source, Source::Own(_))).collect();
        let add = icon_button(Icon::Plus, Message::Runs(RunsMsg::Add), "New command");
        let mut section =
            column![row![ui::heading("Commands"), space::horizontal(), add].align_y(Alignment::Center)].spacing(6);
        if own.is_empty() {
            section = section.push(muted_text("None yet."));
        }
        for r in own {
            section = section.push(self.run_row(project, &folder, r));
        }
        list = list.push(section);

        match self.runs.launch.get(&folder) {
            Some(Some(Ok(configs))) => {
                let mut section = column![ui::heading("launch.json")].spacing(6);
                for r in configs {
                    section = section.push(self.run_row(project, &folder, r.clone()));
                }
                list = list.push(section);
            }
            Some(Some(Err(e))) => {
                list =
                    list.push(column![ui::heading("launch.json"), ui::note_text(Tone::Danger, e.clone())].spacing(6));
            }
            _ => {}
        }

        let refresh = icon_button(Icon::Refresh, Message::Runs(RunsMsg::Refresh), "Read launch.json again");
        let header = row![muted_text(crate::sidebar::short_dir(&folder, 36)), space::horizontal(), refresh]
            .spacing(6)
            .align_y(Alignment::Center);
        column![header, ui::scroll(list).height(Length::Fill)].spacing(10).into()
    }

    /// A choice's row: its name, and what to pick from (or type).
    fn choice_row<'a>(&'a self, project: ProjectId, choice: run::Choice) -> Element<'a, Message> {
        let key = choice.key.clone();
        let picked = self.picked(project, &key).cloned();
        let label = muted_text(choice.label.clone()).width(56);
        let pick = |options: Vec<ChoiceOption>| -> Element<'a, Message> {
            let shown = picked.clone().or_else(|| choice.default.clone()).map(|v| {
                options.iter().find(|o| o.value == v).cloned().unwrap_or(ChoiceOption { label: v.clone(), value: v })
            });
            let key = key.clone();
            pick_list(options.into_iter().map(Picked).collect::<Vec<_>>(), shown.map(Picked), move |p| {
                Message::Runs(RunsMsg::Pick(key.clone(), p.0.value))
            })
            .placeholder("Choose…")
            .text_size(12)
            .padding([3, 8])
            .width(Length::Fill)
            .style(theme::dropdown)
            .menu_style(theme::dropdown_menu)
            .into()
        };
        let control: Element<'a, Message> = match &choice.options {
            Options::Fixed(options) => pick(options.clone()),
            Options::Prompt => {
                let k = key.clone();
                ui::input(choice.default.as_deref().unwrap_or(""), picked.as_deref().unwrap_or(""))
                    .on_input(move |v| Message::Runs(RunsMsg::Pick(k.clone(), v)))
                    .size(12)
                    .padding([3, 8])
                    .into()
            }
            Options::Listed(_) => {
                let again = icon_button(Icon::Refresh, Message::Runs(RunsMsg::List(key.clone())), "Look again");
                let listing = self.runs.listed.get(&(project, key.clone()));
                let control: Element<'a, Message> = match listing {
                    Some(Listing::Found(options)) => pick(options.clone()),
                    Some(Listing::Failed(e)) => tip(
                        text("Can't list")
                            .size(12)
                            .style(|t: &iced::Theme| text::Style { color: Some(theme::tone_color(t, Tone::Danger)) }),
                        e.clone(),
                        tooltip::Position::Bottom,
                    ),
                    Some(Listing::Reading) | None => muted_text("Looking…").into(),
                };
                return row![label, container(control).width(Length::Fill), again]
                    .spacing(6)
                    .align_y(Alignment::Center)
                    .into();
            }
        };
        row![label, control].spacing(6).align_y(Alignment::Center).into()
    }

    /// A command's row: run, its name and line, how its run stands, stop.
    fn run_row<'a>(&'a self, project: ProjectId, folder: &Path, r: Runnable) -> Element<'a, Message> {
        let key = run_key(&r).map(str::to_owned);
        let session = key.as_deref().and_then(|k| self.run_session(project, folder, k));
        let state = session.and_then(|(_, pane)| self.run_state(pane));
        let play: Element<'a, Message> = match (&key, &r.plan) {
            (Some(k), Ok(_)) => {
                let label = if state.is_some_and(RunState::running) { "Run again" } else { "Run" };
                icon_button(Icon::Run, Message::Runs(RunsMsg::Run(k.clone())), label)
            }
            _ => container(icon(Icon::Run, 14.0, |t| theme::muted(t).scale_alpha(0.35))).padding(4).into(),
        };
        let runnable = r.plan.is_ok();
        let detail = match &r.plan {
            Ok(plan) => plan.spec.invocation.display(),
            Err(why) => why.clone(),
        };
        // One that can't run reads as such.
        let name = text(r.name.clone())
            .size(TEXT)
            .wrapping(text::Wrapping::WordOrGlyph)
            .style(move |t: &iced::Theme| text::Style { color: (!runnable).then(|| theme::muted(t)) });
        let detail = muted_text(detail).wrapping(text::Wrapping::WordOrGlyph);
        let mut body = column![name, detail].spacing(1).width(Length::Fill);
        if let Some((tab, _)) = session {
            body = body
                .push(ui::small("Show session", theme::button_ghost).padding([0, 0]).on_press(Message::SelectTab(tab)));
        }
        let mut line = row![play, body].spacing(6).align_y(Alignment::Start);
        if let Some(state) = state {
            line = line.push(ui::badge(state.label(), state.tone()));
        }
        if let (Some((_, pane)), Some(true)) = (session, state.map(RunState::running)) {
            line = line.push(icon_button(Icon::Stop, Message::Runs(RunsMsg::Stop(pane)), "Stop"));
        }
        if let Source::Own(id) = r.source {
            let open = self.runs.menu == Some(id);
            let items = open.then(|| {
                menu([("Edit…", Message::Runs(RunsMsg::Edit(id))), ("Delete", Message::Runs(RunsMsg::Delete(id)))])
            });
            let more = icon_button(Icon::More, Message::Runs(RunsMsg::Menu(Some(id))), "More");
            line = line.push(
                context_menu(more, items, Message::Runs(RunsMsg::Menu(None)))
                    .indent(ICON_BUTTON_WIDTH - 170.0)
                    .content_toggles(),
            );
        }
        container(line).padding([6, 8]).width(Length::Fill).style(theme::task_card(false)).into()
    }

    /// The dialog that adds a command or changes one.
    pub(crate) fn view_command_dialog<'a>(&self, form: &'a CommandForm) -> DialogParts<'a> {
        let title = if form.editing.is_some() { "Edit command" } else { "New command" };
        let body = column![
            ui::field(
                "Name",
                ui::input("Build APK", &form.name)
                    .id(DIALOG_FIRST_INPUT)
                    .on_input(|v| Message::Runs(RunsMsg::DialogName(v)))
                    .on_submit(Message::DialogSubmit)
            ),
            ui::field(
                "Command",
                ui::input("flutter build apk", &form.line)
                    .font(theme::MONO)
                    .on_input(|v| Message::Runs(RunsMsg::DialogLine(v)))
                    .on_submit(Message::DialogSubmit)
            ),
            ui::field(
                "Folder",
                ui::input("the session's folder", &form.folder)
                    .on_input(|v| Message::Runs(RunsMsg::DialogFolder(v)))
                    .on_submit(Message::DialogSubmit)
            ),
            muted_text("Runs in the project's shell, in a session of its own."),
        ]
        .spacing(12);
        DialogParts::new(title, body).confirm(if form.editing.is_some() { "Save" } else { "Add" }, false)
    }

    /// The pane bar's button for a terminal that runs a command: stop it,
    /// or run it again.
    pub(crate) fn run_control<'a>(&self, pane: PaneId) -> Option<Element<'a, Message>> {
        let state = self.run_state(pane)?;
        Some(if state.running() {
            ui::small_with_icon(Icon::Stop, "Stop", theme::button_secondary)
                .on_press(Message::Runs(RunsMsg::Stop(pane)))
                .into()
        } else {
            ui::small_with_icon(Icon::Run, "Run again", theme::button_secondary)
                .on_press(Message::RestartPane(pane))
                .into()
        })
    }

    /// The headline of a notice that a command's run failed, if `pane` runs
    /// one: `None` for one that was stopped, or ended well.
    pub(crate) fn run_failed(&self, pane: PaneId, code: i32) -> Option<Option<String>> {
        let spec: &RunSpec = self.core.state().pane(pane)?.run.as_deref()?;
        let stopped = self.core.run_status(pane).is_some_and(|s| s.stopped);
        Some((!stopped && code != 0 && !interrupted(code)).then(|| format!("{} failed", spec.name)))
    }
}

/// The key a runnable's run goes by, once it can run.
fn run_key(r: &Runnable) -> Option<&str> {
    r.plan.as_ref().ok().map(|p| p.spec.key.as_str())
}

/// A choice's option in a dropdown, shown by its label.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Picked(ChoiceOption);

impl std::fmt::Display for Picked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.label)
    }
}

/// Per project, what was chosen for each choice (see `Prefs::run_choices`).
pub type Choices = BTreeMap<ProjectId, BTreeMap<String, String>>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side_panel::SideTab;

    /// An app on a database of its own, with one project selected, in a
    /// folder whose launch.json has one configuration.
    fn app_with_a_project(dir: &Path) -> (App, ProjectId) {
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
        let mut core = termroost_core::Core::open(config).unwrap();
        let waits = if cfg!(windows) { "cmd /c more" } else { "sh -c \"exec cat\"" };
        core.dispatch(Command::SetDefaultShell(Some(waits.into()))).unwrap();
        std::fs::create_dir(dir.join(".vscode")).unwrap();
        let launch = r#"{
            // As VS Code writes it.
            "configurations": [
                { "name": "Say hi", "type": "node-terminal", "request": "launch", "command": "echo hi-from-launch" },
                { "name": "Attach", "type": "node", "request": "attach" },
            ]
        }"#;
        std::fs::write(dir.join(".vscode").join("launch.json"), launch).unwrap();
        let created = Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None };
        let Ok(Outcome::Project(project)) = core.dispatch(created) else { panic!("no project") };
        (App::new(core, None).0, project)
    }

    fn sessions(app: &App, project: ProjectId) -> Vec<TabId> {
        app.core.state().tabs_of(project).map(|t| t.id).collect()
    }

    fn shown_run(app: &App) -> Option<String> {
        let s = app.core.state();
        let pane = s.active_tab()?.layout.first_pane();
        Some(s.pane(pane)?.run.as_ref()?.key.clone())
    }

    #[test]
    fn the_run_tab_lists_and_runs_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, project) = app_with_a_project(dir.path());
        crate::run_through(&mut app, Message::Shortcut(crate::keymap::Action::ToggleRun));
        assert_eq!(app.shown_side_tab(), SideTab::Run);
        assert!(app.prefs.side_run, "remembered");
        let listed = app.runnables(project, dir.path());
        let names: Vec<&str> = listed.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Say hi", "Attach"], "launch.json read as the tab showed");
        assert!(listed[1].plan.is_err());

        // A command of the project's own, added in the dialog.
        let _ = app.update(Message::Runs(RunsMsg::Add));
        let _ = app.update(Message::Runs(RunsMsg::DialogName("Hello".into())));
        let _ = app.update(Message::Runs(RunsMsg::DialogLine("echo hi-from-own".into())));
        let _ = app.update(Message::DialogSubmit);
        assert!(app.dialog.is_none());
        let own = app.core.state().commands_of(project).next().unwrap().id;
        let _ = app.update(Message::Runs(RunsMsg::Add));
        let _ = app.update(Message::DialogSubmit);
        assert!(matches!(app.dialog, Some(Dialog::Command(_))), "no name: it stays, saying why");
        assert!(app.error.is_some());
        let _ = app.update(Message::DialogCancel);

        // Each runs in a session of its own, which shows; again, in the same.
        let first = sessions(&app, project)[0];
        let own_key = format!("own:{own}");
        let _ = app.update(Message::Runs(RunsMsg::Run(own_key.clone())));
        assert_eq!(shown_run(&app), Some(own_key.clone()));
        let _ = app.update(Message::Runs(RunsMsg::Run("launch:Say hi".into())));
        assert_eq!(shown_run(&app).as_deref(), Some("launch:Say hi"));
        assert_eq!(sessions(&app, project).len(), 3);
        let _ = app.update(Message::SelectTab(first));
        let _ = app.update(Message::Runs(RunsMsg::Run(own_key.clone())));
        assert_eq!(shown_run(&app), Some(own_key));
        assert_eq!(sessions(&app, project).len(), 3, "the same session");
        let _ = app.update(Message::Runs(RunsMsg::Run("launch:Attach".into())));
        assert_eq!(sessions(&app, project).len(), 3, "what can't run doesn't");

        // Deleting the command leaves its session as it is.
        let _ = app.update(Message::Runs(RunsMsg::Delete(own)));
        assert_eq!(app.core.state().commands_of(project).count(), 0);
        assert_eq!(sessions(&app, project).len(), 3);
    }

    #[test]
    fn a_file_changed_while_it_is_read_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, project) = app_with_a_project(dir.path());
        let folder = dir.path().to_path_buf();
        let _reading = app.update(Message::ShowPanel(SideTab::Run));
        // Asked for again before the answer came, which is the old one.
        let _ = app.update(Message::Runs(RunsMsg::Refresh));
        crate::run_through(&mut app, Message::Runs(RunsMsg::LaunchRead(folder.clone(), None)));
        assert_eq!(app.runnables(project, &folder).len(), 2, "as it is now");
        assert!(app.runs.launch_reads.is_empty());
    }

    /// A named pipe stands in for a file that a busy disk holds back: reading
    /// it waits until something is written.
    #[cfg(unix)]
    #[test]
    fn the_run_tab_shows_while_the_disk_is_busy() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let (mut app, project) = app_with_a_project(dir.path());
        let file = dir.path().join(".vscode").join("launch.json");
        let says = std::fs::read(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&file).status().unwrap().success());
        let answers = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            std::fs::write(&file, says).unwrap();
        });

        let asked = Instant::now();
        let reading = app.update(Message::ShowPanel(SideTab::Run));
        let tab = sessions(&app, project)[0];
        let _ = app.update(Message::SelectTab(tab));
        assert!(asked.elapsed() < Duration::from_secs(1), "the window waited: {:?}", asked.elapsed());
        assert!(app.runnables(project, dir.path()).is_empty());

        crate::run_task(&mut app, reading);
        assert_eq!(app.runnables(project, dir.path()).len(), 2, "listed once it is read");
        answers.join().unwrap();
    }

    #[test]
    fn choices_are_kept_per_project_and_the_run_tab_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, project) = app_with_a_project(dir.path());
        let _ = app.update(Message::Runs(RunsMsg::Pick("flutter.device".into(), "R5C".into())));
        assert_eq!(app.picked(project, "flutter.device").map(String::as_str), Some("R5C"));
        let _ = app.update(Message::ShowPanel(SideTab::Run));
        let saved = serde_json::to_string(&app.prefs).unwrap();
        let mut prefs: crate::app::Prefs = serde_json::from_str(&saved).unwrap();
        assert_eq!(prefs.side_tab, SideTab::Tasks, "stored as a tab older builds know");
        if prefs.side_run {
            prefs.side_tab = SideTab::Run;
        }
        assert_eq!(prefs.side_tab, SideTab::Run);
        assert_eq!(prefs.run_choices[&project]["flutter.device"], "R5C");
        let _ = app.update(Message::ShowPanel(SideTab::Notes));
        assert!(!app.prefs.side_run);
    }

    #[test]
    fn interrupted_runs_are_stopped_not_failed() {
        assert!(interrupted(130) && interrupted(0xC000_013A_u32 as i32));
        assert!(!interrupted(1) && !interrupted(0));
        assert_eq!(RunState::Failed(2).label(), "Exited 2");
        assert!(RunState::Reloading.running() && !RunState::Done.running());
    }
}
