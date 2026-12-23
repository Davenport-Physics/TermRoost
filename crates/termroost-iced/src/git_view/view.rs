//! How commits and their changes look: a card with the message and who
//! made it, then each file in a frame, its hunks under it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use iced::widget::text_editor::{Binding, Content, KeyPress, Status};
use iced::widget::{Column, Row, button, center, column, container, row, space, text, text_editor};
use iced::{Alignment, Element, Font, Length};
use termroost_core::git::{CommitDetails, FileDiff, FileStatus, Hunk, Signature, Version};

use super::changes_view::{copy_items, hunk_items};
use super::{COMMIT_SCROLL, CommitDoc, GitViewMsg, LineAt, MessagePart, Place, Selection, Spot};
use crate::app::{App, Message};
use crate::context_menu::context_menu;
use crate::diff_lines::{self, DiffLines, FileColors};
use crate::editor::code_theme::CodeTheme;
use crate::editor::{DocId, DocKind};
use crate::files::FilesMsg;
use crate::icons::{Icon, icon};
use crate::keymap::{Action, Keymap};
use crate::sidebar::muted_text;
use crate::theme::{self, MONO, SEMIBOLD, Tone};
use crate::ui::{self, icon_button};

/// Width of the labels before a commit's author, committer, id and parents.
const LABEL_WIDTH: f32 = 76.0;

impl App {
    /// A commit, in place of the terminals.
    pub(crate) fn view_commit<'a>(&'a self, doc: DocId, c: &'a CommitDoc) -> Element<'a, Message> {
        let d = match &c.details {
            None => return center(muted_text("Reading the commit…").size(theme::TEXT)).into(),
            Some(Err(e)) => return container(ui::note_text(Tone::Danger, e)).padding(12).into(),
            Some(Ok(d)) => d,
        };
        // Its branches and tags, as the log shows them.
        let log = self.log_of(&c.repo);
        let refs = log
            .and_then(|l| l.commits.as_ref()?.as_ref().ok()?.iter().find(|x| x.id == d.id))
            .map_or(&[][..], |x| &x.refs[..]);
        let mut page = column![commit_card(doc, c, d, refs, &self.keymap), summary(doc, c, &d.files)].spacing(12);
        let theme = self.diff_theme();
        for (index, file) in d.files.iter().enumerate() {
            let open = (file.status != FileStatus::Deleted).then(|| {
                let path = c.repo.file(&file.path);
                icon_button(Icon::Open, Message::Files(FilesMsg::Open(path)), "Open the file as it is now")
            });
            let toggle = Message::GitView(GitViewMsg::ToggleFile(doc, file.path.clone()));
            let folded = c.folded(file);
            let mut block = column![file_header(file, folded, toggle, row(open))];
            if !folded {
                let colors = self.sources.colors(file, theme);
                let place = Place { doc, section: None, version: Version::Commit(d.id.clone()) };
                let font_size = self.prefs.font_size;
                let shown = Shown { place, menu: self.line_menu.as_ref(), selection: c.selection.as_ref(), index };
                block = block.push(file_body(&shown, file, font_size, theme, colors));
            }
            page = page.push(container(block).width(Length::Fill).style(theme::diff_file));
        }
        let page =
            ui::scroll(container(page).padding(iced::Padding { top: 4.0, right: 14.0, bottom: 12.0, left: 4.0 }))
                .id(COMMIT_SCROLL)
                .height(Length::Fill);
        self.with_line_menu(doc, page)
    }

    /// `page` (of commit or changes `doc`), with the menu of a line of its
    /// hunks where it was right-clicked, while it is open.
    pub(super) fn with_line_menu<'a>(
        &'a self,
        doc: DocId,
        page: impl Into<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let menu = self.line_menu.as_ref().filter(|m| m.place.doc == doc).map(|at| self.line_menu(at));
        context_menu(page, menu, Message::GitView(GitViewMsg::LineMenu(None))).at_pointer().into()
    }

    /// The menu of a line of a hunk: it opens the file there, copies the
    /// text selected or the line (among the changes, the lines chosen), and
    /// there stages, unstages or reverts the hunk (or the lines chosen in it).
    fn line_menu<'a>(&'a self, at: &LineAt) -> Element<'a, Message> {
        let item = |label: String, press: Option<Message>| {
            button(text(label).size(13))
                .width(Length::Fill)
                .padding([5, 10])
                .style(theme::row_button)
                .on_press_maybe(press)
                .into()
        };
        let mut items: Vec<Element<'a, Message>> = Vec::new();
        if at.line.is_some() {
            items.push(item("Open at this line".into(), Some(Message::GitView(GitViewMsg::OpenLine(at.clone())))));
        }
        let doc = self.editors.values().flat_map(|f| &f.open).find(|d| d.id == at.place.doc);
        if let Some(DocKind::Changes(c)) = doc.map(|d| &d.kind) {
            items.extend(copy_items(c, at).into_iter().map(|(label, m)| item(label, Some(Message::GitView(m)))));
            items.extend(hunk_items(c, at).into_iter().map(|(label, press)| item(label, press)));
        } else {
            if let Some(DocKind::Commit(c)) = doc.map(|d| &d.kind)
                && c.selection.as_ref().is_some_and(|s| !s.is_empty())
            {
                items.push(item("Copy".into(), Some(Message::GitView(GitViewMsg::CopySelected(at.place.doc)))));
            }
            items.push(item("Copy line".into(), Some(Message::GitView(GitViewMsg::CopyLine(at.clone())))));
        }
        container(column(items)).padding(4).width(180).style(theme::menu).into()
    }
}

/// The lines of hunk `hunk` of `file`, shown at `place`, with a menu when
/// right-clicked, its line marked while `open`.
pub(super) fn with_menu<'a>(
    lines: DiffLines<'a, Message>,
    place: &Place,
    open: Option<&LineAt>,
    file: &'a FileDiff,
    hunk: usize,
) -> DiffLines<'a, Message> {
    let lines = lines.marked(open.and_then(|m| m.index_in(place, &file.path, hunk)));
    let Some(h) = file.hunks.get(hunk) else { return lines };
    let place = place.clone();
    lines.on_menu(move |index| {
        // A deleted file isn't there to open.
        let line = h.new_line(index).filter(|_| file.status != FileStatus::Deleted);
        let at = LineAt { place: place.clone(), path: file.path.clone(), hunk, index, line };
        Message::GitView(GitViewMsg::LineMenu(Some(at)))
    })
}

/// The message (of commit `doc`, to select and copy from), then who made
/// the commit and when, its id and parents.
fn commit_card<'a>(
    doc: DocId,
    c: &'a CommitDoc,
    d: &'a CommitDetails,
    refs: &'a [String],
    keymap: &Arc<Keymap>,
) -> Element<'a, Message> {
    let subject = message_text(doc, MessagePart::Subject, &c.subject, theme::TEXT_TITLE, SEMIBOLD, keymap);
    let mut card = column![subject].spacing(10);
    if !c.body.is_empty() {
        card = card.push(message_text(doc, MessagePart::Body, &c.body, theme::TEXT, theme::UI, keymap));
    }
    if !refs.is_empty() {
        let badges = refs.iter().map(|r| ui::badge(r.as_str(), Tone::Neutral));
        card = card.push(row(badges).spacing(4).wrap().vertical_spacing(4));
    }
    let now = chrono::Utc::now().timestamp();
    let mut facts = column![fact("Author", signature(&d.author, now))].spacing(4);
    let other = (&d.committer.name, &d.committer.email) != (&d.author.name, &d.author.email);
    if other || d.committer.time.abs_diff(d.author.time) > 60 {
        facts = facts.push(fact("Committed", signature(&d.committer, now)));
    }
    let id = row![
        text(&d.id).font(MONO).size(theme::TEXT_SM),
        icon_button(Icon::Copy, Message::CopyText(d.id.clone()), "Copy the commit's id"),
    ]
    .spacing(4)
    .align_y(Alignment::Center);
    facts = facts.push(fact("Commit", id.into()));
    if !d.parents.is_empty() {
        let label = if d.parents.len() > 1 { "Parents" } else { "Parent" };
        let links = d.parents.iter().map(|p| {
            let short = p.get(..7).unwrap_or(p);
            button(text(short).font(MONO).size(theme::TEXT_SM))
                .padding([1, 4])
                .style(theme::button_link(Tone::Neutral))
                .on_press(Message::GitView(GitViewMsg::OpenCommit(p.clone())))
                .into()
        });
        facts = facts.push(fact(label, row(links).spacing(4).into()));
    }
    container(card.push(facts)).padding([12, 14]).width(Length::Fill).style(theme::card).into()
}

/// Part of a commit's message, which looks like any text but can be
/// selected and copied.
fn message_text<'a>(
    doc: DocId,
    part: MessagePart,
    content: &'a Content,
    size: f32,
    font: Font,
    keymap: &Arc<Keymap>,
) -> Element<'a, Message> {
    let keymap = keymap.clone();
    text_editor(content)
        .size(size)
        .font(font)
        .padding(0)
        .height(Length::Shrink)
        .wrapping(text::Wrapping::WordOrGlyph)
        .key_binding(move |press| read_only_keys(&keymap, press))
        .on_action(move |a| Message::GitView(GitViewMsg::SelectInMessage(doc, part, a)))
        .style(theme::selectable_text)
        .into()
}

/// What a key does in text to copy from: it copies (with the terminal copy
/// shortcuts too), selects, or moves the caret. Other keys don't edit it,
/// and app shortcuts reach the app.
fn read_only_keys(keymap: &Keymap, press: KeyPress) -> Option<Binding<Message>> {
    // iced's own bindings check this; a replacement has to as well.
    if !matches!(press.status, Status::Focused { .. }) {
        return None;
    }
    match keymap.action(&press.key, press.physical_key, press.modifiers) {
        Some(Action::Copy) => return Some(Binding::Copy),
        Some(action) if !action.in_terminal() => return None,
        _ => {}
    }
    match Binding::from_key_press(press)? {
        binding @ (Binding::Copy
        | Binding::Move(_)
        | Binding::Select(_)
        | Binding::SelectWord
        | Binding::SelectLine
        | Binding::SelectAll
        | Binding::Unfocus) => Some(binding),
        _ => None,
    }
}

/// One line of a commit's facts: a label, then what it says.
fn fact<'a>(label: &'a str, value: Element<'a, Message>) -> Element<'a, Message> {
    row![text(label).size(theme::TEXT_SM).style(ui::muted).width(LABEL_WIDTH), value].align_y(Alignment::Center).into()
}

/// "Ann <ann@example.com> · 2026-11-17 14:03 (3h ago)".
fn signature<'a>(s: &Signature, now: i64) -> Element<'a, Message> {
    let when = chrono::DateTime::from_timestamp(s.time, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    row![
        text(format!("{} <{}>", s.name, s.email)).size(theme::TEXT_SM),
        muted_text(format!("{when} ({})", crate::git_panel::ago(s.time, now))).size(theme::TEXT_SM),
    ]
    .spacing(8)
    .wrap()
    .into()
}

/// "3 files changed  +120 −33", then Collapse all while a file shows its
/// changes, else Expand all.
fn summary<'a>(doc: DocId, c: &CommitDoc, files: &[FileDiff]) -> Element<'a, Message> {
    let (added, removed) = files.iter().map(FileDiff::counts).fold((0, 0), |(a, r), (fa, fr)| (a + fa, r + fr));
    let n = files.len();
    let count = if n == 1 { "1 file changed".to_owned() } else { format!("{n} files changed") };
    let mut line = counts_row(row![text(count).size(theme::TEXT_SM).font(SEMIBOLD)], added, removed);
    if !files.is_empty() {
        let unfolded = c.any_unfolded(files);
        let label = if unfolded { "Collapse all" } else { "Expand all" };
        let fold =
            ui::small(label, theme::button_ghost).on_press(Message::GitView(GitViewMsg::FoldCommit(doc, unfolded)));
        line = line.push(space::horizontal()).push(fold);
    }
    // Its label lines up with the buttons in the files' bars.
    container(line).padding(iced::Padding { top: 0.0, right: 0.0, bottom: 0.0, left: 4.0 }).into()
}

/// `content`, then the lines added and removed in green and red (unless
/// no line changed, as in a binary file).
fn counts_row<'a>(content: Row<'a, Message>, added: usize, removed: usize) -> Row<'a, Message> {
    let content = content.spacing(8).align_y(Alignment::Center);
    if added == 0 && removed == 0 {
        return content;
    }
    content
        .push(text(format!("+{added}")).size(theme::TEXT_SM).font(MONO).style(theme::diff_count(true)))
        .push(text(format!("−{removed}")).size(theme::TEXT_SM).font(MONO).style(theme::diff_count(false)))
}

/// The bar over a file: pressed, it folds or unfolds the file. Its status,
/// path (both, for a rename) and counts, then `actions`.
pub(super) fn file_header<'a>(
    file: &'a FileDiff,
    folded: bool,
    toggle: Message,
    actions: Row<'a, Message>,
) -> Element<'a, Message> {
    let chevron = icon(if folded { Icon::ChevronRight } else { Icon::ChevronDown }, 13.0, theme::muted);
    let mut name = row![chevron, status_badge(file.status)].spacing(8).align_y(Alignment::Center);
    if let Some(old) = &file.old_path {
        name = name.push(text(old).size(theme::TEXT).style(ui::muted).wrapping(text::Wrapping::WordOrGlyph));
        name = name.push(text("→").size(theme::TEXT).style(ui::muted));
    }
    name = name.push(text(&file.path).size(theme::TEXT).font(SEMIBOLD).wrapping(text::Wrapping::WordOrGlyph));
    let (added, removed) = file.counts();
    let name = counts_row(name, added, removed);
    let toggle = button(name).padding(0).style(theme::button_bare).on_press(toggle).width(Length::Fill);
    container(row![toggle, actions.spacing(2).align_y(Alignment::Center)].spacing(8).align_y(Alignment::Center))
        .padding([6, 10])
        .width(Length::Fill)
        .style(theme::diff_file_header)
        .into()
}

/// The tone for how a file changed: of its badge here, and of its mark in
/// the Files tab.
pub(crate) fn status_tone(status: FileStatus) -> Tone {
    match status {
        FileStatus::Added | FileStatus::Untracked => Tone::Success,
        FileStatus::Deleted => Tone::Danger,
        FileStatus::Conflicted => Tone::Warning,
        FileStatus::Modified | FileStatus::Renamed | FileStatus::Copied => Tone::Accent,
    }
}

/// A letter for how a file changed, in a badge.
fn status_badge<'a>(status: FileStatus) -> Element<'a, Message> {
    let label = match status {
        FileStatus::Untracked => "New".to_owned(),
        FileStatus::Conflicted => "Conflict".to_owned(),
        other => other.letter().to_string(),
    };
    ui::badge(label, status_tone(status))
}

/// What a file's frame says instead of (or besides) lines, if anything.
fn file_note(file: &FileDiff) -> Option<String> {
    let mode = file.mode.as_ref().map(|(old, new)| match (old.as_str(), new.as_str()) {
        ("100644", "100755") => "Made executable.".to_owned(),
        ("100755", "100644") => "No longer executable.".to_owned(),
        (old, new) => format!("Mode {old} → {new}."),
    });
    let what = if file.binary {
        Some("A binary file: no lines to show.".to_owned())
    } else if file.large {
        Some("Too big to show.".to_owned())
    } else if file.status == FileStatus::Conflicted {
        Some("Both sides changed it. Resolve the conflict in the file, then stage it.".to_owned())
    } else if !file.hunks.is_empty() {
        None
    } else if matches!(file.status, FileStatus::Renamed | FileStatus::Copied) {
        Some("Its text is the same.".to_owned())
    } else if file.mode.is_none() {
        Some("An empty file.".to_owned())
    } else {
        None
    };
    let lossy = file.lossy.then(|| "Not UTF-8 text: characters that don't read show as �.".to_owned());
    let notes: Vec<String> = [mode, what, lossy].into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// A file's hunks, with notes about it first. Hunks show their lines as
/// `lines` makes them, under a header line with `actions(i)`.
pub(super) fn file_body_with<'a>(
    file: &'a FileDiff,
    mut lines: impl FnMut(usize, &'a Hunk) -> DiffLines<'a, Message>,
    mut actions: impl FnMut(usize) -> Row<'a, Message>,
) -> Element<'a, Message> {
    let mut body = Column::new();
    if let Some(note) = file_note(file) {
        body = body.push(container(text(note).size(theme::TEXT_SM).style(ui::muted)).padding([6, 12]));
    }
    for (i, hunk) in file.hunks.iter().enumerate() {
        let where_ = text(format!("{} {}", hunk.header(), hunk.context))
            .font(MONO)
            .size(theme::TEXT_SM)
            .wrapping(text::Wrapping::None);
        let header = row![container(where_).width(Length::Fill).clip(true), actions(i).spacing(6)]
            .spacing(8)
            .align_y(Alignment::Center);
        body = body.push(container(header).padding([3, 10]).width(Length::Fill).style(theme::hunk_header));
        body = body.push(lines(i, hunk));
    }
    container(body.push(space::vertical().height(4))).width(Length::Fill).into()
}

/// Where a file of a commit is shown: at `place`, a line's menu `menu`
/// open, `selection` of the commit's text selected, the file `index` of the
/// commit's.
struct Shown<'a> {
    place: Place,
    menu: Option<&'a LineAt>,
    selection: Option<&'a Selection>,
    index: usize,
}

/// A file's hunks of a commit, shown as `shown` says, to look at and copy
/// from, its code in the colors of `theme` (`colors` once the whole file is
/// read).
fn file_body<'a>(
    shown: &Shown<'_>,
    file: &'a FileDiff,
    font_size: f32,
    theme: CodeTheme,
    colors: Option<Rc<RefCell<FileColors>>>,
) -> Element<'a, Message> {
    let digits = file_digits(file);
    let (doc, f) = (shown.place.doc, shown.index);
    let dragging = shown.selection.is_some_and(|s| s.dragging);
    let lines = |i, hunk: &'a Hunk| {
        let selected = shown.selection.and_then(|s| s.in_hunk(f, i, hunk.lines.len()));
        let at = move |pos| Spot { file: f, hunk: i, pos };
        let lines = DiffLines::new(&hunk.lines, digits, font_size)
            .highlight(&file.path, file.old_path.as_deref(), theme)
            .file_colors(colors.clone())
            .selectable(
                selected,
                dragging,
                move |pos, grab| Message::GitView(GitViewMsg::SelectFrom(doc, at(pos), grab)),
                move |pos| Message::GitView(GitViewMsg::SelectTo(doc, at(pos))),
                Message::GitView(GitViewMsg::SelectDone(doc)),
            );
        with_menu(lines, &shown.place, shown.menu, file, i)
    };
    file_body_with(file, lines, |_| Row::new())
}

/// How many digits the line numbers of a file take.
pub(super) fn file_digits(file: &FileDiff) -> usize {
    let last = file.hunks.iter().map(|h| (h.old_start + h.old_lines).max(h.new_start + h.new_lines)).max();
    diff_lines::digits(last.unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use iced::keyboard::key::{Code, Named, Physical};
    use iced::keyboard::{Key, Modifiers};
    use iced::widget::text_editor::Motion;

    use super::*;

    fn press(key: Key, code: Code, mods: Modifiers, text: Option<&str>, focused: bool) -> KeyPress {
        KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: Physical::Code(code),
            modifiers: mods,
            text: text.map(Into::into),
            status: if focused { Status::Focused { is_hovered: false } } else { Status::Active },
        }
    }

    fn letter(c: &str, code: Code, mods: Modifiers) -> KeyPress {
        // With Ctrl held the text is a control character, as on Windows.
        let text = if mods.control() { None } else { Some(c) };
        press(Key::Character(c.into()), code, mods, text, true)
    }

    fn named(key: Named, code: Code, mods: Modifiers) -> KeyPress {
        press(Key::Named(key), code, mods, None, true)
    }

    #[test]
    fn a_commits_message_is_copied_from_not_typed_in() {
        let keymap = Keymap::new(&BTreeMap::new());
        let b = |p| format!("{:?}", read_only_keys(&keymap, p));
        let (ctrl, shift) = (Modifiers::CTRL, Modifiers::SHIFT);
        // Cmd on macOS.
        let command = Modifiers::COMMAND;
        assert_eq!(b(letter("c", Code::KeyC, command)), "Some(Copy)");
        assert_eq!(b(letter("c", Code::KeyC, ctrl | shift)), "Some(Copy)", "the terminals' copy");
        assert_eq!(b(named(Named::Insert, Code::Insert, ctrl)), "Some(Copy)", "Ctrl+Insert");
        assert_eq!(b(letter("a", Code::KeyA, command)), "Some(SelectAll)");
        assert_eq!(
            b(named(Named::ArrowRight, Code::ArrowRight, shift)),
            format!("{:?}", Some(Binding::<Message>::Select(Motion::Right)))
        );
        assert_eq!(b(named(Named::Escape, Code::Escape, Modifiers::empty())), "Some(Unfocus)");
        for (what, p) in [
            ("typing", letter("a", Code::KeyA, Modifiers::empty())),
            ("pasting", letter("v", Code::KeyV, command)),
            ("cutting", letter("x", Code::KeyX, command)),
            ("Backspace", named(Named::Backspace, Code::Backspace, Modifiers::empty())),
            ("Enter", named(Named::Enter, Code::Enter, Modifiers::empty())),
            ("an app shortcut", letter("f", Code::KeyF, ctrl | shift)),
        ] {
            assert_eq!(b(p), "None", "{what}");
        }
        let unfocused = press(Key::Character("c".into()), Code::KeyC, ctrl, None, false);
        assert_eq!(b(unfocused), "None", "without the keyboard");
    }
}
