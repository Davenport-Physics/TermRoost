//! How the uncommitted changes look: a section for each kind of change,
//! its title folding it, with a button to stage (or unstage) all of it,
//! then its files, each with a button for the whole file and one for each
//! hunk (and one to revert it, not staged). Lines chosen in a hunk are
//! marked, and its buttons then act on just those; a line's menu has them
//! too. Above it all (not scrolled away) is the message of the next commit
//! with its button, then one that stashes every change and one that folds
//! or unfolds every file.

use std::collections::BTreeSet;

use iced::keyboard::Key;
use iced::keyboard::key::Named;
use iced::widget::text_editor::{Binding, KeyPress, Status};
use iced::widget::{Row, button, center, column, container, row, space, text, text_editor, tooltip};
use iced::{Alignment, Element, Length, Padding};
use termroost_core::git::{FileDiff, FileStatus, Version, WorkingChanges};

use super::changes::{ChangesDoc, Pick, Section};
use super::view::{file_body_with, file_digits, file_header, with_menu};
use super::{CHANGES_SCROLL, GitViewMsg, LineAt, Place};
use crate::app::{App, Message};
use crate::diff_lines::DiffLines;
use crate::editor::DocId;
use crate::files::FilesMsg;
use crate::git_panel::GitOp;
use crate::icons::{Icon, icon};
use crate::keymap::Keymap;
use crate::sidebar::muted_text;
use crate::theme::{self, MONO, SEMIBOLD, Tone};
use crate::ui::{self, icon_button, tip};

/// Files shown per section; the rest are counted.
const MAX_FILES: usize = 200;

/// What the buttons of a section do to its files.
fn verb(section: Section) -> &'static str {
    match section {
        Section::Conflicts => "Mark resolved",
        Section::Staged => "Unstage",
        Section::Unstaged | Section::Untracked => "Stage",
        Section::Ignored => "Stop ignoring",
    }
}

impl App {
    /// The uncommitted changes, in place of the terminals.
    pub(crate) fn view_changes<'a>(&'a self, doc: DocId, c: &'a ChangesDoc) -> Element<'a, Message> {
        let composer = self.composer(doc, c);
        // Under the message, so it doesn't move the box (which would lose the
        // keyboard); always there, so the changes keep their place (and scroll).
        let note: Element<'a, Message> = match (&c.error, &c.done) {
            (Some(message), _) | (None, Some(message)) => {
                let tone = if c.error.is_some() { Tone::Danger } else { Tone::Success };
                let dismiss = Message::GitView(GitViewMsg::DismissNote(doc));
                let mut line = row![text(message).size(theme::TEXT).width(Length::Fill)];
                if c.error.is_none() && c.undo.is_some() {
                    let undo = (!c.busy).then_some(Message::GitView(GitViewMsg::UndoRevert(doc)));
                    line = line.push(ui::small("Undo", theme::button_ghost).on_press_maybe(undo));
                }
                let line =
                    line.push(icon_button(Icon::Close, dismiss, "Dismiss")).spacing(8).align_y(Alignment::Center);
                container(ui::note(tone, line))
                    .padding(Padding { top: 0.0, right: 14.0, bottom: 10.0, left: 4.0 })
                    .into()
            }
            (None, None) => space::vertical().height(0).into(),
        };
        let body: Element<'a, Message> = match &c.changes {
            None => center(muted_text("Reading the changes…").size(theme::TEXT)).into(),
            Some(Err(e)) => container(ui::note_text(Tone::Danger, e)).padding(12).into(),
            Some(Ok(changes)) => self.view_sections(doc, c, changes),
        };
        column![composer, note, body].into()
    }

    /// The message of the next commit, whether it amends the last one, and
    /// the button that commits.
    fn composer<'a>(&'a self, doc: DocId, c: &'a ChangesDoc) -> Element<'a, Message> {
        let staged = match &c.changes {
            Some(Ok(changes)) => Some(changes.staged.len()),
            _ => None,
        };
        let unborn = matches!(&c.changes, Some(Ok(changes)) if changes.unborn);
        let keymap = self.keymap.clone();
        let mut message = text_editor(&c.message)
            .placeholder(if c.amend { "Message of the amended commit" } else { "Commit message" })
            .font(MONO)
            .size(theme::TEXT)
            .padding([8, 10])
            .height(96)
            .wrapping(text::Wrapping::WordOrGlyph)
            .key_binding(move |press| message_keys(&keymap, doc, press))
            .style(theme::text_box);
        if !c.committing {
            message = message.on_action(move |a| Message::GitView(GitViewMsg::MessageEdit(doc, a)));
        }
        let amend = ui::check(c.amend)
            .label("Amend last commit")
            .text_size(theme::TEXT_SM)
            .on_toggle_maybe((!c.busy && !unborn).then_some(move |on| Message::GitView(GitViewMsg::Amend(doc, on))));
        let count = match staged {
            None => String::new(),
            Some(0) if c.amend => "Nothing staged: only the message changes".to_owned(),
            Some(0) => "Nothing staged yet".to_owned(),
            Some(1) => "1 file staged".to_owned(),
            Some(n) => format!("{n} files staged"),
        };
        let label = match (c.committing, c.amend) {
            (true, _) => "Committing…",
            (false, true) => "Amend",
            (false, false) => "Commit",
        };
        let commit =
            ui::primary(label).on_press_maybe(c.can_commit().then_some(Message::GitView(GitViewMsg::Commit(doc))));
        let commit =
            tip(commit, format!("{label} what is staged\nCtrl+Enter in the message"), tooltip::Position::Bottom);
        let footer = row![amend, space::horizontal(), muted_text(count).size(theme::TEXT_SM), commit]
            .spacing(12)
            .align_y(Alignment::Center);
        container(column![message, footer].spacing(10))
            .padding(Padding { top: 6.0, right: 14.0, bottom: 12.0, left: 4.0 })
            .into()
    }

    /// The sections of the changes and their files, scrolled, under a bar
    /// that folds or unfolds every file.
    fn view_sections<'a>(&'a self, doc: DocId, c: &'a ChangesDoc, changes: &'a WorkingChanges) -> Element<'a, Message> {
        let mut page: Vec<Element<'a, Message>> = Vec::new();
        // Whether there is anything to commit (or not to), ignored or not.
        let (mut to_commit, mut empty) = (false, true);
        for section in Section::ALL {
            let files: Vec<&FileDiff> = section.files(changes).collect();
            if files.is_empty() {
                continue;
            }
            empty = false;
            to_commit |= section != Section::Ignored;
            let folded = c.section_folded(section);
            page.push(section_header(doc, section, files.len(), folded, c.busy));
            if folded {
                continue;
            }
            for file in files.iter().take(MAX_FILES) {
                page.push(self.changed_file(doc, c, section, file, files.len()));
            }
            if files.len() > MAX_FILES {
                let more = format!("{} more files are not shown.", files.len() - MAX_FILES);
                page.push(container(muted_text(more).size(theme::TEXT_SM)).padding([0, 4]).into());
            }
        }
        if !to_commit {
            let what = if !empty {
                "Nothing to commit but the ignored changes."
            } else if changes.unborn {
                "Nothing to commit yet: add some files to the folder."
            } else {
                "Nothing to commit: the files are as the last commit left them."
            };
            page.insert(0, container(text(what).size(theme::TEXT).style(ui::muted)).padding([8, 4]).into());
        }
        let page = column(page).spacing(12);
        let list = ui::scroll(container(page).padding(Padding { top: 0.0, right: 14.0, bottom: 12.0, left: 4.0 }))
            .id(CHANGES_SCROLL)
            .height(Length::Fill);
        // Always there, so the list keeps its place (and scroll) in the tree.
        let stash = (self.running_op().is_none() && !c.busy).then_some(Message::GitOp(GitOp::Stash));
        let bar: Element<'a, Message> =
            if empty { space::vertical().height(0).into() } else { fold_bar(doc, c, changes, stash) };
        column![bar, self.with_line_menu(doc, list)].into()
    }

    /// A file of a section: its header with a button for the whole file,
    /// and unless folded its hunks, each with a button of its own (when
    /// hunks can be staged one by one). An unstaged file can be ignored, and
    /// one whose change was ignored before is marked.
    fn changed_file<'a>(
        &'a self,
        doc: DocId,
        c: &'a ChangesDoc,
        section: Section,
        file: &'a FileDiff,
        in_section: usize,
    ) -> Element<'a, Message> {
        let busy = c.busy;
        let pick = |p: Pick| (!busy).then_some(Message::GitView(GitViewMsg::Move(doc, p)));
        let unless_busy = |m: GitViewMsg| (!busy).then_some(Message::GitView(m));
        let was_ignored = matches!(&c.changes, Some(Ok(w)) if w.was_ignored.contains(&file.path))
            && matches!(section, Section::Staged | Section::Unstaged);
        let mut actions = Row::new();
        if was_ignored {
            actions = actions.push(tip(
                ui::badge("Was ignored", Tone::Warning),
                "Changed since it was ignored",
                tooltip::Position::Top,
            ));
            let forget = Message::GitView(GitViewMsg::Unignore(doc, file.path.clone()));
            actions = actions.push(icon_button(Icon::Close, forget, "Forget it was ignored"));
        }
        if file.status != FileStatus::Deleted {
            let path = c.repo.file(&file.path);
            actions = actions.push(icon_button(Icon::Open, Message::Files(FilesMsg::Open(path)), "Open the file"));
        }
        if section == Section::Unstaged && file.fingerprint().is_some() {
            let ignore = ui::small(if was_ignored { "Ignore again" } else { "Ignore" }, theme::button_ghost)
                .padding([2, 10])
                .on_press_maybe(unless_busy(GitViewMsg::Ignore(doc, file.path.clone())));
            actions = actions.push(tip(ignore, "Leave out of Stage all until it changes", tooltip::Position::Top));
        }
        let press = match section {
            Section::Ignored => unless_busy(GitViewMsg::Unignore(doc, file.path.clone())),
            _ => pick(Pick::File(section, file.path.clone())),
        };
        actions =
            actions.push(ui::small(verb(section), theme::button_secondary).padding([2, 10]).on_press_maybe(press));
        let toggle = Message::GitView(GitViewMsg::ToggleChange(doc, section, file.path.clone()));
        let folded = c.folded(section, file, in_section);
        let mut block = column![file_header(file, folded, toggle, actions)];
        if !folded {
            let digits = file_digits(file);
            let font_size = self.prefs.font_size;
            let theme = self.diff_theme();
            let colors = self.sources.colors(file, theme);
            // An ignored change is looked at, not staged bit by bit.
            let splittable = file.splittable() && section != Section::Ignored;
            let chosen = |i: usize| c.chosen.as_ref().filter(|ch| ch.is(section, &file.path, i)).map(|ch| &ch.lines);
            // Staged lines are counted in the index, the others are on disk.
            let version = if section == Section::Staged { Version::Index } else { Version::WorkTree };
            let place = Place { doc, section: Some(section), version };
            let lines = |i: usize, hunk: &'a termroost_core::git::Hunk| {
                let lines = DiffLines::new(&hunk.lines, digits, font_size)
                    .highlight(&file.path, file.old_path.as_deref(), theme)
                    .file_colors(colors.clone());
                let lines = with_menu(lines, &place, self.line_menu.as_ref(), file, i);
                if !splittable {
                    return lines;
                }
                let path = file.path.clone();
                let press = move |line, mods| {
                    Message::GitView(GitViewMsg::ChooseLine(doc, section, path.clone(), i, line, mods))
                };
                let drag = move |line| Message::GitView(GitViewMsg::DragLine(doc, line));
                lines.chosen(chosen(i)).on_choose(press, drag)
            };
            let actions = |i: usize| {
                if !splittable {
                    return Row::new();
                }
                let lines = chosen(i);
                let what = amount(lines);
                let picked = picked(section, &file.path, i, lines);
                let mut actions = Row::new();
                if section == Section::Unstaged {
                    let revert = unless_busy(GitViewMsg::Revert(doc, picked.clone()));
                    actions = actions.push(hunk_button(format!("Revert {what}"), revert));
                }
                let button = hunk_button(format!("{} {what}", verb(section)), pick(picked));
                if lines.is_none() {
                    let hint = format!(
                        "Or press lines to {} only those: drag over them, or hold Shift for a range and Ctrl for \
                         one more",
                        verb(section).to_lowercase()
                    );
                    return actions.push(tip(button, hint, tooltip::Position::Top));
                }
                let clear = Message::GitView(GitViewMsg::ClearChosen(doc));
                actions.push(button).push(icon_button(Icon::Close, clear, "Choose no lines"))
            };
            block = block.push(file_body_with(file, lines, actions));
        }
        container(block).width(Length::Fill).style(theme::diff_file).into()
    }
}

/// Keys in the commit message: Ctrl+Enter commits, the app's shortcuts
/// reach the app, and the rest type.
fn message_keys(keymap: &Keymap, doc: DocId, press: KeyPress) -> Option<Binding<Message>> {
    // iced's own bindings check this; a replacement has to as well.
    if !matches!(press.status, Status::Focused { .. }) {
        return None;
    }
    if press.modifiers.command() && matches!(press.key.as_ref(), Key::Named(Named::Enter)) {
        return Some(Binding::Custom(Message::GitView(GitViewMsg::Commit(doc))));
    }
    if keymap.action(&press.key, press.physical_key, press.modifiers).is_some_and(|a| !a.in_terminal()) {
        return None;
    }
    crate::keymap::text_keys(press)
}

/// The items of a line's menu that copy, among the changes: the lines
/// chosen in its hunk (and those unchanged in between), when there are
/// several, and the line itself, unless it is one of them.
pub(super) fn copy_items(c: &ChangesDoc, at: &LineAt) -> Vec<(String, GitViewMsg)> {
    let lines = c.copied_by(at).filter(|lines| lines.len() > 1);
    let mut items = Vec::new();
    if lines.is_some() {
        items.push((format!("Copy {}", amount(lines)), GitViewMsg::CopyChosen(at.place.doc)));
    }
    if !lines.is_some_and(|lines| lines.contains(&at.index)) {
        items.push(("Copy line".to_owned(), GitViewMsg::CopyLine(at.clone())));
    }
    items
}

/// The items of a line's menu for its hunk, among the changes: stage or
/// unstage it (or the lines chosen in it), and revert it when not staged.
/// None for a file that only goes whole.
pub(super) fn hunk_items(c: &ChangesDoc, at: &LineAt) -> Vec<(String, Option<Message>)> {
    let Some(section @ (Section::Staged | Section::Unstaged)) = at.place.section else { return Vec::new() };
    let Some(Ok(changes)) = &c.changes else { return Vec::new() };
    if !section.files(changes).any(|f| f.path == at.path && f.splittable() && at.hunk < f.hunks.len()) {
        return Vec::new();
    }
    let lines = c.lines_by(at);
    let (what, picked) = (amount(lines), picked(section, &at.path, at.hunk, lines));
    let unless_busy = |m| (!c.busy).then_some(Message::GitView(m));
    let mut items =
        vec![(format!("{} {what}", verb(section)), unless_busy(GitViewMsg::Move(at.place.doc, picked.clone())))];
    if section == Section::Unstaged {
        items.push((format!("Revert {what}"), unless_busy(GitViewMsg::Revert(at.place.doc, picked))));
    }
    items
}

/// What a hunk's buttons act on: the lines chosen in it, else all of it.
fn picked(section: Section, path: &str, hunk: usize, chosen: Option<&BTreeSet<usize>>) -> Pick {
    match chosen {
        Some(lines) => Pick::Lines(section, path.to_owned(), hunk, lines.clone()),
        None => Pick::Hunk(section, path.to_owned(), hunk),
    }
}

/// What a hunk's buttons say they act on: "hunk", or "3 lines" chosen.
fn amount(chosen: Option<&BTreeSet<usize>>) -> String {
    match chosen.map(BTreeSet::len) {
        None => "hunk".to_owned(),
        Some(1) => "1 line".to_owned(),
        Some(n) => format!("{n} lines"),
    }
}

/// A small button on a hunk's header line.
fn hunk_button<'a>(label: String, press: Option<Message>) -> Element<'a, Message> {
    button(text(label).size(11).wrapping(text::Wrapping::None))
        .padding([1, 8])
        .style(theme::button_secondary)
        .on_press_maybe(press)
        .into()
}

/// Over the list, not scrolled away: Stash changes (pressed with
/// `stash`), and Collapse all while a file shows its changes, else Expand
/// all.
fn fold_bar<'a>(doc: DocId, c: &ChangesDoc, changes: &WorkingChanges, stash: Option<Message>) -> Element<'a, Message> {
    let unfolded = c.any_unfolded(changes, MAX_FILES);
    let label = if unfolded { "Collapse all" } else { "Expand all" };
    // With every section folded, no file would show either way.
    let open = Section::ALL.into_iter().any(|s| !c.section_folded(s) && s.files(changes).next().is_some());
    let press = open.then_some(Message::GitView(GitViewMsg::FoldAll(doc, unfolded)));
    let toggle = ui::small(label, theme::button_ghost).on_press_maybe(press);
    let stash = tip(
        ui::small("Stash changes", theme::button_secondary).on_press_maybe(stash),
        "Set every change aside, new files too\nPop it from the Git tab",
        tooltip::Position::Bottom,
    );
    row![stash, space::horizontal(), toggle].padding(Padding { top: 0.0, right: 14.0, bottom: 4.0, left: 4.0 }).into()
}

/// A section's title and how many files it has, with a button for all of
/// them (but ignored ones). Pressed, the title folds or unfolds the section.
fn section_header<'a>(doc: DocId, section: Section, files: usize, folded: bool, busy: bool) -> Element<'a, Message> {
    let all = match section {
        Section::Staged => Some("Unstage all"),
        Section::Conflicts => Some("Mark all resolved"),
        Section::Unstaged | Section::Untracked => Some("Stage all"),
        Section::Ignored => None,
    };
    let press = (!busy).then_some(Message::GitView(GitViewMsg::Move(doc, Pick::All(section))));
    let tone = if section == Section::Conflicts { Tone::Warning } else { Tone::Neutral };
    let chevron = icon(if folded { Icon::ChevronRight } else { Icon::ChevronDown }, 13.0, theme::muted);
    let title =
        row![chevron, text(section.title()).size(theme::TEXT).font(SEMIBOLD), ui::badge(files.to_string(), tone)]
            .spacing(8)
            .align_y(Alignment::Center);
    let toggle = button(title)
        .padding(0)
        .style(theme::button_bare)
        .on_press(Message::GitView(GitViewMsg::ToggleSection(doc, section)))
        .width(Length::Fill);
    let mut header = row![toggle];
    if let Some(all) = all {
        header = header.push(ui::small(all, theme::button_secondary).on_press_maybe(press));
    }
    header
        .spacing(8)
        .padding(Padding { top: 6.0, right: 0.0, bottom: 0.0, left: 4.0 })
        .align_y(Alignment::Center)
        .into()
}
