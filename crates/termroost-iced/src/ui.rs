//! Building blocks the views share, each in the look `theme` describes: so
//! that a button, a field or a note looks the same wherever it is.

use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{
    Button, Checkbox, Column, Scrollable, TextInput, Toggler, button, checkbox, column, container, row, scrollable,
    space, text, text_input, toggler, tooltip,
};
use iced::{Alignment, Element, Length, Padding, Theme};

use crate::app::Message;
use crate::icons::{Icon, icon};
use crate::theme::{self, SEMIBOLD, TEXT, TEXT_SM, Tone};

/// Size of the icon in an [`icon_button`], and the padding around it.
const ICON_SIZE: f32 = 14.0;
const ICON_PADDING: f32 = 4.0;
/// Width (and height) of an [`icon_button`].
pub const ICON_BUTTON_WIDTH: f32 = ICON_SIZE + 2.0 * ICON_PADDING;
/// The padding over and under the icon in a [`line_button`].
const LINE_BUTTON_PADDING: f32 = 2.0;
/// Height of a [`line_button`].
pub const LINE_BUTTON_HEIGHT: f32 = ICON_SIZE + 2.0 * LINE_BUTTON_PADDING;

/// `content` with a tooltip. Each line break in `label` starts a smaller,
/// dimmer line under the first, such as for a keyboard shortcut.
pub fn tip<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
    position: tooltip::Position,
) -> Element<'a, Message> {
    let label: String = label.into();
    let mut lines = label.lines();
    let first = text(lines.next().unwrap_or_default().to_owned()).size(TEXT_SM);
    let rest = lines.map(|l| {
        text(l.to_owned()).size(11).style(|t: &Theme| text::Style { color: Some(theme::tooltip_hint(t)) }).into()
    });
    let body = Column::with_children(std::iter::once(first.into()).chain(rest)).spacing(1);
    tooltip(content, container(body).padding([5, 9]).style(theme::tooltip), position).gap(6).into()
}

/// A small borderless button showing `glyph`, with a tooltip.
pub fn icon_button<'a>(glyph: Icon, msg: Message, label: impl Into<String>) -> Element<'a, Message> {
    icon_button_maybe(glyph, Some(msg), label)
}

/// An [`icon_button`] that is disabled without `msg`.
pub fn icon_button_maybe<'a>(glyph: Icon, msg: Option<Message>, label: impl Into<String>) -> Element<'a, Message> {
    padded_icon_button(glyph, msg, label, ICON_PADDING.into())
}

/// An [`icon_button_maybe`] that is less tall, to sit on a line of small text
/// without reaching over the one above.
pub fn line_button<'a>(glyph: Icon, msg: Option<Message>, label: impl Into<String>) -> Element<'a, Message> {
    padded_icon_button(glyph, msg, label, [LINE_BUTTON_PADDING, ICON_PADDING].into())
}

fn padded_icon_button<'a>(
    glyph: Icon,
    msg: Option<Message>,
    label: impl Into<String>,
    padding: Padding,
) -> Element<'a, Message> {
    let ink = |t: &Theme| theme::ink(t).scale_alpha(0.78);
    tip(
        button(icon(glyph, ICON_SIZE, ink)).padding(padding).style(theme::button_ghost).on_press_maybe(msg),
        label,
        tooltip::Position::Bottom,
    )
}

fn labeled<'a>(label: impl text::IntoFragment<'a>, size: f32) -> Button<'a, Message> {
    button(text(label).size(size).wrapping(text::Wrapping::None))
}

/// The main action of a dialog or form.
pub fn primary<'a>(label: impl text::IntoFragment<'a>) -> Button<'a, Message> {
    labeled(label, TEXT).padding([7, 14]).style(theme::button_primary)
}

/// Any other action of a dialog or form.
pub fn secondary<'a>(label: impl text::IntoFragment<'a>) -> Button<'a, Message> {
    labeled(label, TEXT).padding([7, 14]).style(theme::button_secondary)
}

/// An action of a dialog that deletes or ends something.
pub fn danger<'a>(label: impl text::IntoFragment<'a>) -> Button<'a, Message> {
    labeled(label, TEXT).padding([7, 14]).style(theme::button_danger)
}

/// A smaller button, for actions beside other content, in `style`.
pub fn small<'a>(
    label: impl text::IntoFragment<'a>,
    style: impl Fn(&Theme, button::Status) -> button::Style + 'a,
) -> Button<'a, Message> {
    labeled(label, TEXT_SM).padding([4, 10]).style(style)
}

/// A smaller button with an icon before its label.
pub fn small_with_icon<'a>(
    glyph: Icon,
    label: impl text::IntoFragment<'a>,
    style: impl Fn(&Theme, button::Status) -> button::Style + 'a,
) -> Button<'a, Message> {
    let content = row![icon(glyph, 13.0, theme::ink), text(label).size(TEXT_SM).wrapping(text::Wrapping::None)]
        .spacing(5)
        .align_y(Alignment::Center);
    button(content).padding([4, 10]).style(style)
}

/// A text field.
pub fn input<'a>(placeholder: &str, value: &str) -> TextInput<'a, Message> {
    text_input(placeholder, value).size(TEXT).padding([6, 10]).style(theme::input)
}

/// A checkbox; give it a label with `.label(…)`.
pub fn check<'a>(checked: bool) -> Checkbox<'a, Message> {
    checkbox(checked).size(15).text_size(TEXT).spacing(8).style(theme::check)
}

/// A switch for a setting that is on or off.
pub fn switch<'a>(on: bool) -> Toggler<'a, Message> {
    toggler(on).size(18).style(theme::switch)
}

/// A vertical scrollable with thin scrollbars over the content's edge.
pub fn scroll<'a>(content: impl Into<Element<'a, Message>>) -> Scrollable<'a, Message> {
    scrollable(content)
        .direction(Direction::Vertical(Scrollbar::new().width(6).scroller_width(6).margin(2)))
        .style(theme::scrollbars)
}

/// A hairline across the width it is given.
pub fn divider<'a>() -> Element<'a, Message> {
    container(space()).width(Length::Fill).height(1).style(theme::divider).into()
}

/// A list in a frame, a hairline between each item and the next.
pub fn framed<'a>(items: impl Iterator<Item = Element<'a, Message>>) -> Element<'a, Message> {
    let mut list = column![];
    for (i, item) in items.enumerate() {
        if i > 0 {
            list = list.push(divider());
        }
        list = list.push(item);
    }
    container(list).width(Length::Fill).style(theme::list_box).into()
}

/// A hairline down the height it is given.
pub fn vertical_divider<'a>() -> Element<'a, Message> {
    container(space()).width(1).height(Length::Fill).style(theme::divider).into()
}

/// A tinted box with a message.
pub fn note<'a>(tone: Tone, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content).padding([8, 12]).width(Length::Fill).style(theme::note(tone)).into()
}

/// A tinted box with a line of text.
pub fn note_text<'a>(tone: Tone, message: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    note(tone, text(message).size(TEXT))
}

/// A count beside a header button's icon, such as the bell's.
pub fn count_label<'a>(n: usize) -> text::Text<'a> {
    let n = if n > 99 { "99+".to_owned() } else { n.to_string() };
    text(n).size(11).font(theme::BOLD)
}

/// A small rounded label.
pub fn badge<'a>(label: impl text::IntoFragment<'a>, tone: Tone) -> Element<'a, Message> {
    container(text(label).size(11).wrapping(text::Wrapping::None)).padding([1, 7]).style(theme::badge(tone)).into()
}

/// A label over the field it names.
pub fn field<'a>(label: &'a str, input: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![text(label).size(TEXT_SM).font(SEMIBOLD).style(muted), input.into()].spacing(6).into()
}

/// Text in the muted color, at its default size.
pub fn muted(t: &Theme) -> text::Style {
    text::Style { color: Some(theme::muted(t)) }
}

/// A small heading over a group of things, such as a column's list.
pub fn heading<'a>(label: &'a str) -> text::Text<'a> {
    text(label).size(TEXT_SM).font(SEMIBOLD).style(muted)
}

/// Choices side by side in a tray, the chosen one raised; for picking one of
/// a few, or for tabs.
pub fn segmented<'a>(choices: impl IntoIterator<Item = (String, bool, Message)>) -> Element<'a, Message> {
    let buttons = choices.into_iter().map(|(label, selected, msg)| {
        let font = if selected { SEMIBOLD } else { theme::UI };
        button(text(label).size(TEXT_SM).font(font).wrapping(text::Wrapping::None))
            .padding([3, 10])
            .style(theme::segment(selected))
            .on_press(msg)
            .into()
    });
    container(row(buttons).spacing(2)).padding(2).style(theme::segment_tray).into()
}

/// `name` in at most `max` characters, with "…" for what is left out of its
/// middle.
pub fn middle_cut(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    let kept = max.saturating_sub(1);
    let (head, tail) = (kept.div_ceil(2), kept / 2);
    chars[..head].iter().chain(['…'].iter()).chain(&chars[chars.len() - tail..]).collect()
}
