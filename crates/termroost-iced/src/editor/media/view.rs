//! The file player's waveform, video, meters and transport controls.

use std::time::Duration;

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{self, Widget};
use iced::advanced::{Clipboard, Shell, mouse};
use iced::widget::{button, center, column, container, image, mouse_area, progress_bar, row, slider, text, tooltip};
use iced::{Alignment, Color, Element, Event, Length, Rectangle, Size, Theme};

use super::{Action, App, DocId, EditorMsg, MediaDoc, Message, OpenFile, Sounding, Waveform, audio};
use crate::icons::{self, Icon};
use crate::sidebar::muted_text;
use crate::theme::{self, Tone};
use crate::ui;

fn message(id: DocId, action: Action) -> Message {
    Message::Editor(EditorMsg::Media(id, action))
}

/// The speaker of the file that plays, `size` pixels square, for its tab
/// and the rows of its session and project: crossed out while it is muted.
/// A click mutes it, or turns its sound back on. On a row its tooltip says
/// so; a tab has a tooltip of its own.
pub(crate) fn speaker<'a>(sounding: &Sounding, size: f32, with_tip: bool) -> Element<'a, Message> {
    let muted = sounding.muted;
    let glyph = if muted { Icon::SpeakerMuted } else { Icon::Speaker };
    let ink = move |t: &Theme| if muted { theme::muted(t) } else { theme::accent(t) };
    let speaker = button(icons::icon(glyph, size, ink))
        .padding(1)
        .style(theme::button_ghost)
        .on_press(message(sounding.doc, Action::Mute));
    if !with_tip {
        return speaker.into();
    }
    let label = if muted {
        format!("{} is muted\nClick to hear it", sounding.name)
    } else {
        format!("Playing {}\nClick to mute", sounding.name)
    };
    ui::tip(speaker, label, tooltip::Position::Bottom)
}

impl App {
    pub(in crate::editor) fn view_media<'a>(&'a self, doc: &'a OpenFile, media: &'a MediaDoc) -> Element<'a, Message> {
        let id = doc.id;
        let playing = self.playing(id);
        let info = &media.info;
        let position = media.dragging.unwrap_or(media.position);
        let fraction = info.duration.map_or(0.0, |total| position.div_duration_f32(total).clamp(0.0, 1.0));
        let title = text(doc.label()).font(theme::SEMIBOLD).size(theme::TEXT_TITLE).wrapping(text::Wrapping::None);
        let details = match info.video {
            Some(size) => format!("{} × {}", size.width, size.height),
            None => format!(
                "{} Hz   ·   {}",
                info.rate,
                match info.channels {
                    1 => "Mono".into(),
                    2 => "Stereo".into(),
                    n => format!("{n} channels"),
                }
            ),
        };
        let header = row![container(title).width(Length::Fill).clip(true), muted_text(details)]
            .align_y(Alignment::Center)
            .spacing(12);
        let stage: Element<'a, Message> = if info.video.is_some() {
            let movie: Element<'a, Message> = match &media.picture {
                Some(frame) => image(frame.handle().clone()).width(Length::Fill).height(Length::Fill).into(),
                None => center(muted_text(if playing { "Starting video…" } else { "Video" })).into(),
            };
            mouse_area(container(movie).style(|_| container::Style::default().background(Color::BLACK)))
                .on_press(message(id, Action::Toggle))
                .interaction(mouse::Interaction::Pointer)
                .into()
        } else if let Some(wave) = &media.waveform {
            Element::new(Wave { id, wave, fraction })
        } else {
            center(muted_text(if media.error.is_some() { "Audio" } else { "Reading waveform…" })).into()
        };
        let mut player = column![header, stage].spacing(12);
        if let Some(error) = &media.error {
            player = player.push(ui::note_text(Tone::Warning, error.as_str()));
        }
        if info.duration.is_some() {
            player = player.push(timeline(id, fraction));
        }
        let label = if playing {
            "Pause"
        } else if Some(media.position) == info.duration {
            "Replay"
        } else {
            "Play"
        };
        let clock = format!("{} / {}", time(position), info.duration.map_or_else(|| "–:––".into(), time));
        let mut controls = row![
            ui::primary(label).on_press(message(id, Action::Toggle)),
            ui::secondary("Stop").on_press(message(id, Action::Stop)),
            text(clock).font(theme::MONO).size(14),
        ]
        .align_y(Alignment::Center)
        .spacing(10);
        if info.channels > 0 {
            let volume = slider(0.0..=1.0, media.volume, move |v| message(id, Action::Volume(v)))
                .step(0.01_f32)
                .width(110)
                .style(theme::slider_track);
            let mute = if media.muted {
                ui::icon_button(Icon::SpeakerMuted, message(id, Action::Mute), "Turn the sound back on")
            } else {
                ui::icon_button(Icon::Speaker, message(id, Action::Mute), "Mute")
            };
            controls = controls.push(row![muted_text("Volume"), mute, volume].align_y(Alignment::Center).spacing(8));
        }
        player = player.push(controls.wrap());
        if info.channels > 0 {
            let [left, right] = if playing { media.levels } else { [0.0; 2] };
            player = player.push(ui::divider());
            if info.channels == 1 {
                player = player.push(meter("Mono", left * media.heard()));
            } else {
                player = player
                    .push(column![meter("L", left * media.heard()), meter("R", right * media.heard())].spacing(4));
            }
        }
        container(player).padding(18).width(Length::Fill).height(Length::Fill).style(theme::terminal_frame).into()
    }
}

/// Iced sends a release after a mouse or touch drag only. Keep the
/// slider's native input handling, but commit wheel and key changes now.
pub(super) fn timeline(id: DocId, fraction: f32) -> Element<'static, Message> {
    let slider = slider(0.0..=1.0, fraction, Action::Drag)
        .step(0.0001_f32)
        .on_release(Action::Release)
        .style(theme::slider_track);
    Element::new(Timeline(slider.into())).map(move |action| message(id, action))
}

struct Timeline(Element<'static, Action>);

impl Widget<Action, Theme, iced::Renderer> for Timeline {
    fn tag(&self) -> widget::tree::Tag {
        self.0.as_widget().tag()
    }

    fn state(&self) -> widget::tree::State {
        self.0.as_widget().state()
    }

    fn size(&self) -> Size<Length> {
        self.0.as_widget().size()
    }

    fn layout(&mut self, tree: &mut widget::Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.0.as_widget_mut().layout(tree, renderer, limits)
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Action>,
        viewport: &Rectangle,
    ) {
        let mut actions = Vec::new();
        let mut slider = Shell::new(&mut actions);
        self.0.as_widget_mut().update(tree, event, layout, cursor, renderer, clipboard, &mut slider, viewport);
        shell.merge(slider, |action| match (event, action) {
            (Event::Keyboard(_) | Event::Mouse(mouse::Event::WheelScrolled { .. }), Action::Drag(value)) => {
                Action::Seek(value)
            }
            (_, other) => other,
        });
    }

    fn mouse_interaction(
        &self,
        tree: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.0.as_widget().mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.0.as_widget().draw(tree, renderer, theme, style, layout, cursor, viewport);
    }
}

fn time(d: Duration) -> String {
    let s = d.as_secs();
    let tenths = d.subsec_millis() / 100;
    if s >= 3600 {
        format!("{}:{:02}:{:02}.{tenths}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}.{tenths}", s / 60, s % 60)
    }
}

fn meter(label: &'static str, level: f32) -> Element<'static, Message> {
    let db = 20.0 * level.log10();
    let value = if level == 0.0 { "−∞ dBFS".to_owned() } else { format!("{db:.1} dBFS") };
    let tone = if db >= 0.0 {
        Tone::Danger
    } else if db >= -6.0 {
        Tone::Warning
    } else {
        Tone::Success
    };
    let bar = progress_bar(-60.0..=0.0, db.clamp(-60.0, 0.0)).girth(7).style(move |t| progress_bar::Style {
        background: theme::line(t).into(),
        bar: theme::tone_color(t, tone).into(),
        border: iced::border::rounded(3),
    });
    row![muted_text(label), bar, text(value).size(12).font(theme::MONO).width(86).align_x(Alignment::End)]
        .align_y(Alignment::Center)
        .spacing(10)
        .into()
}

struct Wave<'a> {
    id: DocId,
    wave: &'a Waveform,
    fraction: f32,
}

impl Widget<Message, Theme, iced::Renderer> for Wave<'_> {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut widget::Tree, _: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        _: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if matches!(event, Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)))
            && let Some(at) = cursor.position_in(bounds)
        {
            shell.publish(message(self.id, Action::Seek(at.x / bounds.width)));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        _: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) { mouse::Interaction::Pointer } else { mouse::Interaction::default() }
    }

    fn draw(
        &self,
        _: &widget::Tree,
        renderer: &mut iced::Renderer,
        t: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
    ) {
        let b = layout.bounds();
        let head = b.x + b.width * self.fraction;
        let mid = b.center_y();
        let scale = b.height * 0.45;
        let peaks = &self.wave.peaks;
        let width = b.width.floor() as usize;
        let mut fill = |bounds: Rectangle, color: Color| {
            if let Some(bounds) = bounds.intersection(&b) {
                renderer.fill_quad(Quad { bounds, ..Quad::default() }, color);
            }
        };
        fill(b, theme::raised(t));
        fill(Rectangle { width: head - b.x, ..b }, theme::accent(t).scale_alpha(0.07));
        for i in 1..10 {
            fill(Rectangle { x: b.x + b.width * i as f32 / 10.0, width: 1.0, ..b }, theme::line(t));
        }
        fill(Rectangle { y: mid, height: 1.0, ..b }, theme::faint(t));
        for i in 0..width {
            let first = i * peaks.len() / width;
            let end = ((i + 1) * peaks.len() / width).max(first + 1);
            let (low, high) = peaks[first..end].iter().copied().fold((0.0, 0.0), audio::combine);
            let x = b.x + i as f32;
            let y = mid - high.min(1.0) * scale;
            let height = mid - low.max(-1.0) * scale - y;
            let color = if x < head { theme::accent(t) } else { theme::muted(t) };
            fill(Rectangle { x, y, width: 1.0, height: height.max(1.0) }, color);
        }
        if let Some(at) = cursor.position_over(b) {
            fill(Rectangle { x: at.x, width: 1.0, ..b }, theme::faint(t));
        }
        fill(Rectangle { x: head - 1.0, width: 2.0, ..b }, theme::ink(t));
    }
}
