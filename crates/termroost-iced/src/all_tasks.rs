//! Every project's tasks in one dialog, each project's under its name. It
//! opens from a button under the projects list. What the Tasks tab does to
//! the selected project's tasks is done here to any project's (adding,
//! checking off, changing, deleting), except linking them to sessions.

use iced::widget::tooltip::Position;
use iced::widget::{Column, button, column, container, mouse_area, operation, pick_list, row, space, text};
use iced::{Alignment, Element, Length, Padding, Task, Theme};
use termroost_core::{Command, Project, ProjectId};

use crate::app::{App, Dialog, Message, TaskList};
use crate::dialogs::DialogParts;
use crate::git_panel::shorten;
use crate::icons::{Icon, icon};
use crate::sidebar::{COLUMN_PADDING, muted_text};
use crate::theme::{self, SEMIBOLD, TEXT, Tone};
use crate::ui::{self, icon_button, tip};

/// Widget id of the field that adds a task, for focusing it.
pub const ALL_TASKS_INPUT: &str = "all-tasks-input";

/// The most characters of a project's name the dropdown shows, which
/// leaves the field beside it room to type in.
const CHOICE_CHARS: usize = 28;

/// What is typed into the dialog, and the project it is for.
#[derive(Default)]
pub struct AllTasks {
    /// The task being typed. Kept when the dialog closes.
    pub new_task: String,
    /// The project picked for it since the dialog opened; `None` is the
    /// selected project.
    add_to: Option<ProjectId>,
}

#[derive(Clone, Debug)]
pub enum AllTasksMsg {
    /// Show the dialog.
    Open,
    ShowDone(bool),
    /// The text of the task being added changed.
    Input(String),
    /// Add what was typed to the project picked for it.
    Add,
    /// New tasks go to this project.
    AddTo(ProjectId),
}

impl AllTasksMsg {
    /// Whether the message may be logged: not what the user types.
    pub fn loggable(&self) -> bool {
        !matches!(self, AllTasksMsg::Input(_))
    }
}

/// A project in the dropdown that says where new tasks go.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProjectChoice {
    id: ProjectId,
    label: String,
}

impl std::fmt::Display for ProjectChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

impl App {
    pub(crate) fn update_all_tasks(&mut self, msg: AllTasksMsg) -> Task<Message> {
        match msg {
            AllTasksMsg::Open => {
                if self.core.state().projects.is_empty() {
                    return Task::none();
                }
                // A name or task being changed elsewhere would keep the keyboard.
                self.rename = None;
                self.task_edit = None;
                self.list_menu = None;
                // New tasks go to the selected project until another is picked.
                self.all_tasks.add_to = None;
                self.dialog = Some(Dialog::AllTasks);
                return operation::focus(ALL_TASKS_INPUT);
            }
            AllTasksMsg::ShowDone(on) => {
                self.prefs.all_tasks_show_done = on;
                self.mark_prefs();
            }
            AllTasksMsg::Input(text) => self.all_tasks.new_task = text,
            AllTasksMsg::Add => {
                let title = std::mem::take(&mut self.all_tasks.new_task);
                if let Some(project) = self.new_task_project()
                    && !title.trim().is_empty()
                {
                    self.dispatch(Command::CreateTask { project, title, tab: None });
                }
            }
            AllTasksMsg::AddTo(project) => {
                self.all_tasks.add_to = Some(project);
                // Picked to type a task for it.
                return operation::focus(ALL_TASKS_INPUT);
            }
        }
        Task::none()
    }

    /// The project a task typed into the dialog goes to: the one picked for
    /// it, else the selected one.
    pub(crate) fn new_task_project(&self) -> Option<ProjectId> {
        let s = self.core.state();
        let picked = self.all_tasks.add_to.filter(|p| s.project(*p).is_some());
        picked.or(s.selected_project).or_else(|| s.projects.first().map(|p| p.id))
    }

    /// Whether the dialog shows a task: it is open, and the task isn't a
    /// finished one while those are left out.
    fn all_tasks_shows(&self, task: &termroost_core::Task) -> bool {
        matches!(self.dialog, Some(Dialog::AllTasks)) && (self.prefs.all_tasks_show_done || !task.done)
    }

    /// Stops changing a task that is gone, or that the dialog it was being
    /// changed in no longer shows: the field would keep the keyboard from
    /// the terminals, out of sight.
    pub(crate) fn drop_hidden_task_edit(&mut self) {
        let Some(edit) = &self.task_edit else { return };
        let shown = match (self.core.state().task(edit.task), edit.list) {
            (None, _) => false,
            (Some(_), TaskList::Tab) => true,
            (Some(task), TaskList::All) => self.all_tasks_shows(task),
        };
        if !shown {
            self.task_edit = None;
        }
    }

    /// The tasks the dialog shows, under their projects, in the order of
    /// the projects list. A project without any isn't listed.
    fn task_groups(&self) -> Vec<(&Project, Vec<&termroost_core::Task>)> {
        let s = self.core.state();
        let show_done = self.prefs.all_tasks_show_done;
        let groups = s.projects.iter().map(|p| (p, s.tasks_of(p.id).filter(|t| show_done || !t.done).collect()));
        groups.filter(|(_, tasks): &(_, Vec<_>)| !tasks.is_empty()).collect()
    }

    /// The button under the projects list that opens the dialog, with how
    /// many tasks are open.
    pub(crate) fn all_tasks_button(&self) -> Element<'_, Message> {
        let s = self.core.state();
        // A task is some project's.
        if s.projects.is_empty() {
            return space::horizontal().width(0).into();
        }
        let open = s.tasks.iter().filter(|t| !t.done).count();
        let mut content = row![icon(Icon::Tasks, 13.0, theme::muted), text("All tasks").size(TEXT).width(Length::Fill)]
            .spacing(8)
            .align_y(Alignment::Center);
        if open > 0 {
            content = content.push(tip(ui::badge(open.to_string(), Tone::Neutral), "Open tasks", Position::Top));
        }
        // As "New project" over it.
        let button = button(content)
            .width(Length::Fill)
            .padding([6, 11])
            .style(theme::add_item_button)
            .on_press(Message::AllTasks(AllTasksMsg::Open));
        column![ui::divider(), container(button).padding([6.0, COLUMN_PADDING])].into()
    }

    /// The dialog: the field that adds a task and the project it goes to,
    /// then every project's tasks.
    pub(crate) fn view_all_tasks(&self) -> DialogParts<'_> {
        let s = self.core.state();
        let show_done = self.prefs.all_tasks_show_done;
        let (open, done) = s.tasks.iter().fold((0, 0), |(o, d), t| if t.done { (o, d + 1) } else { (o + 1, d) });

        let input = ui::input("Add a task…", &self.all_tasks.new_task)
            .id(ALL_TASKS_INPUT)
            .on_input(|text| Message::AllTasks(AllTasksMsg::Input(text)))
            .on_submit(Message::AllTasks(AllTasksMsg::Add));
        let mut add = row![input].spacing(8).align_y(Alignment::Center);
        // Where it goes, when there is more than one place.
        if s.projects.len() > 1 {
            let choices: Vec<ProjectChoice> =
                s.projects.iter().map(|p| ProjectChoice { id: p.id, label: shorten(&p.name, CHOICE_CHARS) }).collect();
            let target = self.new_task_project();
            let picked = choices.iter().find(|c| Some(c.id) == target).cloned();
            let project = pick_list(choices, picked, |c: ProjectChoice| Message::AllTasks(AllTasksMsg::AddTo(c.id)))
                .text_size(TEXT)
                .padding([6, 10])
                .style(theme::dropdown)
                .menu_style(theme::dropdown_menu);
            add = add.push(muted_text("in")).push(project);
        }

        let filters = row![
            ui::check(show_done).label("Show done").on_toggle(|on| Message::AllTasks(AllTasksMsg::ShowDone(on))),
            space::horizontal(),
            muted_text(format!("{open} open · {done} done")),
        ]
        .align_y(Alignment::Center);

        let groups = self.task_groups();
        let list: Element<'_, Message> = if groups.is_empty() {
            muted_text(if done > 0 { "No open tasks" } else { "No tasks" }).size(TEXT).into()
        } else {
            let groups = groups.into_iter().map(|(project, tasks)| self.task_group(project, tasks));
            // Room on the right for the scrollbar, which is drawn over the list's edge.
            let groups = Column::with_children(groups).spacing(14).padding(Padding::ZERO.right(12.0));
            // The card's title, the fields over the list and the margins take about 280 px.
            let height = self.prefs.window.map_or(860.0, |w| w.height);
            container(ui::scroll(groups)).max_height((height - 280.0).clamp(140.0, 520.0)).into()
        };
        DialogParts::new("All tasks", column![add, filters, list].spacing(14))
    }

    /// A project's name and, under it, its tasks in a frame.
    fn task_group<'a>(&'a self, project: &'a Project, tasks: Vec<&'a termroost_core::Task>) -> Element<'a, Message> {
        let name = text(&project.name).size(TEXT).font(SEMIBOLD).width(Length::Fill);
        let add = icon_button(Icon::Plus, Message::AllTasks(AllTasksMsg::AddTo(project.id)), "Add a task");
        // Its ends over the frame's.
        let heading =
            row![name, add].spacing(8).align_y(Alignment::Center).padding(Padding::ZERO.left(2.0).right(10.0));
        column![heading, ui::framed(tasks.into_iter().map(|t| self.all_tasks_item(t)))].spacing(4).into()
    }

    /// A task: its checkbox and text, and the buttons that copy, change and
    /// delete it.
    fn all_tasks_item<'a>(&'a self, task: &'a termroost_core::Task) -> Element<'a, Message> {
        let id = task.id;
        let check = ui::check(task.done).on_toggle(move |done| Message::TaskDone(id, done));
        let title: Element<'_, Message> = match &self.task_edit {
            Some(edit) if edit.task == id && edit.list == TaskList::All => self.task_editor(edit),
            _ => {
                let done = task.done;
                let title = text(&task.title)
                    .size(TEXT)
                    .width(Length::Fill)
                    // A long word, such as a path, breaks rather than running out of the frame.
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .style(move |t: &Theme| text::Style { color: done.then(|| theme::muted(t)) });
                mouse_area(title).on_double_click(Message::EditTask(id, TaskList::All)).into()
            }
        };
        let actions = row![
            icon_button(Icon::Copy, Message::CopyText(task.title.clone()), "Copy"),
            icon_button(Icon::Edit, Message::EditTask(id, TaskList::All), "Edit"),
            icon_button(Icon::Trash, Message::DeleteTask(id), "Delete"),
        ];
        row![check, title, actions].spacing(8).align_y(Alignment::Center).padding([6, 10]).into()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iced::widget::text_editor::{Action, Edit};
    use termroost_core::{Config, Core, Outcome, TaskId};

    use super::*;
    use crate::app::TaskEdit;

    /// An app with projects named `names`, in `dir`, whose shells wait at
    /// their prompt with nothing running below them. The first is selected.
    fn app_with(dir: &std::path::Path, names: &[&str]) -> (App, Vec<ProjectId>) {
        let agents = dir.join("agent-homes");
        let config = Config {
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
        let mut core = Core::open(config).unwrap();
        let shell = if cfg!(windows) { "cmd /k" } else { "sh" };
        core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
        let projects: Vec<ProjectId> = names
            .iter()
            .map(|name| {
                let created =
                    Command::CreateProject { name: (*name).into(), working_dir: dir.into(), shell: None, host: None };
                let Ok(Outcome::Project(p)) = core.dispatch(created) else { panic!("no project") };
                p
            })
            .collect();
        let mut app = App::new(core, None).0;
        let _ = app.update(Message::SelectProject(projects[0]));
        (app, projects)
    }

    fn all(msg: AllTasksMsg) -> Message {
        Message::AllTasks(msg)
    }

    fn open(app: &App) -> bool {
        matches!(app.dialog, Some(Dialog::AllTasks))
    }

    /// Types a task into the dialog's field and presses Enter.
    fn add(app: &mut App, title: &str) {
        let _ = app.update(all(AllTasksMsg::Input(title.into())));
        let _ = app.update(all(AllTasksMsg::Add));
    }

    /// Makes a task without the dialog, and says which.
    fn task(app: &mut App, project: ProjectId, title: &str) -> TaskId {
        let created = Command::CreateTask { project, title: title.into(), tab: None };
        let Some(Outcome::Task(id)) = app.dispatch(created) else { panic!("no task") };
        id
    }

    /// Types `text` over the text of the task being changed.
    fn retype(app: &mut App, text: &str) {
        let _ = app.update(Message::TaskEditAction(Action::SelectAll));
        let _ = app.update(Message::TaskEditAction(Action::Edit(Edit::Paste(Arc::new(text.into())))));
    }

    fn titles(app: &App, project: ProjectId) -> Vec<String> {
        app.core.state().tasks_of(project).map(|t| t.title.clone()).collect()
    }

    /// What the dialog shows: "project: task, task" for each project.
    fn shown(app: &App) -> Vec<String> {
        let line = |(p, tasks): &(&Project, Vec<&termroost_core::Task>)| {
            format!("{}: {}", p.name, tasks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>().join(", "))
        };
        app.task_groups().iter().map(line).collect()
    }

    #[test]
    fn a_task_goes_to_the_selected_project_until_another_is_picked() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p", "q"]);
        let [p, q] = projects[..] else { unreachable!() };

        let _ = app.update(all(AllTasksMsg::Open));
        assert!(open(&app));
        add(&mut app, "one");
        assert_eq!(titles(&app, p), ["one"]);
        assert!(app.all_tasks.new_task.is_empty(), "the field is empty for the next one");
        assert!(open(&app), "and stays for it");

        let _ = app.update(all(AllTasksMsg::AddTo(q)));
        assert_eq!(app.core.state().selected_project, Some(p), "picking a project doesn't select it");
        add(&mut app, "two");
        add(&mut app, "three");
        assert_eq!(titles(&app, q), ["two", "three"], "picked for every task typed after");
        assert_eq!(titles(&app, p), ["one"]);

        add(&mut app, "   ");
        assert_eq!(app.core.state().tasks.len(), 3, "nothing typed adds nothing");
        assert!(app.error.is_none());
        assert!(app.all_tasks.new_task.is_empty());

        // What is typed waits for the dialog to come back; the pick doesn't.
        let _ = app.update(all(AllTasksMsg::Input("four".into())));
        let _ = app.update(Message::Escape);
        assert!(app.dialog.is_none());
        let _ = app.update(all(AllTasksMsg::Open));
        assert_eq!(app.all_tasks.new_task, "four");
        let _ = app.update(all(AllTasksMsg::Add));
        assert_eq!(titles(&app, p), ["one", "four"]);
    }

    #[test]
    fn a_task_for_a_project_that_is_gone_goes_to_the_selected_one() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p", "q"]);
        let [p, q] = projects[..] else { unreachable!() };
        let _ = app.update(all(AllTasksMsg::Open));
        let _ = app.update(all(AllTasksMsg::AddTo(q)));
        // An agent can delete it meanwhile, through the MCP server.
        app.dispatch(Command::DeleteProject(q)).unwrap();
        add(&mut app, "one");
        assert_eq!(titles(&app, p), ["one"]);
    }

    #[test]
    fn tasks_are_listed_under_their_projects() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["web", "docs", "api"]);
        let [web, _docs, api] = projects[..] else { unreachable!() };
        task(&mut app, api, "c");
        task(&mut app, web, "a");
        let b = task(&mut app, web, "b");
        let _ = app.update(Message::TaskDone(b, true));

        assert_eq!(shown(&app), ["web: a", "api: c"], "in the projects' order, without those that have none");
        let _ = app.update(all(AllTasksMsg::ShowDone(true)));
        assert_eq!(shown(&app), ["web: a, b", "api: c"]);
        assert!(app.prefs.all_tasks_show_done);

        // Whatever the projects list is searched for.
        let _ = app.update(Message::ProjectSearch("no-such-project".into()));
        assert_eq!(shown(&app), ["web: a, b", "api: c"]);
    }

    #[test]
    fn a_task_is_changed_in_the_list_it_was_asked_from() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p", "q"]);
        let [p, q] = projects[..] else { unreachable!() };
        let (ours, theirs) = (task(&mut app, p, "ours"), task(&mut app, q, "old"));
        let changing = |app: &App| app.task_edit.as_ref().map(|e| (e.task, e.list));

        // One being changed in the Tasks tab is let go of when the dialog opens.
        let _ = app.update(Message::EditTask(ours, TaskList::Tab));
        assert_eq!(changing(&app), Some((ours, TaskList::Tab)));
        let _ = app.update(all(AllTasksMsg::Open));
        assert_eq!(changing(&app), None);

        // Another project's task, without selecting it.
        let _ = app.update(Message::EditTask(theirs, TaskList::All));
        assert_eq!(changing(&app), Some((theirs, TaskList::All)));
        retype(&mut app, "new");
        let _ = app.update(Message::TaskEditCommit);
        assert_eq!(titles(&app, q), ["new"]);
        assert_eq!(changing(&app), None);
        assert_eq!(app.core.state().selected_project, Some(p));
        assert!(open(&app));

        // Escape stops changing the task, then closes the dialog.
        let _ = app.update(Message::EditTask(theirs, TaskList::All));
        let _ = app.update(Message::Escape);
        assert_eq!(changing(&app), None);
        assert!(open(&app));
        assert_eq!(titles(&app, q), ["new"]);
        let _ = app.update(Message::Escape);
        assert!(app.dialog.is_none());

        // Closed some other way, the dialog takes the change along.
        let _ = app.update(all(AllTasksMsg::Open));
        let _ = app.update(Message::EditTask(theirs, TaskList::All));
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog.is_none());
        assert_eq!(changing(&app), None);

        // Checked off, a task leaves the list while it hides the finished ones.
        let _ = app.update(all(AllTasksMsg::Open));
        let _ = app.update(Message::EditTask(theirs, TaskList::All));
        let _ = app.update(Message::TaskDone(theirs, true));
        assert_eq!(changing(&app), None);
        let _ = app.update(all(AllTasksMsg::ShowDone(true)));
        let _ = app.update(Message::EditTask(theirs, TaskList::All));
        assert_eq!(changing(&app), Some((theirs, TaskList::All)), "shown again with the finished ones");

        // Its project deleted under it.
        app.dispatch(Command::DeleteProject(q)).unwrap();
        let _ = app.update(Message::Tick);
        assert_eq!(changing(&app), None);
    }

    #[test]
    fn a_task_is_changed_from_the_end_of_its_text_and_may_have_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p"]);
        let id = task(&mut app, projects[0], "one");
        let typed = |app: &mut App, edit: Edit| app.update(Message::TaskEditAction(Action::Edit(edit)));

        let _ = app.update(Message::EditTask(id, TaskList::Tab));
        let _ = typed(&mut app, Edit::Insert('!'));
        let _ = typed(&mut app, Edit::Enter);
        // Pasted from a Windows program, with a line left empty at the end.
        let _ = typed(&mut app, Edit::Paste(Arc::new("two\r\nthree\r\n".into())));
        assert_eq!(app.task_edit.as_ref().map(TaskEdit::text).as_deref(), Some("one!\ntwo\nthree\n"));
        let _ = app.update(Message::TaskEditCommit);
        assert_eq!(titles(&app, projects[0]), ["one!\ntwo\nthree"]);

        // Emptied, it stays as it was, and says why.
        let _ = app.update(Message::EditTask(id, TaskList::Tab));
        retype(&mut app, "  ");
        let _ = app.update(Message::TaskEditCommit);
        assert_eq!(titles(&app, projects[0]), ["one!\ntwo\nthree"]);
        assert!(app.error.is_some());
    }

    #[test]
    fn deleting_a_task_in_the_dialog_keeps_it_open() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, projects) = app_with(dir.path(), &["p", "q"]);
        let theirs = task(&mut app, projects[1], "theirs");
        let _ = app.update(all(AllTasksMsg::Open));
        let _ = app.update(Message::DeleteTask(theirs));
        assert!(app.core.state().tasks.is_empty());
        assert!(open(&app));
    }

    #[test]
    fn the_dialog_needs_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with(dir.path(), &["p"]);
        let only = app.core.state().projects[0].id;
        app.dispatch(Command::DeleteProject(only)).unwrap();
        let _ = app.update(all(AllTasksMsg::Open));
        assert!(app.dialog.is_none());
        assert_eq!(app.new_task_project(), None);
    }

    #[test]
    fn what_is_typed_is_not_logged() {
        assert!(!AllTasksMsg::Input("secret".into()).loggable());
        assert!(AllTasksMsg::Add.loggable());
    }
}
