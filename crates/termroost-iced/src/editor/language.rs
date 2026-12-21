//! Language servers in the built-in editor (`termroost_core::lsp::client`):
//! a file's server hears of it when it opens and each time its text
//! changes, and is asked where something is defined. What it answers moves
//! the cursor there, in whatever file that is, and the places left this way
//! can be gone back to. It is also asked what refers to something (see
//! `usages`), and where else a file names what its cursor is on (see
//! `occurrences`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use iced::widget::operation;
use iced::widget::text_editor::Position;
use iced::widget::{button, column, container, text};
use iced::{Element, Length, Task};
use termroost_core::lsp::client::{
    Answer, Encoding, Event, Hub, Incoming, Location, LookedUp, Refused, Request, RequestId, Status,
};

use super::code::{Content, PopupAt};
use super::menu::{Popup, PopupKind, RENAME_INPUT};
use super::text::Indent;
use super::{DocId, DocKind, EditorMsg, OpenFile, TextDoc, occurrences};
use crate::app::{App, Message};
use crate::keymap::Action;
use crate::theme;

/// What the editor waits to hear from a language server.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// The file it was asked about.
    doc: DocId,
    what: Waiting,
}

#[derive(Clone, Copy, Debug)]
enum Waiting {
    /// Where what is at the cursor is defined.
    Definition,
    /// What refers to what is at this place, the `asked`th time that is
    /// asked, of the text at this version.
    Usages { at: Position, asked: u64, version: u64 },
    /// Where else the file names what the name starting at `word` names, in
    /// the text at this version.
    Occurrences { word: Position, version: u64 },
    /// What is at this place: its type, its documentation.
    Info(Position),
    /// Whether what is at this place can be renamed.
    CanRename(Position),
    /// The changes a rename makes, asked for the text at this version.
    Renamed { version: u64 },
    /// The changes that format the file, as its text was at this version.
    Formatted { version: u64 },
}

/// How many places jumped from are kept to go back to.
const MAX_JUMPS: usize = 100;

/// A place the cursor was at, to go back to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    path: PathBuf,
    line: usize,
    /// In bytes.
    column: usize,
}

/// The editor's side of the language servers.
#[derive(Debug)]
pub struct Lsp {
    pub hub: Hub,
    asked: HashMap<RequestId, Asked>,
    /// Where in its line the cursor of a file goes once it is on the line
    /// (see [`EditorMsg::GoTo`]), as a server counts.
    columns: HashMap<DocId, (u32, Encoding)>,
    /// The places jumped from, oldest first, and where among them the
    /// cursor is: going back steps down, going forward up.
    jumps: Vec<Place>,
    jump_at: usize,
    /// Something to say under the text of a file: what came of what was
    /// asked there.
    pub note: Option<(DocId, String)>,
    /// The list of a file's problems shows under its text.
    pub problems_open: bool,
    /// How often usages were asked for: those last asked for are shown.
    pub(super) usages_asked: u64,
    /// Where else a file names what its cursor is on, being asked.
    pub(super) occurrences: occurrences::Asking,
    /// The files whose servers are being looked for.
    looking: HashSet<DocId>,
}

impl Default for Lsp {
    fn default() -> Self {
        Lsp {
            // Tests open files without starting the servers this computer has.
            hub: if cfg!(test) { Hub::idle() } else { Hub::new() },
            asked: HashMap::new(),
            columns: HashMap::new(),
            jumps: Vec::new(),
            jump_at: 0,
            note: None,
            looking: HashSet::new(),
            problems_open: false,
            usages_asked: 0,
            occurrences: occurrences::Asking::default(),
        }
    }
}

impl Lsp {
    /// The byte of `line` the cursor of file `id` goes to, if a server
    /// named one: asked once, when the cursor gets to the line.
    pub(super) fn take_column(&mut self, id: DocId, line: &str) -> Option<usize> {
        self.columns.remove(&id).map(|(character, encoding)| encoding.column(line, character))
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.jump_at > 0
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        self.jump_at + 1 < self.jumps.len()
    }

    /// A file closed: nothing waits for it any more.
    pub(super) fn forget(&mut self, id: DocId) {
        self.columns.remove(&id);
        self.looking.remove(&id);
        self.asked.retain(|_, asked| asked.doc != id);
        self.occurrences.forget(id);
        if self.note.as_ref().is_some_and(|(doc, _)| *doc == id) {
            self.note = None;
        }
    }
}

/// Said when a file's server is asked something before it was found.
const STILL_LOOKING: &str = "Still looking for this file's language server; try again in a moment.";

/// The word the cursor is in or just after: where it starts, and its text.
pub(super) fn word_at(content: &Content, at: Position) -> Option<(Position, String)> {
    let line = content.line(at.line)?.text.into_owned();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    // A place from before the text changed may be inside a character now.
    let mut column = at.column.min(line.len());
    while !line.is_char_boundary(column) {
        column -= 1;
    }
    let start = line[..column].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(column, |(i, _)| i);
    let end = column + line[column..].chars().take_while(|c| is_word(*c)).map(char::len_utf8).sum::<usize>();
    (end > start).then(|| (Position { line: at.line, column: start }, line[start..end].to_owned()))
}

/// The text of a file as its server gets it: its lines, each ended the
/// same way.
pub(super) fn text_of(doc: &TextDoc) -> String {
    doc.content.lines().map(|line| line.text).collect::<Vec<_>>().join("\n")
}

impl App {
    /// Whether a file of the built-in editor has a server that answers.
    pub(super) fn lsp_ready(&self, path: &Path) -> bool {
        matches!(self.lsp.hub.status(path), Status::Ready(_) | Status::Busy(..))
    }

    /// A file was read into the built-in editor: its language's server
    /// hears of it. Where that isn't installed, whether it can be is looked
    /// at, to offer it.
    pub(super) fn lsp_open(&mut self, id: DocId) -> Task<Message> {
        // Language servers run on this computer, for its files: a file on
        // another one has none (see `lsp_there`).
        if self.doc_machine(id).is_remote() {
            return Task::none();
        }
        let Some((_, doc)) = self.doc(id) else { return Task::none() };
        let (path, look_up) = (doc.path.clone(), self.lsp.hub.look_up());
        self.lsp.looking.insert(id);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(look_up(&path));
        });
        Task::perform(async move { rx.recv().await.ok() }, move |found| match found {
            Some(found) => Message::Editor(EditorMsg::ServersFound(id, Box::new(found))),
            None => Message::Noop,
        })
    }

    /// The servers of a file open in the built-in editor were looked up:
    /// they hear of it, as it is by now.
    pub(super) fn lsp_found(&mut self, id: DocId, found: &LookedUp) -> Task<Message> {
        self.lsp.looking.remove(&id);
        if self.lsp.note.as_ref().is_some_and(|(doc, note)| *doc == id && note == STILL_LOOKING) {
            self.lsp.note = None;
        }
        if self.doc(id).is_some() && !self.lsp.hub.is_current(found) {
            // One was installed, or ended, since.
            return self.lsp_open(id);
        }
        let Some(OpenFile { path, kind: DocKind::Text(doc), .. }) = self.doc_mut(id) else { return Task::none() };
        let path = path.clone();
        doc.synced = Some(doc.version);
        let text = text_of(doc);
        self.lsp.hub.open_found(&path, text, found);
        match self.lsp.hub.missing(&path) {
            Some(package) => self.languages_wanted(&[package]),
            None => Task::none(),
        }
    }

    /// Whether the text of a file changed since its server last heard.
    pub(crate) fn lsp_stale(&self) -> bool {
        self.lsp.hub.is_running()
            && self.editors.values().flat_map(|f| &f.open).any(|d| match &d.kind {
                DocKind::Text(t) => t.synced.is_some_and(|synced| synced != t.version),
                _ => false,
            })
    }

    /// Tells the servers of the text of every file that changed since they
    /// last heard.
    pub(super) fn lsp_sync(&mut self) {
        let stale: Vec<DocId> = self
            .editors
            .values()
            .flat_map(|f| &f.open)
            .filter(|d| matches!(&d.kind, DocKind::Text(t) if t.synced.is_some_and(|synced| synced != t.version)))
            .map(|d| d.id)
            .collect();
        for id in stale {
            self.lsp_sync_doc(id);
        }
    }

    /// Tells a file's server of its text as it is now.
    pub(super) fn lsp_sync_doc(&mut self, id: DocId) {
        let Some(OpenFile { path, kind: DocKind::Text(doc), .. }) = self.doc_mut(id) else { return };
        if doc.synced.is_none_or(|synced| synced == doc.version) {
            return;
        }
        doc.synced = Some(doc.version);
        let (path, text) = (path.clone(), text_of(doc));
        self.lsp.hub.change(&path, text);
    }

    /// A file of the built-in editor closed: its server hears, unless the
    /// file is open in another session too.
    pub(super) fn lsp_close(&mut self, path: &Path) {
        let still_open =
            self.editors.values().flat_map(|f| &f.open).any(|d| matches!(d.kind, DocKind::Text(_)) && d.path == path);
        if !still_open {
            self.lsp.hub.close(path);
        }
    }

    /// A file was written: its server hears (some check a project then).
    pub(super) fn lsp_saved(&mut self, id: DocId) {
        self.lsp_sync_doc(id);
        if let Some((_, doc)) = self.doc(id) {
            let path = doc.path.clone();
            self.lsp.hub.saved(&path);
        }
    }

    /// Asks the server of a file something, once it has heard of the text
    /// as it is. Why not, if it can't be asked, is said under the text.
    fn lsp_ask(&mut self, id: DocId, request: Request, what: Waiting) {
        if let Some(host) = self.doc_machine(id).host() {
            let why = format!("Language servers don't run for files on another computer ({host}) yet.");
            self.lsp.note = Some((id, why));
            return;
        }
        self.lsp_sync_doc(id);
        let Some((_, doc)) = self.doc(id) else { return };
        let path = doc.path.clone();
        match self.lsp.hub.request(&path, request) {
            Ok(asked) => {
                self.lsp.asked.insert(asked, Asked { doc: id, what });
            }
            Err(Refused::NotServed) if self.lsp.looking.contains(&id) => {
                self.lsp.note = Some((id, STILL_LOOKING.to_owned()));
            }
            Err(refused) => self.lsp.note = Some((id, format!("{refused}."))),
        }
    }

    /// Where the cursor of a file in the built-in editor is.
    fn cursor_of(&mut self, id: DocId) -> Option<Position> {
        self.text_mut(id).map(|doc| doc.content.cursor().position)
    }

    /// Asks where what is at the cursor of a file is defined; the cursor
    /// goes there when the answer comes.
    pub(super) fn go_to_definition(&mut self, id: DocId) -> Task<Message> {
        if let Some(at) = self.cursor_of(id) {
            self.lsp_ask(id, Request::Definition((at.line, at.column)), Waiting::Definition);
        }
        Task::none()
    }

    /// Asks what refers to what is at the cursor of a file: its usages,
    /// which show where the settings say when the answer comes.
    pub(super) fn show_usages(&mut self, id: DocId) -> Task<Message> {
        let Some(at) = self.cursor_of(id) else { return Task::none() };
        // Every file as it is: any of them may refer to it.
        self.lsp_sync();
        // Asked again before an answer came: only this one is shown.
        self.lsp.usages_asked += 1;
        let asked = self.lsp.usages_asked;
        let version = self.text_mut(id).map_or(0, |doc| doc.version);
        self.lsp_ask(id, Request::References((at.line, at.column)), Waiting::Usages { at, asked, version });
        Task::none()
    }

    /// Asks where else file `id` names what the name starting at `word`
    /// does (see `occurrences`), as its text is at `version`. Unlike what is
    /// asked for, nothing is said when it can't be asked: returns whether
    /// it was.
    pub(super) fn ask_occurrences(&mut self, id: DocId, word: Position, version: u64) -> bool {
        self.lsp_sync_doc(id);
        let Some((_, doc)) = self.doc(id) else { return false };
        let path = doc.path.clone();
        match self.lsp.hub.request(&path, Request::Occurrences((word.line, word.column))) {
            Ok(asked) => {
                self.lsp.asked.insert(asked, Asked { doc: id, what: Waiting::Occurrences { word, version } });
                true
            }
            Err(_) => false,
        }
    }

    /// Asks what is at the cursor of a file; a card over the text says,
    /// when the answer comes.
    pub(super) fn show_info(&mut self, id: DocId) -> Task<Message> {
        if let Some(at) = self.cursor_of(id) {
            self.lsp_ask(id, Request::Hover((at.line, at.column)), Waiting::Info(at));
        }
        Task::none()
    }

    /// Asks whether what is at the cursor of a file can be renamed. If so
    /// a box opens there to type its new name in.
    pub(super) fn rename_symbol(&mut self, id: DocId) -> Task<Message> {
        let Some(at) = self.cursor_of(id) else { return Task::none() };
        // Every file as it is: the server changes them as it knows them.
        self.lsp_sync();
        let Some((_, doc)) = self.doc(id) else { return Task::none() };
        let path = doc.path.clone();
        match self.lsp.hub.request(&path, Request::PrepareRename((at.line, at.column))) {
            Ok(asked) => {
                self.lsp.asked.insert(asked, Asked { doc: id, what: Waiting::CanRename(at) });
                Task::none()
            }
            // A server that can't say what is there: the word at the cursor,
            // which it may still rename.
            Err(Refused::Unsupported(_)) => {
                let word = self.text_mut(id).and_then(|doc| word_at(&doc.content, at));
                match word {
                    Some((start, name)) => self.open_rename(id, at, start, name),
                    None => {
                        self.lsp.note = Some((id, "Nothing to rename here.".into()));
                        Task::none()
                    }
                }
            }
            Err(refused) => {
                self.lsp.note = Some((id, format!("{refused}.")));
                Task::none()
            }
        }
    }

    /// Opens the box a new name is typed in, over the name at `start`, with
    /// the keyboard and the old name selected.
    fn open_rename(&mut self, id: DocId, at: Position, start: Position, name: String) -> Task<Message> {
        let kind = PopupKind::Rename { at, was: name.clone(), name };
        self.editor_popup = Some(Popup { doc: id, at: PopupAt::Text(start), kind });
        Task::batch([operation::focus(RENAME_INPUT), operation::select_all(RENAME_INPUT)])
    }

    /// The new name was typed: the server is asked for the changes that
    /// rename makes.
    pub(super) fn submit_rename(&mut self) -> Task<Message> {
        let Some(Popup { doc: id, kind: PopupKind::Rename { at, name, was }, .. }) = self.editor_popup.take() else {
            return Task::none();
        };
        let name = name.trim().to_owned();
        if !name.is_empty() && name != was {
            let version = self.text_mut(id).map_or(0, |doc| doc.version);
            self.lsp_sync();
            self.lsp_ask(id, Request::Rename((at.line, at.column), name), Waiting::Renamed { version });
        }
        self.focus_active()
    }

    /// Asks for a file formatted as its language's formatter would have it.
    pub(super) fn format_file(&mut self, id: DocId) -> Task<Message> {
        let Some(doc) = self.text_mut(id) else { return Task::none() };
        let (tab_size, spaces) = match doc.indent {
            Indent::Tabs => (4, false),
            Indent::Spaces(n) => (u32::try_from(n).unwrap_or(4), true),
        };
        let version = doc.version;
        self.lsp_ask(id, Request::Format { tab_size, spaces }, Waiting::Formatted { version });
        Task::none()
    }

    /// A message from a language server: what it answers, finds or says.
    pub(super) fn lsp_incoming(&mut self, incoming: Vec<Incoming>) -> Task<Message> {
        let mut tasks = Vec::new();
        for event in incoming.into_iter().flat_map(|i| self.lsp.hub.handle(i)).collect::<Vec<_>>() {
            match event {
                Event::Answered { id, answer } => {
                    if let Some(asked) = self.lsp.asked.remove(&id) {
                        tasks.push(self.lsp_answered(asked, answer));
                    } else if !self.map_answered(id, &answer) {
                        self.completion_answered(id, answer);
                    }
                }
                Event::Said { server, message, error: true } => self.lsp_say(format!("{server}: {message}")),
                Event::Stopped { server, .. } => self.lsp_say(format!("{server} stopped.")),
                Event::Diagnostics { path, items } => self.set_problems(&path, items),
                Event::Changed => self.completion_server_changed(),
                Event::Said { .. } => {}
            }
        }
        // A map on screen has more to ask, now that some is answered.
        tasks.push(self.map_goes_on());
        Task::batch(tasks)
    }

    /// Says something under the text of the file on screen.
    fn lsp_say(&mut self, what: String) {
        if let Some(doc) = self.shown_doc().filter(|d| matches!(d.kind, DocKind::Text(_))) {
            self.lsp.note = Some((doc.id, what));
        }
    }

    /// A server answered what it was asked about a file.
    fn lsp_answered(&mut self, asked: Asked, answer: Result<Answer, String>) -> Task<Message> {
        let id = asked.doc;
        // Asked as the cursor moves, not by the user: a failure isn't said.
        if let Waiting::Occurrences { word, version } = asked.what {
            let found = match answer {
                Ok(Answer::Occurrences(found)) => Some(found),
                _ => None,
            };
            self.occurrences_answered(id, word, version, found);
            return Task::none();
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(why) => {
                self.lsp.note = Some((id, why));
                return Task::none();
            }
        };
        match (asked.what, answer) {
            (Waiting::Definition, Answer::Definition(mut places)) => match places.len() {
                0 => {
                    let note = self.nothing_found(id, "No definition found.");
                    self.lsp.note = Some((id, note));
                    Task::none()
                }
                1 => self.jump_to(id, places.remove(0)),
                // Several (parts of one class, say): which one is picked.
                _ => {
                    let Some(at) = self.cursor_of(id) else { return Task::none() };
                    self.editor_popup = Some(Popup { doc: id, at: PopupAt::Text(at), kind: PopupKind::Places(places) });
                    Task::none()
                }
            },
            (Waiting::Usages { at, asked, version }, Answer::References(places)) => {
                self.usages_answered(id, at, asked, version, places)
            }
            // What is at a place the cursor has left since isn't shown there.
            (Waiting::Info(at) | Waiting::CanRename(at), _) if self.cursor_of(id) != Some(at) => Task::none(),
            (Waiting::Info(at), Answer::Hover(said)) => {
                match said {
                    Some(said) => {
                        self.editor_popup = Some(Popup { doc: id, at: PopupAt::Text(at), kind: PopupKind::Info(said) });
                    }
                    None => self.lsp.note = Some((id, self.nothing_found(id, "Nothing to say about this."))),
                }
                Task::none()
            }
            (Waiting::CanRename(at), Answer::PrepareRename(found)) => match found {
                Some(found) => {
                    let start = Position { line: found.start.0, column: found.start.1 };
                    self.open_rename(id, at, start, found.name)
                }
                None => {
                    self.lsp.note = Some((id, self.nothing_found(id, "Nothing to rename here.")));
                    Task::none()
                }
            },
            (Waiting::Renamed { version }, Answer::Rename(changes)) => {
                // The server counted places in the text as it was then.
                if self.text_mut(id).is_some_and(|doc| doc.version != version) {
                    self.lsp.note = Some((id, "Not renamed: the text changed meanwhile.".into()));
                    return Task::none();
                }
                self.rename_in_files(id, changes)
            }
            (Waiting::Formatted { version }, Answer::Format(edits, encoding)) => {
                if self.text_mut(id).is_some_and(|doc| doc.version != version) {
                    self.lsp.note = Some((id, "Not formatted: the text changed meanwhile.".into()));
                    return Task::none();
                }
                if self.edit_doc(id, &edits, encoding, super::edits::Caret::Keep) {
                    return self.text_changed(id);
                }
                self.lsp.note = Some((id, "Nothing to format.".into()));
                Task::none()
            }
            // An answer of another kind than was asked for: none at all.
            _ => Task::none(),
        }
    }

    /// What to say when a file's server had no answer: `nothing`, and that
    /// it is still busy, if it is. A server that hasn't taken in a project
    /// yet knows little of it.
    pub(super) fn nothing_found(&self, id: DocId, nothing: &str) -> String {
        let status = self.doc(id).map(|(_, doc)| self.lsp.hub.status(&doc.path));
        match status {
            Some(Status::Busy(server, what)) => format!("{nothing} {server} is still busy ({what})."),
            _ => nothing.to_owned(),
        }
    }

    /// Where the cursor of file `id` is, as a place to come back to.
    fn cursor_place(&mut self, id: DocId) -> Option<Place> {
        let at = self.cursor_of(id)?;
        let path = self.doc(id)?.1.path.clone();
        Some(Place { path, line: at.line, column: at.column })
    }

    /// Moves the cursor from file `from` to `place` in some file, opening
    /// it if need be, and keeps where it was to go back to.
    pub(super) fn jump_to(&mut self, from: DocId, place: Location) -> Task<Message> {
        self.editor_popup = None;
        if let Some(here) = self.cursor_place(from) {
            // What could be gone forward to is another way now.
            self.lsp.jumps.truncate(self.lsp.jump_at);
            self.lsp.jumps.push(here);
            // The oldest go once there are too many to walk back through.
            let extra = self.lsp.jumps.len().saturating_sub(MAX_JUMPS);
            self.lsp.jumps.drain(..extra);
            self.lsp.jump_at = self.lsp.jumps.len();
        }
        let start = place.range.start;
        self.open_at_column(place.path, start.line as usize, (start.character, place.encoding))
    }

    /// Moves the cursor to `place` from wherever it is in the file on
    /// screen (which can be gone back to), as for a usage picked from a
    /// list.
    pub(crate) fn go_to_place(&mut self, place: Location) -> Task<Message> {
        let from = self.shown_doc().filter(|doc| matches!(doc.kind, DocKind::Text(_))).map(|doc| doc.id);
        match from {
            Some(from) => self.jump_to(from, place),
            // From the terminals, or a file the built-in editor doesn't show.
            None => {
                self.editor_popup = None;
                let start = place.range.start;
                self.open_at_column(place.path, start.line as usize, (start.character, place.encoding))
            }
        }
    }

    /// Moves the cursor of an open file to `line` (from 0), at `column` of
    /// it.
    pub(super) fn go_to_column(&mut self, id: DocId, line: usize, column: (u32, Encoding)) -> Task<Message> {
        self.lsp.columns.insert(id, column);
        self.go_to_line(id, u32::try_from(line + 1).unwrap_or(u32::MAX))
    }

    /// Opens a file with the cursor on `line` (from 0), at `column` of it.
    fn open_at_column(&mut self, path: PathBuf, line: usize, column: (u32, Encoding)) -> Task<Message> {
        let line_number = u32::try_from(line + 1).unwrap_or(u32::MAX);
        let opened = self.open_file_at(path, Some(line_number));
        // The file is on screen now, read or not: its cursor gets the column
        // when it gets to the line.
        if let Some(id) = self.session_files().and_then(|f| f.shown) {
            self.lsp.columns.insert(id, column);
        }
        opened
    }

    /// Goes back to where the cursor was before the last jump, or forward
    /// again to where it was gone back from.
    pub(super) fn go_back(&mut self, id: DocId, forward: bool) -> Task<Message> {
        let lsp = &self.lsp;
        if !(if forward { lsp.can_go_forward() } else { lsp.can_go_back() }) {
            return Task::none();
        }
        // The place gone back from is one to go forward to.
        if !forward
            && self.lsp.jump_at == self.lsp.jumps.len()
            && let Some(here) = self.cursor_place(id)
        {
            self.lsp.jumps.push(here);
        }
        self.lsp.jump_at = if forward { self.lsp.jump_at + 1 } else { self.lsp.jump_at - 1 };
        let Some(place) = self.lsp.jumps.get(self.lsp.jump_at).cloned() else { return Task::none() };
        let column = u32::try_from(place.column).unwrap_or(u32::MAX);
        self.open_at_column(place.path, place.line, (column, Encoding::Utf8))
    }

    /// The mouse's back button was pressed, or its `forward` one, wherever
    /// the pointer is: with a file of the built-in editor on screen, that
    /// goes back or forward as the editor's own shortcuts do.
    pub(crate) fn back_button(&mut self, forward: bool) -> Task<Message> {
        // Not behind a dialog or a question, and not from the settings.
        if self.dialog.is_some() || self.asks.open() || self.settings.is_some() {
            return Task::none();
        }
        if !forward && self.map_back() {
            return Task::none();
        }
        let shown = self.shown_doc().filter(|doc| matches!(doc.kind, DocKind::Text(_))).map(|doc| doc.id);
        match shown {
            Some(id) => self.run_editor_action(id, if forward { Action::GoForward } else { Action::GoBack }),
            None => Task::none(),
        }
    }

    /// Where a file's language support stands, for the line under its text:
    /// nothing for a file no server knows, or one that is ready.
    pub(super) fn lsp_status(&self, path: &Path) -> Option<String> {
        match self.lsp.hub.status(path) {
            Status::None | Status::NotInstalled(_) => None,
            Status::Starting(server) => Some(format!("Starting {server}…")),
            Status::Ready(server) => Some(server.to_owned()),
            Status::Busy(server, what) => Some(format!("{server}: {what}")),
            Status::Stopped(server) => Some(format!("{server} stopped")),
        }
    }

    /// The places something is defined at, to pick one of.
    pub(super) fn places_menu<'a>(&'a self, id: DocId, places: &'a [Location]) -> Element<'a, Message> {
        let mut items = column![];
        for (index, place) in places.iter().enumerate() {
            let label = format!("{}:{}", self.doc_label(&place.path), place.range.start.line + 1);
            items = items.push(
                button(text(label).size(13).wrapping(text::Wrapping::None))
                    .width(Length::Fill)
                    .padding([5, 10])
                    .style(theme::row_button)
                    .on_press(Message::Editor(EditorMsg::JumpTo(id, index))),
            );
        }
        container(items).padding(4).width(360).style(theme::menu).into()
    }
}

#[cfg(test)]
mod tests {
    use termroost_core::lsp::client::{Pos, Range};

    use super::super::tests::{app_with_a_project, arrive, open};
    use super::*;

    /// A place a server names: `line`, from `character` on.
    fn place(path: &Path, line: u32, character: u32) -> Location {
        let range = Range { start: Pos { line, character }, end: Pos { line, character: character + 1 } };
        Location { path: path.to_path_buf(), range, encoding: Encoding::Utf16 }
    }

    #[test]
    fn the_cursor_goes_to_a_definition_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
        std::fs::write(&b, "first\n    lét x = 1;\nlast\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let id = open(&mut app, &a);
        app.text_mut(id).unwrap().content.set_cursor(Position { line: 2, column: 3 });
        let asked = Asked { doc: id, what: Waiting::Definition };

        // Nothing there: said under the text, and the cursor stays.
        let _ = app.lsp_answered(asked, Ok(Answer::Definition(vec![])));
        assert_eq!(app.lsp.note, Some((id, "No definition found.".to_owned())));
        assert!(!app.lsp.can_go_back());
        let _ = app.lsp_answered(asked, Err("no such thing".into()));
        assert_eq!(app.lsp.note, Some((id, "no such thing".to_owned())));

        // In another file: it opens, with the cursor on the character the
        // server counted to (é is one of its characters, and two bytes).
        let _ = app.lsp_answered(asked, Ok(Answer::Definition(vec![place(&b, 1, 8)])));
        assert_eq!(arrive(&mut app, 1), (b.clone(), Position { line: 1, column: 9 }));
        assert!(app.lsp.can_go_back() && !app.lsp.can_go_forward());

        let there = app.shown_doc().unwrap().id;
        let _ = app.update(Message::Editor(EditorMsg::Run(there, crate::keymap::Action::GoBack)));
        assert_eq!(arrive(&mut app, 2), (a.clone(), Position { line: 2, column: 3 }));
        assert!(!app.lsp.can_go_back() && app.lsp.can_go_forward());
        let _ = app.update(Message::Editor(EditorMsg::Run(id, crate::keymap::Action::GoForward)));
        assert_eq!(arrive(&mut app, 1), (b.clone(), Position { line: 1, column: 9 }));
        assert!(!app.lsp.can_go_forward());

        // In the same file: no other is opened.
        let _ = app.lsp_answered(
            Asked { doc: there, what: Waiting::Definition },
            Ok(Answer::Definition(vec![place(&b, 2, 2)])),
        );
        assert_eq!(arrive(&mut app, 2), (b.clone(), Position { line: 2, column: 2 }));
        assert_eq!(app.session_files().unwrap().open.len(), 2);
    }

    #[test]
    fn the_mouses_back_and_forward_buttons_go_back_and_forward() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
        std::fs::write(&b, "first\nsecond\nlast\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let id = open(&mut app, &a);
        app.text_mut(id).unwrap().content.set_cursor(Position { line: 2, column: 3 });
        let back = || Message::BackButton { forward: false };

        // Nowhere to go back to yet.
        let _ = app.update(back());
        assert_eq!(app.shown_doc().unwrap().path, a);

        let asked = Asked { doc: id, what: Waiting::Definition };
        let _ = app.lsp_answered(asked, Ok(Answer::Definition(vec![place(&b, 1, 2)])));
        assert_eq!(arrive(&mut app, 1), (b.clone(), Position { line: 1, column: 2 }));
        let there = app.shown_doc().unwrap().id;

        // Not from behind a dialog, nor while the terminals are shown.
        app.dialog = Some(crate::app::Dialog::EditorShortcuts);
        let _ = app.update(back());
        app.dialog = None;
        let _ = app.update(Message::Editor(EditorMsg::Show(None)));
        let _ = app.update(back());
        assert!(app.shown_doc().is_none());
        let _ = app.update(Message::Editor(EditorMsg::Show(Some(there))));
        assert!(app.lsp.can_go_back() && !app.lsp.can_go_forward(), "nothing was gone back to");

        let _ = app.update(back());
        assert_eq!(arrive(&mut app, 2), (a.clone(), Position { line: 2, column: 3 }));
        let _ = app.update(Message::BackButton { forward: true });
        assert_eq!(arrive(&mut app, 1), (b.clone(), Position { line: 1, column: 2 }));
        assert!(!app.lsp.can_go_forward());
    }

    #[test]
    fn the_window_says_when_the_mouses_back_and_forward_buttons_are_pressed() {
        use iced::mouse::Button;

        let heard = |button| {
            let press = iced::Event::Mouse(iced::mouse::Event::ButtonPressed(button));
            crate::app::window_event(press, iced::event::Status::Ignored, iced::window::Id::unique())
        };
        assert!(matches!(heard(Button::Back), Some(Message::BackButton { forward: false })));
        assert!(matches!(heard(Button::Forward), Some(Message::BackButton { forward: true })));
        assert!(heard(Button::Left).is_none());
        assert!(heard(Button::Other(6)).is_none());
    }

    #[test]
    fn one_of_several_definitions_is_picked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let id = open(&mut app, &a);
        let places = vec![place(&a, 0, 1), place(&a, 2, 4)];
        let _ = app.lsp_answered(Asked { doc: id, what: Waiting::Definition }, Ok(Answer::Definition(places)));
        assert!(matches!(&app.editor_popup, Some(Popup { kind: PopupKind::Places(places), .. }) if places.len() == 2));
        assert_eq!(app.text_mut(id).unwrap().content.cursor().position, Position { line: 0, column: 0 }, "not yet");

        let _ = app.update(Message::Editor(EditorMsg::JumpTo(id, 1)));
        assert!(app.editor_popup.is_none());
        assert_eq!(arrive(&mut app, 2), (a, Position { line: 2, column: 4 }));
    }

    #[test]
    fn a_file_whose_server_is_looked_for_says_that() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let path = root.join("a.rs");
        let _ = app.open_file(path.clone());
        let id = app.shown_doc().unwrap().id;
        let read = super::super::disk::read(&termroost_core::Machine::Local, &path);
        let looking = app.update(Message::Editor(EditorMsg::Loaded(id, read)));
        let ask = || Message::Editor(EditorMsg::Run(id, crate::keymap::Action::GoToDefinition));
        let _ = app.update(ask());
        assert_eq!(app.lsp.note, Some((id, STILL_LOOKING.to_owned())));

        // Something is installed before the answer comes: looked for again.
        app.lsp.hub.installed_changed();
        crate::run_task(&mut app, looking);
        assert!(app.lsp.looking.is_empty() && app.lsp.hub.missing(&path).is_some());
        assert!(app.lsp.note.as_ref().is_none_or(|(_, note)| note != STILL_LOOKING));
        let _ = app.update(ask());
        assert_eq!(app.lsp.note, Some((id, "Rust support isn't installed.".to_owned())));
    }

    #[test]
    fn a_file_no_server_knows_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let text = open(&mut app, &root.join("a.txt"));
        let _ = app.update(Message::Editor(EditorMsg::Run(text, crate::keymap::Action::GoToDefinition)));
        assert_eq!(app.lsp.note, Some((text, "No language server for this file.".to_owned())));
        assert!(!app.lsp_ready(&root.join("a.txt")));
        assert_eq!(app.lsp_status(&root.join("a.txt")), None);

        // Rust, with no rust-analyzer (as in these tests): its support can be installed.
        let rust = open(&mut app, &root.join("a.rs"));
        let _ = app.update(Message::Editor(EditorMsg::Run(rust, crate::keymap::Action::GoToDefinition)));
        assert_eq!(app.lsp.note, Some((rust, "Rust support isn't installed.".to_owned())));
        assert!(app.lsp.hub.missing(&root.join("a.rs")).is_some());
        assert!(!app.lsp.hub.is_running());
    }
}

#[cfg(test)]
mod edit_tests {
    use std::time::{Duration, Instant};

    use termroost_core::lsp::client::{FileEdits, Pos, Range, RenameAt, TextEdit, WorkspaceEdit};

    use super::super::tests::{app_with_a_project, open};
    use super::*;

    fn edit(from: (u32, u32), to: (u32, u32), new_text: &str) -> TextEdit {
        let pos = |(line, character)| Pos { line, character };
        TextEdit { range: Range { start: pos(from), end: pos(to) }, new_text: new_text.into() }
    }

    fn text(app: &mut App, id: DocId) -> String {
        text_of(app.text_mut(id).unwrap())
    }

    #[test]
    fn a_symbol_is_renamed_in_open_files_and_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        std::fs::write(&a, "let old = 1;\nold\n").unwrap();
        std::fs::write(&b, "use old;\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let id = open(&mut app, &a);
        let at = Position { line: 1, column: 1 };
        app.text_mut(id).unwrap().content.set_cursor(at);

        // What is there can be renamed: a box opens on it, holding its name.
        let found = RenameAt { start: (1, 0), end: (1, 3), name: "old".into() };
        let _ =
            app.lsp_answered(Asked { doc: id, what: Waiting::CanRename(at) }, Ok(Answer::PrepareRename(Some(found))));
        let Some(Popup { at: PopupAt::Text(over), kind: PopupKind::Rename { name, .. }, .. }) = &app.editor_popup
        else {
            panic!("no box: {:?}", app.editor_popup);
        };
        assert_eq!((*over, name.as_str()), (Position { line: 1, column: 0 }, "old"));
        let _ = app.update(Message::Editor(EditorMsg::RenameInput("new".into())));
        // No server in these tests: asking for the rename is refused, and said so.
        let _ = app.update(Message::Editor(EditorMsg::RenameSubmit));
        assert!(app.editor_popup.is_none());
        assert_eq!(app.lsp.note, Some((id, "No language server for this file.".to_owned())));
        // The same name, or none: nothing is asked.
        app.lsp.note = None;
        let kind = PopupKind::Rename { at, name: " old ".into(), was: "old".into() };
        app.editor_popup = Some(Popup { doc: id, at: PopupAt::Text(at), kind });
        let _ = app.update(Message::Editor(EditorMsg::RenameSubmit));
        assert_eq!(app.lsp.note, None);

        // The server's changes: to the open file's text, and to the other on disk.
        let version = app.text_mut(id).unwrap().version;
        let files = vec![
            FileEdits { path: a.clone(), edits: vec![edit((0, 4), (0, 7), "new"), edit((1, 0), (1, 3), "new")] },
            FileEdits { path: b.clone(), edits: vec![edit((0, 4), (0, 7), "new")] },
        ];
        let changes = WorkspaceEdit { files, encoding: Encoding::Utf16, more: false };
        let asked = Asked { doc: id, what: Waiting::Renamed { version } };
        let _ = app.lsp_answered(asked, Ok(Answer::Rename(changes.clone())));
        assert_eq!(text(&mut app, id), "let new = 1;\nnew\n");
        assert!(app.doc(id).unwrap().1.modified(), "to be saved by the user");
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&b).unwrap() != "use new;\n" {
            assert!(Instant::now() < deadline, "b.txt wasn't rewritten");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "let old = 1;\nold\n", "the open one isn't written");
        // One step back undoes all of it here.
        let _ = app.update(Message::Editor(EditorMsg::Undo(id)));
        assert_eq!(text(&mut app, id), "let old = 1;\nold\n");

        // Changes counted for a text that has changed since aren't made.
        let typed = iced::widget::text_editor::Action::Edit(iced::widget::text_editor::Edit::Insert('x'));
        let _ = app.update(Message::Editor(EditorMsg::Action(id, typed)));
        let _ = app.lsp_answered(asked, Ok(Answer::Rename(changes)));
        assert_eq!(text(&mut app, id), "let old = 1;\noxld\n");
        assert_eq!(app.lsp.note, Some((id, "Not renamed: the text changed meanwhile.".to_owned())));

        // An answer about a place the cursor has left since is let go.
        app.lsp.note = None;
        let _ = app.lsp_answered(Asked { doc: id, what: Waiting::CanRename(at) }, Ok(Answer::PrepareRename(None)));
        assert_eq!(app.lsp.note, None);
        let DocKind::Text(doc) = &app.shown_doc().unwrap().kind else { panic!("expected text") };
        assert!(app.editor_popup_view(id, doc).is_none(), "a stale answer opens no rename box");
        // Nothing there to rename.
        app.text_mut(id).unwrap().content.set_cursor(at);
        let _ = app.lsp_answered(Asked { doc: id, what: Waiting::CanRename(at) }, Ok(Answer::PrepareRename(None)));
        assert_eq!(app.lsp.note, Some((id, "Nothing to rename here.".to_owned())));
    }

    #[test]
    fn a_file_is_formatted_in_one_step() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        std::fs::write(&a, "fn main(){a();}\n").unwrap();
        let mut app = app_with_a_project(dir.path(), &root);
        let id = open(&mut app, &a);
        let version = app.text_mut(id).unwrap().version;
        let asked = Asked { doc: id, what: Waiting::Formatted { version } };
        let edits = vec![edit((0, 9), (0, 9), " "), edit((0, 10), (0, 10), "\n    "), edit((0, 14), (0, 14), "\n")];
        let _ = app.lsp_answered(asked, Ok(Answer::Format(edits.clone(), Encoding::Utf8)));
        assert_eq!(text(&mut app, id), "fn main() {\n    a();\n}\n");
        let _ = app.update(Message::Editor(EditorMsg::Undo(id)));
        assert_eq!(text(&mut app, id), "fn main(){a();}\n");
        assert!(!app.doc(id).unwrap().1.modified(), "back at what is on disk");

        // As it should be already: said, and nothing to undo is added.
        let asked = Asked { doc: id, what: Waiting::Formatted { version: app.text_mut(id).unwrap().version } };
        let _ = app.lsp_answered(asked, Ok(Answer::Format(vec![], Encoding::Utf8)));
        assert_eq!(app.lsp.note, Some((id, "Nothing to format.".to_owned())));
        assert!(!app.text_mut(id).unwrap().history.can_undo());
    }

    #[test]
    fn the_word_at_the_cursor_is_found() {
        let content = Content::with_text("let total_área = sum(x);");
        let at = |column| Position { line: 0, column };
        assert_eq!(word_at(&content, at(6)), Some((at(4), "total_área".to_owned())));
        assert_eq!(word_at(&content, at(4)), Some((at(4), "total_área".to_owned())), "at its start");
        assert_eq!(word_at(&content, at(15)), Some((at(4), "total_área".to_owned())), "just after it");
        assert_eq!(word_at(&content, at(17)), None, "between = and a space");
        assert_eq!(word_at(&content, at(99)), None, "past the end, after `;`");
        assert_eq!(word_at(&content, at(11)), Some((at(4), "total_área".to_owned())), "inside á: before it");
        assert_eq!(word_at(&content, Position { line: 9, column: 0 }), None);
    }
}
