//! The settings page: appearance (themes), terminal options, dictation,
//! integrations and shortcuts.
//!
//! Each section is a heading over a card of rows: what a setting is on the
//! left, its control on the right, with a hairline between rows.

use std::path::PathBuf;

use iced::advanced::widget::{self, Operation, operation::Outcome};
use iced::widget::operation::{AbsoluteOffset, scroll_to};
use iced::widget::{
    Column, button, column, container, pick_list, row, slider, space, text, text_editor, text_input, tooltip,
};
use iced::{Alignment, Border, Color, Element, Length, Padding, Rectangle, Task};
use termroost_core::dictation::{Microphone, Microphones};
use termroost_core::lsp::usages::View;
use termroost_core::session::shell::{self, ShellOption};
use termroost_core::session::{bundled_bash, bundled_nvim, nvim_themes};

use crate::app::{App, Message, SettingsState};
use crate::color_picker;
use crate::connections::ConnectionsMsg;
use crate::dialogs::DialogParts;
use crate::editor::code_theme::{CodeTheme, Page};
use crate::editor::highlight::Highlighter;
use crate::editor::{EditorApp, EditorMsg, FileEditor};
use crate::icons::{Icon, icon};
use crate::keymap::{Action, Combo, EDITOR_GROUP, Scope};
use crate::meter::MeterMsg;
use crate::notify::{Category, Level};
use crate::recent::{self, RecentMsg};
use crate::remote_helpers::HELPERS;
use crate::sidebar::muted_text;
use crate::theme::{self, MONO, SEMIBOLD, TEXT, TEXT_SM, Tone};
use crate::themes::{ANSI_NAMES, ColorField, Hex, ThemeDef};
use crate::toasts;
use crate::ui::{self, tip};
use crate::usages::UsagesMsg;

/// How wide the sections get on a wide window.
const MAX_WIDTH: f32 = 860.0;
/// Padding of a row in a section's card.
const ROW_PADDING: Padding = Padding { top: 14.0, right: 18.0, bottom: 14.0, left: 18.0 };

fn swatch<'a>(hex: Hex, size: f32) -> Element<'a, Message> {
    container(space())
        .width(size)
        .height(size)
        .style(move |t: &iced::Theme| container::Style {
            background: Some(hex.color().into()),
            border: Border { width: 1.0, color: theme::ink(t).scale_alpha(0.2), radius: 4.0.into() },
            ..container::Style::default()
        })
        .into()
}

const SETTINGS_BODY: &str = "settings-body";
const SETTINGS_SCROLL: &str = "settings-scroll";

/// Read the heading's position in the current layout. Section heights vary
/// with window width, theme editing and installed tools.
pub(crate) fn jump_to_section(title: &'static str) -> Task<Message> {
    struct SectionOffset {
        body: widget::Id,
        heading: widget::Id,
        top: Option<f32>,
        offset: Option<f32>,
    }

    impl Operation<f32> for SectionOffset {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<f32>)) {
            if self.offset.is_none() {
                visit(self);
            }
        }

        fn container(&mut self, id: Option<&widget::Id>, bounds: Rectangle) {
            if id == Some(&self.body) {
                self.top = Some(bounds.y);
            } else if id == Some(&self.heading) {
                self.offset = self.top.map(|top| bounds.y - top);
            }
        }

        fn finish(&self) -> Outcome<f32> {
            self.offset.map_or(Outcome::None, Outcome::Some)
        }
    }

    widget::operate(SectionOffset { body: SETTINGS_BODY.into(), heading: title.into(), top: None, offset: None })
        .then(|y| scroll_to(SETTINGS_SCROLL, AbsoluteOffset { x: None, y: Some(y) }))
}

/// A card holding the rows of a settings section.
fn settings_card<'a>(rows: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    let mut card = column![];
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.push(ui::divider());
        }
        card = card.push(r);
    }
    container(card).width(Length::Fill).style(theme::card).into()
}

/// What a setting is: its name, and a line or two about it.
fn about<'a>(label: impl text::IntoFragment<'a>, help: Option<String>) -> Element<'a, Message> {
    let mut col = column![text(label).size(14)].spacing(3);
    if let Some(help) = help.filter(|h| !h.is_empty()) {
        col = col.push(text(help).size(TEXT_SM).style(ui::muted));
    }
    col.into()
}

/// A row of a section: what the setting is on the left, `control` on the right.
fn setting<'a>(
    label: impl text::IntoFragment<'a>,
    help: Option<String>,
    control: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    row![container(about(label, help)).width(Length::Fill), control.into()]
        .spacing(24)
        .align_y(Alignment::Center)
        .padding(ROW_PADDING)
        .into()
}

/// A row of a section whose control needs the whole width: it goes under the label.
fn stacked<'a>(
    label: impl text::IntoFragment<'a>,
    help: Option<String>,
    control: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    column![about(label, help), control.into()].spacing(10).padding(ROW_PADDING).into()
}

/// A row of a section holding anything else.
fn block<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content).padding(ROW_PADDING).width(Length::Fill).into()
}

/// A heading inside a section's card.
fn subheading<'a>(label: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(label).size(14).font(SEMIBOLD)
}

/// The spots pop-ups can take, laid out as they sit in the window: the top
/// row over the bottom one.
fn position_picker<'a>(current: toasts::Position) -> Element<'a, Message> {
    let spot = |at: toasts::Position| -> Element<'a, Message> {
        let selected = at == current;
        let font = if selected { SEMIBOLD } else { theme::UI };
        button(text(at.label()).size(TEXT_SM).font(font).wrapping(text::Wrapping::None).center().width(Length::Fill))
            .width(Length::Fill)
            .padding([3, 10])
            .style(theme::segment(selected))
            .on_press(Message::ToastPosition(at))
            .into()
    };
    let rows = toasts::Position::ALL.chunks(3).map(|spots| row(spots.iter().map(|&at| spot(at))).spacing(2).into());
    container(Column::with_children(rows).spacing(2)).width(330).padding(2).style(theme::segment_tray).into()
}

/// A row of small swatches summarizing a theme.
fn theme_strip<'a>(t: &ThemeDef) -> Element<'a, Message> {
    let colors = [
        t.ui.background,
        t.ui.text,
        t.ui.primary,
        t.terminal.background,
        t.terminal.foreground,
        t.terminal.ansi[1],
        t.terminal.ansi[2],
        t.terminal.ansi[3],
        t.terminal.ansi[4],
        t.terminal.ansi[5],
    ];
    row(colors.into_iter().map(|c| swatch(c, 14.0))).spacing(3).into()
}

impl App {
    pub(crate) fn view_settings(&self) -> Element<'_, Message> {
        let Some(st) = &self.settings else { return space().into() };
        let back = button(
            row![icon(Icon::ChevronLeft, 14.0, theme::ink), text("Back").size(TEXT)]
                .spacing(4)
                .align_y(Alignment::Center),
        )
        .padding([6, 10])
        .style(theme::button_ghost)
        .on_press(Message::CloseSettings);
        let header = container(
            row![
                back,
                column![
                    text("Settings").size(theme::TEXT_PAGE).font(SEMIBOLD),
                    text("How Terminal Rooster looks, and how its terminals, editor and alerts behave")
                        .size(TEXT)
                        .style(ui::muted),
                ]
                .spacing(2),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        )
        .padding([16, 24])
        .width(Length::Fill)
        .style(theme::side_column);

        let sections = [
            (
                "Appearance",
                "interface theme system light dark terminal colors cpu memory use meter recent projects",
                self.appearance_section(st),
            ),
            ("Terminal", "font size default shell bash powershell", self.terminal_section(st)),
            (
                "Dictation",
                "speech voice microphone whisper model stop listening pause press enter",
                self.dictation_section(),
            ),
            (
                "Editor",
                "edit files theme colors syntax line numbers diffs terminal command neovim vim show usages",
                self.editor_section(st),
            ),
            ("Languages", "language servers lsp install support", settings_card(self.languages_rows())),
            (
                "Notifications",
                "coding agents failed commands alerts pop-up position shell integration quit",
                self.notifications_section(),
            ),
            ("Integrations", "codex hook mcp server", self.integrations_section()),
            ("Remote hosts", "ssh connections helper linux macos windows build zig", self.remote_section()),
            ("Keyboard shortcuts", "keys bindings hotkeys", self.shortcuts_section()),
            ("Folders", "data logs folder", self.folder_buttons(st)),
        ];
        let query = st.section_query.to_lowercase();
        let mut search = ui::input("Search sections", &st.section_query).on_input(Message::SettingsSectionQuery);
        let mut matches = Vec::new();
        let mut body = column![].spacing(32).max_width(MAX_WIDTH);
        for (title, keywords, content) in sections {
            let name = title.to_lowercase();
            if query.split_whitespace().all(|word| name.contains(word) || keywords.contains(word)) {
                matches.push((title, name.contains(query.trim())));
            }
            let heading = container(text(title).size(TEXT).font(SEMIBOLD).style(ui::muted))
                .id(title)
                .padding(Padding { left: 4.0, ..Padding::ZERO });
            body = body.push(column![heading, content].spacing(10));
        }
        // Put title matches first so Enter on "Terminal" opens Terminal.
        matches.sort_by_key(|(_, title_match)| !title_match);
        let index: Element<'_, Message> = if let Some(&(first, _)) = matches.first() {
            search = search.on_submit(Message::JumpToSettingsSection(first));
            let links = matches.into_iter().map(|(title, _)| {
                button(text(title).size(TEXT))
                    .width(Length::Fill)
                    .padding([5, 10])
                    .style(theme::row_button)
                    .on_press(Message::JumpToSettingsSection(title))
                    .into()
            });
            Column::with_children(links).spacing(2).into()
        } else {
            muted_text("No matching sections").into()
        };
        let navigation = container(column![search, ui::scroll(index).height(Length::Fill)].spacing(10))
            .padding([16, 10])
            .width(174)
            .height(Length::Fill)
            .style(theme::side_column);
        let content =
            container(container(body).max_width(MAX_WIDTH).id(SETTINGS_BODY)).padding([20, 16]).center_x(Length::Fill);

        column![
            header,
            ui::divider(),
            row![
                navigation,
                ui::vertical_divider(),
                ui::scroll(content).id(SETTINGS_SCROLL).width(Length::Fill).height(Length::Fill)
            ]
            .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// Buttons that open the folders Terminal Rooster keeps its files in,
    /// each folder's path in its tooltip.
    fn folder_buttons<'a>(&'a self, st: &'a SettingsState) -> Element<'a, Message> {
        let data = self.core.data_dir().to_path_buf();
        let logs = crate::logging::log_dir(&data);
        let open = |label: &'a str, about: String, dir: PathBuf| {
            let button =
                ui::small_with_icon(Icon::Open, label, theme::button_secondary).on_press(Message::OpenFolder(dir));
            tip(button, about, tooltip::Position::Top)
        };
        let data_about = format!("{}\n{} in it holds everything", data.display(), termroost_core::paths::DB_FILE);
        let buttons =
            row![open("Data folder", data_about, data), open("Logs folder", logs.display().to_string(), logs)]
                .spacing(8);
        let mut col = column![buttons].spacing(8);
        if let Some(e) = &st.folder_error {
            col = col.push(ui::note_text(Tone::Danger, e));
        }
        container(col).padding(Padding { left: 4.0, ..Padding::ZERO }).into()
    }

    fn appearance_section<'a>(&'a self, st: &'a SettingsState) -> Element<'a, Message> {
        let follow = self.prefs.follow_system;
        let tone = if self.system_is_dark() { "dark" } else { "light" };
        let note = if follow {
            format!(
                "Your system is {tone}. Light mode uses “{}” and dark mode uses “{}”. Using a theme makes it the \
                 choice for its mode.",
                self.prefs.light_theme, self.prefs.dark_theme
            )
        } else {
            "The theme you use stays on regardless of the system setting.".to_owned()
        };
        let active = self.active_theme().name;
        let list = Column::with_children(self.themes.all().map(|t| self.theme_row(t, st, &active))).spacing(8);

        let mut themes = column![
            subheading("Interface theme"),
            list,
            muted_text("Built-in themes can't be changed. Duplicate one to make your own, then edit its colors.")
                .size(TEXT_SM),
        ]
        .spacing(12);
        if let Some(t) = st.editing.as_deref().and_then(|n| self.themes.find(n)) {
            themes = themes.push(self.theme_editor(st, t));
        }
        let mut rows = vec![
            setting(
                "Match the system's light/dark setting",
                Some(note),
                ui::switch(follow).on_toggle(Message::FollowSystem),
            ),
            block(themes),
            block(self.terminal_colors()),
            setting(
                "Show CPU and memory use",
                Some("Above the terminals, for the computer the session is on.".to_owned()),
                ui::switch(self.prefs.show_meter).on_toggle(|on| Message::Meter(MeterMsg::Show(on))),
            ),
            setting(
                "Show recent projects",
                Some("Over the projects list: the ones last typed into or heard from.".to_owned()),
                ui::switch(self.prefs.show_recent).on_toggle(|on| Message::Recent(RecentMsg::Show(on))),
            ),
        ];
        if self.prefs.show_recent {
            rows.push(setting("Recent projects to show", None, recent::count_slider(self.prefs.recent_count)));
        }
        settings_card(rows)
    }

    /// Terminal colors can follow the interface theme or come from any theme,
    /// e.g. dark terminals under a light interface.
    fn terminal_colors(&self) -> Element<'_, Message> {
        let chosen = self.prefs.terminal_theme.as_deref();
        let matching = self.active_theme();
        let mut cards = vec![terminal_card(
            "Match interface".to_owned(),
            &matching,
            chosen.is_none(),
            Message::TerminalTheme(None),
        )];
        cards.extend(self.themes.all().map(|t| {
            terminal_card(
                t.name.clone(),
                t,
                chosen == Some(t.name.as_str()),
                Message::TerminalTheme(Some(t.name.clone())),
            )
        }));
        column![
            column![
                subheading("Terminal colors"),
                muted_text(
                    "Terminals can use another theme's colors, for example dark terminals with a light interface."
                )
                .size(TEXT_SM),
            ]
            .spacing(3),
            row(cards).spacing(10).wrap().vertical_spacing(10),
        ]
        .spacing(12)
        .into()
    }

    fn theme_row<'a>(&'a self, t: &'a ThemeDef, st: &'a SettingsState, active: &str) -> Element<'a, Message> {
        let builtin = self.themes.is_builtin(&t.name);
        let in_use = t.name == active;
        let mut tags = vec![if builtin { "built-in" } else { "custom" }, if t.is_dark() { "dark" } else { "light" }];
        if self.prefs.follow_system {
            if t.name == self.prefs.light_theme {
                tags.push("light mode");
            }
            if t.name == self.prefs.dark_theme {
                tags.push("dark mode");
            }
        }
        let editing = st.editing.as_deref() == Some(t.name.as_str());
        let mut actions = row![].spacing(6).align_y(Alignment::Center);
        actions = actions.push(if in_use {
            ui::badge("In use", Tone::Accent)
        } else {
            ui::small("Use", theme::button_primary).on_press(Message::UseTheme(t.name.clone())).into()
        });
        if !builtin {
            actions = actions.push(
                ui::small(if editing { "Editing" } else { "Edit" }, theme::button_secondary)
                    .on_press_maybe((!editing).then(|| Message::EditTheme(t.name.clone()))),
            );
        }
        actions = actions
            .push(ui::small("Duplicate", theme::button_secondary).on_press(Message::DuplicateTheme(t.name.clone())));
        if !builtin {
            actions = actions.push(
                ui::small("Delete", theme::button_link(Tone::Danger)).on_press(Message::DeleteTheme(t.name.clone())),
            );
        }
        container(
            row![
                theme_strip(t),
                column![text(&t.name).size(14), muted_text(tags.join(" · "))].spacing(2).width(Length::Fill),
                actions,
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        )
        .padding([10, 12])
        .style(theme::choice(in_use || editing))
        .into()
    }

    fn color_input<'a>(&self, st: &'a SettingsState, t: &ThemeDef, field: ColorField) -> Element<'a, Message> {
        let value = st.inputs.get(&field).cloned().unwrap_or_else(|| t.get(field).to_string());
        let valid = Hex::parse(&value).is_some();
        let open = st.picker.is_some_and(|p| p.field == field);
        row![
            color_picker::field_swatch(t.get(field), open, Message::PickColor((!open).then_some(field))),
            text_input("#rrggbb", &value)
                .on_input(move |v| Message::ThemeColor(field, v))
                .font(MONO)
                .size(12)
                .padding([4, 8])
                .width(92)
                .style(move |th: &iced::Theme, status| {
                    let mut s = theme::input(th, status);
                    if !valid {
                        s.border.color = th.extended_palette().danger.base.color;
                    }
                    s
                }),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    }

    fn theme_editor<'a>(&'a self, st: &'a SettingsState, t: &'a ThemeDef) -> Element<'a, Message> {
        let labeled = |label: &'a str, field: ColorField| -> Element<'a, Message> {
            row![text(label).size(TEXT).width(100), self.color_input(st, t, field)].align_y(Alignment::Center).into()
        };
        let ui_colors = Column::with_children(ColorField::UI.iter().map(|(f, l)| labeled(l, *f))).spacing(6);
        let term = Column::with_children(ColorField::TERMINAL.iter().map(|(f, l)| labeled(l, *f))).spacing(6);
        let ansi_row = |bright: bool| -> Element<'a, Message> {
            row((0..8u8).map(|i| {
                let idx = i + if bright { 8 } else { 0 };
                column![muted_text(ANSI_NAMES[i as usize]), self.color_input(st, t, ColorField::Ansi(idx))]
                    .spacing(3)
                    .into()
            }))
            .spacing(8)
            .wrap()
            .vertical_spacing(8)
            .into()
        };

        let mut name_col = column![
            row![
                text("Name").size(TEXT).width(100),
                ui::input("Theme name", &st.name_input).on_input(Message::ThemeNameInput).width(260),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(6);
        if let Some(err) = &st.name_error {
            name_col = name_col.push(ui::note_text(Tone::Danger, err));
        }

        // The picker opens under the group holding the color being picked.
        let picker_after = |group: usize| -> Option<Element<'a, Message>> {
            let p = st.picker.as_ref()?;
            let at = match p.field {
                ColorField::Ansi(i) if i < 8 => 1,
                ColorField::Ansi(_) => 2,
                _ => 0,
            };
            (at == group).then(|| color_picker::panel(p, t))
        };
        let group_title = |label: &'a str| text(label).size(TEXT).font(SEMIBOLD);

        let editor = column![
            column![
                subheading(format!("Editing “{}”", t.name)).size(15),
                muted_text(
                    "Changes apply immediately and are saved automatically. Type a #rrggbb color, or click a color's \
                     square to choose from a palette."
                )
                .size(TEXT_SM),
            ]
            .spacing(3),
            name_col,
            row![
                column![group_title("Interface"), ui_colors].spacing(8),
                column![group_title("Terminal"), term].spacing(8),
            ]
            .spacing(48),
        ]
        .push(picker_after(0))
        .push(group_title("Terminal colors (ANSI)"))
        .push(muted_text("Normal"))
        .push(ansi_row(false))
        .push(picker_after(1))
        .push(muted_text("Bright"))
        .push(ansi_row(true))
        .push(picker_after(2))
        .push(group_title("Preview"))
        .push(preview(t))
        .spacing(12);
        container(editor).padding(16).width(Length::Fill).style(theme::list_box).into()
    }

    fn notifications_section(&self) -> Element<'_, Message> {
        let level_row = |category: Category, label: &'static str, help: &'static str| -> Element<'_, Message> {
            let current = self.prefs.level(category);
            let choices = Level::ALL
                .into_iter()
                .map(|level| (level.label().to_owned(), level == current, Message::NotifyLevel(category, level)));
            setting(label, Some(help.to_owned()), ui::segmented(choices))
        };
        let integration = self.core.state().settings.shell_integration;
        settings_card(vec![
            level_row(
                Category::Agent,
                "Coding agents",
                "Claude Code, Codex, Grok, Antigravity or Mistral Vibe finishes its turn or waits for you. Programs \
                     that ask for a notification count too.",
            ),
            setting(
                "Notify while sub-agents run",
                Some(
                    "Claude Code and Grok can end a turn while sub-agents they started still work, and go on by \
                         themselves when those report back."
                        .to_owned(),
                ),
                ui::switch(self.prefs.notify_subagent_waits).on_toggle(Message::NotifySubagentWaits),
            ),
            level_row(
                Category::Error,
                "Failed commands",
                "A command exits with an error status, or a terminal's shell does.",
            ),
            setting(
                "How alerts show",
                Some(
                    "Subtle marks the terminal, its session and its project until you look at the terminal. \
                         Prominent also pops up a note when the terminal is out of view, and a desktop notification \
                         with a flashing taskbar entry while Terminal Rooster is in the background. The terminal you \
                         are looking at never notifies."
                        .to_owned(),
                ),
                ui::small("Send a test notification", theme::button_secondary).on_press(Message::TestNotification),
            ),
            setting("Pop-up position", None, position_picker(self.prefs.toast_position)),
            setting(
                "Shell integration for bash and PowerShell",
                Some(
                    "Gives each terminal its own command history, and lets Terminal Rooster see how each \
                         command ends, which failed commands need. It is loaded \
                         when a terminal starts, from Terminal Rooster's own folder; your startup files are not \
                         changed. Other shells can report a command's status themselves with OSC 133;D. Applies to \
                         terminals started from now on."
                        .to_owned(),
                ),
                ui::switch(integration).on_toggle(Message::ShellIntegration),
            ),
            setting(
                "Ask before quitting while terminals run programs",
                None,
                ui::switch(self.prefs.confirm_quit).on_toggle(Message::ConfirmQuitPref),
            ),
        ])
    }

    /// What files from the Files tab open in, what lines of diffs open in,
    /// and the terminal editor's command.
    fn editor_section<'a>(&'a self, st: &'a SettingsState) -> Element<'a, Message> {
        let current = self.prefs.file_editor;
        let choices = [("Built-in editor", FileEditor::Builtin), ("Neovim or Vim", FileEditor::Terminal)]
            .map(|(label, value)| (label.to_owned(), current == value, Message::FileEditor(value)));
        let placeholder = match &st.editor_found {
            Some(p) => format!("Empty: {}", p.display()),
            None => "Empty: Neovim or Vim (none found)".to_owned(),
        };
        let apps: Vec<&str> =
            EditorApp::ALL.into_iter().filter(|app| app.for_this_system()).map(EditorApp::name).collect();
        let listed = match apps.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => apps.concat(),
        };
        let mut diff_help = format!(
            "Right-click a line of a commit or of the changes: Open at this line. Lists {listed} when installed."
        );
        if let Some(app) = self.prefs.diff_editor.filter(|app| !app.goes_to_lines()) {
            diff_help.push_str(&format!(" {} opens the file at its top.", app.name()));
        }
        let mut rows = vec![
            setting(
                "Edit files with",
                Some("Files you open from the Files tab show in place of the session's terminals.".to_owned()),
                ui::segmented(choices),
            ),
            setting("Open lines of diffs with", Some(diff_help), self.diff_editor_picker(st)),
            stacked(
                "Terminal editor command",
                Some(
                    "Neovim or Vim runs in a terminal; quitting it (:q) closes the file. A command set here runs with \
                     your own configuration. The file's path is added to the command. Leave it empty to use Neovim, \
                     or Vim when there is no Neovim. Ctrl+Shift shortcuts and Alt+arrows stay with Terminal Rooster; \
                     every other key goes to the editor."
                        .to_owned(),
                ),
                ui::input(&placeholder, &self.prefs.editor_command).on_input(Message::EditorCommand),
            ),
        ];
        rows.insert(1, self.code_theme_row());
        rows.insert(
            2,
            setting(
                "Line numbers",
                Some("In the built-in editor.".to_owned()),
                ui::switch(self.prefs.line_numbers).on_toggle(|on| Message::Editor(EditorMsg::LineNumbers(on))),
            ),
        );
        rows.insert(
            3,
            setting(
                "Minimap",
                Some(
                    "In the built-in editor: the file in miniature beside its text. Click it to scroll there."
                        .to_owned(),
                ),
                ui::switch(self.prefs.minimap).on_toggle(|on| Message::Editor(EditorMsg::Minimap(on))),
            ),
        );
        rows.push(self.neovim_row(st));
        rows.extend(self.neovim_themes_row(st));
        rows.push(setting(
            "Terminal Rooster's Neovim setup",
            Some(
                "Language servers (see Languages), completion, diagnostics and the theme. Off: Neovim runs your \
                 own configuration."
                    .to_owned(),
            ),
            ui::switch(st.nvim_setup).on_toggle(Message::NvimSetup),
        ));
        // The setup's: Neovim with another configuration has its own colors.
        if st.nvim_setup && nvim_themes::installed().is_some() {
            rows.push(setting(
                "Neovim theme",
                Some("The editor's theme, or a colorscheme of one of the theme plugins.".to_owned()),
                self.nvim_theme_picker(),
            ));
        }
        // The built-in editor's, and the setup's: Neovim with another
        // configuration shows them its own way.
        let shown = self.prefs.usages;
        let views = [(View::List, "List below"), (View::Popup, "Popup"), (View::Panel, "Right panel")]
            .map(|(view, label)| (label.to_owned(), shown == view, Message::Usages(UsagesMsg::Show(view))));
        let keys = self.keymap.hint("Show usages in the right-click menu", Action::ShowUsages);
        let neovim = if st.nvim_setup { "; grr in Neovim" } else { "" };
        rows.push(setting(
            "Show usages in",
            Some(format!(
                "What refers to the name under the cursor: {keys}{neovim}. In a list below the file, a popup at \
                 the cursor, or the right panel here."
            )),
            ui::segmented(views),
        ));
        settings_card(rows)
    }

    /// The theme code is colored in: a dropdown of them, over a few lines
    /// of code as the one chosen colors them.
    fn code_theme_row<'a>(&self) -> Element<'a, Message> {
        let chosen = self.prefs.code_theme;
        let choices: Vec<CodeThemeChoice> =
            std::iter::once(None).chain(CodeTheme::ALL.map(Some)).map(CodeThemeChoice).collect();
        let picker = pick_list(choices, Some(CodeThemeChoice(chosen)), |c: CodeThemeChoice| {
            Message::Editor(EditorMsg::Theme(c.0))
        })
        .text_size(TEXT)
        .padding([6, 10])
        .width(200)
        .style(theme::dropdown)
        .menu_style(theme::dropdown_menu);
        let help =
            "Colors of code in the built-in editor, in diffs, and in Neovim with Terminal Rooster's setup.".to_owned();
        let top = row![container(about("Theme", Some(help))).width(Length::Fill), picker]
            .spacing(24)
            .align_y(Alignment::Center);
        column![top, code_sample(self.code_theme(), self.code_page())].spacing(12).padding(ROW_PADDING).into()
    }

    /// Dropdown of what lines of diffs open in: as files do, or an editor
    /// app that is installed. The app set stays listed when it no longer
    /// is, and says so once the apps have been looked for.
    fn diff_editor_picker<'a>(&self, st: &SettingsState) -> Element<'a, Message> {
        let current = self.prefs.diff_editor;
        let mut choices = vec![DiffEditorChoice { app: None, label: "Same as files".to_owned() }];
        for app in EditorApp::ALL {
            let installed = st.editor_apps.as_ref().map(|apps| apps.contains(&app));
            if installed == Some(true) || current == Some(app) {
                let label = match installed {
                    Some(false) => format!("{} (not found)", app.name()),
                    _ => app.name().to_owned(),
                };
                choices.push(DiffEditorChoice { app: Some(app), label });
            }
        }
        let picked = choices.iter().find(|c| c.app == current).cloned();
        pick_list(choices, picked, |c: DiffEditorChoice| Message::DiffEditor(c.app))
            .text_size(TEXT)
            .padding([6, 10])
            .width(200)
            .style(theme::dropdown)
            .menu_style(theme::dropdown_menu)
            .into()
    }

    /// Dropdown of the colorscheme Neovim gets: the editor's theme, or one
    /// of a theme plugin.
    fn nvim_theme_picker<'a>(&self) -> Element<'a, Message> {
        let chosen = self.prefs.nvim_theme.as_deref().and_then(nvim_themes::find).map(|scheme| scheme.key);
        let choices: Vec<NvimThemeChoice> = std::iter::once(None)
            .chain(nvim_themes::schemes().map(|scheme| Some(scheme.key)))
            .map(NvimThemeChoice)
            .collect();
        pick_list(choices, Some(NvimThemeChoice(chosen)), |c: NvimThemeChoice| {
            Message::NvimTheme(c.0.map(str::to_owned))
        })
        .text_size(TEXT)
        .padding([6, 10])
        .width(200)
        .style(theme::dropdown)
        .menu_style(theme::dropdown_menu)
        .into()
    }

    /// The theme plugins that come with Terminal Rooster's own Neovim:
    /// where they are, or a button to get them (a Neovim it installed
    /// before they came with it has none). No row for another Neovim.
    fn neovim_themes_row<'a>(&'a self, st: &'a SettingsState) -> Option<Element<'a, Message>> {
        if st.nvim_on_path.is_some() || bundled_nvim::installed().is_none() {
            return None;
        }
        let names: Vec<&str> = nvim_themes::PACKS.iter().map(|pack| pack.name).collect();
        let listed = match names.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => names.concat(),
        };
        let mb = nvim_themes::download_size().div_ceil(1_000_000);
        Some(install_row(
            "Neovim themes",
            &self.nvim_themes_install,
            nvim_themes::installed().map(|dir| format!("{listed}, in {}.", dir.display())),
            format!("{listed}: a {mb} MB download from GitHub, unpacked into Terminal Rooster's own folder."),
            "Could not install the themes",
            "Install",
            Message::InstallNvimThemes,
        ))
    }

    /// Getting Neovim: on Windows Terminal Rooster can install it for itself;
    /// elsewhere the system's package manager does. Nothing to do when the
    /// user's own Neovim is on PATH.
    fn neovim_row<'a>(&'a self, st: &'a SettingsState) -> Element<'a, Message> {
        if let Some(path) = &st.nvim_on_path {
            return setting("Neovim", Some(format!("Found at {}.", path.display())), space::horizontal().width(0));
        }
        if !bundled_nvim::SUPPORTED {
            let how = if cfg!(target_os = "macos") {
                "brew install neovim"
            } else {
                "your package manager, e.g. sudo apt install neovim, sudo dnf install neovim or sudo pacman -S neovim"
            };
            return setting(
                "Neovim",
                Some(format!("Neovim isn't installed. Install it with {how}, then reopen Settings.")),
                space::horizontal().width(0),
            );
        }
        let installed = bundled_nvim::installed();
        let kind = if installed.is_some() && matches!(self.nvim_install, crate::app::InstallState::Failed(_)) {
            self.nvim_install_kind
        } else {
            bundled_nvim::Install::EditorAndPlugin
        };
        let mb = kind.download_size().div_ceil(1_000_000);
        let version = bundled_nvim::NVIM_VERSION;
        install_row(
            "Neovim",
            &self.nvim_install,
            installed.filter(|_| !bundled_nvim::needs_git_plugin()).map(|exe| {
                format!("Neovim with Fugitive is installed in {}. Use :Git for status and staging.", exe.display())
            }),
            match kind {
                bundled_nvim::Install::PluginOnly => {
                    "Add the Fugitive Git plugin to the existing Neovim installation.".to_owned()
                }
                bundled_nvim::Install::EditorAndPlugin => format!(
                    "Install Neovim {version} with the Fugitive Git plugin ({mb} MB) in Terminal Rooster's own folder."
                ),
            },
            "Installation failed",
            "Install and use",
            Message::InstallNvim(kind),
        )
    }

    fn dictation_section(&self) -> Element<'_, Message> {
        use termroost_core::dictation::Model;

        use crate::dictation::{DictationMsg, model_name};

        let p = &self.prefs;
        // Which one the system's default is, while it is the one listened to.
        let default_microphone = match (&p.dictation_microphone, &self.microphones) {
            (None, Some(found)) => Some(match &found.default {
                Some(default) => format!("System default: {}.", default.name),
                None => "No microphone was found.".to_owned(),
            }),
            _ => None,
        };
        let models = Model::ALL.map(|m| {
            let label = match m {
                Model::Tiny => "Fast",
                Model::Base => "Balanced",
                Model::Small => "Accurate",
            };
            (label.to_owned(), p.dictation_model == m, Message::Dictation(DictationMsg::UseModel(m)))
        });
        let sizes = Model::ALL
            .map(|m| {
                let mb = m.download_size().div_ceil(1_000_000);
                let have = if m.installed().is_some() { ", downloaded" } else { "" };
                format!("{} {mb} MB{have}", model_name(m))
            })
            .join(" · ");
        let pauses = [Some(1000), Some(2000), Some(3000), Some(5000), None].map(|ms| {
            let label = ms.map_or_else(|| "Never".to_owned(), |ms| format!("{} s", ms / 1000));
            (label, p.dictation_stop_after_ms == ms, Message::Dictation(DictationMsg::StopAfter(ms)))
        });
        let shortcut = self.keymap.combos(Action::Dictate).first().map(|c| format!(" or {c}")).unwrap_or_default();
        settings_card(vec![
            setting("Microphone", default_microphone, self.microphone_picker()),
            setting(
                "Speech model",
                Some(format!(
                    "Whisper turns what you say into text on this computer. Bigger models make fewer mistakes, \
                         and take longer. {sizes}."
                )),
                ui::segmented(models),
            ),
            setting(
                "Stop listening after a pause",
                Some(format!("Never: it listens until you press Send{shortcut}.")),
                ui::segmented(pauses),
            ),
            setting(
                "Press Enter after the text",
                Some("Off: the text waits in the terminal for you to check it.".to_owned()),
                ui::switch(p.dictation_enter).on_toggle(|on| Message::Dictation(DictationMsg::PressEnter(on))),
            ),
        ])
    }

    /// Dropdown of the microphone dictation listens to: the system's
    /// default one, or one that is connected. Opening it looks for them
    /// again: one may have been plugged in since.
    fn microphone_picker<'a>(&self) -> Element<'a, Message> {
        use crate::dictation::DictationMsg;

        let (choices, set) = microphone_choices(self.microphones.as_ref(), self.prefs.dictation_microphone.as_ref());
        let picked = choices.get(set).cloned();
        pick_list(choices, picked, |c: MicrophoneChoice| Message::Dictation(DictationMsg::UseMicrophone(c.microphone)))
            .on_open(Message::Dictation(DictationMsg::FindMicrophones))
            .text_size(TEXT)
            .padding([6, 10])
            .width(MICROPHONE_WIDTH)
            .style(theme::dropdown)
            .menu_style(theme::dropdown_menu)
            .into()
    }

    fn integrations_section(&self) -> Element<'_, Message> {
        let h = &self.codex_hook;
        let (status, tone, actions): (String, Tone, Vec<Element<'_, Message>>) = if !h.codex_found {
            ("Codex isn't set up on this computer".to_owned(), Tone::Neutral, vec![])
        } else if h.installed_in.is_none() {
            (
                "Not added".to_owned(),
                Tone::Neutral,
                vec![ui::small("Add hook", theme::button_primary).on_press(Message::AddCodexHook).into()],
            )
        } else {
            let remove = ui::small("Remove hook", theme::button_secondary).on_press(Message::RemoveCodexHook).into();
            match (h.trusted, self.core.codex_hook_last_report()) {
                (_, Some(at)) => {
                    let at: chrono::DateTime<chrono::Local> = at.into();
                    (format!("Active · last report at {}", at.format("%H:%M:%S")), Tone::Success, vec![remove])
                }
                // The trust entry may be for an earlier version of the hook (e.g.
                // TermRoost's), so offer to trust it again until a report shows it runs.
                (true, None) => (
                    "Added and trusted".to_owned(),
                    Tone::Success,
                    vec![
                        ui::small("Trust again…", theme::button_secondary).on_press(Message::TrustCodexHook).into(),
                        remove,
                    ],
                ),
                (false, None) => (
                    "Added, but not trusted in Codex yet".to_owned(),
                    Tone::Warning,
                    vec![
                        ui::small("Trust in Codex…", theme::button_primary).on_press(Message::TrustCodexHook).into(),
                        remove,
                    ],
                ),
            }
        };
        let about = column![
            row![text("Codex session hook").size(14), ui::badge(status, tone)].spacing(8).align_y(Alignment::Center),
            text("Lets Terminal Rooster resume the right Codex conversation in each terminal.")
                .size(TEXT_SM)
                .style(ui::muted),
        ]
        .spacing(4);
        let line = row![container(about).width(Length::Fill), row(actions).spacing(8)]
            .spacing(24)
            .align_y(Alignment::Center)
            .padding(ROW_PADDING);
        settings_card(vec![line.into(), self.mcp_row()])
    }

    /// The MCP server's switch and, while it is on, how to add it to an agent.
    fn mcp_row(&self) -> Element<'_, Message> {
        use crate::mcp::McpMsg;

        let on = self.prefs.mcp_server;
        let switch = ui::switch(on).on_toggle(|on| Message::Mcp(McpMsg::Enable(on)));
        let help = "Lets coding agents list sessions, close them, remove worktrees with their sessions, show you \
                    files, and add tasks.";
        let mut col = column![
            row![container(about("MCP server", Some(help.to_owned()))).width(Length::Fill), switch]
                .spacing(24)
                .align_y(Alignment::Center)
        ]
        .spacing(12);
        if let Some(e) = &self.mcp_error {
            col = col.push(ui::note_text(Tone::Danger, e));
        }
        if on {
            let help = "Agents are told when to use these on their own, as they work: to show you the file they \
                        talk about, follow their sub-agents, remove a worktree they merged, note follow-ups as \
                        tasks. Off, they use them when you ask. For agents started after it is changed.";
            let switch = ui::switch(self.prefs.mcp_instructive).on_toggle(|on| Message::Mcp(McpMsg::Instructive(on)));
            col = col.push(
                row![container(about("Agents use it on their own", Some(help.to_owned()))).width(Length::Fill), switch]
                    .spacing(24)
                    .align_y(Alignment::Center),
            );
            let exe = self.mcp_exe.as_ref().map_or_else(|| "terminalrooster".to_owned(), |p| p.display().to_string());
            let commands = [
                ("Claude Code", format!("claude mcp add --scope user terminalrooster -- \"{exe}\" mcp")),
                ("Codex", format!("codex mcp add terminalrooster -- \"{exe}\" mcp")),
                ("Antigravity", format!("agy mcp add terminalrooster -- \"{exe}\" mcp")),
                (
                    "Mistral Vibe",
                    format!("vibe mcp add terminalrooster --transport stdio --command \"{exe}\" --arg mcp"),
                ),
            ];
            let mut lines = column![text("Run once to add it to an agent:").size(TEXT_SM).style(ui::muted)].spacing(6);
            for (agent, command) in commands {
                let shown = container(text(command.clone()).size(TEXT_SM).font(MONO))
                    .padding([5, 10])
                    .width(Length::Fill)
                    .style(theme::list_box);
                lines = lines.push(
                    row![
                        text(agent).size(TEXT_SM).width(88),
                        shown,
                        ui::icon_button(Icon::Copy, Message::CopyText(command), "Copy")
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            col = col.push(lines);
        }
        container(col).padding(ROW_PADDING).width(Length::Fill).into()
    }

    fn terminal_section<'a>(&'a self, st: &'a SettingsState) -> Element<'a, Message> {
        let platform = {
            let sh = shell::default_shell();
            std::iter::once(sh.program).chain(sh.args).collect::<Vec<_>>().join(" ")
        };
        let font_size = row![
            slider(8.0_f32..=32.0, self.prefs.font_size, Message::FontSize)
                .step(1.0_f32)
                .width(220)
                .style(theme::slider_track),
            text(format!("{} px", self.prefs.font_size)).size(TEXT).font(MONO).width(48),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let shell_input = row![
            ui::input(&format!("platform default: {platform}"), &st.shell_input)
                .on_input(Message::ShellInput)
                .on_submit(Message::ShellCommit)
                .width(Length::Fill),
            self.shell_picker(&st.shell_input, &platform, Message::PickDefaultShell),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let mut rows = vec![
            setting("Font size", None, font_size),
            stacked(
                "Default shell",
                Some(
                    "Pick an installed shell, or type any command line. Used for new terminals in projects without \
                     their own shell. Typed changes are saved when you press Enter or leave settings."
                        .to_owned(),
                ),
                shell_input,
            ),
        ];
        if bundled_bash::SUPPORTED {
            rows.push(self.bundled_bash_row(&st.shell_input, &platform));
        }
        settings_card(rows)
    }

    /// Projects on other computers: the connections, and the helpers copied there.
    pub(crate) fn remote_section(&self) -> Element<'_, Message> {
        let count = match self.core.state().connections.len() {
            0 => "Other computers to make projects on.".to_owned(),
            1 => "1 connection.".to_owned(),
            n => format!("{n} connections."),
        };
        let open = ui::small("Manage…", theme::button_secondary).on_press(Message::Connections(ConnectionsMsg::Open));
        // A dialog over this shows the build itself.
        let helpers = match self.helper_build().filter(|_| self.dialog.is_none()) {
            Some(build) => stacked("Helpers", Some(HELPERS.to_owned()), build),
            None => {
                let (about, build) = self.helpers_setting();
                setting("Helpers", Some(about), build)
            }
        };
        settings_card(vec![setting("SSH connections", Some(count), open), helpers])
    }

    /// Dropdown of the installed shells, showing the one `input` (or, when it
    /// is empty, `fallback`) runs. Hidden until detection has found some.
    pub(crate) fn shell_picker<'a>(
        &'a self,
        input: &str,
        fallback: &str,
        on_pick: fn(ShellOption) -> Message,
    ) -> Option<Element<'a, Message>> {
        if self.shells.is_empty() {
            return None;
        }
        let current = if input.trim().is_empty() { fallback } else { input };
        let picker = pick_list(self.shells.as_slice(), crate::app::shell_matching(&self.shells, current), on_pick)
            .placeholder("Installed shells…")
            .text_size(TEXT)
            .padding([6, 10])
            .width(200)
            .style(theme::dropdown)
            .menu_style(theme::dropdown_menu);
        Some(picker.into())
    }

    /// Windows: download Terminal Rooster's own bash, or say where it is.
    fn bundled_bash_row<'a>(&'a self, input: &str, platform: &str) -> Element<'a, Message> {
        use crate::app::shell_matching;

        let mb = bundled_bash::download_size() / 1_000_000;
        let version = bundled_bash::GIT_VERSION;
        let installed = bundled_bash::installed().map(|_| {
            let current = if input.trim().is_empty() { platform } else { input };
            let in_use = shell_matching(&self.shells, current).is_some_and(|o| o.name == bundled_bash::NAME);
            let dir = bundled_bash::install_dir().map(|d| d.display().to_string()).unwrap_or_default();
            if in_use {
                format!("Installed in {dir} and used for new terminals.")
            } else {
                format!("Installed in {dir}. Pick “{}” above to use it.", bundled_bash::NAME)
            }
        });
        install_row(
            bundled_bash::NAME,
            &self.bash_install,
            installed,
            format!(
                "Bash with coreutils, vim, less, ssh and git, from Git for Windows {version}: a {mb} MB download, a \
                 few hundred MB unpacked into Terminal Rooster's own folder. Nothing else on the system changes."
            ),
            "Could not install bash",
            "Install and use",
            Message::InstallBash,
        )
    }
}

/// A choice of what lines of diffs open in: an editor app, or (`None`) the
/// editor files open in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffEditorChoice {
    app: Option<EditorApp>,
    label: String,
}

impl std::fmt::Display for DiffEditorChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// A choice of the microphone dictation listens to: one of them, or (`None`)
/// the system's default one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MicrophoneChoice {
    microphone: Option<Microphone>,
    label: String,
}

impl std::fmt::Display for MicrophoneChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// What the microphone dropdown lists, and which of it is `set`: the
/// system's default one, then those connected. The one set stays listed
/// when it isn't connected, and says so once the microphones have been
/// looked for (`found`).
fn microphone_choices(found: Option<&Microphones>, set: Option<&Microphone>) -> (Vec<MicrophoneChoice>, usize) {
    const GONE: &str = " (not connected)";

    let connected = found.map_or(&[][..], |found| found.connected.as_slice());
    let mut choices = vec![MicrophoneChoice { microphone: None, label: "System default".to_owned() }];
    let labels = microphone_labels(connected);
    choices
        .extend(connected.iter().zip(labels).map(|(m, label)| MicrophoneChoice { microphone: Some(m.clone()), label }));
    let Some(set) = set else { return (choices, 0) };
    if let Some(at) = set.position_in(connected.iter()) {
        return (choices, at + 1);
    }
    let label = match found {
        Some(_) => format!("{}{GONE}", ui::middle_cut(&set.name, MICROPHONE_CHARS - GONE.len())),
        None => ui::middle_cut(&set.name, MICROPHONE_CHARS),
    };
    choices.push(MicrophoneChoice { microphone: Some(set.clone()), label });
    let last = choices.len() - 1;
    (choices, last)
}

/// What the dropdown calls each of `mics`: its name, cut to fit. Those the
/// system gives one name (two microphones of one make) are numbered; what
/// else tells them apart, their ids, tells a person nothing.
fn microphone_labels(mics: &[Microphone]) -> Vec<String> {
    let named_alike = |mic: &Microphone, among: &[Microphone]| among.iter().filter(|m| m.name == mic.name).count();
    mics.iter()
        .enumerate()
        .map(|(at, mic)| {
            if named_alike(mic, mics) == 1 {
                return ui::middle_cut(&mic.name, MICROPHONE_CHARS);
            }
            let number = format!(" ({})", named_alike(mic, &mics[..=at]));
            format!("{}{number}", ui::middle_cut(&mic.name, MICROPHONE_CHARS - number.len()))
        })
        .collect()
}

/// Width of the microphone dropdown.
const MICROPHONE_WIDTH: f32 = 360.0;
/// The longest microphone name the dropdown shows whole: a dropdown breaks a
/// label it has no room for into lines, which run out of it, and cuts off
/// the items of its list. Names of this many characters fit
/// [`MICROPHONE_WIDTH`], unless most of their letters are wide ones. Longer
/// ones lose their middle: Windows says what a microphone is at the start
/// ("Headset Microphone (…)") and whose at the end, ALSA the other way around.
const MICROPHONE_CHARS: usize = 46;

/// A choice of the theme code is colored in: one, or (`None`) the one for
/// the interface's tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CodeThemeChoice(Option<CodeTheme>);

impl std::fmt::Display for CodeThemeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.map_or("Match the interface", CodeTheme::name))
    }
}

/// A few lines of code in the colors of `theme`, on `page` (none: on the
/// file editor's own, the interface's).
fn code_sample<'a>(theme: CodeTheme, page: Option<Page>) -> Element<'a, Message> {
    const SAMPLE: &str = "// Says hello to each name.
fn greet(names: &[&str]) -> usize {
    for name in names {
        println!(\"Hello, {name}!\");
    }
    names.len() + 1
}";
    let mut highlighter = Highlighter::new(theme, "rs");
    let mut lines = column![];
    for line in SAMPLE.lines() {
        let mut pieces = row![];
        for (range, look) in highlighter.highlight_line(line) {
            let piece = text(&line[range]).font(look.font().unwrap_or(MONO)).size(12);
            pieces = pieces.push(match look.color.or(page.map(|p| p.text)) {
                Some(color) => piece.color(color),
                None => piece,
            });
        }
        lines = lines.push(pieces);
    }
    container(lines)
        .padding(10)
        .width(Length::Fill)
        .style(move |t: &iced::Theme| {
            let editor = theme::file_editor(t, text_editor::Status::Active);
            container::Style {
                background: Some(page.map_or(editor.background, |p| p.background.into())),
                border: Border { width: 1.0, color: theme::line(t), radius: theme::RADIUS_SM.into() },
                ..container::Style::default()
            }
        })
        .into()
}

/// A choice of the colorscheme Neovim gets: one of a theme plugin (by its
/// key), or (`None`) the editor's theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NvimThemeChoice(Option<&'static str>);

impl std::fmt::Display for NvimThemeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.unwrap_or("Same as the editor"))
    }
}

/// A row for something Terminal Rooster can download for itself: where it
/// is once installed, how the download goes, or what it would be and a
/// button (`action`) to get it.
fn install_row<'a>(
    name: &'a str,
    state: &crate::app::InstallState,
    installed: Option<String>,
    offer: String,
    failed: &str,
    action: &'a str,
    install: Message,
) -> Element<'a, Message> {
    use crate::app::InstallState;

    match (state, installed) {
        (InstallState::Running(progress), _) => setting(name, Some(progress.to_string()), space::horizontal().width(0)),
        (_, Some(installed)) => setting(name, Some(installed), ui::badge("Installed", Tone::Success)),
        (InstallState::Failed(e), None) => stacked(
            name,
            Some(offer),
            row![
                container(ui::note_text(Tone::Danger, format!("{failed}: {e}"))).width(Length::Fill),
                ui::small("Try again", theme::button_secondary).on_press(install),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        ),
        (InstallState::Idle, None) => {
            setting(name, Some(offer), ui::small(action, theme::button_primary).on_press(install))
        }
    }
}

/// A clickable miniature terminal in a theme's colors.
fn terminal_card<'a>(label: String, t: &ThemeDef, selected: bool, msg: Message) -> Element<'a, Message> {
    let term = t.terminal.clone();
    let line = |s: &'a str, c: Hex| text(s).font(MONO).size(12).color(c.color());
    let dots = row(term.ansi[..8].iter().map(|c| line("●", *c).into())).spacing(1);
    let screen = container(
        column![row![line("~ $ ", term.ansi[2]), line("claude", term.foreground)], line("✓ ready", term.ansi[4]), dots]
            .spacing(1),
    )
    .padding(8)
    .width(150)
    .style(move |_: &iced::Theme| container::Style {
        background: Some(term.background.color().into()),
        border: Border::default().rounded(theme::RADIUS_SM),
        ..container::Style::default()
    });
    let font = if selected { SEMIBOLD } else { theme::UI };
    button(column![screen, text(label).size(TEXT_SM).font(font)].spacing(6).align_x(Alignment::Center))
        .padding(5)
        .on_press(msg)
        .style(theme::choice_button(selected))
        .into()
}

/// Mock interface and terminal drawn with a theme's colors.
fn preview<'a>(t: &ThemeDef) -> Element<'a, Message> {
    let ui_colors = t.ui.clone();
    let chip = |label: &'a str, bg: Hex, fg: Hex| -> Element<'a, Message> {
        container(text(label).size(12).color(fg.color()))
            .padding([3, 8])
            .style(move |_: &iced::Theme| container::Style {
                background: Some(bg.color().into()),
                border: Border::default().rounded(theme::RADIUS_SM),
                ..container::Style::default()
            })
            .into()
    };
    let on = |c: Hex| if c.luminance() > 0.4 { Hex(0, 0, 0) } else { Hex(255, 255, 255) };
    let ui_mock = container(
        column![
            text("Interface").size(13).color(ui_colors.text.color()),
            text("Projects, sessions and tasks use these colors.").size(12).color(ui_colors.text.color()),
            row![
                chip("Accent", ui_colors.primary, on(ui_colors.primary)),
                chip("Success", ui_colors.success, on(ui_colors.success)),
                chip("Warning", ui_colors.warning, on(ui_colors.warning)),
                chip("Danger", ui_colors.danger, on(ui_colors.danger)),
            ]
            .spacing(6),
        ]
        .spacing(8),
    )
    .padding(12)
    .width(Length::FillPortion(2))
    .style(move |_: &iced::Theme| container::Style {
        background: Some(ui_colors.background.color().into()),
        border: Border { width: 1.0, color: Color { a: 0.2, ..ui_colors.text.color() }, radius: theme::RADIUS.into() },
        ..container::Style::default()
    });

    let term = t.terminal.clone();
    let line = |s: &'a str, c: Hex| text(s).font(MONO).size(13).color(c.color());
    let ansi_dots = row(term.ansi.iter().map(|c| line("██", *c).into())).spacing(0);
    let selection = container(line("selected text", term.foreground)).style(move |_: &iced::Theme| container::Style {
        background: Some(term.selection.color().into()),
        ..container::Style::default()
    });
    let cursor = container(line(" ", term.background)).style(move |_: &iced::Theme| container::Style {
        background: Some(term.cursor.color().into()),
        ..container::Style::default()
    });
    let term_mock = container(
        column![
            row![line("~/project $ ", term.ansi[2]), line("cargo test", term.foreground)],
            line("test result: ok. 27 passed", term.ansi[10]),
            line("warning: unused variable `x`", term.ansi[3]),
            line("error[E0425]: cannot find value", term.ansi[1]),
            row![line("● ", term.ansi[4]), line("Reading src/main.rs", term.foreground)],
            row![selection, line(" ", term.foreground), cursor],
            ansi_dots,
        ]
        .spacing(2),
    )
    .padding(12)
    .width(Length::FillPortion(3))
    .style(move |_: &iced::Theme| container::Style {
        background: Some(term.background.color().into()),
        border: Border { width: 1.0, color: Color { a: 0.2, ..term.foreground.color() }, radius: theme::RADIUS.into() },
        ..container::Style::default()
    });
    row![ui_mock, term_mock].spacing(12).into()
}

/// A shortcut as a key cap with a remove button.
fn key_chip<'a>(combo: Combo, remove: Message) -> Element<'a, Message> {
    let remove = button(icon(Icon::Close, 10.0, theme::muted)).padding(2).style(theme::button_ghost).on_press(remove);
    key_cap(row![text(combo.to_string()).font(MONO).size(12), remove].spacing(4).align_y(Alignment::Center), 3.0)
}

/// The key-cap frame around a shortcut.
fn key_cap<'a>(content: impl Into<Element<'a, Message>>, right: f32) -> Element<'a, Message> {
    container(content).padding(Padding { top: 2.0, bottom: 2.0, left: 8.0, right }).style(theme::key_cap).into()
}

impl App {
    fn shortcuts_section(&self) -> Element<'_, Message> {
        let changed = !self.prefs.shortcuts.is_empty();
        let mut intro = column![
            row![
                text(
                    "Click + and press the keys for a new shortcut, or ✕ to remove one. Programs in terminals use \
                     plain Ctrl+letter keys such as Ctrl+C, so Ctrl+Shift, Alt and the function keys work best."
                )
                .size(TEXT_SM)
                .style(ui::muted)
                .width(Length::Fill),
                ui::small("Reset all", theme::button_secondary)
                    .on_press_maybe(changed.then_some(Message::ResetShortcuts(None))),
            ]
            .spacing(24)
            .align_y(Alignment::Center),
        ]
        .spacing(10);
        if let Some(note) = &self.shortcut_edit.note {
            intro = intro.push(ui::note(Tone::Accent, text(note).size(TEXT_SM)));
        }
        let mut rows = vec![block(intro)];
        let mut group = "";
        let mut list = column![].spacing(2);
        for action in Action::ALL {
            if action.group() != group {
                if !group.is_empty() {
                    rows.push(block(list));
                    list = column![].spacing(2);
                }
                group = action.group();
                let mut heading = column![subheading(group)].spacing(3);
                if group == EDITOR_GROUP {
                    heading = heading.push(
                        text("While a file has the keyboard. There these win over the ones above.")
                            .size(TEXT_SM)
                            .style(ui::muted),
                    );
                }
                list = list.push(container(heading).padding(Padding { bottom: 6.0, ..Padding::ZERO }));
            }
            list = list.push(self.shortcut_row(action));
        }
        rows.push(block(list));
        let mut fixed =
            column![container(subheading("Fixed")).padding(Padding { bottom: 6.0, ..Padding::ZERO })].spacing(2);
        for (keys, what) in
            [("Right click", "Copy the selection, or paste"), ("Shift+Enter", "New line in Claude Code / Codex")]
        {
            fixed = fixed.push(
                row![text(what).size(TEXT).width(260), key_cap(text(keys).font(MONO).size(12), 8.0)]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .height(30),
            );
        }
        rows.push(block(fixed));
        settings_card(rows)
    }

    /// The dialog of the built-in editor's shortcuts, which its menu opens.
    pub(crate) fn view_editor_shortcuts(&self) -> DialogParts<'_> {
        let rows = Action::ALL.into_iter().filter(|a| a.scope() == Scope::Editor).map(|a| self.shortcut_row(a));
        let mut body = column![
            text("While a file has the keyboard. Click + and press the keys for a new shortcut, or ✕ to remove one.")
                .size(TEXT_SM)
                .style(ui::muted),
        ]
        .spacing(12);
        if let Some(note) = &self.shortcut_edit.note {
            body = body.push(ui::note(Tone::Accent, text(note).size(TEXT_SM)));
        }
        let list = Column::with_children(rows).spacing(2).padding(Padding { right: 10.0, ..Padding::ZERO });
        body = body.push(container(ui::scroll(list)).max_height(420));
        DialogParts::new("Editor shortcuts", body).button(ui::primary("Done").on_press(Message::DialogCancel))
    }

    fn shortcut_row(&self, action: Action) -> Element<'_, Message> {
        let mut keys = row(self.keymap.combos(action).iter().map(|&c| key_chip(c, Message::RemoveShortcut(action, c))))
            .spacing(6)
            .align_y(Alignment::Center);
        keys = keys.push(if self.shortcut_edit.recording == Some(action) {
            ui::small("Press the keys… (Esc cancels)", theme::button_primary)
                .on_press(Message::RecordShortcut(None))
                .into()
        } else {
            tip(
                button(icon(Icon::Plus, 12.0, theme::muted))
                    .padding(4)
                    .style(theme::button_ghost)
                    .on_press(Message::RecordShortcut(Some(action))),
                "Add a shortcut",
                tooltip::Position::Bottom,
            )
        });
        let reset: Element<'_, Message> = if self.prefs.shortcuts.contains_key(action.id()) {
            ui::small("Reset", theme::button_link(Tone::Neutral)).on_press(Message::ResetShortcuts(Some(action))).into()
        } else {
            space().into()
        };
        row![text(action.label()).size(TEXT).width(260), container(keys).width(Length::Fill), reset]
            .spacing(8)
            .align_y(Alignment::Center)
            .height(30)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(id: &str, name: &str) -> Microphone {
        Microphone { id: id.into(), name: name.into() }
    }

    fn labels(choices: &[MicrophoneChoice]) -> Vec<&str> {
        choices.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn the_microphone_set_stays_listed_when_it_is_not_connected() {
        let found = Microphones { connected: vec![mic("a", "Webcam"), mic("b", "Headset")], default: None };

        let (choices, set) = microphone_choices(Some(&found), None);
        assert_eq!(labels(&choices), ["System default", "Webcam", "Headset"]);
        assert_eq!(choices[set].microphone, None);

        let (choices, set) = microphone_choices(Some(&found), Some(&mic("b", "Headset")));
        assert_eq!(labels(&choices), ["System default", "Webcam", "Headset"]);
        assert_eq!(choices[set].label, "Headset");

        let unplugged = mic("c", "Desk microphone");
        let (choices, set) = microphone_choices(Some(&found), Some(&unplugged));
        assert_eq!(labels(&choices), ["System default", "Webcam", "Headset", "Desk microphone (not connected)"]);
        assert_eq!(choices[set].microphone, Some(unplugged.clone()), "picking it again keeps it");

        // Not looked for yet: nothing says it is gone.
        let (choices, set) = microphone_choices(None, Some(&unplugged));
        assert_eq!(labels(&choices), ["System default", "Desk microphone"]);
        assert_eq!(set, 1);
    }

    #[test]
    fn microphones_named_alike_are_numbered() {
        let twin = mic("c", "USB Audio Device");
        let found = Microphones {
            connected: vec![mic("a", "USB Audio Device"), mic("b", "Webcam"), twin.clone()],
            default: None,
        };
        let (choices, set) = microphone_choices(Some(&found), Some(&twin));
        assert_eq!(labels(&choices), ["System default", "USB Audio Device (1)", "Webcam", "USB Audio Device (2)"]);
        assert_eq!(choices[set].label, "USB Audio Device (2)");
        assert_eq!(choices[set].microphone, Some(twin), "kept under the system's name for it");
    }

    #[test]
    fn a_long_microphone_name_loses_its_middle() {
        let long = mic("a", "Headset Microphone (SteelSeries Arctis Nova Pro Wireless)");
        let found = Microphones { connected: vec![long.clone()], default: None };

        let (choices, set) = microphone_choices(Some(&found), Some(&long));
        assert_eq!(choices[set].label, "Headset Microphone (Ste…tis Nova Pro Wireless)");
        assert_eq!(choices[set].label.chars().count(), MICROPHONE_CHARS);
        assert_eq!(choices[set].microphone, Some(long.clone()), "the name kept is the whole one");

        // Unplugged, there is still room to say so.
        let (choices, set) = microphone_choices(Some(&Microphones::default()), Some(&long));
        assert_eq!(choices[set].label, "Headset Microph… Pro Wireless) (not connected)");
        assert_eq!(choices[set].label.chars().count(), MICROPHONE_CHARS);

        assert_eq!(ui::middle_cut("Microphone (Yeti)", MICROPHONE_CHARS), "Microphone (Yeti)");
        assert_eq!(ui::middle_cut("naïve café", 6), "naï…fé");
    }
}

#[cfg(test)]
mod navigation_tests {
    use super::*;
    use termroost_core::{AgentHomes, Config, Core};

    #[test]
    fn navigate_settings_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let application = iced::application(
            move || {
                let core = Core::open(Config {
                    data_dir: Some(root.join("data")),
                    agent_homes: AgentHomes {
                        claude: root.join("claude"),
                        codex: root.join("codex"),
                        grok: root.join("grok"),
                        antigravity: root.join("antigravity"),
                        vibe: root.join("vibe"),
                    },
                    ..Config::default()
                })
                .unwrap();
                App::new(core, None).0
            },
            App::update,
            App::view,
        )
        .default_font(theme::UI)
        .settings(iced::Settings { default_text_size: TEXT.into(), ..Default::default() });
        iced_test::run(application, concat!(env!("CARGO_MANIFEST_DIR"), "/tests/settings")).unwrap();
    }
}
