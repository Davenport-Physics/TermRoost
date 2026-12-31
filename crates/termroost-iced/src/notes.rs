//! The right panel's Notes tab, and the notes popup: text kept for a while,
//! like a scratch file. A note stays, across restarts, until it is closed.
//! Each project has notes of its own; both show the selected project's.

use std::collections::HashMap;

use iced::keyboard::Key;
use iced::keyboard::key::Named;
use iced::widget::text_editor::{Action, Binding, KeyPress, Motion, Status};
use iced::widget::{
    Id, column, container, keyed_column, mouse_area, operation, responsive, row, selector, space, text, text_editor,
    tooltip,
};
use iced::{Alignment, Element, Length, Padding, Rectangle, Size, Task, mouse};
use termroost_core::{Command, Note, NoteId, Outcome, ProjectId};

use crate::app::{App, Dialog, Message, RENAME_INPUT, RenameTarget};
use crate::dialogs::{DialogParts, modal};
use crate::editor::history::{self, History, Snapshot};
use crate::icons::Icon;
use crate::keymap::{self, Keymap};
use crate::sidebar::muted_text;
use crate::theme::{self, MONO, SEMIBOLD};
use crate::ui::{self, icon_button, tip};

const NOTES_LIST: &str = "notes-list";
const SELECTED_CARD: &str = "selected-note-card";
const EDITOR_PADDING: Padding = Padding { top: 4.0, bottom: 4.0, left: 6.0, right: 6.0 };

fn editor_id(note: Option<NoteId>) -> Id {
    match note {
        Some(id) => format!("note-editor-{id}").into(),
        None => "note-draft".into(),
    }
}

/// A note's text as it is being edited.
#[derive(Default)]
pub struct NoteDoc {
    pub content: text_editor::Content,
    history: History,
    /// Changed since the core last got its text.
    unsaved: bool,
}

impl NoteDoc {
    /// With the cursor at the end, so what is typed or pasted goes after the text.
    fn new(text: &str) -> NoteDoc {
        let mut content = text_editor::Content::with_text(text);
        content.perform(Action::Move(text_editor::Motion::DocumentEnd));
        NoteDoc { content, ..NoteDoc::default() }
    }

    /// Top of the active cursor row, relative to the text. Most notes need
    /// no shaping here, even when they extend beyond the viewport.
    fn caret_y(&self, editor: Rectangle, font_size: f32) -> f32 {
        use iced::advanced::graphics::text::Editor as RawEditor;
        use iced::advanced::text::{Editor as _, highlighter::PlainText};
        use text_editor::{Cursor, Selection};

        let at = self.content.cursor().position;
        let line_height = text::LineHeight::default();
        let line = line_height.to_absolute(font_size.into()).0;
        let height = editor.height - EDITOR_PADDING.y();
        if (height / line).round() as usize == self.content.line_count() {
            return at.line as f32 * line;
        }
        if at.line + 1 == self.content.line_count()
            && self.content.line(at.line).is_some_and(|l| l.text.len() == at.column)
        {
            return (height - line).max(0.0);
        }
        // Iced exposes a byte position, but not its wrapped row. Shape through
        // the whole cursor line (a word after the caret can affect wrapping).
        let prefix = self.content.lines().take(at.line + 1).map(|l| l.text.into_owned()).collect::<Vec<_>>().join("\n");
        let mut probe = RawEditor::with_text(&prefix);
        probe.update(
            Size::new(editor.width - EDITOR_PADDING.x(), f32::INFINITY),
            MONO,
            font_size.into(),
            line_height,
            text::Wrapping::WordOrGlyph,
            &mut PlainText,
        );
        probe.move_to(Cursor { position: at, selection: None });
        let Selection::Caret(point) = probe.selection() else { unreachable!("the probe has no selection") };
        point.y
    }
}

/// Query the laid-out editor and its scrollable together. A fully visible
/// editor needs no adjustment. Manual scrolling never requests this operation.
fn follow_caret(note: Option<NoteId>) -> Task<Message> {
    let Some(note) = note else { return Task::none() };
    let editor_id = editor_id(Some(note));
    let list_id = Id::new(NOTES_LIST);
    let mut list = None;
    selector::find(move |candidate: selector::Candidate<'_>| {
        match candidate {
            selector::Candidate::Scrollable { id: Some(id), bounds, translation, .. } if *id == list_id => {
                list = Some((bounds, translation));
            }
            selector::Candidate::Focusable { id: Some(id), bounds, visible_bounds, state }
                if *id == editor_id && state.is_focused() =>
            {
                if !visible_bounds.is_some_and(|b| b.height >= bounds.height) {
                    let (viewport, translation) = list?;
                    return Some(NotesMsg::RevealCaret {
                        note,
                        editor: bounds - translation,
                        viewport,
                        offset: translation.y,
                    });
                }
            }
            _ => {}
        }
        None
    })
    .and_then(|msg| Task::done(Message::Notes(msg)))
}

impl std::fmt::Debug for NoteDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the text: logs must not show what people paste.
        f.debug_struct("NoteDoc").field("lines", &self.content.line_count()).field("unsaved", &self.unsaved).finish()
    }
}

/// The text of the notes, and an empty page for when there are none.
#[derive(Debug, Default)]
pub struct Notes {
    docs: HashMap<NoteId, NoteDoc>,
    /// Shown while there is no note: typing in it makes one.
    draft: NoteDoc,
}

impl Notes {
    pub fn of(notes: &[Note]) -> Notes {
        Notes { docs: notes.iter().map(|n| (n.id, NoteDoc::new(&n.text))).collect(), draft: NoteDoc::default() }
    }

    /// Some note has changes the core doesn't have yet.
    pub fn unsaved(&self) -> bool {
        self.docs.values().any(|d| d.unsaved)
    }

    /// The text of each note with changes the core doesn't have yet.
    pub fn take_unsaved(&mut self) -> Vec<(NoteId, String)> {
        let changed = self.docs.iter_mut().filter(|(_, d)| d.unsaved);
        changed
            .map(|(id, d)| {
                d.unsaved = false;
                (*id, d.content.text())
            })
            .collect()
    }

    /// Takes in the text of notes it doesn't have yet, such as those of a
    /// project back from the archive.
    pub fn adopt(&mut self, notes: &[Note]) {
        for n in notes {
            self.docs.entry(n.id).or_insert_with(|| NoteDoc::new(&n.text));
        }
    }

    /// Drops the text of notes the core no longer has.
    pub fn forget(&mut self, notes: &[NoteId]) {
        for id in notes {
            self.docs.remove(id);
        }
    }

    /// The text being edited for `note` (`None`: the empty page).
    fn doc_mut(&mut self, note: Option<NoteId>) -> Option<&mut NoteDoc> {
        match note {
            Some(id) => self.docs.get_mut(&id),
            None => Some(&mut self.draft),
        }
    }
}

#[derive(Clone, Debug)]
pub enum NotesMsg {
    Show(NoteId),
    New,
    /// Close a note; its text is gone.
    Close(NoteId),
    /// Close every note of the selected project, after asking.
    AskCloseAll,
    CloseAll(ProjectId),
    /// Show the selected project's notes in a popup.
    OpenPopup,
    /// Something done in the editor of a note (`None`: the empty page):
    /// typing, moving, selecting, scrolling.
    Action(Option<NoteId>, Action),
    /// Page motion in visual rows of the current list, upward when negative.
    Page {
        note: Option<NoteId>,
        rows: i32,
        select: bool,
    },
    RevealCaret {
        note: NoteId,
        editor: Rectangle,
        viewport: Rectangle,
        offset: f32,
    },
    Undo(Option<NoteId>),
    Redo(Option<NoteId>),
}

impl NotesMsg {
    /// Whether the message may be logged: actions carry what the user types or pastes.
    pub fn loggable(&self) -> bool {
        !matches!(self, NotesMsg::Action(..) | NotesMsg::RevealCaret { .. })
    }
}

impl App {
    /// The note to focus: the one picked last in the selected project,
    /// else its first.
    pub(crate) fn shown_note(&self) -> Option<NoteId> {
        let s = self.core.state();
        let project = s.selected_project?;
        let picked = self.prefs.shown_notes.get(&project).copied();
        let picked = picked.filter(|id| s.note(*id).is_some_and(|n| n.project == project));
        picked.or_else(|| s.notes_of(project).next().map(|n| n.id))
    }

    fn show_note(&mut self, project: ProjectId, note: Option<NoteId>) {
        let changed = match note {
            Some(id) => self.prefs.shown_notes.insert(project, id) != Some(id),
            None => self.prefs.shown_notes.remove(&project).is_some(),
        };
        if changed {
            self.mark_prefs();
        }
    }

    /// Restore the keyboard and reveal the current editor when opening a list
    /// of cards or changing the selection with a header control.
    pub(crate) fn focus_note(&self) -> Task<Message> {
        let note = self.shown_note();
        let focus = operation::focus(editor_id(note));
        let reveal = selector::find(Id::new(SELECTED_CARD)).then(move |target| {
            let Some(card) = target else { return Task::none() };
            if card.visible_bounds().is_some_and(|visible| visible.height >= card.bounds().height) {
                return Task::none();
            }
            selector::find(Id::new(NOTES_LIST)).then(move |target| {
                let Some(selector::Target::Scrollable { bounds, content_bounds, .. }) = target else {
                    return Task::none();
                };
                if card.bounds().height > bounds.height {
                    return follow_caret(note);
                }
                let y = card.bounds().y - content_bounds.y;
                operation::scroll_to(NOTES_LIST, operation::AbsoluteOffset { x: None, y: Some(y) })
            })
        });
        focus.chain(reveal)
    }

    pub(crate) fn update_notes(&mut self, msg: NotesMsg) -> Task<Message> {
        match msg {
            NotesMsg::Show(id) => {
                if self.rename.as_ref().is_some_and(|r| r.target != RenameTarget::Note(id)) {
                    self.rename = None;
                }
                // On the second press, leave focus to the double-click rename.
                if self.shown_note() == Some(id) {
                    return Task::none();
                }
                let Some(project) = self.core.state().note(id).map(|n| n.project) else { return Task::none() };
                self.show_note(project, Some(id));
                return operation::focus(editor_id(Some(id)));
            }
            NotesMsg::New => {
                let Some(project) = self.core.state().selected_project else { return Task::none() };
                if let Some(Outcome::Note(id)) = self.dispatch(Command::CreateNote { project, title: None }) {
                    self.notes.docs.insert(id, NoteDoc::default());
                    self.show_note(project, Some(id));
                }
            }
            NotesMsg::Close(id) => {
                let s = self.core.state();
                let Some(project) = s.note(id).map(|n| n.project) else { return Task::none() };
                let notes: Vec<&Note> = s.notes_of(project).collect();
                let next = match notes.iter().position(|n| n.id == id) {
                    // The note after it, else the one before.
                    Some(i) if self.shown_note() == Some(id) => {
                        notes.get(i + 1).or_else(|| i.checked_sub(1).and_then(|i| notes.get(i))).map(|n| n.id)
                    }
                    _ => self.shown_note(),
                };
                self.dispatch(Command::CloseNote(id));
                self.notes.docs.remove(&id);
                if self.rename.as_ref().is_some_and(|r| r.target == RenameTarget::Note(id)) {
                    self.rename = None;
                }
                self.show_note(project, next);
            }
            NotesMsg::AskCloseAll => {
                let Some(project) = self.core.state().selected_project else { return Task::none() };
                self.rename = None;
                let popup = matches!(self.dialog, Some(Dialog::Notes));
                self.dialog = Some(Dialog::CloseAllNotes { project, popup });
                return Task::none();
            }
            NotesMsg::CloseAll(project) => {
                let closed: Vec<NoteId> = self.core.state().notes_of(project).map(|n| n.id).collect();
                self.dispatch(Command::CloseAllNotes(project));
                self.notes.forget(&closed);
                self.show_note(project, None);
            }
            NotesMsg::OpenPopup => {
                if self.core.state().selected_project.is_none() {
                    return Task::none();
                }
                // A name being changed elsewhere would keep the keyboard from the note.
                self.rename = None;
                self.dialog = Some(Dialog::Notes);
            }
            NotesMsg::Action(note, action) => return self.note_action(note, action),
            NotesMsg::Page { note, rows, select } => {
                if let Some(doc) = self.notes.doc_mut(note) {
                    doc.history.close_step();
                    let motion = if rows < 0 { Motion::Up } else { Motion::Down };
                    for _ in 0..rows.unsigned_abs() {
                        doc.content.perform(if select { Action::Select(motion) } else { Action::Move(motion) });
                    }
                }
                return follow_caret(note);
            }
            NotesMsg::RevealCaret { note, editor, viewport, offset } => {
                if self.shown_note() != Some(note) {
                    return Task::none();
                }
                let line = text::LineHeight::default().to_absolute(self.prefs.font_size.into()).0;
                let top = editor.y + EDITOR_PADDING.top + self.notes.docs[&note].caret_y(editor, self.prefs.font_size);
                let shift = (top - viewport.y).min(0.0) + (top + line - viewport.y - viewport.height).max(0.0);
                if shift != 0.0 {
                    return operation::scroll_to(
                        NOTES_LIST,
                        operation::AbsoluteOffset { x: None, y: Some(offset + shift) },
                    );
                }
                return Task::none();
            }
            NotesMsg::Undo(note) | NotesMsg::Redo(note) => {
                let undo = matches!(msg, NotesMsg::Undo(_));
                if let Some(doc) = self.notes.doc_mut(note) {
                    let current = Snapshot::of(&doc.content, 0);
                    let target = if undo { doc.history.undo(current) } else { doc.history.redo(current) };
                    if let Some(target) = target {
                        target.restore(&mut doc.content);
                        doc.unsaved = note.is_some();
                        return follow_caret(note);
                    }
                }
                return Task::none();
            }
        }
        self.focus_note()
    }

    /// Typing on the empty page makes it a note.
    fn note_action(&mut self, note: Option<NoteId>, action: Action) -> Task<Message> {
        let mut task = Task::none();
        let note = match (note, &action) {
            (None, Action::Edit(_)) => {
                let Some(project) = self.core.state().selected_project else { return task };
                let Some(Outcome::Note(id)) = self.dispatch(Command::CreateNote { project, title: None }) else {
                    return task;
                };
                let draft = std::mem::take(&mut self.notes.draft);
                self.notes.docs.insert(id, draft);
                self.show_note(project, Some(id));
                // The new card replaces the draft widget.
                task = operation::focus(editor_id(Some(id)));
                Some(id)
            }
            (Some(id), Action::Click(_) | Action::SelectWord | Action::SelectLine) => {
                let Some(project) = self.core.state().note(id).map(|n| n.project) else { return task };
                self.show_note(project, Some(id));
                self.rename = None;
                Some(id)
            }
            _ => note,
        };
        let Some(doc) = self.notes.doc_mut(note) else { return task };
        let follow = matches!(action, Action::Edit(_) | Action::Move(_) | Action::Select(_) | Action::SelectAll);
        match &action {
            Action::Edit(edit) => {
                doc.history.before_edit(history::Kind::of(edit), &doc.content, 0);
                doc.content.perform(action);
                doc.unsaved = true;
            }
            // Scrolling doesn't end what is being typed; moving the cursor does.
            Action::Scroll { .. } => doc.content.perform(action),
            _ => {
                doc.history.close_step();
                doc.content.perform(action);
            }
        }
        if follow { task.chain(follow_caret(note)) } else { task }
    }

    /// The Notes tab of the right panel.
    pub(crate) fn view_notes(&self) -> Element<'_, Message> {
        let Some(project) = self.core.state().selected_project else { return space::horizontal().width(0).into() };
        // One at a time: the popup's editor and name box have the same ids.
        if matches!(self.dialog, Some(Dialog::Notes)) {
            return muted_text("Open in the notes popup.").into();
        }
        // Keys go to a dialog, not to the editor behind it.
        self.notes_page(project, Length::Fill, self.dialog.is_none())
    }

    /// The notes popup: the selected project's notes over everything else,
    /// as big as the window allows.
    pub(crate) fn view_notes_popup(&self) -> Element<'_, Message> {
        let s = self.core.state();
        let (width, height) = self.prefs.window.map_or((1400.0, 860.0), |w| (w.width, w.height));
        let parts = match s.selected_project.and_then(|p| s.project(p)) {
            Some(project) => {
                // The card's title, padding and margins take about 260 px.
                let page = self.notes_page(project.id, Length::Fixed((height - 260.0).clamp(160.0, 640.0)), true);
                DialogParts::new(format!("Notes · {}", project.name), page)
            }
            None => DialogParts::new("Notes", muted_text("No project is selected.")),
        };
        modal(parts, (width - 96.0).clamp(360.0, 860.0), true)
    }

    /// The project's notes share a scrollable stack beneath the controls.
    fn notes_page(&self, project: ProjectId, height: Length, takes_keys: bool) -> Element<'_, Message> {
        let s = self.core.state();
        let shown = self.shown_note();
        let n = s.notes_of(project).count();
        let count = match n {
            0 => "No notes".to_owned(),
            1 => "1 note".to_owned(),
            n => format!("{n} notes"),
        };
        let close_all: Element<'_, Message> = if n == 0 {
            space::horizontal().width(0).into()
        } else {
            ui::small("Close all", theme::button_secondary).on_press(Message::Notes(NotesMsg::AskCloseAll)).into()
        };
        let header = row![
            muted_text(count),
            space::horizontal(),
            icon_button(Icon::Plus, Message::Notes(NotesMsg::New), "New note"),
            close_all,
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let list = responsive(move |size| {
            let line = text::LineHeight::default().to_absolute(self.prefs.font_size.into()).0;
            let rows = (size.height / line).floor().max(1.0) as i32;
            let cards: Element<'_, Message> = if n == 0 {
                let draft = self.note_editor(None, &self.notes.draft, takes_keys, rows);
                container(draft).padding(8).style(theme::card).into()
            } else {
                keyed_column(s.notes_of(project).map(|note| {
                    let id = Some(note.id);
                    let header = self.note_header(note, shown == id);
                    let editor = self.note_editor(id, &self.notes.docs[&note.id], takes_keys, rows);
                    let mut card = container(column![header, editor].spacing(2)).padding(8).style(theme::card);
                    if shown == id {
                        card = card.id(SELECTED_CARD);
                    }
                    (id, card.into())
                }))
                .spacing(8)
                .into()
            };
            ui::scroll(container(cards).padding(Padding::new(2.0).right(12))).id(NOTES_LIST).height(Length::Fill).into()
        })
        .height(height);
        column![header, list].spacing(8).into()
    }

    fn note_editor<'a>(
        &'a self,
        id: Option<NoteId>,
        doc: &'a NoteDoc,
        takes_keys: bool,
        rows: i32,
    ) -> Element<'a, Message> {
        let keymap = self.keymap.clone();
        let mut editor = text_editor(&doc.content)
            .id(editor_id(id))
            .placeholder("Type or paste…")
            .font(MONO)
            .size(self.prefs.font_size)
            .padding(EDITOR_PADDING)
            .wrapping(text::Wrapping::WordOrGlyph)
            .height(Length::Shrink)
            .key_binding(move |press| binding(&keymap, id, press))
            .style(theme::selectable_text);
        if takes_keys {
            editor = editor.on_action(move |action| {
                // The editor grows without a height limit. A page is the number
                // of wrapped rows in the viewport, including when extending a selection.
                let (rows, select) = match action {
                    Action::Move(Motion::PageUp) => (-rows, false),
                    Action::Move(Motion::PageDown) => (rows, false),
                    Action::Select(Motion::PageUp) => (-rows, true),
                    Action::Select(Motion::PageDown) => (rows, true),
                    other => return Message::Notes(NotesMsg::Action(id, other)),
                };
                Message::Notes(NotesMsg::Page { note: id, rows, select })
            });
        }
        editor.into()
    }

    /// The card title (double click to rename) and its close button.
    fn note_header<'a>(&'a self, note: &'a Note, selected: bool) -> Element<'a, Message> {
        let id = note.id;
        let close = icon_button(Icon::Close, Message::Notes(NotesMsg::Close(id)), "Close");
        if let Some(r) = self.rename.as_ref().filter(|r| r.target == RenameTarget::Note(id)) {
            let input = ui::input("Name", &r.value)
                .id(RENAME_INPUT)
                .on_input(Message::RenameInput)
                .on_submit(Message::RenameCommit)
                .size(theme::TEXT_SM)
                .padding([2, 8])
                .width(Length::Fill);
            return row![input, close].align_y(Alignment::Center).into();
        }
        let font = if selected { SEMIBOLD } else { theme::UI };
        let name = container(text(&note.title).size(theme::TEXT_SM).font(font)).width(Length::Fill).padding([2, 6]);
        let name = mouse_area(name)
            .on_press(Message::Notes(NotesMsg::Show(id)))
            .on_double_click(Message::StartRename(RenameTarget::Note(id)))
            .interaction(mouse::Interaction::Pointer);
        row![tip(name, "Double-click to rename", tooltip::Position::Bottom), close].align_y(Alignment::Center).into()
    }
}

/// What a key press does in a note's editor (`note`, `None` for the empty
/// page), on top of iced's own keys: undo, redo, Tab, and the app's shortcuts.
fn binding(keymap: &Keymap, note: Option<NoteId>, press: KeyPress) -> Option<Binding<Message>> {
    // An editor without the keyboard takes no keys.
    if !matches!(press.status, Status::Focused { .. }) {
        return None;
    }
    match keymap.action(&press.key, press.physical_key, press.modifiers) {
        // The terminal copy/paste shortcuts work here too (Ctrl+Insert, Shift+Insert).
        Some(keymap::Action::Copy) => return Some(Binding::Copy),
        Some(keymap::Action::Paste) => return Some(Binding::Paste),
        // App shortcuts reach the app (iced's bindings take Ctrl+Shift+C/X/V/A).
        Some(action) if !action.in_terminal() => return None,
        _ => {}
    }
    let mods = press.modifiers;
    // Not with Alt: AltGr arrives as Ctrl+Alt and types characters.
    if mods.command() && !mods.alt() {
        let msg = match press.key.to_latin(press.physical_key) {
            Some('z') if mods.shift() => Some(NotesMsg::Redo(note)),
            Some('z') => Some(NotesMsg::Undo(note)),
            Some('y') => Some(NotesMsg::Redo(note)),
            _ => None,
        };
        if let Some(msg) = msg {
            return Some(Binding::Custom(Message::Notes(msg)));
        }
    }
    match press.key.as_ref() {
        // iced lets go of the keyboard on Escape, then typing goes nowhere.
        Key::Named(Named::Escape) => None,
        Key::Named(Named::Tab) if mods.is_empty() => Some(Binding::Insert('\t')),
        _ => crate::keymap::text_keys(press),
    }
}

#[cfg(test)]
mod workflow_tests;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use iced::keyboard::Modifiers;
    use iced::keyboard::key::{Code, Physical};

    use super::*;

    fn press(key: Key, code: Code, mods: Modifiers, text: Option<&str>) -> KeyPress {
        KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Code(code),
            modifiers: mods,
            text: text.map(Into::into),
            status: Status::Focused { is_hovered: false },
        }
    }

    fn describe(b: Option<Binding<Message>>) -> String {
        match b {
            None => "none".into(),
            Some(Binding::Custom(Message::Notes(NotesMsg::Undo(_)))) => "undo".into(),
            Some(Binding::Custom(Message::Notes(NotesMsg::Redo(_)))) => "redo".into(),
            Some(Binding::Insert(c)) => format!("insert {c:?}"),
            Some(Binding::Copy) => "copy".into(),
            Some(Binding::Paste) => "paste".into(),
            Some(other) => format!("{other:?}"),
        }
    }

    #[test]
    fn note_keys() {
        let keymap = Keymap::new(&BTreeMap::new());
        let b = |p| describe(binding(&keymap, Some(NoteId(1)), p));
        let ctrl = Modifiers::CTRL;
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        // What the editing shortcuts are held with.
        let held = if cfg!(target_os = "macos") { Modifiers::LOGO } else { Modifiers::CTRL };
        let letter = |c: &str, code, mods: Modifiers| {
            // With Ctrl held the text is a control character, as on Windows.
            press(Key::Character(c.into()), code, mods, (!mods.control()).then_some(c))
        };
        assert_eq!(b(letter("z", Code::KeyZ, held)), "undo");
        assert_eq!(b(letter("y", Code::KeyY, held)), "redo");
        assert_eq!(b(letter("z", Code::KeyZ, held | Modifiers::SHIFT)), "redo");
        assert_eq!(b(letter("v", Code::KeyV, held)), "paste");
        assert_eq!(b(letter("v", Code::KeyV, ctrl_shift)), "paste");
        assert_eq!(b(letter("a", Code::KeyA, Modifiers::empty())), "insert 'a'");
        assert_eq!(b(letter("s", Code::KeyS, held)), "none", "nothing to save: notes keep themselves");
        assert_eq!(b(letter("k", Code::KeyK, ctrl_shift)), "none", "Show / hide tasks reaches the app");
        let named = |key, code, mods| press(Key::Named(key), code, mods, None);
        assert_eq!(b(named(Named::Tab, Code::Tab, Modifiers::empty())), "insert '\\t'");
        assert_eq!(b(named(Named::Tab, Code::Tab, ctrl)), "none", "Ctrl+Tab is the next session");
        assert_eq!(b(named(Named::Escape, Code::Escape, Modifiers::empty())), "none", "keeps the keyboard");
    }

    #[test]
    fn a_note_without_the_keyboard_takes_no_keys() {
        let keymap = Keymap::new(&BTreeMap::new());
        let mut p = press(Key::Character("z".into()), Code::KeyZ, Modifiers::CTRL, None);
        p.status = Status::Active;
        assert!(binding(&keymap, None, p).is_none());
    }

    /// An app on a database of its own, with one project selected whose
    /// terminal runs a program that only waits.
    pub(super) fn app_with_a_project(dir: &std::path::Path) -> (App, ProjectId) {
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
        let created = Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None };
        let Ok(Outcome::Project(project)) = core.dispatch(created) else { panic!("no project") };
        (App::new(core, None).0, project)
    }

    #[test]
    fn cards_fit_their_text_and_share_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with_a_project(dir.path());
        let _ = app.update(Message::ShowPanel(crate::side_panel::SideTab::Notes));
        let screen = iced::Size::new(1200.0, 720.0);
        let settings = iced::Settings {
            default_font: theme::UI,
            default_text_size: theme::TEXT.into(),
            fonts: theme::FONTS.iter().map(|font| std::borrow::Cow::Borrowed(*font)).collect(),
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings.clone(), screen, app.view());
        ui.click(editor_id(None)).unwrap();
        let _ = ui.typewrite("a");
        for message in ui.into_messages() {
            let _ = app.update(message);
        }
        let first = app.shown_note().unwrap();
        let _ = app.update(Message::Notes(NotesMsg::New));
        let second = app.shown_note().unwrap();
        let mut ui = iced_test::Simulator::with_size(settings.clone(), screen, app.view());
        let a = ui.find(editor_id(Some(first))).unwrap().visible_bounds().unwrap();
        let b = ui.click(editor_id(Some(second))).unwrap().visible_bounds().unwrap();
        assert!(a.height < 80.0 && b.height < 80.0 && a.y + a.height < b.y);
        let _ = ui.typewrite("second");
        ui.click(editor_id(Some(first))).unwrap();
        let long = " wrapped words".repeat(32);
        let _ = ui.typewrite(&long);
        for message in ui.into_messages() {
            let _ = app.update(message);
        }
        assert_eq!(app.shown_note(), Some(first));
        assert!(app.notes.docs[&first].content.text().contains(&long));
        assert_eq!(app.notes.docs[&second].content.text(), "second");

        let mut ui = iced_test::Simulator::with_size(settings.clone(), screen, app.view());
        let wrapped = ui.find(editor_id(Some(first))).unwrap().bounds();
        let next = ui.find(editor_id(Some(second))).unwrap().bounds();
        assert!(wrapped.height > a.height * 3.0 && next.y > wrapped.y + wrapped.height);
        drop(ui);

        // A wheel over the body of a note scrolls the stack even when the
        // window is too short to show the next card.
        let mut ui =
            iced_test::Simulator::with_size(settings.clone(), iced::Size::new(screen.width, 320.0), app.view());
        assert!(ui.find(editor_id(Some(second))).unwrap().visible_bounds().is_none());
        let body = ui.find(editor_id(Some(first))).unwrap().visible_bounds().unwrap();
        ui.point_at(body.center());
        let _ = ui.simulate([iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: -20.0 },
        })]);
        ui.click(editor_id(Some(second))).unwrap();
        drop(ui);

        let _ = app.update(Message::Shortcut(keymap::Action::NotesPopup));
        let mut ui = iced_test::Simulator::with_size(settings, screen, app.view());
        let wider = ui.find(editor_id(Some(first))).unwrap().visible_bounds().unwrap();
        assert!(wider.width > wrapped.width && wider.height < wrapped.height);
        assert!(ui.find(editor_id(Some(second))).unwrap().visible_bounds().is_some());
    }

    #[test]
    fn the_notes_popup() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, project) = app_with_a_project(dir.path());
        let popup = |app: &App| matches!(app.dialog, Some(Dialog::Notes));
        let notes = |app: &App| app.core.state().notes_of(project).count();

        let _ = app.update(Message::Shortcut(keymap::Action::NotesPopup));
        assert!(popup(&app), "the shortcut opens it");
        let typed = Action::Edit(text_editor::Edit::Insert('x'));
        let _ = app.update(Message::Notes(NotesMsg::Action(None, typed)));
        assert_eq!(notes(&app), 1, "typing makes a note of the project");

        let _ = app.update(Message::Notes(NotesMsg::AskCloseAll));
        assert!(matches!(app.dialog, Some(Dialog::CloseAllNotes { popup: true, .. })));
        let _ = app.update(Message::DialogCancel);
        assert!(popup(&app) && notes(&app) == 1, "not closing them: back to the popup");
        let _ = app.update(Message::Notes(NotesMsg::AskCloseAll));
        let _ = app.update(Message::Enter);
        assert!(popup(&app) && notes(&app) == 0, "closing them: back to the popup");

        let _ = app.update(Message::Notes(NotesMsg::New));
        let note = app.core.state().notes_of(project).next().unwrap().id;
        let _ = app.update(Message::StartRename(RenameTarget::Note(note)));
        let _ = app.update(Message::Escape);
        assert!(app.rename.is_none() && popup(&app), "Escape stops renaming, not the popup");
        let _ = app.update(Message::StartRename(RenameTarget::Note(note)));
        let _ = app.update(Message::Shortcut(keymap::Action::NotesPopup));
        assert!(app.dialog.is_none(), "the shortcut closes it again");
        assert!(app.rename.is_none(), "with the name being changed in it");

        let _ = app.update(Message::Shortcut(keymap::Action::NotesPopup));
        let _ = app.update(Message::Escape);
        assert!(app.dialog.is_none(), "Escape closes it");
    }
}
