//! Modal dialogs: a title with a ✕, the content, and the buttons along the bottom.

use std::path::Path;
use std::sync::Arc;

use iced::widget::{Column, button, center, column, container, mouse_area, opaque, row, space, text};
use iced::{Alignment, Element, Length, Padding};
use termroost_core::session::shell;
use termroost_core::{AgentKind, ProjectId};

use crate::app::{App, DIALOG_FIRST_INPUT, Dialog, Message, RunningTerminal};
use crate::archive::ArchiveMsg;
use crate::editor::EditorMsg;
use crate::file_delete::BIN;
use crate::file_moves::Op;
use crate::files::FilesMsg;
use crate::groups::Row;
use crate::icons::{Icon, icon};
use crate::keymap::Keymap;
use crate::sidebar::muted_text;
use crate::terminal_view::{KeyboardFocus, TerminalView};
use crate::theme::{self, MONO, SEMIBOLD, TEXT, TEXT_TITLE, Tone};
use crate::ui::{self, field};

/// What a dialog shows.
pub(crate) struct DialogParts<'a> {
    pub title: String,
    pub body: Element<'a, Message>,
    /// Along the bottom, right-aligned; the main action last.
    pub buttons: Vec<Element<'a, Message>>,
    /// Whether the ✕ can be pressed; not while git is busy, for example.
    pub closable: bool,
    /// What the ✕ (and a click outside, where allowed) does.
    pub cancel: Message,
}

impl<'a> DialogParts<'a> {
    pub fn new(title: impl Into<String>, body: impl Into<Element<'a, Message>>) -> Self {
        DialogParts {
            title: title.into(),
            body: body.into(),
            buttons: Vec::new(),
            closable: true,
            cancel: Message::DialogCancel,
        }
    }

    /// Makes the ✕ send `cancel` instead of closing `App::dialog`.
    pub fn on_cancel(mut self, cancel: Message) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn button(mut self, button: impl Into<Element<'a, Message>>) -> Self {
        self.buttons.push(button.into());
        self
    }

    /// Cancel, then `confirm` (in the danger color if it deletes or ends something).
    pub fn confirm(self, confirm: &'a str, danger: bool) -> Self {
        let confirm = if danger { ui::danger(confirm) } else { ui::primary(confirm) };
        self.button(ui::secondary("Cancel").on_press(Message::DialogCancel))
            .button(confirm.on_press(Message::DialogSubmit))
    }
}

/// Said when deleting a session or project closes files with unsaved changes.
pub(crate) fn unsaved_note(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => " A file with unsaved changes is closed without saving.".into(),
        n => format!(" {n} files with unsaved changes are closed without saving."),
    }
}

/// Body text of a dialog.
/// The terminal settings' switch for keeping a terminal running when
/// Terminal Rooster quits. `was`: the setting as saved.
fn keep_running<'a>(keep: bool, was: bool) -> Element<'a, Message> {
    let switch = row![
        para("Keep running when Terminal Rooster quits").width(Length::Fill),
        ui::switch(keep).on_toggle(Message::DialogKeepRunning)
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if keep == was {
        return switch.into();
    }
    column![switch, ui::note(Tone::Warning, para("Saving restarts this terminal."))].spacing(8).into()
}

pub(crate) fn para<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).size(TEXT)
}

/// The last part of `path`, or all of it for a drive.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A list with a dot before each item.
fn bullets<'a>(items: impl Iterator<Item = Element<'a, Message>>) -> Element<'a, Message> {
    let dot = || {
        container(text("•").size(TEXT).style(ui::muted))
            .height(text::LineHeight::default().to_absolute(TEXT.into()))
            .center_y(Length::Shrink)
    };
    Column::with_children(items.map(|item| row![dot(), item].spacing(8).into())).spacing(6).into()
}

/// Terminals running programs, each with where it is, scrolling past a few.
pub(crate) fn running_list(running: &[RunningTerminal]) -> Element<'_, Message> {
    let list = bullets(
        running.iter().map(|r| column![para(&r.programs), muted_text(&r.place)].spacing(1).width(Length::Fill).into()),
    );
    container(ui::scroll(list)).max_height(320).into()
}

/// A dialog's card: the title and ✕, the content, then the buttons on a
/// tinted strip. `dismiss_outside` lets a click outside it cancel it.
pub(crate) fn modal<'a>(parts: DialogParts<'a>, width: f32, dismiss_outside: bool) -> Element<'a, Message> {
    let close = button(icon(Icon::Close, 14.0, theme::muted))
        .padding(5)
        .style(theme::button_ghost)
        .on_press_maybe(parts.closable.then(|| parts.cancel.clone()));
    let header = row![text(parts.title).size(TEXT_TITLE).font(SEMIBOLD).width(Length::Fill), close]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding(Padding { top: 14.0, right: 14.0, bottom: 14.0, left: 22.0 });
    let body = container(parts.body).padding([18, 22]).width(Length::Fill);
    let mut card = column![header, ui::divider(), body];
    if !parts.buttons.is_empty() {
        let buttons =
            row(std::iter::once(space::horizontal().into()).chain(parts.buttons)).spacing(8).align_y(Alignment::Center);
        card = card
            .push(ui::divider())
            .push(container(buttons).padding([12, 22]).width(Length::Fill).style(theme::modal_footer));
    }
    let card = opaque(container(card).width(width).style(theme::modal_card));
    let backdrop = center(card).padding(24).style(theme::modal_backdrop);
    if dismiss_outside { opaque(mouse_area(backdrop).on_press(parts.cancel)) } else { opaque(backdrop) }
}

/// The small Codex window for trusting the hook. Clicking outside does not
/// close it (it would end Codex); Done does.
fn codex_window<'a>(
    handle: &'a termroost_core::TerminalHandle,
    keymap: &Arc<Keymap>,
    focus: &KeyboardFocus,
    font_size: f32,
    active: bool,
) -> Element<'a, Message> {
    let term = TerminalView::new(
        handle.clone(),
        keymap.clone(),
        focus.clone(),
        active,
        font_size,
        Message::Noop,
        Message::Noop,
    );
    let body = column![
        para("Type /hooks and trust the Terminal Rooster hook."),
        container(term).padding(1).height(420).style(theme::terminal_frame),
    ]
    .spacing(12);
    let parts =
        DialogParts::new("Trust the Codex hook", body).button(ui::primary("Done").on_press(Message::DialogCancel));
    modal(parts, 820.0, false)
}

impl App {
    /// What deleting listed `projects` loses, said before it is done.
    fn deleting(&self, projects: &[ProjectId]) -> String {
        let s = self.core.state();
        let tabs = || projects.iter().flat_map(|p| s.tabs_of(*p));
        let terms: usize = tabs().map(|t| t.layout.panes().len()).sum();
        let tasks: usize = projects.iter().map(|p| s.tasks_of(*p).count()).sum();
        let notes = match projects.iter().map(|p| s.notes_of(*p).count()).sum() {
            0 => String::new(),
            n => format!(", {n} note(s)"),
        };
        let notes = match projects.iter().map(|p| s.commands_of(*p).count()).sum() {
            0 => notes,
            n => format!("{notes}, {n} command(s)"),
        };
        let dirs = if projects.len() == 1 { "The directory on disk is" } else { "The directories on disk are" };
        format!(
            "This closes {terms} terminal(s) in {} session(s) and deletes {tasks} task(s){notes} and all saved \
             scrollback. {dirs} not touched. This cannot be undone.{}",
            tabs().count(),
            unsaved_note(self.unsaved_of(projects))
        )
    }

    pub(crate) fn view_dialog<'a>(&'a self, dialog: &'a Dialog) -> Element<'a, Message> {
        let s = self.core.state();
        let platform_shell = {
            let sh = shell::default_shell();
            std::iter::once(sh.program).chain(sh.args).collect::<Vec<_>>().join(" ")
        };
        let parts: DialogParts<'_> = match dialog {
            Dialog::Project { editing, name, dir, shell, host, checking, error } => {
                let remote = !host.trim().is_empty();
                let default_shell = if remote {
                    "the login shell there".to_owned()
                } else {
                    s.settings.default_shell.clone().unwrap_or_else(|| platform_shell.clone())
                };
                // A project stays on the computer it was made on.
                let host_input = ui::input("This computer", host).on_submit(Message::DialogSubmit);
                let host_input = if editing.is_none() { host_input.on_input(Message::DialogHost) } else { host_input };
                let hosts = (editing.is_none() && !self.ssh_hosts.is_empty()).then(|| {
                    let picked = self.ssh_hosts.iter().find(|h| h.as_str() == host.trim()).cloned();
                    iced::widget::pick_list(self.ssh_hosts.as_slice(), picked, Message::DialogHost)
                        .placeholder("SSH hosts…")
                        .text_size(TEXT)
                        .padding([6, 10])
                        .width(160)
                        .style(theme::dropdown)
                        .menu_style(theme::dropdown_menu)
                });
                let browse = ui::secondary("Browse…");
                let browse = if remote { browse } else { browse.on_press(Message::BrowseDir) };
                let mut col = column![
                    field(
                        "Name",
                        ui::input("my-service", name)
                            .id(DIALOG_FIRST_INPUT)
                            .on_input(Message::DialogName)
                            .on_submit(Message::DialogSubmit),
                    ),
                    column![
                        field("Computer", row![host_input].push(hosts).spacing(8).align_y(Alignment::Center)),
                        muted_text(if editing.is_some() {
                            "A project stays on the computer it was made on."
                        } else {
                            "Empty for this computer, or an SSH host as ssh takes it (droplet, me@203.0.113.7): \
                             the project's terminals, files and git are there."
                        }),
                    ]
                    .spacing(6),
                    field(
                        "Working directory",
                        row![
                            ui::input(if remote { "~/project, or /srv/project" } else { "/path/to/project" }, dir)
                                .on_input(Message::DialogDir)
                                .on_submit(Message::DialogSubmit),
                            browse,
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    ),
                    field(
                        "Shell (optional)",
                        row![
                            ui::input(&format!("default: {default_shell}"), shell)
                                .on_input(Message::DialogShell)
                                .on_submit(Message::DialogSubmit),
                        ]
                        // Empty means "the default", so nothing is shown as picked.
                        // This computer's shells are no use on another.
                        .push(
                            (!remote)
                                .then(|| self.shell_picker(shell, "", |o| Message::DialogShell(o.command)))
                                .flatten()
                        )
                        .spacing(8)
                        .align_y(Alignment::Center),
                    ),
                ]
                .spacing(16);
                if *checking {
                    col = col.push(muted_text(format!("Connecting to {}…", host.trim())));
                }
                if let Some(e) = error {
                    col = col.push(ui::note_text(Tone::Danger, e));
                }
                let title = if editing.is_some() { "Edit project" } else { "New project" };
                let confirm = if editing.is_some() { "Save" } else { "Create" };
                if *checking {
                    DialogParts::new(title, col)
                        .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
                        .button(ui::primary(confirm))
                } else {
                    DialogParts::new(title, col).confirm(confirm, false)
                }
            }
            Dialog::ConfirmDeleteProject(p) => {
                let name = s.project(*p).map(|p| p.name.as_str()).unwrap_or("project");
                // Archiving keeps it all, for later.
                let archive = Message::Archive(ArchiveMsg::Archive(Row::Project(*p)));
                DialogParts::new(format!("Delete project “{name}”?"), para(self.deleting(&[*p])))
                    .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
                    .button(ui::secondary("Archive").on_press(archive))
                    .button(ui::danger("Delete project").on_press(Message::DialogSubmit))
            }
            Dialog::ConfirmDeleteGroup(g) => {
                let name = s.group(*g).map(|g| g.name.as_str()).unwrap_or("group");
                let projects = self.listed_of(Row::Group(*g));
                let mut body = column![para(self.deleting(&projects))].spacing(10);
                match s.archived_in(*g).count() {
                    0 => {}
                    1 => body = body.push(para("Its archived project stays in the archive.")),
                    n => body = body.push(para(format!("Its {n} archived projects stay in the archive."))),
                }
                let title = match projects.len() {
                    1 => format!("Delete group “{name}” and its project?"),
                    n => format!("Delete group “{name}” and its {n} projects?"),
                };
                let archive = Message::Archive(ArchiveMsg::Archive(Row::Group(*g)));
                DialogParts::new(title, body)
                    .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
                    .button(ui::secondary("Archive").on_press(archive))
                    .button(ui::danger("Delete group").on_press(Message::DialogSubmit))
            }
            Dialog::ConfirmArchive { item, running } => self.view_confirm_archive(*item, running),
            Dialog::Archive { missing } => self.view_archive(missing),
            Dialog::ConfirmDeleteArchived(item) => self.view_delete_archived(*item),
            Dialog::ConfirmDeleteTab(t) => {
                let tab = s.tab(*t);
                let name = tab.map(|t| t.title.as_str()).unwrap_or("session");
                let terms = tab.map(|t| t.layout.panes().len()).unwrap_or(0);
                let linked = s.tasks.iter().filter(|x| x.tab == Some(*t)).count();
                let body = para(format!(
                    "This closes {terms} terminal(s) and their saved scrollback. {linked} linked task(s) are kept and \
                     unlinked.{}",
                    unsaved_note(self.unsaved_in(*t))
                ));
                DialogParts::new(format!("Delete session “{name}”?"), body).confirm("Delete session", true)
            }
            Dialog::CloseSessions { project, running } => self.view_close_sessions(*project, running),
            Dialog::ConfirmQuit { running, unsaved, dont_ask } => {
                let mut col = column![].spacing(14);
                let removing = self.removing_worktrees();
                let deleting = self.deleting_branches();
                if running.is_empty() && unsaved.is_empty() && removing.is_empty() && deleting.is_empty() {
                    // It was asked only for worktrees or branches, and git is done with them.
                    col = col.push(para("Nothing is being removed any more."));
                }
                if !unsaved.is_empty() {
                    let n = unsaved.len();
                    let list = bullets(unsaved.iter().map(|f| para(f).into()));
                    col = col
                        .push(para(if n == 1 {
                            "A file has unsaved changes. Quitting loses them.".to_owned()
                        } else {
                            format!("{n} files have unsaved changes. Quitting loses them.")
                        }))
                        .push(container(ui::scroll(list)).max_height(200));
                }
                if !removing.is_empty() {
                    let n = removing.len();
                    let list = bullets(removing.into_iter().map(|d| para(d).into()));
                    col = col
                        .push(para(if n == 1 {
                            "A worktree is still being removed. Quitting now can leave it, or part of its folder."
                                .to_owned()
                        } else {
                            format!(
                                "{n} worktrees are still being removed. Quitting now can leave them, or parts of \
                                 their folders."
                            )
                        }))
                        .push(container(ui::scroll(list)).max_height(120));
                }
                if !deleting.is_empty() {
                    let n = deleting.len();
                    let list = bullets(deleting.into_iter().map(|b| para(b).into()));
                    col = col
                        .push(para(if n == 1 {
                            "A branch is still being deleted. Quitting now can leave it.".to_owned()
                        } else {
                            format!("{n} branches are still being deleted. Quitting now can leave some of them.")
                        }))
                        .push(container(ui::scroll(list)).max_height(120));
                }
                if !running.is_empty() {
                    let n = running.len();
                    col = col
                        .push(para(if n == 1 {
                            "A terminal is still running a program. Quitting stops it.".to_owned()
                        } else {
                            format!("{n} terminals are still running programs. Quitting stops them.")
                        }))
                        .push(running_list(running));
                    if running.iter().any(|r| r.agent) {
                        col = col.push(ui::note_text(
                            Tone::Neutral,
                            "Coding agents come back in the same conversation when Terminal Rooster starts again, but \
                             a reply they are writing now is cut off.",
                        ));
                    }
                    // Unsaved files are asked about either way.
                    col = col.push(
                        ui::check(*dont_ask)
                            .label("Don't ask again about running programs (Settings → Notifications)")
                            .on_toggle(Message::DialogDontAsk)
                            .text_size(12),
                    );
                }
                DialogParts::new("Quit Terminal Rooster?", col).confirm("Quit", true)
            }
            Dialog::SaveConflict { doc, name } => DialogParts::new(
                format!("{name} changed on disk"),
                para(
                    "It was changed outside Terminal Rooster since you opened or saved it, maybe by an agent. \
                     Overwrite replaces that version with yours; Reload shows it and drops your changes (undo \
                     brings them back).",
                ),
            )
            .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
            .button(ui::secondary("Reload").on_press(Message::Editor(EditorMsg::Reload(*doc))))
            .button(ui::danger("Overwrite").on_press(Message::DialogSubmit)),
            Dialog::CloseFiles { docs, names } => {
                let (title, body, save): (_, Element<'_, Message>, _) = match names.as_slice() {
                    [name] => (
                        format!("Save the changes to {name}?"),
                        para("If you don't save them, they are lost.").into(),
                        "Save",
                    ),
                    _ => (
                        format!("Save the changes to {} files?", names.len()),
                        column![
                            container(ui::scroll(bullets(names.iter().map(|n| para(n).into())))).max_height(200),
                            para("If you don't save them, they are lost."),
                        ]
                        .spacing(12)
                        .into(),
                        "Save all",
                    ),
                };
                DialogParts::new(title, body)
                    .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
                    .button(ui::danger("Don't save").on_press(Message::Editor(EditorMsg::Discard(docs.clone()))))
                    .button(ui::primary(save).on_press(Message::DialogSubmit))
            }
            Dialog::DropFiles { files, into } => {
                // The session's folder by its name, a folder in it by its path there.
                let place = match self.files_root() {
                    Some(root) if *into == root => file_name(into),
                    _ => self.doc_label(into),
                };
                let body: Element<'_, Message> = match files.as_slice() {
                    [file] => para(file_name(file)).into(),
                    _ => container(ui::scroll(bullets(files.iter().map(|f| para(file_name(f)).into()))))
                        .max_height(200)
                        .into(),
                };
                DialogParts::new(format!("Move or copy into {place}?"), body)
                    .button(ui::secondary("Cancel").on_press(Message::DialogCancel))
                    .button(ui::secondary("Move").on_press(Message::Files(FilesMsg::Take(Op::Move))))
                    .button(ui::primary("Copy").on_press(Message::Files(FilesMsg::Take(Op::Copy))))
            }
            Dialog::DeleteFile { path, is_dir, refused: None } => {
                let body = if *is_dir {
                    format!("The folder and everything in it go to the {BIN}.")
                } else {
                    format!("It goes to the {BIN}.")
                };
                DialogParts::new(format!("Delete “{}”?", file_name(path)), para(body)).confirm("Delete", true)
            }
            Dialog::DeleteFile { path, refused: Some(why), .. } => DialogParts::new(
                format!("Delete “{}” for good?", file_name(path)),
                para(format!("The {BIN} didn't take it: {why}.")),
            )
            .confirm("Delete for good", true),
            Dialog::CloseAllNotes { project, .. } => {
                let n = s.notes_of(*project).count();
                let title = if n == 1 { "Close the note?".to_owned() } else { format!("Close all {n} notes?") };
                DialogParts::new(title, para("Their text is gone.")).confirm("Close all", true)
            }
            Dialog::Notes => return self.view_notes_popup(),
            Dialog::AllTasks => self.view_all_tasks(),
            Dialog::Command(form) => self.view_command_dialog(form),
            Dialog::Search => return self.view_search(),
            Dialog::EditorShortcuts => self.view_editor_shortcuts(),
            Dialog::ConfirmRevert(q) => self.view_confirm_revert(q),
            Dialog::ConfirmDropStash(q) => self.view_confirm_drop_stash(q),
            Dialog::ConfirmLeave(q) => self.view_confirm_leave(q),
            Dialog::CodexTrust(handle) => {
                return codex_window(
                    handle,
                    &self.keymap,
                    &self.keyboard_focus,
                    self.prefs.font_size,
                    !self.asks.open(),
                );
            }
            Dialog::Worktree(form) => self.view_worktree(form),
            Dialog::RemoveWorktree(form) => self.view_remove(form),
            Dialog::Remotes(form) => self.view_remotes(form),
            Dialog::Branches(form) => self.view_branches(form),
            Dialog::CodexHook => DialogParts::new(
                "Track Codex sessions?",
                column![
                    para(
                        "Add a small hook to Codex so Terminal Rooster always resumes the right conversation in each \
                         terminal."
                    ),
                    muted_text("You can change this later in Settings.").size(12),
                ]
                .spacing(8),
            )
            .button(ui::secondary("Not now").on_press(Message::DialogCancel))
            .button(ui::primary("Add hook").on_press(Message::DialogSubmit)),
            Dialog::Renamed(renamed) => {
                let mut body = column![].spacing(10);
                if let Some(from) = &renamed.moved_from {
                    body = body.push(para(format!(
                        "Your projects, sessions, tasks, scrollback and settings were moved from {} to {}.",
                        from.display(),
                        self.core.data_dir().display()
                    )));
                }
                if renamed.codex_hook_updated {
                    body = body
                        .push(para(
                            "The Codex hook now reports to the new folder. Codex only runs hooks you trust, so \
                             trust it again: type /hooks in the Codex window that opens.",
                        ))
                        .push(muted_text("You can also do this later in Settings → Integrations.").size(12));
                    DialogParts::new("TermRoost is now Terminal Rooster", body)
                        .button(ui::secondary("Later").on_press(Message::DialogCancel))
                        .button(ui::primary("Trust in Codex…").on_press(Message::DialogSubmit))
                } else {
                    DialogParts::new("TermRoost is now Terminal Rooster", body)
                        .button(ui::primary("OK").on_press(Message::DialogSubmit))
                }
            }
            Dialog::Pane { pane, resume, args, keep } => {
                let agent = s.pane(*pane).and_then(|p| p.agent.as_ref());
                let status: Element<'_, Message> = match agent {
                    Some(a) => {
                        let session = a.session_id.clone().unwrap_or_else(|| "(no conversation yet)".into());
                        let resume_line =
                            a.resume_command().unwrap_or_else(|| format!("{} (no conversation yet)", a.kind.as_str()));
                        ui::note(
                            Tone::Neutral,
                            row![
                                column![
                                    para(format!("{} is running here · session {session}", a.kind.label())),
                                    muted_text(format!("On restore: {resume_line}")),
                                ]
                                .spacing(2)
                                .width(Length::Fill),
                                ui::small("Don't resume it", theme::button_secondary)
                                    .on_press(Message::DialogClearAgent),
                            ]
                            .spacing(12)
                            .align_y(Alignment::Center),
                        )
                    }
                    None => muted_text("No coding agent is running in this terminal.").size(12).into(),
                };
                let start = row(AgentKind::ALL.iter().map(|k| {
                    ui::small(format!("Start {}", k.label()), theme::button_secondary)
                        .on_press(Message::DialogStartAgent(*k))
                        .into()
                }))
                .spacing(6)
                .wrap()
                .vertical_spacing(6);
                let body = column![
                    status,
                    field(
                        "Agent arguments",
                        ui::input("e.g. --model opus", args).id(DIALOG_FIRST_INPUT).on_input(Message::DialogArgs),
                    ),
                    start,
                    muted_text(
                        "Claude Code, Codex, Grok and Antigravity are detected automatically, also when you start \
                         them yourself, and Terminal Rooster follows the session they are in (including /clear). \
                         After a restart each terminal resumes its own conversation, not just the most recent one.",
                    )
                    .size(12),
                    field(
                        "Resume command (used when no agent is running)",
                        ui::input("e.g. npm run dev", resume)
                            .on_input(Message::DialogResume)
                            .on_submit(Message::DialogSubmit),
                    ),
                    keep_running(*keep, s.pane(*pane).is_some_and(|p| p.keep_running)),
                ]
                .spacing(14);
                DialogParts::new("Terminal settings", body).confirm("Save", false)
            }
            Dialog::InstallAgent { kind, command, .. } => {
                let label = kind.label();
                let body = column![
                    para(format!("{label} isn't installed. Its installer runs in this terminal, then {label} starts.")),
                    ui::note(Tone::Neutral, text(command).font(MONO).size(12)),
                ]
                .spacing(12);
                DialogParts::new(format!("Install {label}?"), body).confirm("Install", false)
            }
            Dialog::DictationModel { .. } => {
                let model = self.prefs.dictation_model;
                let mb = model.download_size().div_ceil(1_000_000);
                let body = para(format!(
                    "Dictation turns speech into text on this computer, with Whisper. It needs Whisper's {} model: \
                     a {mb} MB download into Terminal Rooster's own folder, done once.",
                    crate::dictation::model_name(model)
                ));
                DialogParts::new("Download the speech model?", body).confirm("Download and dictate", false)
            }
        };
        // The worktree, remote and branch lists need room for a path, URL or
        // branch and its buttons.
        let width = match dialog {
            Dialog::Worktree(_) | Dialog::Remotes(_) | Dialog::EditorShortcuts => 620.0,
            Dialog::Archive { .. } | Dialog::AllTasks => 560.0,
            Dialog::Branches(_) => 680.0,
            _ => 500.0,
        };
        modal(parts, width, true)
    }
}
