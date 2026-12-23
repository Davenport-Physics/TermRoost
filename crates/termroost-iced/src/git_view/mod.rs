//! Commits clicked in the Git tab, shown in place of the session's
//! terminals like an open file: the message, who made it and when, and
//! what it changed, file by file and hunk by hunk. And the changes not
//! committed yet, which are staged and unstaged there (see `changes`).

mod changes;
mod changes_view;
mod select;
mod sources;
mod view;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use iced::Task;
use iced::keyboard::{Key, Modifiers, key::Physical};
use iced::widget::operation::{self, RelativeOffset};
use iced::widget::text_editor::{self, Content};
use termroost_core::git::{CommitDetails, FileDiff, Repo, Version, WorkingChanges};

pub use changes::{ChangesDoc, Pick, Section};
pub use select::{Selection, Spot};
pub use sources::Sources;
pub(crate) use view::status_tone;

use crate::app::{App, Message};
use crate::diff_lines::{Grab, Source};
use crate::editor::{DocId, DocKind, EditorApp, OpenFile};
use crate::keymap::Action;

/// Widget id of the scrollable a commit is shown in, so a commit picked
/// next starts at its top.
const COMMIT_SCROLL: &str = "commit-scroll";

/// Widget id of the scrollable the uncommitted changes are listed in, so
/// folding or unfolding them all starts at the top.
const CHANGES_SCROLL: &str = "changes-scroll";

/// Files with more changed lines than this start folded.
const FOLD_LINES: usize = 1000;

/// A commit shown in place of the terminals. A session has one at most:
/// another commit picked in the Git tab shows in it instead.
pub struct CommitDoc {
    pub repo: Repo,
    /// The full id.
    pub id: String,
    /// `None` while it is read.
    pub details: Option<Result<CommitDetails, String>>,
    /// Files the user folded or unfolded, by path (big ones start folded).
    pub toggled: HashSet<String>,
    /// Every file folded (by Collapse all) or unfolded (by Expand all),
    /// instead of as they start. Files toggled since are the exceptions.
    pub all_folded: Option<bool>,
    /// The message once read, its subject and the rest, to select and copy
    /// from (not to change).
    pub subject: Content,
    pub body: Content,
    /// Text selected in the changes, to copy.
    pub selection: Option<Selection>,
}

/// The subject of a commit's message or the rest of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessagePart {
    Subject,
    Body,
}

/// A commit message's subject (its first line) and the rest, without the
/// blank lines around it.
fn split_message(message: &str) -> (&str, &str) {
    match message.split_once('\n') {
        Some((subject, body)) => (subject, body.trim()),
        None => (message, ""),
    }
}

impl CommitDoc {
    /// Commit `id` of `repo`, before it is read.
    pub fn new(repo: Repo, id: String) -> Self {
        CommitDoc {
            repo,
            id,
            details: None,
            toggled: HashSet::new(),
            all_folded: None,
            subject: Content::new(),
            body: Content::new(),
            selection: None,
        }
    }

    /// The files it changed, once read.
    fn files(&self) -> &[FileDiff] {
        files_of(&self.details)
    }

    /// Selects from `at` of its changes, pressed, as `grab` says.
    fn select(&mut self, at: Spot, grab: Grab) {
        self.selection = Some(Selection::press(self.files(), at, grab, self.selection.as_ref()));
    }

    /// Takes the selection being dragged on to `at`.
    fn select_to(&mut self, at: Spot) {
        if let Some(s) = self.selection.as_mut().filter(|s| s.dragging) {
            s.drag(files_of(&self.details), at);
        }
    }

    /// The button selecting was let go.
    fn end_select(&mut self) {
        if let Some(s) = &mut self.selection {
            s.dragging = false;
        }
    }

    /// Selects all its changes' text.
    fn select_all(&mut self) {
        self.selection = Selection::all(self.files());
    }

    /// The text selected in its changes (those shown), unless none is.
    fn selected_text(&self) -> Option<String> {
        let text = self.selection.as_ref()?.text(self.files(), |f| !self.folded(f));
        (!text.is_empty()).then_some(text)
    }

    /// The commit as read (or why it couldn't be), its message ready to
    /// select from.
    fn set_details(&mut self, details: Result<CommitDetails, String>) {
        if let Ok(d) = &details {
            let (subject, body) = split_message(&d.message);
            self.subject = Content::with_text(subject);
            self.body = Content::with_text(body);
        }
        self.details = Some(details);
    }

    /// Selects in the message as `action` says, or moves the caret: it is
    /// there to copy from, so edits do nothing.
    fn select_in_message(&mut self, part: MessagePart, action: text_editor::Action) {
        if action.is_edit() {
            return;
        }
        // Selecting there instead.
        if matches!(
            action,
            text_editor::Action::Click(_)
                | text_editor::Action::Drag(_)
                | text_editor::Action::SelectWord
                | text_editor::Action::SelectLine
                | text_editor::Action::SelectAll
        ) {
            self.selection = None;
        }
        match part {
            MessagePart::Subject => self.subject.perform(action),
            MessagePart::Body => self.body.perform(action),
        }
    }

    /// The abbreviated id, for the strip of open files.
    pub fn short(&self) -> &str {
        self.id.get(..7).unwrap_or(&self.id)
    }

    fn folded(&self, file: &FileDiff) -> bool {
        self.all_folded.unwrap_or_else(|| starts_folded(file)) != self.toggled.contains(&file.path)
    }

    /// Folds a file, or unfolds it. What was selected moves, so it goes.
    fn toggle_file(&mut self, path: String) {
        if !self.toggled.remove(&path) {
            self.toggled.insert(path);
        }
        self.selection = None;
    }

    /// Folds every file, or unfolds every file.
    fn fold_all(&mut self, fold: bool) {
        self.all_folded = Some(fold);
        self.toggled.clear();
        self.selection = None;
    }

    /// Whether one of `files` shows its changes: Collapse all would fold it.
    fn any_unfolded(&self, files: &[FileDiff]) -> bool {
        files.iter().any(|f| !self.folded(f))
    }
}

impl std::fmt::Debug for CommitDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the changes: logs must not show what is in people's files.
        f.debug_struct("CommitDoc").field("repo", &self.repo.worktree).field("id", &self.id).finish()
    }
}

/// The files a commit changed, once read.
fn files_of(details: &Option<Result<CommitDetails, String>>) -> &[FileDiff] {
    match details {
        Some(Ok(d)) => &d.files,
        _ => &[],
    }
}

/// Whether a file's changes start folded: too many lines to scroll past.
fn starts_folded(file: &FileDiff) -> bool {
    file.hunks.iter().map(|h| h.lines.len()).sum::<usize>() > FOLD_LINES
}

/// Where a file's hunks are shown: in commit or changes `doc`, in
/// `section` of the changes (`None` in a commit), their lines counted in
/// `version` of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub doc: DocId,
    pub section: Option<Section>,
    pub version: Version,
}

/// A line of a file in a commit or among the changes, right-clicked: its
/// menu opens the file at it or copies it, and it is marked while the menu
/// is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineAt {
    pub place: Place,
    /// The file, relative to the top of the working tree.
    pub path: String,
    /// The hunk (by its index in the file), and the line in it.
    pub hunk: usize,
    pub index: usize,
    /// Where the file is opened, in `place.version`, from 1. None for a
    /// file deleted, which isn't there to open.
    pub line: Option<u32>,
}

impl LineAt {
    /// Which line of hunk `hunk` of file `path` at `place` it is, if one.
    fn index_in(&self, place: &Place, path: &str, hunk: usize) -> Option<usize> {
        (self.place == *place && self.path == path && self.hunk == hunk).then_some(self.index)
    }
}

#[derive(Clone, Debug)]
pub enum GitViewMsg {
    /// Show a commit (by id) of the repository of the session on screen.
    OpenCommit(String),
    /// A commit was read, for the commit view of `DocId`.
    CommitRead(DocId, String, Box<Result<CommitDetails, String>>),
    /// Fold or unfold a file of the commit shown.
    ToggleFile(DocId, String),
    /// Fold (`true`) or unfold every file of the commit shown.
    FoldCommit(DocId, bool),
    /// Selecting in the message of the commit shown, or moving about in it.
    SelectInMessage(DocId, MessagePart, text_editor::Action),
    /// The text of the commit's changes was pressed at this place: select
    /// from there, as `Grab` says.
    SelectFrom(DocId, Spot, Grab),
    /// The pointer pressed on the commit's changes was dragged to this place.
    SelectTo(DocId, Spot),
    /// The button pressed on the commit's changes was let go.
    SelectDone(DocId),
    /// Copy the text selected in the commit's changes.
    CopySelected(DocId),
    /// Copy the text of a line of a hunk.
    CopyLine(LineAt),
    /// Copy the text of the lines chosen among the changes.
    CopyChosen(DocId),
    /// Show the uncommitted changes of the session's repository.
    OpenChanges,
    /// The changes were read (the read's number, for the changes view of `DocId`).
    ChangesRead(DocId, u64, Box<Result<WorkingChanges, String>>),
    /// Fold or unfold a file of the changes.
    ToggleChange(DocId, Section, String),
    /// Fold or unfold a section of the changes.
    ToggleSection(DocId, Section),
    /// Fold (`true`) or unfold every file of the changes.
    FoldAll(DocId, bool),
    /// Stage what is picked, or unstage it when it is staged.
    Move(DocId, Pick),
    /// Take what is picked (a hunk of the unstaged changes, or lines of
    /// it) out of the working tree.
    Revert(DocId, Pick),
    /// It was reverted (what the note says, and the patch taken out), or why
    /// not, and the changes read again.
    Reverted(DocId, u64, Result<(String, String), String>, Box<Result<WorkingChanges, String>>),
    /// Put back what was reverted last.
    UndoRevert(DocId),
    /// Ignore the unstaged change of a file (by path), as shown.
    Ignore(DocId, String),
    /// Stop ignoring a file's change, or marking it as ignored before.
    Unignore(DocId, String),
    /// It was staged, unstaged or ignored (or why not), and the changes read
    /// again.
    Moved(DocId, u64, Result<(), String>, Box<Result<WorkingChanges, String>>),
    /// A line of a hunk was pressed (section, path, hunk, line, keys held).
    ChooseLine(DocId, Section, String, usize, usize, iced::keyboard::Modifiers),
    /// The pointer, pressed on a line, was dragged onto this line of its hunk.
    DragLine(DocId, usize),
    /// Choose no lines.
    ClearChosen(DocId),
    /// Typing and moving about in the commit message.
    MessageEdit(DocId, iced::widget::text_editor::Action),
    /// Amend the last commit instead of making a new one.
    Amend(DocId, bool),
    /// The last commit's message, read to amend it.
    LastMessage(DocId, Result<String, String>),
    /// Commit what is staged with the message written.
    Commit(DocId),
    /// It was committed (what happened) or why not, and the changes read again.
    Committed(DocId, u64, Result<String, String>, Box<Result<WorkingChanges, String>>),
    /// Hide the note about the last stage, unstage or commit.
    DismissNote(DocId),
    /// Whole versions of changed files were read, by blob id (see
    /// `sources`).
    SourcesRead(Vec<(String, Option<Arc<Source>>)>),
    /// Open the menu of a line of a hunk, or close it (`None`).
    LineMenu(Option<LineAt>),
    /// Open the file of a line at that line, where it is now.
    OpenLine(LineAt),
    /// Where the line is in the file now; `None` when the file is gone.
    LineFound(PathBuf, Option<u32>),
    /// The editor app set for lines of diffs was started on a line's file
    /// (named as in an error), or why not.
    AppStarted(String, Result<(), String>),
}

impl GitViewMsg {
    /// Whether the message may be logged: some carry what is in files.
    pub fn loggable(&self) -> bool {
        !matches!(
            self,
            GitViewMsg::CommitRead(..)
                | GitViewMsg::ChangesRead(..)
                | GitViewMsg::Moved(..)
                | GitViewMsg::Reverted(..)
                | GitViewMsg::MessageEdit(..)
                | GitViewMsg::SelectInMessage(..)
                | GitViewMsg::LastMessage(..)
                | GitViewMsg::Committed(..)
                | GitViewMsg::SourcesRead(..)
        )
    }
}

impl App {
    /// The commit shown in place of the session's terminals, if any.
    pub(crate) fn shown_commit(&self) -> Option<&str> {
        match &self.shown_doc()?.kind {
            DocKind::Commit(c) => Some(&c.id),
            _ => None,
        }
    }

    fn commit_doc_mut(&mut self, id: DocId) -> Option<&mut CommitDoc> {
        let doc = self.editors.values_mut().flat_map(|f| f.open.iter_mut()).find(|d| d.id == id)?;
        match &mut doc.kind {
            DocKind::Commit(c) => Some(c),
            _ => None,
        }
    }

    /// Shows commit `id` of the session's repository, in the session's
    /// commit view (made if it has none), reading it on a thread.
    fn open_commit(&mut self, id: String) -> Task<Message> {
        let Some(tab) = self.active_tab_id() else { return Task::none() };
        let Some(repo) = self.active_repo().cloned() else { return Task::none() };
        self.open_files_dirty = true;
        // (The session's commit view, and whether it shows this commit already.)
        let existing = self.session_files().and_then(|f| {
            f.open.iter().find_map(|d| match &d.kind {
                DocKind::Commit(c) => Some((d.id, c.id == id && c.repo == repo && matches!(c.details, Some(Ok(_))))),
                _ => None,
            })
        });
        let fresh = existing.is_none().then(|| self.new_doc_id());
        let files = self.editors.entry(tab).or_default();
        let kind = DocKind::Commit(Box::new(CommitDoc::new(repo.clone(), id.clone())));
        let doc = match (existing, fresh) {
            (Some((doc, true)), _) => {
                files.shown = Some(doc);
                return Task::none();
            }
            (Some((doc, false)), _) => {
                if let Some(d) = files.open.iter_mut().find(|d| d.id == doc) {
                    d.path = repo.worktree.clone();
                    d.kind = kind;
                }
                doc
            }
            (None, Some(doc)) => {
                files.open.push(OpenFile { id: doc, path: repo.worktree.clone(), kind });
                doc
            }
            (None, None) => return Task::none(),
        };
        files.shown = Some(doc);
        let (tx, rx) = async_channel::bounded(1);
        let wanted = id.clone();
        std::thread::spawn(move || {
            let _ = tx.send_blocking(repo.commit_details(&wanted));
        });
        let read = Task::perform(
            async move { rx.recv().await.unwrap_or_else(|_| Err("reading the commit stopped".into())) },
            move |r| Message::GitView(GitViewMsg::CommitRead(doc, id.clone(), Box::new(r))),
        );
        Task::batch([read, operation::snap_to(COMMIT_SCROLL, RelativeOffset::START)])
    }

    pub(crate) fn update_git_view(&mut self, msg: GitViewMsg) -> Task<Message> {
        // A diff came in: its files' whole versions are read for coloring.
        let read = matches!(
            msg,
            GitViewMsg::CommitRead(..)
                | GitViewMsg::ChangesRead(..)
                | GitViewMsg::Moved(..)
                | GitViewMsg::Reverted(..)
                | GitViewMsg::Committed(..)
        );
        let task = self.handle_git_view(msg);
        if read { Task::batch([task, self.read_sources()]) } else { task }
    }

    fn handle_git_view(&mut self, msg: GitViewMsg) -> Task<Message> {
        match msg {
            GitViewMsg::OpenCommit(id) => return self.open_commit(id),
            GitViewMsg::SourcesRead(read) => self.take_sources(read),
            GitViewMsg::CommitRead(doc, id, result) => {
                if let Err(e) = result.as_ref() {
                    tracing::warn!(commit = %id, error = %e, "reading a commit failed");
                }
                // Another commit may have been picked meanwhile.
                if let Some(c) = self.commit_doc_mut(doc).filter(|c| c.id == id) {
                    c.set_details(*result);
                }
            }
            GitViewMsg::SelectInMessage(doc, part, action) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.select_in_message(part, action);
                }
            }
            GitViewMsg::SelectFrom(doc, at, grab) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.select(at, grab);
                }
            }
            GitViewMsg::SelectTo(doc, at) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.select_to(at);
                }
            }
            GitViewMsg::SelectDone(doc) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.end_select();
                }
            }
            GitViewMsg::CopySelected(doc) => {
                self.line_menu = None;
                if let Some(text) = self.commit_doc_mut(doc).and_then(|c| c.selected_text()) {
                    return iced::clipboard::write(text);
                }
            }
            GitViewMsg::CopyLine(at) => {
                self.line_menu = None;
                if let Some(text) = self.line_text(&at) {
                    return iced::clipboard::write(text);
                }
            }
            GitViewMsg::CopyChosen(doc) => {
                self.line_menu = None;
                if let Some(text) = self.changes_doc_mut(doc).and_then(|c| c.chosen_text()) {
                    return iced::clipboard::write(text);
                }
            }
            GitViewMsg::ToggleFile(doc, path) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.toggle_file(path);
                }
            }
            GitViewMsg::FoldCommit(doc, fold) => {
                if let Some(c) = self.commit_doc_mut(doc) {
                    c.fold_all(fold);
                }
                // What was in view has moved: start from the top.
                return operation::snap_to(COMMIT_SCROLL, RelativeOffset::START);
            }
            GitViewMsg::LineMenu(at) => self.line_menu = at,
            GitViewMsg::OpenLine(at) => {
                self.line_menu = None;
                return self.open_line(at);
            }
            // (From a line's menu, too.)
            GitViewMsg::Move(doc, pick) => {
                self.line_menu = None;
                return self.move_pick(doc, pick);
            }
            GitViewMsg::Revert(doc, pick) => {
                self.line_menu = None;
                return self.revert_pick(doc, pick);
            }
            GitViewMsg::LineFound(path, Some(line)) => {
                // An app of this computer can't open a file on another one.
                let app = self.prefs.diff_editor.filter(|_| !self.files_machine().is_remote());
                return match app {
                    Some(app) => self.open_in_app(app, path, line),
                    None => self.open_file_at(path, Some(line)),
                };
            }
            GitViewMsg::LineFound(path, None) => {
                let name = self.file_label(self.active_tab_id(), &path);
                self.error = Some(format!("Can't open {name}: it was moved or deleted since."));
            }
            GitViewMsg::AppStarted(name, Err(e)) => self.error = Some(format!("Can't open {name}: {e}")),
            GitViewMsg::AppStarted(_, Ok(())) => {}
            other => return self.update_changes(other),
        }
        Task::none()
    }

    /// Closes the menu of a line of a hunk, if one is open.
    pub(crate) fn close_line_menu(&mut self) -> bool {
        self.line_menu.take().is_some()
    }

    /// The text of a line of a commit or of the changes, without the `\r`
    /// of a CRLF ending.
    fn line_text(&self, at: &LineAt) -> Option<String> {
        let doc = self.editors.values().flat_map(|f| &f.open).find(|d| d.id == at.place.doc)?;
        let file = match (&doc.kind, at.place.section) {
            (DocKind::Commit(c), _) => c.files().iter().find(|f| f.path == at.path),
            (DocKind::Changes(c), Some(section)) => match &c.changes {
                Some(Ok(changes)) => section.files(changes).find(|f| f.path == at.path),
                _ => None,
            },
            _ => None,
        }?;
        let text = &file.hunks.get(at.hunk)?.lines.get(at.index)?.text;
        Some(text.strip_suffix('\r').unwrap_or(text).to_owned())
    }

    /// A key pressed while a commit is shown: the editor's Copy (or the
    /// terminals') copies the text selected in its changes, and Select all
    /// selects all of it. None for other keys, and while the commit's
    /// message has the keyboard (it takes them itself).
    pub(crate) fn commit_key(&mut self, key: &Key, physical: Physical, mods: Modifiers) -> Option<Task<Message>> {
        if self.dialog.is_some() || self.asks.open() {
            return None;
        }
        let doc = self.shown_doc().filter(|d| matches!(d.kind, DocKind::Commit(_)))?.id;
        let editor = self.keymap.editor_action(key, physical, mods);
        let copy = editor == Some(Action::EditorCopy) || self.keymap.action(key, physical, mods) == Some(Action::Copy);
        let c = self.commit_doc_mut(doc)?;
        if copy {
            return c.selected_text().map(iced::clipboard::write);
        }
        if editor == Some(Action::EditorSelectAll) {
            c.select_all();
            return Some(Task::none());
        }
        None
    }

    /// Opens the file of a line of a commit or of the changes where that
    /// line is now (changes made since move it), finding out on a thread.
    fn open_line(&mut self, at: LineAt) -> Task<Message> {
        let repo =
            self.editors.values().flat_map(|f| &f.open).find(|d| d.id == at.place.doc).and_then(|d| match &d.kind {
                DocKind::Commit(c) => Some(c.repo.clone()),
                DocKind::Changes(c) => Some(c.repo.clone()),
                _ => None,
            });
        let (Some(repo), Some(line)) = (repo, at.line) else { return Task::none() };
        let path = repo.file(&at.path);
        let (tx, rx) = async_channel::bounded(1);
        let file = path.clone();
        std::thread::spawn(move || {
            let found = repo.machine.metadata(&file).is_ok_and(|meta| meta.is_file).then(|| {
                repo.line_now(&at.place.version, &at.path, line).unwrap_or_else(|e| {
                    // Near enough, most of the time.
                    tracing::warn!(error = %e, "following a line to the working tree failed");
                    line
                })
            });
            let _ = tx.send_blocking(found);
        });
        Task::perform(async move { rx.recv().await.ok().flatten() }, move |found| {
            Message::GitView(GitViewMsg::LineFound(path.clone(), found))
        })
    }

    /// Opens `path` at `line` (from 1) in editor app `app`, which is looked
    /// for and started on a thread, once the task runs.
    fn open_in_app(&self, app: EditorApp, path: PathBuf, line: u32) -> Task<Message> {
        let name = self.file_label(self.active_tab_id(), &path);
        let started = async move {
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let _ = tx.send_blocking(app.open(&path, line));
            });
            rx.recv().await.unwrap_or_else(|_| Err(format!("starting {} stopped.", app.name())))
        };
        Task::perform(started, move |result| Message::GitView(GitViewMsg::AppStarted(name.clone(), result)))
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::git::{FileStatus, Hunk};

    use super::*;

    fn file(path: &str, lines: usize) -> FileDiff {
        let line = termroost_core::git::DiffLine {
            kind: termroost_core::git::LineKind::Added,
            text: "x".into(),
            old: None,
            new: None,
            no_newline: false,
        };
        let hunk = Hunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: lines as u32,
            context: String::new(),
            lines: vec![line; lines],
        };
        FileDiff {
            path: path.into(),
            old_path: None,
            status: FileStatus::Added,
            binary: false,
            large: false,
            mode: None,
            blobs: None,
            hunks: vec![hunk],
            lossy: false,
        }
    }

    #[test]
    fn every_file_of_a_commit_folds_and_unfolds_at_once() {
        let repo = Repo {
            machine: Default::default(),
            worktree: "/w".into(),
            git_dir: "/w/.git".into(),
            common_dir: "/w/.git".into(),
        };
        let mut c = CommitDoc::new(repo, "abc".into());
        let (small, big) = (file("small.rs", 3), file("big.rs", FOLD_LINES + 1));
        let files = [small.clone(), big.clone()];
        assert!(!c.folded(&small) && c.folded(&big), "only big files start folded");
        assert!(c.any_unfolded(&files));

        c.fold_all(true);
        assert!(c.folded(&small) && c.folded(&big));
        assert!(!c.any_unfolded(&files));
        // One unfolded by hand is the exception, until all fold or unfold.
        c.toggle_file(small.path.clone());
        assert!(!c.folded(&small));
        assert!(c.any_unfolded(&files));

        c.fold_all(false);
        assert!(!c.folded(&small) && !c.folded(&big), "big files unfold too");
        // Folded by hand after that, a file stays folded.
        c.toggle_file(big.path.clone());
        assert!(c.folded(&big) && !c.folded(&small));
    }

    #[test]
    fn a_commits_message_is_selected_not_changed() {
        use iced::widget::text_editor::{Action, Edit};
        let repo = Repo {
            machine: Default::default(),
            worktree: "/w".into(),
            git_dir: "/w/.git".into(),
            common_dir: "/w/.git".into(),
        };
        let mut c = CommitDoc::new(repo, "abc".into());
        let who = termroost_core::git::Signature { name: "Ann".into(), email: "ann@example.com".into(), time: 0 };
        c.set_details(Ok(CommitDetails {
            id: "abc".into(),
            parents: Vec::new(),
            author: who.clone(),
            committer: who,
            message: "Fix: The thing\n\nIt broke.\nNow it doesn't.\n".into(),
            files: Vec::new(),
        }));
        assert_eq!(c.subject.text(), "Fix: The thing");
        assert_eq!(c.body.text().trim_end(), "It broke.\nNow it doesn't.");

        c.select_in_message(MessagePart::Body, Action::Edit(Edit::Insert('x')));
        c.select_in_message(MessagePart::Body, Action::Edit(Edit::Paste(Arc::new("pasted".into()))));
        assert_eq!(c.body.text().trim_end(), "It broke.\nNow it doesn't.", "not changed");
        c.select_in_message(MessagePart::Body, Action::SelectAll);
        assert_eq!(c.body.selection().as_deref(), Some("It broke.\nNow it doesn't."));
        assert_eq!(c.subject.selection(), None, "only the part selected in");
        c.select_in_message(MessagePart::Subject, Action::SelectWord);
        assert_eq!(c.subject.selection().as_deref(), Some("Fix"));
    }

    #[test]
    fn only_the_line_right_clicked_is_marked() {
        let place = |doc, section, version| Place { doc: DocId::of(doc), section, version };
        let unstaged = place(1, Some(Section::Unstaged), Version::WorkTree);
        let at = LineAt { place: unstaged.clone(), path: "a.rs".into(), hunk: 1, index: 4, line: Some(20) };
        assert_eq!(at.index_in(&unstaged, "a.rs", 1), Some(4));
        assert_eq!(at.index_in(&unstaged, "a.rs", 0), None, "another hunk");
        assert_eq!(at.index_in(&unstaged, "b.rs", 1), None, "another file");
        // The same file staged, or in another commit shown in its place.
        assert_eq!(at.index_in(&place(1, Some(Section::Staged), Version::Index), "a.rs", 1), None);
        let commit = |id: &str| place(2, None, Version::Commit(id.into()));
        let at = LineAt { place: commit("abc"), ..at };
        assert_eq!(at.index_in(&commit("abc"), "a.rs", 1), Some(4));
        assert_eq!(at.index_in(&commit("def"), "a.rs", 1), None);
    }

    /// An app on a database in `dir`, showing commit "abc" of `files` in
    /// place of its session's terminals.
    fn app_showing(dir: &std::path::Path, files: Vec<FileDiff>) -> (App, DocId) {
        let mut app = crate::editor::tests::app_with_a_project(dir, dir);
        let tab = app.active_tab_id().expect("a session");
        let id = app.new_doc_id();
        let repo =
            Repo { machine: Default::default(), worktree: dir.into(), git_dir: dir.into(), common_dir: dir.into() };
        let mut c = CommitDoc::new(repo, "abc".into());
        let who = termroost_core::git::Signature { name: "Ann".into(), email: "ann@example.com".into(), time: 0 };
        let message = "Change: Totals".into();
        let details = CommitDetails {
            id: "abc".into(),
            parents: Vec::new(),
            author: who.clone(),
            committer: who,
            message,
            files,
        };
        c.set_details(Ok(details));
        let session = app.editors.entry(tab).or_default();
        session.open.push(OpenFile { id, path: dir.into(), kind: DocKind::Commit(Box::new(c)) });
        session.shown = Some(id);
        (app, id)
    }

    /// A file of `lines` (each added), changed as `status` says.
    fn changed(path: &str, status: FileStatus, lines: &[&str]) -> FileDiff {
        let lines: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(i, text)| termroost_core::git::DiffLine {
                kind: termroost_core::git::LineKind::Added,
                text: (*text).into(),
                old: None,
                new: Some(i as u32 + 1),
                no_newline: false,
            })
            .collect();
        FileDiff {
            status,
            hunks: vec![Hunk { new_lines: lines.len() as u32, lines, ..file(path, 0).hunks[0].clone() }],
            ..file(path, 0)
        }
    }

    #[test]
    fn text_selected_in_a_commit_is_copied_by_its_keys_and_menu() {
        use iced::keyboard::key::Code;

        use crate::diff_lines::TextPos;

        let dir = tempfile::tempdir().unwrap();
        let files = vec![
            changed("a.rs", FileStatus::Modified, &["let total = a + b;\r", "total"]),
            changed("gone.rs", FileStatus::Deleted, &["fn gone() {}"]),
        ];
        let (mut app, id) = app_showing(dir.path(), files);
        let at = |file, line, char| Spot { file, hunk: 0, pos: TextPos { line, char } };
        let send = |app: &mut App, m| {
            let _ = app.update(Message::GitView(m));
        };
        let selected = |app: &mut App| app.commit_doc_mut(id).and_then(|c| c.selected_text());
        let key = |c: &str, code| (Key::Character(c.into()), Physical::Code(code));
        let (copy, all) = (key("c", Code::KeyC), key("a", Code::KeyA));

        // Cmd on macOS.
        let command = Modifiers::COMMAND;
        assert!(app.commit_key(&copy.0, copy.1, command).is_none(), "nothing selected: Ctrl+C is left alone");
        send(&mut app, GitViewMsg::SelectFrom(id, at(0, 0, 4), Grab::Caret));
        send(&mut app, GitViewMsg::SelectTo(id, at(0, 0, 9)));
        send(&mut app, GitViewMsg::SelectDone(id));
        send(&mut app, GitViewMsg::SelectTo(id, at(0, 0, 12)));
        assert_eq!(selected(&mut app).as_deref(), Some("total"), "let go, it stays");
        assert!(app.commit_key(&copy.0, copy.1, command).is_some(), "Ctrl+C copies it");
        assert!(app.commit_key(&copy.0, copy.1, Modifiers::empty()).is_none());

        // Its menu copies it too, or the line; a deleted file's lines have
        // nothing to open.
        let place = Place { doc: id, section: None, version: Version::Commit("abc".into()) };
        let line = LineAt { place, path: "a.rs".into(), hunk: 0, index: 0, line: Some(1) };
        assert_eq!(app.line_text(&line).as_deref(), Some("let total = a + b;"), "without the \\r");
        let gone = LineAt { path: "gone.rs".into(), line: None, ..line.clone() };
        let items = |app: &mut App, at: &LineAt| {
            send(app, GitViewMsg::LineMenu(Some(at.clone())));
            let fonts = crate::theme::FONTS.iter().map(|font| std::borrow::Cow::Borrowed(*font)).collect();
            let settings = iced::Settings { default_font: crate::theme::UI, fonts, ..iced::Settings::default() };
            let mut ui = iced_test::Simulator::with_size(settings, iced::Size::new(1250.0, 900.0), app.view());
            ["Open at this line", "Copy", "Copy line"].map(|label| ui.find(label).is_ok())
        };
        assert_eq!(items(&mut app, &line), [true, true, true]);
        assert_eq!(items(&mut app, &gone), [false, true, true]);
        send(&mut app, GitViewMsg::CopySelected(id));
        assert_eq!(app.line_menu, None, "copying closes the menu");

        // Ctrl+A selects all, over the files.
        assert!(app.commit_key(&all.0, all.1, command).is_some());
        assert_eq!(selected(&mut app).as_deref(), Some("let total = a + b;\ntotal\nfn gone() {}"));

        // Selecting in the message instead unselects; so does folding.
        let click = text_editor::Action::Click(iced::Point::ORIGIN);
        send(&mut app, GitViewMsg::SelectInMessage(id, MessagePart::Subject, click));
        assert_eq!(selected(&mut app), None);
        send(&mut app, GitViewMsg::SelectFrom(id, at(0, 1, 0), Grab::Line));
        assert_eq!(selected(&mut app).as_deref(), Some("total\n"));
        assert_eq!(items(&mut app, &line), [true, true, true]);
        send(&mut app, GitViewMsg::ToggleFile(id, "gone.rs".into()));
        assert_eq!(selected(&mut app), None);
        assert_eq!(items(&mut app, &line), [true, false, true], "no Copy without a selection");
    }
}
