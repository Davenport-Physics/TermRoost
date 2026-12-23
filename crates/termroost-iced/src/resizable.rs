//! A column whose right edge can be dragged, and what is right of it.
//!
//! The hairline between them takes the pointer a few pixels to either side
//! too, before what is under it there does. It never moves for that, and a
//! drag that started elsewhere (text being selected, a task on its way to a
//! session) passes over it as if it weren't there.
//!
//! The column gives way in a small window, so that what is right of it keeps
//! its room; the width it was given stays as it is for when there is more.

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse::{Click, click};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{self, Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, overlay};
use iced::{Color, Element, Event, Length, Point, Rectangle, Size, Theme, Vector, mouse, window};

use crate::theme;

/// Width of the line between the two.
pub const DIVIDER: f32 = 1.0;
/// How far left of the line it still takes the pointer: as far as the margin
/// right of a list's scrollbar.
const GRAB_LEFT: f32 = 2.0;
/// How far right of it: as far as the margin around a terminal's text.
const GRAB_RIGHT: f32 = 4.0;
/// How far the line is dragged before letting go of it isn't a click, which
/// another one would make a double-click.
const DRAGGED: f32 = 6.0;

/// What the user does to the column's width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Resize {
    /// It is this wide now, the edge still held.
    To(f32),
    /// The edge was let go.
    Done,
    /// Back to what it is by default.
    Reset,
}

/// How wide the column is, and how wide it can be made.
#[derive(Clone, Copy, Debug)]
pub struct Widths {
    pub width: f32,
    pub least: f32,
    pub most: f32,
    /// What is right of it keeps at least this, unless the column would get
    /// less than its least.
    pub beside: f32,
}

impl Widths {
    /// `width` within the limits, where both have `all` together.
    fn fit(&self, width: f32, all: f32) -> f32 {
        width.min(self.most).min(all - DIVIDER - self.beside).max(self.least)
    }
}

pub struct Resizable<'a, Message> {
    /// The column, and what is right of it.
    children: [Element<'a, Message, Theme, iced::Renderer>; 2],
    widths: Widths,
    on_resize: Box<dyn Fn(Resize) -> Message + 'a>,
}

/// `column`, with `rest` right of it in the width it leaves. `on_resize` says
/// what the user does to the line between them; a double-click resets it.
pub fn resizable<'a, Message>(
    column: impl Into<Element<'a, Message>>,
    rest: impl Into<Element<'a, Message>>,
    widths: Widths,
    on_resize: impl Fn(Resize) -> Message + 'a,
) -> Resizable<'a, Message> {
    Resizable { children: [column.into(), rest.into()], widths, on_resize: Box::new(on_resize) }
}

/// The line, held.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// Where the pointer took it, and how wide the column was then.
    from: f32,
    width: f32,
    /// The width last asked for.
    asked: f32,
    moved: bool,
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    last_click: Option<Click>,
    /// A button that was pressed elsewhere is still down.
    held_elsewhere: bool,
    /// The line was lit when last looked at.
    lit: bool,
}

impl State {
    /// Whether the line has the pointer: it is held, or the pointer is over it.
    fn has_pointer(&self, cursor: mouse::Cursor, line: Rectangle) -> bool {
        self.drag.is_some() || (!self.held_elsewhere && cursor.is_over(grab_area(line)))
    }
}

/// The line between the column and the rest.
fn line(layout: Layout<'_>) -> Rectangle {
    let column = layout.children().next().unwrap().bounds();
    Rectangle { x: column.x + column.width, width: DIVIDER, ..layout.bounds() }
}

/// Where the line takes the pointer.
fn grab_area(line: Rectangle) -> Rectangle {
    Rectangle { x: line.x - GRAB_LEFT, width: GRAB_LEFT + line.width + GRAB_RIGHT, ..line }
}

impl<Message> Widget<Message, Theme, iced::Renderer> for Resizable<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        let size = limits.max();
        let width = self.widths.fit(self.widths.width, size.width);
        let left = width + DIVIDER;
        let mut lay_out = |i: usize, width: f32| {
            let limits = layout::Limits::new(Size::ZERO, Size::new(width, size.height));
            self.children[i].as_widget_mut().layout(&mut tree.children[i], renderer, &limits)
        };
        let column = lay_out(0, width);
        let rest = lay_out(1, (size.width - left).max(0.0)).move_to(Point::new(left, 0.0));
        layout::Node::with_children(size, vec![column, rest])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((child, state), layout) in self.children.iter_mut().zip(&mut tree.children).zip(layout.children()) {
                child.as_widget_mut().operate(state, layout, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let line = line(layout);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                let at = cursor.position_over(grab_area(line));
                state.held_elsewhere = at.is_none();
                if let (mouse::Button::Left, Some(at)) = (button, at) {
                    let click = Click::new(at, *button, state.last_click);
                    state.last_click = Some(click);
                    let width = line.x - layout.bounds().x;
                    state.drag = match click.kind() {
                        click::Kind::Double => {
                            shell.publish((self.on_resize)(Resize::Reset));
                            None
                        }
                        _ => Some(Drag { from: at.x, width, asked: width, moved: false }),
                    };
                    // Nothing else hears of it: the keyboard stays where it is.
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.drag.is_some() => {
                // Over another layer (a pop-up) the pointer is still where it is.
                if let Some((drag, at)) = state.drag.as_mut().zip(cursor.land().position()) {
                    // By whole pixels, so the line stays sharp.
                    if (at.x - drag.from).abs() >= DRAGGED {
                        state.last_click = None;
                    }
                    let width = self.widths.fit(drag.width + (at.x - drag.from).round(), layout.bounds().width);
                    if width != drag.asked {
                        drag.asked = width;
                        drag.moved = true;
                        shell.publish((self.on_resize)(Resize::To(width)));
                    }
                }
                shell.capture_event();
                return;
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.drag.is_some() => {
                self.let_go(state, shell);
                shell.capture_event();
                return;
            }
            // Those under the pointer hear of it below, as it was theirs.
            Event::Mouse(mouse::Event::ButtonReleased(_)) => state.held_elsewhere = false,
            // The button may be let go where the window never hears of it.
            Event::Window(window::Event::Unfocused) => {
                state.held_elsewhere = false;
                self.let_go(state, shell);
            }
            _ => {}
        }

        let has_pointer = state.has_pointer(cursor, line);
        if has_pointer != state.lit {
            state.lit = has_pointer;
            shell.request_redraw();
        }
        let cursor = if has_pointer { cursor.levitate() } else { cursor };
        for ((child, state), layout) in self.children.iter_mut().zip(&mut tree.children).zip(layout.children()) {
            child.as_widget_mut().update(state, event, layout, cursor, renderer, clipboard, shell, viewport);
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<State>().has_pointer(cursor, line(layout)) {
            return mouse::Interaction::ResizingHorizontally;
        }
        self.children
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .map(|((child, state), layout)| {
                child.as_widget().mouse_interaction(state, layout, cursor, viewport, renderer)
            })
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let line = line(layout);
        let has_pointer = state.has_pointer(cursor, line);
        let child_cursor = if has_pointer { cursor.levitate() } else { cursor };
        for ((child, state), layout) in self.children.iter().zip(&tree.children).zip(layout.children()) {
            child.as_widget().draw(state, renderer, theme, style, layout, child_cursor, viewport);
        }

        if !has_pointer {
            let color = theme::divider(theme).background.unwrap_or(Color::TRANSPARENT.into());
            renderer.fill_quad(Quad { bounds: line, ..Quad::default() }, color);
            return;
        }
        // Lit like the line between two terminals. What it is wider goes over
        // the column, whose edge is empty.
        let grid = theme::pane_grid_style(theme);
        let lit = if state.drag.is_some() { grid.picked_split } else { grid.hovered_split };
        let bounds = Rectangle { x: line.x + line.width - lit.width, width: lit.width, ..line };
        renderer.with_layer(bounds, |renderer| {
            renderer.fill_quad(Quad { bounds, ..Quad::default() }, lit.color);
        });
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        overlay::from_children(&mut self.children, tree, layout, renderer, viewport, translation)
    }
}

impl<Message> Resizable<'_, Message> {
    /// Ends a drag, if there is one.
    fn let_go(&self, state: &mut State, shell: &mut Shell<'_, Message>) {
        let Some(drag) = state.drag.take() else { return };
        if drag.moved {
            shell.publish((self.on_resize)(Resize::Done));
        }
        shell.request_redraw();
    }
}

impl<'a, Message: 'a> From<Resizable<'a, Message>> for Element<'a, Message> {
    fn from(resizable: Resizable<'a, Message>) -> Self {
        Element::new(resizable)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use iced::advanced::clipboard;
    use iced::advanced::renderer::Headless as _;
    use iced::advanced::widget::Operation as _;
    use iced::mouse::{Button, Cursor, Event as Mouse, Interaction};
    use iced_test::runtime::user_interface::{Cache, State, UserInterface};
    use iced_test::selector::{Bounded, Selector as _};
    use termroost_core::Command;

    use super::*;
    use crate::app::{App, Message};
    use crate::connections::tests::app_in;
    use crate::sidebar::{SideColumn, TERMINALS_ROOM};

    pub(crate) const PRESS: Event = Event::Mouse(Mouse::ButtonPressed(Button::Left));
    pub(crate) const RELEASE: Event = Event::Mouse(Mouse::ButtonReleased(Button::Left));

    /// The app's window with a pointer in it. What the app is told changes
    /// what shows next, and the widgets keep their state meanwhile, as in the
    /// app itself.
    pub(crate) struct Window {
        pub(crate) app: App,
        pub(crate) size: Size,
        pub(crate) pointer: Cursor,
        cache: Cache,
        renderer: iced::Renderer,
    }

    impl Window {
        pub(crate) fn new(app: App) -> Self {
            let renderer = iced::Renderer::new(theme::UI, theme::TEXT.into(), Some("tiny-skia"));
            let renderer = iced_test::futures::futures::executor::block_on(renderer).unwrap();
            for font in theme::FONTS {
                iced::advanced::graphics::text::font_system().write().unwrap().load_font((*font).into());
            }
            let size = Size::new(1400.0, 800.0);
            Self { app, size, pointer: Cursor::Unavailable, cache: Cache::default(), renderer }
        }

        /// What shows, with the pointer where it is.
        pub(crate) fn see<T>(
            &mut self,
            look: impl FnOnce(&mut UserInterface<'_, Message, Theme, iced::Renderer>, &mut iced::Renderer) -> T,
        ) -> T {
            let cache = std::mem::take(&mut self.cache);
            let mut ui = UserInterface::build(self.app.view(), self.size, cache, &mut self.renderer);
            let seen = look(&mut ui, &mut self.renderer);
            self.cache = ui.into_cache();
            seen
        }

        /// Lets this happen where the pointer is. The app's messages about it
        /// are given back, once it has handled them.
        pub(crate) fn happens(&mut self, events: &[Event]) -> Vec<Message> {
            let mut messages = Vec::new();
            let pointer = self.pointer;
            self.see(|ui, renderer| {
                ui.update(events, pointer, renderer, &mut clipboard::Null, &mut messages);
            });
            for message in &messages {
                let _ = self.app.update(message.clone());
            }
            messages
        }

        pub(crate) fn moves(&mut self, x: f32, y: f32) -> Vec<Message> {
            let position = Point::new(x, y);
            self.pointer = Cursor::Available(position);
            self.happens(&[Event::Mouse(Mouse::CursorMoved { position })])
        }

        pub(crate) fn clicks(&mut self, x: f32, y: f32) -> Vec<Message> {
            let mut messages = self.moves(x, y);
            messages.extend(self.happens(&[PRESS]));
            messages.extend(self.happens(&[RELEASE]));
            messages
        }

        /// Where all that says `text` is, from the top.
        pub(crate) fn places(&mut self, text: &str) -> Vec<Rectangle> {
            let mut all = text.find_all();
            self.see(|ui, renderer| ui.operate(renderer, &mut widget::operation::black_box(&mut all)));
            let widget::operation::Outcome::Some(found) = all.finish() else { panic!("not looked for {text}") };
            let mut found: Vec<Rectangle> = found.iter().map(Bounded::bounds).collect();
            found.sort_by(|a, b| a.y.total_cmp(&b.y));
            found
        }

        /// What it looks like, a pixel for each of its own.
        pub(crate) fn picture(&mut self) -> image::RgbaImage {
            let (pointer, size, theme) = (self.pointer, self.size, self.app.theme());
            let base = iced::theme::Base::base(&theme);
            let physical = Size::new(size.width as u32, size.height as u32);
            let rgba = self.see(|ui, renderer| {
                let redraw = Event::Window(window::Event::RedrawRequested(std::time::Instant::now()));
                ui.update(&[redraw], pointer, renderer, &mut clipboard::Null, &mut Vec::new());
                ui.draw(renderer, &theme, &renderer::Style { text_color: base.text_color }, pointer);
                renderer.screenshot(physical, 1.0, base.background_color)
            });
            image::RgbaImage::from_raw(physical.width, physical.height, rgba).unwrap()
        }

        /// What the pointer looks like where it is.
        pub(crate) fn looks(&mut self) -> Interaction {
            let pointer = self.pointer;
            self.see(|ui, renderer| match ui.update(&[], pointer, renderer, &mut clipboard::Null, &mut Vec::new()).0 {
                State::Updated { mouse_interaction, .. } => mouse_interaction,
                State::Outdated => panic!("nothing happened"),
            })
        }

        /// How wide the two columns are, by where their right edges can be
        /// taken.
        fn columns(&mut self) -> [f32; 2] {
            let size = self.size;
            let grabs: Vec<f32> = self.see(|ui, renderer| {
                let mut at = |x: f32| {
                    let pointer = Cursor::Available(Point::new(x, size.height / 2.0));
                    ui.update(&[], pointer, renderer, &mut clipboard::Null, &mut Vec::new()).0
                };
                let mut resizes = |x: f32| {
                    let resizing = Interaction::ResizingHorizontally;
                    matches!(at(x), State::Updated { mouse_interaction, .. } if mouse_interaction == resizing)
                };
                let columns = (0..size.width as u16).map(f32::from);
                columns.filter(|x| resizes(*x) && !resizes(*x - 1.0)).collect()
            });
            let [projects, sessions] = grabs[..] else { panic!("{grabs:?}") };
            let projects = projects + GRAB_LEFT;
            [projects, sessions + GRAB_LEFT - projects - DIVIDER]
        }

        /// How wide they were made, as the preferences say.
        fn saved(&self) -> [f32; 2] {
            [self.app.prefs.projects_width, self.app.prefs.sessions_width]
        }

        /// Drags from `from` to `to`, in a few steps.
        fn drags(&mut self, from: f32, to: f32) -> Vec<Message> {
            let y = self.size.height / 2.0;
            let mut messages = self.moves(from, y);
            messages.extend(self.happens(&[PRESS]));
            for step in 1_u8..=4 {
                messages.extend(self.moves(from + (to - from) * f32::from(step) / 4.0, y));
            }
            messages.extend(self.happens(&[RELEASE]));
            messages
        }
    }

    fn window(dir: &Path) -> Window {
        let mut app = app_in(dir);
        for name in ["first", "a-project-with-quite-a-long-name-of-its-own"] {
            let working_dir = dir.join(format!("the-folder-of-{name}"));
            std::fs::create_dir_all(&working_dir).unwrap();
            app.dispatch(Command::CreateProject { name: name.into(), working_dir, shell: None, host: None }).unwrap();
        }
        app.prefs.panel_open = false;
        Window::new(app)
    }

    fn resizes(messages: &[Message]) -> Vec<Resize> {
        messages.iter().filter_map(|m| if let Message::ResizeColumn(_, r) = m { Some(*r) } else { None }).collect()
    }

    const DEFAULTS: [f32; 2] = [SideColumn::Projects.default_width(), SideColumn::Sessions.default_width()];

    #[test]
    fn dragging_an_edge_makes_its_column_as_much_wider() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let [projects, sessions] = DEFAULTS;
        assert_eq!(w.columns(), DEFAULTS);

        // From anywhere the edge can be taken: it doesn't jump there.
        let messages = w.drags(projects - GRAB_LEFT, projects - GRAB_LEFT + 100.0);
        assert_eq!(w.columns(), [projects + 100.0, sessions]);
        let steps = resizes(&messages);
        assert_eq!(steps.first(), Some(&Resize::To(projects + 25.0)), "{steps:?}");
        assert_eq!(steps.last(), Some(&Resize::Done), "{steps:?}");
        assert_eq!(steps.iter().filter(|s| **s == Resize::Done).count(), 1, "{steps:?}");

        let edge = projects + 100.0 + DIVIDER + sessions;
        w.drags(edge + DIVIDER + GRAB_RIGHT - 1.0, edge + DIVIDER + GRAB_RIGHT - 1.0 + 60.0);
        assert_eq!(w.columns(), [projects + 100.0, sessions + 60.0]);
        w.drags(edge + 60.0, edge + 20.0);
        assert_eq!(w.columns(), [projects + 100.0, sessions + 20.0], "and narrower");
        assert_eq!(w.saved(), w.columns());

        // With no project there are no sessions, in as wide a column.
        let ids: Vec<_> = w.app.core.state().projects.iter().map(|p| p.id).collect();
        for id in ids {
            w.app.dispatch(Command::DeleteProject(id)).unwrap();
        }
        assert!(w.app.core.state().selected_project.is_none());
        assert_eq!(w.columns(), [projects + 100.0, sessions + 20.0]);
    }

    #[test]
    fn a_click_on_an_edge_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let messages = w.clicks(DEFAULTS[0] + 2.0, 300.0);
        assert!(messages.is_empty(), "{messages:?}");
        assert_eq!(w.columns(), DEFAULTS);
    }

    #[test]
    fn columns_stay_within_their_limits() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        w.size.width = 2400.0;
        let [projects, sessions] = DEFAULTS;
        w.drags(projects, 5.0);
        assert_eq!(w.columns(), DEFAULTS, "the header's buttons need it all");
        w.drags(projects, 1900.0);
        let [most, _] = w.columns();
        assert!((400.0..600.0).contains(&most), "{most}");
        w.drags(most, projects);

        w.drags(projects + DIVIDER + sessions, 0.0);
        let [_, least] = w.columns();
        assert!(least < sessions && least > 150.0, "{least}");
        w.drags(projects + DIVIDER + least, 2300.0);
        assert_eq!(w.columns(), [projects, most]);
    }

    #[test]
    fn a_small_window_leaves_the_terminals_their_room() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        w.size.width = 2000.0;
        let edge = DEFAULTS[0] + DIVIDER + DEFAULTS[1];
        w.drags(edge, edge + 190.0);
        w.drags(DEFAULTS[0], 420.0);
        let wide = [420.0, 400.0];
        assert_eq!(w.columns(), wide);

        let terminals = |w: &mut Window| {
            let [projects, sessions] = w.columns();
            w.size.width - projects - sessions - 2.0 * DIVIDER
        };
        // The sessions give way first, then the projects.
        w.size.width = 1000.0;
        assert_eq!((terminals(&mut w), w.columns()[0]), (TERMINALS_ROOM, 420.0));
        w.size.width = 800.0;
        assert_eq!(terminals(&mut w), TERMINALS_ROOM);
        assert!(w.columns()[0] < 420.0);
        // The right panel needs its own.
        w.size.width = 1200.0;
        w.app.prefs.panel_open = true;
        assert_eq!(terminals(&mut w), TERMINALS_ROOM + DIVIDER + crate::side_panel::PANEL_WIDTH);
        // In the smallest window they have no less than they had.
        w.app.prefs.panel_open = false;
        w.size.width = 640.0;
        assert!(terminals(&mut w) >= 640.0 - DEFAULTS[0] - DEFAULTS[1] - 2.0);
        assert_eq!(w.saved(), wide, "still what they were made");

        // Dragging one there goes on from where it is, and leaves the other
        // as it was made.
        w.size.width = 1000.0;
        let [projects, sessions] = w.columns();
        let edge = projects + DIVIDER + sessions;
        w.drags(edge, edge - 30.0);
        assert_eq!(w.columns(), [projects, sessions - 30.0]);
        w.drags(edge - 30.0, edge + 200.0);
        assert_eq!(w.columns(), [projects, sessions]);
        assert_eq!(w.saved(), [420.0, sessions]);
        w.size.width = 2000.0;
        assert_eq!(w.columns(), [420.0, sessions]);
    }

    #[test]
    fn a_double_click_on_an_edge_resets_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let [projects, sessions] = DEFAULTS;
        w.drags(projects, projects + 80.0);
        let edge = projects + 80.0 + DIVIDER + sessions;
        w.drags(edge, edge + 50.0);
        assert_eq!(w.columns(), [projects + 80.0, sessions + 50.0]);

        // At once, as the time between the clicks counts.
        let twice = |w: &mut Window, x: f32| {
            let position = Point::new(x, 300.0);
            let moved = Event::Mouse(Mouse::CursorMoved { position });
            w.moves(x, 300.0);
            w.happens(&[PRESS, RELEASE, moved, PRESS, RELEASE])
        };
        let messages = twice(&mut w, edge + 50.0);
        assert_eq!(resizes(&messages), [Resize::Reset]);
        assert_eq!(w.columns(), [projects + 80.0, sessions]);
        twice(&mut w, projects + 80.0);
        assert_eq!(w.columns(), DEFAULTS);
        // The pointer is let go of: it doesn't take the edge along.
        w.moves(500.0, 300.0);
        assert_eq!(w.columns(), DEFAULTS);
    }

    #[test]
    fn widths_come_back_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let edge = DEFAULTS[0] + DIVIDER + DEFAULTS[1];
        w.drags(edge, edge + 45.0);
        w.drags(DEFAULTS[0], DEFAULTS[0] + 70.0);
        let widths = [DEFAULTS[0] + 70.0, DEFAULTS[1] + 45.0];
        // What it saves by itself every so often.
        let _ = w.app.update(Message::Tick);
        drop(w);
        let mut w = Window::new(app_in(dir.path()));
        assert_eq!(w.columns(), widths);
        w.app.prefs.panel_open = false;
        assert_eq!(w.columns(), widths);
    }

    #[test]
    fn nothing_is_saved_while_an_edge_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        w.app.flush_pending();
        let saved = |w: &Window| crate::app::Prefs::load(&w.app.core).projects_width;
        let x = DEFAULTS[0];
        w.moves(x, 300.0);
        w.happens(&[PRESS]);
        w.moves(x + 50.0, 300.0);
        w.app.flush_pending();
        assert_eq!((w.saved()[0], saved(&w)), (x + 50.0, x));
        w.happens(&[RELEASE]);
        w.app.flush_pending();
        assert_eq!(saved(&w), x + 50.0);
    }

    #[test]
    fn a_drag_ends_wherever_the_button_is_let_go() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let x = DEFAULTS[0];
        let hold = |w: &mut Window, x: f32, to: f32| {
            w.moves(x, 300.0);
            w.happens(&[PRESS]);
            w.moves(to, 300.0);
            assert_eq!(w.looks(), Interaction::ResizingHorizontally);
        };
        // Beside the window.
        hold(&mut w, x, x + 30.0);
        w.moves(-40.0, 900.0);
        assert_eq!(w.looks(), Interaction::ResizingHorizontally, "still held");
        w.pointer = Cursor::Unavailable;
        let messages = w.happens(&[Event::Mouse(Mouse::CursorLeft), RELEASE]);
        assert_eq!(resizes(&messages), [Resize::Done]);
        w.moves(x + 90.0, 300.0);
        assert_eq!(w.columns(), DEFAULTS);

        // Where the window doesn't hear of it.
        hold(&mut w, x, x + 30.0);
        let messages = w.happens(&[Event::Window(window::Event::Unfocused)]);
        assert_eq!(resizes(&messages), [Resize::Done]);
        w.moves(x + 90.0, 300.0);
        assert_eq!(w.columns(), [x + 30.0, DEFAULTS[1]]);
    }

    #[test]
    fn what_is_beside_an_edge_still_takes_clicks() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let [projects, sessions] = DEFAULTS;
        let first = w.app.core.state().projects[0].id;
        w.clicks(60.0, 95.0);
        assert_eq!(w.app.core.state().selected_project, Some(first));
        // Its own buttons, at the end of its row.
        let edit = w.clicks(projects - crate::sidebar::COLUMN_PADDING - 6.0, 89.0);
        assert!(edit.iter().any(|m| matches!(m, Message::EditProject(p) if *p == first)), "{edit:?}");
        let _ = w.app.update(Message::DialogCancel);
        // The buttons at the right end of each column's header.
        let new_project = w.clicks(projects - crate::sidebar::COLUMN_PADDING - 2.0, 21.0);
        assert!(new_project.iter().any(|m| matches!(m, Message::NewProject)), "{new_project:?}");
        let _ = w.app.update(Message::DialogCancel);
        let edge = projects + DIVIDER + sessions;
        let mythos = w.clicks(edge - crate::sidebar::COLUMN_PADDING - 2.0, 27.0);
        assert!(mythos.iter().any(|m| matches!(m, Message::Mythos(_))), "{mythos:?}");
        let _ = w.app.update(Message::DialogCancel);

        // A scrollbar, whose thumb is as near to the edge.
        w.size.height = 300.0;
        for i in 0..12 {
            let (name, working_dir) = (format!("more {i}"), dir.path().to_path_buf());
            w.app.dispatch(Command::CreateProject { name, working_dir, shell: None, host: None }).unwrap();
        }
        let first_row = |w: &mut Window| w.clicks(60.0, 95.0);
        assert!(first_row(&mut w).iter().any(|m| matches!(m, Message::SelectProject(p) if *p == first)));
        w.moves(projects - GRAB_LEFT - 1.0, 250.0);
        assert_ne!(w.looks(), Interaction::ResizingHorizontally);
        w.happens(&[PRESS]);
        w.happens(&[RELEASE]);
        let selected = first_row(&mut w);
        assert!(!selected.iter().any(|m| matches!(m, Message::SelectProject(p) if *p == first)), "it scrolled");
        assert_eq!(w.columns(), DEFAULTS);
    }

    #[test]
    fn a_drag_from_elsewhere_passes_over_an_edge() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        w.moves(60.0, 95.0);
        w.happens(&[PRESS]);
        w.moves(DEFAULTS[0], 300.0);
        assert_ne!(w.looks(), Interaction::ResizingHorizontally);
        w.moves(DEFAULTS[0] + 60.0, 300.0);
        w.happens(&[RELEASE]);
        assert_eq!(w.columns(), DEFAULTS);
        w.moves(DEFAULTS[0], 300.0);
        assert_eq!(w.looks(), Interaction::ResizingHorizontally, "let go: it can be taken again");
    }

    #[test]
    fn a_pop_up_leaves_an_edge_held() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = window(dir.path());
        let x = DEFAULTS[0];
        w.moves(x, 300.0);
        w.happens(&[PRESS]);
        w.moves(x + 20.0, 300.0);
        w.app.toasts.push(crate::notify::Toast {
            about: crate::notify::About::Pane(termroost_core::PaneId(1)),
            entry: 1,
            notice: crate::notify::Notice::shell_exited(1),
            place: "Session 1".into(),
            shown: std::time::Instant::now(),
        });
        w.moves(x + 40.0, 300.0);
        assert_eq!(w.saved()[0], x + 40.0);
        w.app.toasts.clear();
        w.moves(x + 60.0, 300.0);
        w.happens(&[RELEASE]);
        assert_eq!(w.columns()[0], x + 60.0);
    }
}
