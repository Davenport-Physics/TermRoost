//! The strip of open files above the terminals, and the file shown.

use iced::widget::{Button, Row, button, center, column, container, mouse_area, row, space, stack, text, tooltip};
use iced::{Alignment, Element, Length, Padding, Theme};
use termroost_core::lsp::nvim::{Colors, Plugin};
use termroost_core::session::nvim_themes;

use super::code::CodeEditor;
use super::code_theme::{CodeTheme, Page};
use super::markdown::{self, MarkdownDoc};
use super::picture::{self, PictureDoc, Zoom};
use super::text::char_column;
use super::{Conflict, DocId, DocKind, EditorMsg, FILE_EDITOR, MenuOf, OpenFile, Side, TextDoc, highlight, keys};
use crate::app::{App, Message};
use crate::context_menu::context_menu;
use crate::file_icons::{self, Hues, Look};
use crate::icons::{self, Icon};
use crate::keymap::Action;
use crate::picture_view::PictureView;
use crate::sidebar::{display_dir, muted_text};
use crate::terminal_view::TerminalView;
use crate::theme::{self, SEMIBOLD, TEXT_SM, Tone};
use crate::ui::{self, tip};

/// Size of a tab's name in the strip of open files. Its line is 1.3 times
/// this tall (iced's default line height).
const TAB_TEXT: f32 = 12.0;
/// Space above and below a tab's name.
const TAB_PADDING_Y: f32 = 3.0;
/// Height of the box a file tab's close button sits at the top of; the
/// taller it is, the higher the button sits next to the name.
const CLOSE_BOX: f32 = 20.0;
/// Size of the cross on a file tab's close button.
const CLOSE_ICON: f32 = 12.0;

impl App {
    /// "Terminals", then each file the visible session has open. Nothing
    /// while it has none open.
    pub(crate) fn view_file_strip<'a>(&'a self) -> Element<'a, Message> {
        let Some(files) = self.session_files().filter(|f| !f.open.is_empty()) else {
            return space::vertical().height(0).into();
        };
        let hues = Hues::of(&self.active_theme());
        let sounding = self.sounding();
        // A file's tab leads with the icon its name has in the Files tab, and
        // the one that plays has its speaker after the name.
        let tab = |label: String, look: Option<Look>, selected: bool, msg: Message, close: Option<Message>, id| {
            let font = if selected { SEMIBOLD } else { theme::UI };
            let icon = look.map(|look| file_icons::icon(look, hues, false, 13.0));
            let speaker =
                sounding.as_ref().filter(|s| Some(s.doc) == id).map(|s| super::media::speaker(s, 13.0, false));
            let label = row![icon, text(label).size(TAB_TEXT).font(font).wrapping(text::Wrapping::None), speaker]
                .spacing(5)
                .align_y(Alignment::Center);
            let style = theme::segment(selected);
            let Some(close) = close else {
                return button(label).padding([TAB_PADDING_Y, 10.0]).style(style).on_press(msg);
            };
            // The close button is inside the tab, toward its top right corner:
            // it sits at the top of a box taller than the name's line, and the
            // tab's padding gives up the difference, so the tab keeps its height.
            // It takes its own clicks, so closing doesn't show the file first.
            let ink = |t: &iced::Theme| theme::ink(t).scale_alpha(0.78);
            let x =
                button(icons::icon(Icon::Close, CLOSE_ICON, ink)).padding(2).style(theme::button_ghost).on_press(close);
            let label = row![label, container(x).height(CLOSE_BOX)].spacing(6).align_y(Alignment::Center);
            let padding_y = TAB_PADDING_Y - (CLOSE_BOX - TAB_TEXT * 1.3) / 2.0;
            button(label)
                .padding(Padding { top: padding_y, bottom: padding_y, left: 10.0, right: 3.0 })
                .style(style)
                .on_press(msg)
        };
        // Right-clicking a tab opens its menu, under it.
        let with_menu = |tab: Element<'a, Message>, of: MenuOf, at: usize| {
            let tab = mouse_area(tab).on_right_press(Message::Editor(EditorMsg::Menu(Some(of))));
            let menu = (self.strip_menu == Some(of)).then(|| tab_menu(of, at, &files.open));
            Element::from(context_menu(tab, menu, Message::Editor(EditorMsg::Menu(None))))
        };
        let terminals =
            tab("Terminals".into(), None, files.shown.is_none(), Message::Editor(EditorMsg::Show(None)), None, None);
        let mut strip = row![with_menu(terminals.into(), MenuOf::Terminals, 0)].spacing(4).align_y(Alignment::Center);
        for (at, doc) in files.open.iter().enumerate() {
            let mut name = doc.label();
            // A commit or the changes isn't a file, so it has no file icon.
            let look = doc.is_file().then(|| file_icons::file(&name));
            if doc.modified() {
                name.push_str(" ●");
            }
            let item = tab(
                name,
                look,
                files.shown == Some(doc.id),
                Message::Editor(EditorMsg::Show(Some(doc.id))),
                Some(Message::Editor(EditorMsg::Close(doc.id))),
                Some(doc.id),
            );
            // The menu takes the tooltip's place while it is open.
            let item = tip(item, display_dir(&doc.path), tooltip::Position::Bottom);
            strip = strip.push(with_menu(item, MenuOf::Doc(doc.id), at));
        }
        let strip = super::strip::draggable_tabs(strip, &files.open);
        container(column![container(strip).padding([5, 8]), ui::divider()]).into()
    }

    /// A file shown in place of the terminals.
    pub(crate) fn view_doc<'a>(&'a self, doc: &'a OpenFile) -> Element<'a, Message> {
        match &doc.kind {
            DocKind::Commit(c) => self.view_commit(doc.id, c),
            DocKind::Changes(c) => self.view_changes(doc.id, c),
            DocKind::Map(m) => self.view_map(doc.id, m),
            DocKind::Loading | DocKind::Restored(_) => center(muted_text("Reading…")).into(),
            DocKind::Media(media) => self.view_media(doc, media),
            DocKind::Picture(p) => {
                let id = doc.id;
                let view = PictureView::new(&p.file.picture, p.zoom, move |z| Message::Editor(EditorMsg::Zoom(id, z)));
                let framed =
                    container(view).padding(1).width(Length::Fill).height(Length::Fill).style(theme::terminal_frame);
                column![framed, deleted_banner(id, p.deleted), self.picture_status(doc, p)].into()
            }
            DocKind::Markdown(m) => {
                let id = doc.id;
                let page =
                    markdown::page(m, &self.theme()).map(move |url| Message::Editor(EditorMsg::MarkdownLink(id, url)));
                let framed =
                    container(page).padding(1).width(Length::Fill).height(Length::Fill).style(theme::terminal_frame);
                column![framed, deleted_banner(id, m.deleted), self.markdown_status(doc, m)].into()
            }
            // Neovim or Vim: a terminal like the session's, with the keyboard
            // unless a dialog is open; under it, an offer of the file's
            // language support.
            DocKind::Terminal { handle, languages, .. } => {
                let terminal = container(TerminalView::new(
                    handle.clone(),
                    self.keymap.clone(),
                    self.keyboard_focus.clone(),
                    self.terminals_take_keys(),
                    self.prefs.font_size,
                    Message::Noop,
                    Message::Noop,
                ))
                .padding(1)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(theme::terminal_frame);
                column![terminal, self.language_banner(languages)].into()
            }
            DocKind::Text(t) => {
                let id = doc.id;
                let keymap = self.keymap.clone();
                let ways = keys::Ways {
                    back: self.lsp.can_go_back(),
                    forward: self.lsp.can_go_forward(),
                    pick: self.picking_usage(id),
                    complete: self.completion_for(id).is_some_and(|s| s.is_ready()),
                };
                let (found, found_now) = self.find_shades(id, t);
                let mut editor =
                    CodeEditor::new(&t.content, highlight::Settings::new(id, &doc.path, self.code_theme()))
                        .id(FILE_EDITOR)
                        .size(self.prefs.font_size)
                        .page(self.code_page())
                        .line_numbers(self.prefs.line_numbers)
                        .minimap(self.prefs.minimap)
                        .changes(&t.compared.lines)
                        .marks(&t.problems.marks)
                        .occurrences(t.occurrences_now())
                        .found(found, found_now)
                        .key_binding(move |press| keys::binding(&keymap, id, ways, press));
                // Keys go to a dialog, not to the editor behind it (which keeps
                // the keyboard for when the dialog closes).
                if self.dialog.is_none() {
                    editor = editor
                        .on_action(move |a| Message::Editor(EditorMsg::Action(id, a)))
                        .on_right_press(move |at| Message::Editor(EditorMsg::RightPress(id, at)))
                        .on_command_click(move |_| Message::Editor(EditorMsg::Run(id, Action::GoToDefinition)));
                }
                if let Some((popup, at)) = self.editor_popup_view(id, t) {
                    editor = editor.popup(popup, at, Message::Editor(EditorMsg::ClosePopup));
                }
                // The banner goes below the text: above it, appearing moves the
                // editor, which then loses the keyboard (seen with iced 0.14;
                // cause not found). The text doesn't jump this way either. The
                // find box floats over the text, on a layer that is always
                // there, so the editor's place in the tree stays the same.
                column![
                    stack![editor, self.find_layer(id, t)],
                    conflict_banner(id, t.conflict),
                    self.language_note(doc),
                    self.problems_panel(id, t),
                    self.usages_below(),
                    self.status_line(doc, t)
                ]
                .into()
            }
        }
    }
}

impl App {
    /// The theme code gets in the file editor: the one chosen, else the one
    /// for the interface's tone.
    pub(crate) fn code_theme(&self) -> CodeTheme {
        let dark = self.theme().extended_palette().is_dark;
        self.prefs.code_theme.unwrap_or_else(|| CodeTheme::default_for(dark))
    }

    /// The page the file editor puts code on: a chosen theme's own. With
    /// none chosen, code is on the interface's background.
    pub(crate) fn code_page(&self) -> Option<Page> {
        self.prefs.code_theme.map(CodeTheme::page)
    }

    /// The colors Neovim gets, with Terminal Rooster's setup: the chosen
    /// theme's, on its page. With none chosen, the terminal's own page
    /// stays, under the code colors for its tone. What this returns looks
    /// whether the chosen plugin is installed: call it on a thread.
    pub(crate) fn nvim_colors(&self) -> impl Fn() -> Colors + Send + 'static {
        let colors = match self.prefs.code_theme {
            Some(theme) => theme.for_neovim(None),
            None => {
                let terminal = self.terminal_theme().terminal;
                let (background, text) = (terminal.background.color(), terminal.foreground.color());
                let dark = background.relative_luminance() < 0.4;
                CodeTheme::default_for(dark).for_neovim(Some((background, text)))
            }
        };
        // The colorscheme of a theme plugin chosen for Neovim, while the
        // plugins are installed.
        let scheme = self.prefs.nvim_theme.as_deref().and_then(nvim_themes::find);
        let plugin = scheme.map(|scheme| Plugin {
            colorscheme: scheme.colorscheme.to_owned(),
            background: scheme.background.map(str::to_owned),
        });
        move || Colors { plugin: plugin.clone().filter(|_| nvim_themes::installed().is_some()), ..colors.clone() }
    }

    /// Tells the Neovims that run with the setup of the colors and settings
    /// now: after a change of theme, the interface's or the code's, or of
    /// where usages show.
    pub(crate) fn sync_nvim_setup(&self) {
        // A test's app would write the setup of the user's own.
        #[cfg(not(test))]
        {
            use termroost_core::lsp::nvim;
            nvim::want(self.nvim_settings(), self.nvim_colors());
            std::thread::spawn(|| {
                if let Err(e) = nvim::update() {
                    tracing::warn!(error = %e, "could not bring Terminal Rooster's Neovim setup up to date");
                }
            });
        }
    }

    /// The theme code gets in diffs, which are on the interface's
    /// background: the one chosen when it is made for that tone, else the
    /// one for it.
    pub(crate) fn diff_theme(&self) -> CodeTheme {
        let dark = self.theme().extended_palette().is_dark;
        self.prefs.code_theme.filter(|theme| theme.is_dark() == dark).unwrap_or_else(|| CodeTheme::default_for(dark))
    }
}

impl App {
    /// Under the text of a file: what came of something asked of its
    /// language server, or an offer to install its language's support.
    fn language_note<'a>(&'a self, doc: &'a OpenFile) -> Element<'a, Message> {
        if let Some((_, note)) = self.lsp.note.as_ref().filter(|(id, _)| *id == doc.id) {
            let line = text(note).size(13).width(Length::Fill);
            return container(ui::note(Tone::Neutral, line)).padding([6, 0]).into();
        }
        // What is installed here serves the files here, not a host's.
        match self.lsp.hub.missing(&doc.path).filter(|_| !self.doc_machine(doc.id).is_remote()) {
            Some(package) => self.language_banner(&[package]),
            None => space::vertical().height(0).into(),
        }
    }
}

/// Under the text when the file went its own way on disk: what happened,
/// and what to do about it.
fn conflict_banner<'a>(id: DocId, conflict: Option<Conflict>) -> Element<'a, Message> {
    let (message, buttons, tone) = match conflict {
        None => return space::vertical().height(0).into(),
        Some(Conflict::Changed(_)) => (
            "This file changed on disk, and you have unsaved changes here.",
            row![banner_button("Reload", EditorMsg::Reload(id)), banner_button("Keep mine", EditorMsg::KeepMine(id))],
            Tone::Accent,
        ),
        Some(Conflict::Deleted) => (
            "This file was deleted from disk.",
            row![
                banner_button("Save it again", EditorMsg::SaveAnyway(id)),
                banner_button("Close", EditorMsg::Close(id))
            ],
            Tone::Danger,
        ),
    };
    banner(message, buttons, tone)
}

/// The menu of a tab at its current position among the open documents.
fn tab_menu<'a>(of: MenuOf, at: usize, open: &[OpenFile]) -> Element<'a, Message> {
    let item = |label: &'static str, msg: EditorMsg| {
        button(text(label).size(13))
            .width(Length::Fill)
            .padding([5, 10])
            .style(theme::row_button)
            .on_press(Message::Editor(msg))
    };
    let mut items = column![];
    match of {
        MenuOf::Terminals => items = items.push(item("Close all other tabs", EditorMsg::CloseBeside(None, Side::Both))),
        MenuOf::Doc(id) => {
            if at > 0 {
                items = items.push(item("Move tab left", EditorMsg::MoveTab { id, to: open[at - 1].id }));
            }
            if let Some(next) = open.get(at + 1) {
                items = items.push(item("Move tab right", EditorMsg::MoveTab { id, to: next.id }));
            }
            items = items.push(item("Close", EditorMsg::Close(id)));
            if open.len() > 1 {
                items = items.push(item("Close other tabs", EditorMsg::CloseBeside(Some(id), Side::Both)));
            }
            if at > 0 {
                items = items.push(item("Close tabs to the left", EditorMsg::CloseBeside(Some(id), Side::Left)));
            }
            if at + 1 < open.len() {
                items = items.push(item("Close tabs to the right", EditorMsg::CloseBeside(Some(id), Side::Right)));
            }
        }
    }
    container(items).padding(4).width(200).style(theme::menu).into()
}

/// Under a picture whose file was deleted.
fn deleted_banner<'a>(id: DocId, deleted: bool) -> Element<'a, Message> {
    if !deleted {
        return space::vertical().height(0).into();
    }
    banner("This file was deleted from disk.", row![banner_button("Close", EditorMsg::Close(id))], Tone::Danger)
}

fn banner<'a>(message: &'a str, buttons: Row<'a, Message>, tone: Tone) -> Element<'a, Message> {
    let line = row![text(message).size(13).width(Length::Fill), buttons.spacing(6)].align_y(Alignment::Center);
    container(ui::note(tone, line)).padding([6, 0]).into()
}

fn banner_button<'a>(label: &'a str, msg: EditorMsg) -> Button<'a, Message> {
    ui::small(label, theme::button_secondary).on_press(Message::Editor(msg))
}

/// A button small enough for the status line.
fn status_button<'a>(
    label: &'a str,
    style: impl Fn(&Theme, button::Status) -> button::Style + 'a,
) -> Button<'a, Message> {
    button(text(label).size(TEXT_SM).wrapping(text::Wrapping::None)).padding([0, 6]).style(style)
}

impl App {
    /// Under a picture: the file, the picture's size and format, and how it is zoomed.
    fn picture_status<'a>(&'a self, doc: &'a OpenFile, p: &'a PictureDoc) -> Element<'a, Message> {
        let id = doc.id;
        let pic = &p.file.picture;
        let info = format!("{} × {}  ·  {}  ·  {}", pic.width, pic.height, pic.format, picture::size_label(p.file.len));
        let zoom_to = |label: &'a str, zoom: Zoom, on: bool| {
            let font = if on { SEMIBOLD } else { theme::UI };
            button(text(label).size(TEXT_SM).font(font).wrapping(text::Wrapping::None))
                .padding([0, 6])
                .style(theme::segment(on))
                .on_press(Message::Editor(EditorMsg::Zoom(id, zoom)))
        };
        // The same spot stays in the middle.
        let actual = Zoom { scale: Some(1.0), offset: p.zoom.offset * (1.0 / p.zoom.scale.unwrap_or(1.0)) };
        let mut line = row![
            container(muted_text(self.doc_label(&doc.path)).wrapping(text::Wrapping::None))
                .width(Length::Fill)
                .clip(true),
            muted_text(info).wrapping(text::Wrapping::None),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        // Zoomed other than to 100%: how far.
        if let Some(scale) = p.zoom.scale.filter(|s| *s != 1.0) {
            line = line.push(muted_text(format!("{:.0}%", scale * 100.0)).wrapping(text::Wrapping::None));
        }
        let mut zoom = row![zoom_to("Fit", Zoom::default(), p.zoom.scale.is_none())]
            .push(zoom_to("100%", actual, p.zoom.scale == Some(1.0)))
            .spacing(2);
        if picture::has_text(&doc.path) {
            zoom = zoom.push(
                status_button("Edit as text", theme::button_ghost).on_press(Message::Editor(EditorMsg::AsText(id))),
            );
        }
        line.push(zoom).padding([3, 8]).into()
    }

    /// Under a Markdown file shown formatted: the file, and the way to edit it.
    fn markdown_status<'a>(&'a self, doc: &'a OpenFile, m: &'a MarkdownDoc) -> Element<'a, Message> {
        let blocks = match m.file.items.len() {
            1 => "1 block".to_owned(),
            n => format!("{n} blocks"),
        };
        row![
            container(muted_text(self.doc_label(&doc.path)).wrapping(text::Wrapping::None))
                .width(Length::Fill)
                .clip(true),
            muted_text(format!("Formatted  ·  {blocks}")).wrapping(text::Wrapping::None),
            status_button("Edit", theme::button_ghost).on_press(Message::Editor(EditorMsg::AsText(doc.id))),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding([3, 8])
        .into()
    }

    /// Under the editor: the file, where the cursor is, and how the file is stored.
    fn status_line<'a>(&'a self, doc: &'a OpenFile, t: &'a TextDoc) -> Element<'a, Message> {
        let at = t.content.cursor().position;
        let column = t.content.line(at.line).map_or(0, |l| char_column(&l.text, at.column));
        let mut info = vec![format!("Ln {}, Col {}", at.line + 1, column + 1), t.format.eol.label().to_owned()];
        info.push(if t.format.bom { "UTF-8 with BOM" } else { "UTF-8" }.to_owned());
        info.push(t.indent.label());
        info.extend(self.lsp_status(&doc.path));
        if t.saving {
            info.push("Saving…".to_owned());
        }
        // What is wrong where the cursor is, if anything; else the file.
        let about: Element<'_, Message> = match self.problem_at_cursor(t) {
            Some(problem) => problem,
            None => muted_text(self.doc_label(&doc.path)).wrapping(text::Wrapping::None).into(),
        };
        let mut line = row![container(about).width(Length::Fill).clip(true)].spacing(12).align_y(Alignment::Center);
        line = line.push(self.problems_button(t));
        line = line.push(muted_text(info.join("  ·  ")).wrapping(text::Wrapping::None));
        // So is a Markdown file's formatted page.
        if markdown::is_markdown(&doc.path) {
            let read = status_button("Read formatted", theme::button_ghost);
            line = line.push(if t.modified() || t.saving {
                tip(read, "Save first", tooltip::Position::Top)
            } else {
                read.on_press(Message::Editor(EditorMsg::AsMarkdown(doc.id))).into()
            });
        }
        // An SVG's picture is drawn from the file, so it shows once saved.
        if picture::has_text(&doc.path) {
            let show = status_button("Show picture", theme::button_ghost);
            line = line.push(if t.modified() || t.saving {
                tip(show, "Save first", tooltip::Position::Top)
            } else {
                show.on_press(Message::Editor(EditorMsg::AsPicture(doc.id))).into()
            });
        }
        line.padding([3, 8]).into()
    }
}
