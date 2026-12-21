//! What refers to a name, as an editor of an open file found it (see
//! `termroost_core::lsp::usages`), shown where the settings say: in a list
//! under the file, in a popup at the cursor, or in the Usages tab of the
//! right panel, which is there while the settings name it. Neovim shows
//! the first two itself and hands over its usages for the panel; the
//! built-in editor's are all drawn here (see `editor::usages`). Pressing
//! one has the editor that listed them go to it.

use std::path::{Path, PathBuf};

use iced::advanced::widget::operation::{Focusable, Outcome};
use iced::advanced::widget::{self, Operation};
use iced::widget::scrollable::{AbsoluteOffset, RelativeOffset};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{Column, button, column, container, operation, rich_text, row, span, text};
use iced::{Alignment, Element, Font, Length, Rectangle, Task, font};
use termroost_core::lsp::client::Location;
use termroost_core::lsp::nvim::Settings;
use termroost_core::lsp::usages::{self, Usage, Usages, View};
use termroost_core::{PaneId, TabId};

use crate::app::{App, Message};
use crate::editor::{DocId, DocKind, FILE_EDITOR, FileEditor, Popup, PopupKind};
use crate::icons::{self, Icon};
use crate::side_panel::SideTab;
use crate::sidebar::{display_dir, muted_text};
use crate::theme::{self, MONO, SEMIBOLD};
use crate::ui;

/// Widget id of the panel's list, for showing a new one from its top.
const USAGES_LIST: &str = "usages-list";
/// Widget ids of the list under a file, and of the one in the popup, for
/// showing the usage they are at.
const USAGES_BELOW: &str = "usages-below";
const USAGES_POPUP: &str = "usages-popup";

/// The list shows this many usages; a name used more often says how many
/// more there are.
const MOST_SHOWN: usize = 500;

/// About how many characters of a row show in the panel, the line number
/// included: a line whose name would come later starts later.
const ROW_CHARS: usize = 35;

/// Size of a row's text, and how tall a row of the lists under a file and
/// in the popup is: a line of that text, and its padding.
const ROW_TEXT: f32 = 12.0;
const ROW_PADDING: f32 = 3.0;
const ROW_HEIGHT: f32 = ROW_TEXT * 1.3 + 2.0 * ROW_PADDING;

/// How wide the popup is, about how many characters of a row show in it,
/// and how many rows before it scrolls.
const POPUP_WIDTH: f32 = 640.0;
const POPUP_CHARS: usize = 84;
const POPUP_ROWS: usize = 12;

/// About how many characters of a row show under a file, and how many rows
/// before the list scrolls.
const BELOW_CHARS: usize = 100;
const BELOW_ROWS: usize = 8;

/// The most characters a row gives to where its usage is; a longer place
/// loses its start.
const PLACE_CHARS: usize = 40;

/// Who listed usages, and so how one of them is gone to.
#[derive(Debug)]
pub(crate) enum By {
    /// The Neovim of this open file, which goes to one by its number.
    Neovim(DocId),
    /// The built-in editor: where each is, as the language server counts.
    Builtin(Vec<Location>),
}

/// A name's usages, as an editor of a session last listed them.
#[derive(Debug)]
pub struct Listed {
    pub(crate) by: By,
    pub(crate) usages: Usages,
    /// The usage last gone to; of the built-in editor's, the one they were
    /// asked from until then.
    pub(crate) at: Option<usize>,
    /// Listed under the files of the built-in editor, until closed.
    pub(crate) below: bool,
}

#[derive(Clone, Debug)]
pub enum UsagesMsg {
    /// Usages show in a list under the file, in a popup, or in the panel
    /// (settings).
    Show(View),
    /// The usages a file's Neovim listed were read (or why not).
    Read(DocId, Result<Usages, String>),
    /// Go to a usage of the visible session's list.
    GoTo(usize),
    /// In the popup: the usage after the one it is at, or the one before.
    Step { back: bool },
    /// In the popup: go to the usage it is at.
    GoToPicked,
    /// Close the list under the file.
    Close,
    /// The built-in editor listed usages for the panel, which turns to
    /// them: unless the keyboard is `elsewhere` by now (in a note, a field).
    Turn { elsewhere: bool },
}

impl UsagesMsg {
    /// Whether the message may be logged: usages hold lines of people's files.
    pub fn loggable(&self) -> bool {
        !matches!(self, UsagesMsg::Read(..))
    }
}

impl App {
    /// What Neovim's setup takes from the settings.
    pub(crate) fn nvim_settings(&self) -> Settings {
        Settings { usages: self.prefs.usages }
    }

    /// Whether the right panel has its Usages tab: while usages show
    /// there, and an editor that lists them is in use (the built-in one, or
    /// Neovim with Terminal Rooster's setup) or has listed some.
    pub(crate) fn usages_in_panel(&self) -> bool {
        let lists = || {
            self.nvim_setup_now
                || self.prefs.file_editor == FileEditor::Builtin
                || self.active_tab_id().is_some_and(|tab| self.usages.contains_key(&tab))
        };
        self.prefs.usages == View::Panel && lists()
    }

    /// The usages the built-in editor last listed in the session on screen.
    fn own_usages(&self) -> Option<(TabId, &Listed)> {
        let tab = self.active_tab_id()?;
        self.usages.get(&tab).filter(|listed| matches!(listed.by, By::Builtin(_))).map(|listed| (tab, listed))
    }

    /// Whether the popup of usages floats over the text of file `doc`: the
    /// arrows and Enter are then its own.
    pub(crate) fn picking_usage(&self, doc: DocId) -> bool {
        matches!(&self.editor_popup, Some(Popup { doc: over, kind: PopupKind::Usages, .. }) if *over == doc)
    }

    /// The built-in editor listed usages in session `tab`, asked from the
    /// one at `here`: they show where the settings say, `over` the text of
    /// the file asked from if in a popup (`None`: its cursor has left).
    /// Nothing changes on screen unless `showing`, the file still being
    /// the one there: the answer can come long after the question.
    pub(crate) fn list_usages(
        &mut self,
        tab: TabId,
        usages: Usages,
        places: Vec<Location>,
        here: Option<usize>,
        over: Option<Popup>,
        showing: bool,
    ) -> Task<Message> {
        let view = self.prefs.usages;
        // A list or a popup nobody is shown isn't kept to be found later.
        if view != View::Panel && !(showing && (view == View::List || over.is_some())) {
            return Task::none();
        }
        let listed = Listed { by: By::Builtin(places), usages, at: here, below: view == View::List };
        let any = !listed.usages.usages.is_empty();
        self.usages.insert(tab, listed);
        if !showing || !any {
            return Task::none();
        }
        match view {
            View::List => operation::scroll_to(USAGES_BELOW, offset_of(here, BELOW_ROWS)),
            View::Popup => {
                self.editor_popup = over;
                operation::scroll_to(USAGES_POPUP, offset_of(here, POPUP_ROWS))
            }
            // The panel turns to them only if nothing else is being typed
            // in by now, which the widgets know.
            View::Panel => {
                widget::operate(typing_elsewhere()).map(|elsewhere| Message::Usages(UsagesMsg::Turn { elsewhere }))
            }
        }
    }

    /// A file for a Neovim about to start to write its usages to. Its folder
    /// may have to be made.
    pub(crate) fn new_usages_file(&mut self) -> Option<PathBuf> {
        self.usages_files += 1;
        usages::file(self.usages_files)
    }

    /// Removes the files Neovims wrote their usages to: an earlier run's
    /// as this one starts, and this run's as it ends.
    pub(crate) fn remove_usages_files() {
        // A test's app would take the files of the user's own.
        #[cfg(not(test))]
        usages::remove_files();
    }

    /// An open file's Neovim ended: its usages go, and the file it wrote
    /// them to.
    pub(crate) fn forget_usages(&mut self, doc: DocId, file: Option<&Path>) {
        self.usages.retain(|_, listed| !matches!(listed.by, By::Neovim(by) if by == doc));
        if let Some(file) = file.map(Path::to_path_buf) {
            std::thread::spawn(move || std::fs::remove_file(file));
        }
    }

    /// The Neovim in terminal `pane` listed usages for the panel: reads
    /// them, on a thread.
    pub(crate) fn usages_listed(&mut self, pane: PaneId) -> Task<Message> {
        let listing = self.editors.values().flat_map(|f| &f.open).find_map(|d| match &d.kind {
            DocKind::Terminal { handle, usages: Some(file), .. } if handle.pane() == pane => Some((d.id, file.clone())),
            _ => None,
        });
        // Any program can set the variable; only a file's Neovim has usages.
        let Some((doc, file)) = listing else { return Task::none() };
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(usages::read(&file).map_err(|e| e.to_string()));
        });
        Task::perform(async move { rx.recv().await.unwrap_or_else(|_| Err("reading them stopped".into())) }, move |r| {
            Message::Usages(UsagesMsg::Read(doc, r))
        })
    }

    pub(crate) fn update_usages(&mut self, msg: UsagesMsg) -> Task<Message> {
        match msg {
            UsagesMsg::Show(view) => {
                self.prefs.usages = view;
                self.mark_prefs();
                // What the built-in editor listed the other way is put away.
                if matches!(&self.editor_popup, Some(Popup { kind: PopupKind::Usages, .. })) {
                    self.editor_popup = None;
                }
                for listed in self.usages.values_mut() {
                    listed.below &= view == View::List;
                }
                // The Neovims that run take it from their next `grr` on.
                self.sync_nvim_setup();
            }
            UsagesMsg::Read(doc, Ok(usages)) => {
                let Some((tab, file)) = self.doc(doc) else { return Task::none() };
                // The answer can come long after the question (a language
                // server still reading the project): the panel turns to it
                // only if the user is still in that Neovim. Elsewhere, it
                // waits in its tab. Nor does the panel open to say "none",
                // which Neovim says itself.
                let asking =
                    matches!(&file.kind, DocKind::Terminal { handle, .. } if self.keyboard_focus.has(handle.pane()));
                let show = asking && !usages.usages.is_empty() && Some(tab) == self.active_tab_id();
                tracing::debug!(%tab, usages = usages.usages.len(), show, "Neovim listed usages");
                self.usages.insert(tab, Listed { by: By::Neovim(doc), usages, at: None, below: false });
                if show && self.usages_in_panel() {
                    self.prefs.panel_open = true;
                    self.prefs.side_tab = SideTab::Usages;
                    self.mark_prefs();
                    return operation::snap_to(USAGES_LIST, RelativeOffset::START);
                }
            }
            UsagesMsg::Read(doc, Err(e)) => {
                // Neovim goes by the list it wrote, whatever the panel
                // shows: an earlier one would lead to other places.
                self.usages.retain(|_, listed| !matches!(listed.by, By::Neovim(by) if by == doc));
                // A file closed meanwhile took its usages with it.
                if self.doc(doc).is_some() {
                    tracing::warn!(error = %e, "could not read the usages Neovim listed");
                    self.error = Some(format!("Could not read the usages Neovim listed: {e}"));
                }
            }
            UsagesMsg::GoTo(index) => {
                let Some(tab) = self.active_tab_id() else { return Task::none() };
                let Some(listed) = self.usages.get_mut(&tab).filter(|l| index < l.usages.usages.len()) else {
                    return Task::none();
                };
                let doc = match &listed.by {
                    By::Neovim(doc) => *doc,
                    // The built-in editor goes there itself, opening the
                    // file if need be.
                    By::Builtin(places) => {
                        let Some(place) = places.get(index).cloned() else { return Task::none() };
                        listed.at = Some(index);
                        return self.go_to_place(place);
                    }
                };
                let Some(files) = self.editors.get_mut(&tab) else { return Task::none() };
                let Some(DocKind::Terminal { handle, .. }) = files.open.iter().find(|d| d.id == doc).map(|d| &d.kind)
                else {
                    return Task::none();
                };
                handle.write(usages::go_to_keys(index));
                listed.at = Some(index);
                if files.shown != Some(doc) {
                    files.shown = Some(doc);
                    self.open_files_dirty = true;
                }
                return self.focus_active();
            }
            UsagesMsg::Step { back } => {
                if !self.shown_doc().is_some_and(|doc| self.picking_usage(doc.id)) {
                    return Task::none();
                }
                let Some(listed) = self.active_tab_id().and_then(|tab| self.usages.get_mut(&tab)) else {
                    return Task::none();
                };
                let shown = listed.usages.usages.len().min(MOST_SHOWN);
                if shown == 0 {
                    return Task::none();
                }
                // Around the ends of the list.
                let next = match (listed.at.filter(|at| *at < shown), back) {
                    (None, false) => 0,
                    (None, true) => shown - 1,
                    (Some(at), false) => (at + 1) % shown,
                    (Some(at), true) => (at + shown - 1) % shown,
                };
                listed.at = Some(next);
                return operation::scroll_to(USAGES_POPUP, offset_of(Some(next), POPUP_ROWS));
            }
            UsagesMsg::GoToPicked => {
                let picked = self.own_usages().and_then(|(_, listed)| listed.at);
                return match picked {
                    Some(index) => self.update_usages(UsagesMsg::GoTo(index)),
                    None => Task::none(),
                };
            }
            UsagesMsg::Close => {
                if let Some(listed) = self.active_tab_id().and_then(|tab| self.usages.get_mut(&tab)) {
                    listed.below = false;
                }
                return self.focus_active();
            }
            UsagesMsg::Turn { elsewhere } => {
                // Elsewhere, they wait in their tab.
                if !elsewhere && self.usages_in_panel() {
                    self.prefs.panel_open = true;
                    self.prefs.side_tab = SideTab::Usages;
                    self.mark_prefs();
                    return operation::snap_to(USAGES_LIST, RelativeOffset::START);
                }
            }
        }
        Task::none()
    }

    /// The name asked about, and how often it is used: over each list.
    fn usages_heading<'a>(&self, listed: &'a Listed) -> iced::widget::Row<'a, Message> {
        let all = &listed.usages.usages;
        let files = 1 + all.windows(2).filter(|pair| pair[0].path != pair[1].path).count();
        let count = match (all.len(), files) {
            (0, _) => "No usages".to_owned(),
            (1, _) => "1 usage".to_owned(),
            (n, 1) => format!("{n} usages"),
            (n, files) => format!("{n} usages in {files} files"),
        };
        let mut header = row![].spacing(8).align_y(Alignment::Center);
        // No name: asked where there is none (an empty line).
        if !listed.usages.symbol.is_empty() {
            let name = text(&listed.usages.symbol).size(13).font(Font { weight: font::Weight::Semibold, ..MONO });
            header = header.push(name.wrapping(Wrapping::None));
        }
        header.push(muted_text(count).wrapping(Wrapping::None))
    }

    /// The usages of a list a row each, as the lists under a file and in
    /// the popup show them: where each is, then its line, of which about
    /// `room` characters show.
    fn usage_rows<'a>(&self, tab: TabId, listed: &'a Listed, room: usize) -> Column<'a, Message> {
        let s = self.core.state();
        let root = s.tab(tab).map(|t| s.tab_working_dir(t));
        let theme = self.theme();
        let (accent, muted) = (theme::accent(&theme), theme::muted(&theme));
        let all = &listed.usages.usages;
        let places: Vec<String> = all.iter().take(MOST_SHOWN).map(|usage| spot(root.as_deref(), usage)).collect();
        // The lines line up down the whole list.
        let widest = places.iter().map(|place| place.chars().count()).max().unwrap_or(0);
        let mut list = column![];
        for (i, (usage, place)) in all.iter().zip(places).enumerate() {
            let (before, name, after) = shown(usage, room.saturating_sub(widest + 2));
            // The name by its color alone: a word is drawn in the weight of
            // its first character, so a bold name would take what follows
            // it along, or not be bold at all.
            let code: Vec<Span<'_, (), Font>> = vec![
                span(format!("{place:<widest$}  ")).color(muted),
                span(before),
                span(name.to_owned()).color(accent),
                span(after.to_owned()),
            ];
            list = list.push(
                button(rich_text(code).size(ROW_TEXT).font(MONO).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .padding([ROW_PADDING, 6.0])
                    .style(theme::list_button(listed.at == Some(i)))
                    .on_press(Message::Usages(UsagesMsg::GoTo(i))),
            );
        }
        if all.len() > MOST_SHOWN {
            list = list.push(row![muted_text(format!("{} more not shown", all.len() - MOST_SHOWN))].padding([6, 6]));
        }
        list
    }

    /// Under the text of a file in the built-in editor: the usages it
    /// listed in this session, until the list is closed. Going to one in
    /// another file leaves the list under that one.
    pub(crate) fn usages_below(&self) -> Option<Element<'_, Message>> {
        let (tab, listed) = self.own_usages().filter(|(_, listed)| listed.below)?;
        let close = button(icons::icon(Icon::Close, 12.0, theme::muted))
            .padding(3)
            .style(theme::button_ghost)
            .on_press(Message::Usages(UsagesMsg::Close));
        let header =
            row![self.usages_heading(listed).width(Length::Fill), close].align_y(Alignment::Center).padding([4, 8]);
        let rows = self.usage_rows(tab, listed, BELOW_CHARS);
        let body = container(ui::scroll(rows).id(USAGES_BELOW)).max_height(ROW_HEIGHT * BELOW_ROWS as f32);
        Some(column![ui::divider(), header, body].into())
    }

    /// Over the text of a file in the built-in editor, at its cursor: the
    /// usages it listed, to pick one of.
    pub(crate) fn usages_popup(&self) -> Option<Element<'_, Message>> {
        let (tab, listed) = self.own_usages()?;
        let header = container(self.usages_heading(listed)).padding([4, 6]);
        let hint = container(text("↑↓ pick   ↵ go   Esc close").size(theme::TEXT_SM).style(ui::muted)).padding([4, 6]);
        let rows = self.usage_rows(tab, listed, POPUP_CHARS);
        let body = container(ui::scroll(rows).id(USAGES_POPUP)).max_height(ROW_HEIGHT * POPUP_ROWS as f32);
        Some(container(column![header, body, hint]).padding(4).width(POPUP_WIDTH).style(theme::menu).into())
    }

    /// The Usages tab of the right panel.
    pub(crate) fn view_usages(&self) -> Element<'_, Message> {
        let Some((tab, listed)) = self.active_tab_id().and_then(|t| Some((t, self.usages.get(&t)?))) else {
            return muted_text("Nothing listed. Right-click a name → Show usages, or grr in Neovim.").into();
        };
        let s = self.core.state();
        let root = s.tab(tab).map(|t| s.tab_working_dir(t));
        let all = &listed.usages.usages;
        let header = self.usages_heading(listed);

        let theme = self.theme();
        let (accent, muted) = (theme::accent(&theme), theme::muted(&theme));
        // Line numbers line up down the whole list.
        let digits = all.iter().take(MOST_SHOWN).map(|u| u.line).max().unwrap_or(1).to_string().len();
        let mut list = column![].spacing(1);
        for (i, usage) in all.iter().enumerate().take(MOST_SHOWN) {
            if i == 0 || all[i - 1].path != usage.path {
                let (file, folder) = place(root.as_deref(), &usage.path);
                let line = row![
                    text(file).size(12).font(SEMIBOLD).wrapping(Wrapping::None),
                    muted_text(folder).wrapping(Wrapping::None)
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .padding(iced::Padding {
                    top: if i == 0 { 0.0 } else { 8.0 },
                    right: 6.0,
                    bottom: 2.0,
                    left: 6.0,
                });
                list = list.push(line);
            }
            let (before, name, after) = shown(usage, ROW_CHARS.saturating_sub(digits + 2));
            let mut code: Vec<Span<'_, (), Font>> = vec![span(format!("{:>digits$}  ", usage.line)).color(muted)];
            code.push(span(before));
            code.push(span(name.to_owned()).color(accent));
            code.push(span(after.to_owned()));
            list = list.push(
                button(rich_text(code).size(12).font(MONO).wrapping(Wrapping::None))
                    .width(Length::Fill)
                    .padding([2, 6])
                    .style(theme::list_button(listed.at == Some(i)))
                    .on_press(Message::Usages(UsagesMsg::GoTo(i))),
            );
        }
        if all.len() > MOST_SHOWN {
            list = list.push(row![muted_text(format!("{} more not shown", all.len() - MOST_SHOWN))].padding([6, 6]));
        }
        column![header, ui::scroll(list).id(USAGES_LIST).height(Length::Fill)].spacing(8).into()
    }
}

/// Whether the keyboard is in something other than the text of a file in
/// the built-in editor: a note, a field of the panel, a name being typed.
fn typing_elsewhere() -> impl Operation<bool> {
    struct Elsewhere {
        editor: widget::Id,
        found: bool,
    }

    impl Operation<bool> for Elsewhere {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<bool>)) {
            visit(self);
        }

        fn focusable(&mut self, id: Option<&widget::Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
            self.found |= state.is_focused() && id != Some(&self.editor);
        }

        fn finish(&self) -> Outcome<bool> {
            Outcome::Some(self.found)
        }
    }

    Elsewhere { editor: FILE_EDITOR.into(), found: false }
}

/// How far down a list of rows is scrolled to show the usage it is at with
/// rows around it, where `rows` show at a time.
fn offset_of(at: Option<usize>, rows: usize) -> AbsoluteOffset<Option<f32>> {
    let above = at.unwrap_or(0).saturating_sub(rows.saturating_sub(1) / 2);
    AbsoluteOffset { x: None, y: Some(above as f32 * ROW_HEIGHT) }
}

/// Where a usage is, as a row of a list names it: its file from inside the
/// session's folder `root` (else its whole path) and its line, from the
/// end when that is long.
fn spot(root: Option<&Path>, usage: &Usage) -> String {
    let file = root.and_then(|root| inside(root, &usage.path)).unwrap_or_else(|| display_dir(&usage.path));
    let whole = format!("{file}:{}", usage.line);
    let length = whole.chars().count();
    if length <= PLACE_CHARS {
        return whole;
    }
    let kept: String = whole.chars().skip(length - (PLACE_CHARS - 1)).collect();
    format!("…{kept}")
}

/// A usage's line in three, as the list shows it: what comes before the
/// name, the name, and what follows. A row shows `room` characters: a line
/// whose name is further in starts later, at a word if one starts near.
fn shown(usage: &Usage, room: usize) -> (String, &str, &str) {
    let (before, name, after) = usage.around_name();
    let (lead, named) = (before.chars().count(), name.chars().count());
    if name.is_empty() || lead + named <= room {
        return (before.to_owned(), name, after);
    }
    // The name, and the "…" that stands for what is left out.
    let keep = room.saturating_sub(named + 1).min(lead);
    let from = before.char_indices().nth(lead - keep).map_or(before.len(), |(i, _)| i);
    let mut kept = &before[from..];
    let in_word = !before[..from].ends_with(char::is_whitespace);
    if in_word && let Some(space) = kept.find(char::is_whitespace).filter(|at| *at < kept.len() / 3) {
        kept = &kept[space..];
    }
    (format!("…{}", kept.trim_start()), name, after)
}

/// A file's name, and its folder inside the session's folder `root` (with
/// `/`), else its whole folder.
fn place(root: Option<&Path>, path: &Path) -> (String, String) {
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let folder = path.parent().unwrap_or(Path::new(""));
    let folder = match root.and_then(|root| inside(root, folder)) {
        Some(inside) => inside,
        None => display_dir(folder),
    };
    (name, folder)
}

/// `path` from inside `root`, with `/`; `None` outside it. Windows takes
/// names in any case, and language servers spell drives in lowercase.
fn inside(root: &Path, path: &Path) -> Option<String> {
    let mut rest = path.components();
    for want in root.components() {
        let have = rest.next()?;
        let same = if cfg!(windows) {
            have.as_os_str().to_string_lossy().to_lowercase() == want.as_os_str().to_string_lossy().to_lowercase()
        } else {
            have == want
        };
        if !same {
            return None;
        }
    }
    Some(rest.map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(json: &str) -> Usage {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_line_starts_where_its_name_still_shows() {
        let fits = usage(r#"{"path":"a.ts","line":3,"text":"const small = new Circle(2);","name":[18,24]}"#);
        assert_eq!(shown(&fits, 32), ("const small = new ".to_owned(), "Circle", "(2);"));
        let at_start = usage(r#"{"path":"a.ts","line":1,"text":"area(): number {","name":[0,4]}"#);
        assert_eq!(shown(&at_start, 32), (String::new(), "area", "(): number {"));
        // The name ends past the row: from a word that leaves it room.
        let far =
            usage(r#"{"path":"a.ts","line":9,"text":"export function describe(c: Circle): string {","name":[28,34]}"#);
        assert_eq!(shown(&far, 32), ("…function describe(c: ".to_owned(), "Circle", "): string {"));
        // No word starts near: from the middle of one.
        let no_words = usage(
            r#"{"path":"a.ts","line":1,"text":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.name()","name":[41,45]}"#,
        );
        assert_eq!(shown(&no_words, 12), ("…aaaaaa.".to_owned(), "name", "()"));
        // A name longer than a row: from the name.
        assert_eq!(shown(&far, 4), ("…".to_owned(), "Circle", "): string {"));
        // Neovim didn't say where the name is: the line from its start.
        let unknown = usage(r#"{"path":"a.ts","line":1,"text":"export function describe(c: Circle): string {"}"#);
        assert_eq!(shown(&unknown, 32), ("export function describe(c: Circle): string {".to_owned(), "", ""));
    }

    #[cfg(windows)]
    #[test]
    fn files_are_named_from_the_session_folder() {
        let root = Path::new(r"C:\w\app");
        // As TypeScript's server spells the drive.
        assert_eq!(place(Some(root), Path::new(r"c:\w\app\src\ui\main.ts")), ("main.ts".into(), "src/ui".into()));
        assert_eq!(place(Some(root), Path::new(r"C:\w\app\main.ts")), ("main.ts".into(), String::new()));
        assert_eq!(place(Some(root), Path::new(r"C:\w\other\lib.ts")), ("lib.ts".into(), r"C:\w\other".into()));
        assert_eq!(place(None, Path::new(r"C:\w\app\main.ts")), ("main.ts".into(), r"C:\w\app".into()));
    }

    #[cfg(unix)]
    #[test]
    fn files_are_named_from_the_session_folder() {
        let root = Path::new("/w/app");
        assert_eq!(place(Some(root), Path::new("/w/app/src/ui/main.ts")), ("main.ts".into(), "src/ui".into()));
        assert_eq!(place(Some(root), Path::new("/w/app/main.ts")), ("main.ts".into(), String::new()));
        assert_eq!(place(Some(root), Path::new("/w/App/main.ts")), ("main.ts".into(), "/w/App".into()));
    }
}
