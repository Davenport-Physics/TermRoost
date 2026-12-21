//! Dragging document tabs in the wrapping row that starts with Terminals.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{self, Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell, overlay};
use iced::widget::Row;
use iced::{Element, Event, Length, Point, Rectangle, Size, Theme, Vector, mouse, window};

use super::{DocId, EditorMsg, OpenFile};
use crate::app::Message;
use crate::theme;

const DRAG_THRESHOLD: f32 = 5.0;

pub(super) fn draggable_tabs<'a>(row: Row<'a, Message>, docs: &'a [OpenFile]) -> Element<'a, Message> {
    Element::new(TabStrip { row: row.width(Length::Fill).wrap().into(), docs })
}

struct TabStrip<'a> {
    row: Element<'a, Message>,
    docs: &'a [OpenFile],
}

#[derive(Clone, Copy)]
struct Drag {
    id: DocId,
    origin: Point,
    moving: bool,
}

impl TabStrip<'_> {
    /// The document occupying the requested position, and the insertion line.
    fn destination(&self, id: DocId, cursor: mouse::Cursor, layout: Layout<'_>) -> Option<(DocId, Rectangle)> {
        let p = cursor.position_over(layout.bounds())?;
        let from = self.docs.iter().position(|doc| doc.id == id)?;
        // Choose the wrapped row first, then the tab nearest the pointer.
        let distance = |b: Rectangle| {
            let dy = (b.y - p.y).max(p.y - b.y - b.height).max(0.0);
            let dx = (b.x - p.x).max(p.x - b.x - b.width).max(0.0);
            (dy, dx)
        };
        let (slot, bounds) = layout.children().map(|tab| tab.bounds()).enumerate().min_by(|(_, a), (_, b)| {
            let (ay, ax) = distance(*a);
            let (by, bx) = distance(*b);
            ay.total_cmp(&by).then_with(|| ax.total_cmp(&bx))
        })?;
        // Slot zero is Terminals. Either half of it means the first document.
        let before = slot > 0 && p.x < bounds.center_x();
        let gap = slot - usize::from(before);
        // Lifting the source shifts every gap to its right back by one.
        let to = gap - usize::from(from < gap);
        let x = if before { bounds.x } else { bounds.x + bounds.width };
        let line = Rectangle { x: x - 1.0, width: 2.0, ..bounds };
        (to != from).then(|| (self.docs[to].id, line))
    }
}

impl Widget<Message, Theme, iced::Renderer> for TabStrip<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Option<Drag>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(None::<Drag>)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.row)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.row));
    }

    fn size(&self) -> Size<Length> {
        self.row.as_widget().size()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.row.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.row.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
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
        let drag = tree.state.downcast_mut::<Option<Drag>>();
        let mut dragged_release = false;
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if self.docs.len() > 1 => {
                *drag = layout.children().skip(1).zip(self.docs).find_map(|(tab, doc)| {
                    let origin = cursor.position_over(tab.bounds())?;
                    Some(Drag { id: doc.id, origin, moving: false })
                });
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(drag) = drag {
                    drag.moving |= drag.origin.distance(*position) >= DRAG_THRESHOLD;
                    if drag.moving {
                        shell.request_redraw();
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = drag.take().filter(|d| d.moving) {
                    if let Some((to, _)) = self.destination(drag.id, cursor, layout) {
                        shell.publish(Message::Editor(EditorMsg::MoveTab { id: drag.id, to }));
                    }
                    dragged_release = true;
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::Unfocused) if drag.take().is_some() => {
                // The real release may happen in another window. Release the
                // pressed tab or close button now, outside its bounds. Its
                // capture of this synthetic release belongs to it alone.
                self.row.as_widget_mut().update(
                    &mut tree.children[0],
                    &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                    layout,
                    mouse::Cursor::Unavailable,
                    renderer,
                    clipboard,
                    &mut Shell::new(&mut Vec::new()),
                    viewport,
                );
                shell.request_redraw();
            }
            _ => {}
        }
        // Let the pressed button clear its state on release without firing a
        // click on the tab or its close button after a drag.
        let cursor =
            if dragged_release || drag.is_some_and(|d| d.moving) { mouse::Cursor::Unavailable } else { cursor };
        self.row.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if dragged_release {
            shell.capture_event();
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
        if tree.state.downcast_ref::<Option<Drag>>().is_some_and(|d| d.moving) {
            return mouse::Interaction::Grabbing;
        }
        self.row.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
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
        let drag = tree.state.downcast_ref::<Option<Drag>>().filter(|d| d.moving);
        let row_cursor = if drag.is_some() { mouse::Cursor::Unavailable } else { cursor };
        self.row.as_widget().draw(&tree.children[0], renderer, theme, style, layout, row_cursor, viewport);
        if let Some((_, bounds)) = drag.and_then(|d| self.destination(d.id, cursor, layout)) {
            renderer.fill_quad(Quad { bounds, ..Quad::default() }, theme::accent(theme));
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, iced::Renderer>> {
        if tree.state.downcast_ref::<Option<Drag>>().is_some_and(|d| d.moving) {
            return None;
        }
        self.row.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::editor::tests::{app_with_a_project, open};
    use crate::git_view::GitViewMsg;
    use iced_test::Simulator;

    fn simulator(app: &App) -> Simulator<'_, Message> {
        let fonts = theme::FONTS.iter().map(|font| std::borrow::Cow::Borrowed(*font)).collect();
        let settings = iced::Settings { default_font: theme::UI, fonts, ..Default::default() };
        Simulator::with_size(settings, Size::new(700.0, 520.0), app.view())
    }

    fn interact(app: &mut App, f: impl FnOnce(&mut Simulator<'_, Message>)) {
        let mut ui = simulator(app);
        f(&mut ui);
        for msg in ui.into_messages() {
            let _ = app.update(msg);
        }
    }

    fn drag(ui: &mut Simulator<'_, Message>, from: &str, to: Point) {
        let start = ui.find(from).unwrap().bounds().center();
        ui.point_at(start);
        let _ = ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))]);
        ui.point_at(to);
        let _ = ui.simulate([
            Event::Mouse(mouse::Event::CursorMoved { position: to }),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ]);
    }

    #[test]
    fn dragging_a_terminal_editor_tab_keeps_it_ready_for_typing() {
        use iced::advanced::renderer::Headless;
        use iced_test::futures::futures::{StreamExt, executor::block_on};
        use iced_test::runtime::{self, UserInterface};

        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        app.prefs.panel_open = false;
        let first = dir.path().join("first.txt");
        let edited = dir.path().join("edit.txt");
        std::fs::write(&first, "").unwrap();
        std::fs::write(&edited, "").unwrap();
        open(&mut app, &first);

        // A real terminal that waits for input, independent of which editors are installed.
        app.prefs.file_editor = crate::editor::FileEditor::Terminal;
        app.prefs.editor_command = if cfg!(windows) { "cmd /d /k type" } else { "sh -c \"exec cat\"" }.into();
        let opened = app.open_file(edited);
        crate::run_task(&mut app, opened);
        let pane = app.shown_editor_pane().unwrap();
        let id = app.shown_doc().unwrap().id;
        let mut ui = simulator(&app);
        ui.click(crate::terminal_view::widget_id(pane)).unwrap();
        assert!(app.keyboard_focus.has(pane));
        let target = ui.find("Terminals").unwrap().bounds().center();
        drag(&mut ui, "edit.txt", target);

        // Run the focus operations from the app's update on the reordered interface.
        let mut renderer = block_on(iced::Renderer::new(theme::UI, theme::TEXT.into(), Some("tiny-skia"))).unwrap();
        for msg in ui.into_messages() {
            let Some(mut actions) = runtime::task::into_stream(app.update(msg)) else { continue };
            let mut view = UserInterface::build(app.view(), Size::new(700.0, 520.0), Default::default(), &mut renderer);
            while let Some(action) = block_on(actions.next()) {
                if let runtime::Action::Widget(mut op) = action {
                    view.operate(&renderer, &mut op);
                    let _ = op.finish();
                }
            }
        }
        assert_eq!(app.session_files().unwrap().open[0].id, id);
        assert_eq!(app.shown_editor_pane(), Some(pane));
        assert!(app.keyboard_focus.has(pane), "the moved terminal editor should have the keyboard");
        assert_eq!(simulator(&app).typewrite("x"), iced::event::Status::Captured);
    }

    #[test]
    fn losing_window_focus_during_a_drag_cancels_the_close_button() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        app.prefs.panel_open = false;
        for name in ["first.txt", "second.txt"] {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            open(&mut app, &path);
        }
        let mut ui = simulator(&app);
        let label = ui.find("first.txt").unwrap().bounds();
        let close = Point::new(label.x + label.width + 14.0, label.center_y() - 2.0);
        let other = ui.find("second.txt").unwrap().bounds().center();
        ui.point_at(close);
        let _ = ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))]);
        ui.point_at(other);
        let _ = ui.simulate([
            Event::Mouse(mouse::Event::CursorMoved { position: other }),
            Event::Window(window::Event::Unfocused),
        ]);
        ui.point_at(close);
        let _ = ui.simulate([
            Event::Window(window::Event::Focused),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ]);
        for msg in ui.into_messages() {
            let _ = app.update(msg);
        }
        assert_eq!(app.session_files().unwrap().open.len(), 2, "an interrupted drag must leave the tab open");
        interact(&mut app, |ui| {
            ui.point_at(close);
            let _ = ui.simulate(iced_test::simulator::click());
        });
        let open = &app.session_files().unwrap().open;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].label(), "second.txt", "a fresh click still closes the intended tab");
    }

    #[test]
    fn files_commits_and_changes_move_across_rows_with_terminals_first() {
        use iced::widget::text_editor::{Action, Edit};
        use termroost_core::git::{Repo, Status};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut app = app_with_a_project(root, root);
        app.prefs.panel_open = false;
        app.mark_prefs();
        let repo =
            Repo { machine: Default::default(), worktree: root.into(), git_dir: root.into(), common_dir: root.into() };
        let place = app.tab_place(app.core.state().active_tab().unwrap());
        app.git.insert(place, Some(Status { repo, head: None }));

        let long = "a-filename-long-enough-to-wrap-the-tabs-across-rows.txt";
        for name in ["first.txt", long] {
            let path = root.join(name);
            std::fs::write(&path, "contents").unwrap();
            open(&mut app, &path);
        }
        let dirty = app.shown_doc().unwrap().id;
        let _ = app.update(Message::Editor(EditorMsg::Action(dirty, Action::Edit(Edit::Insert('!')))));
        let _ = app.update(Message::GitView(GitViewMsg::OpenCommit("abcdef0".into())));
        let _ = app.update(Message::GitView(GitViewMsg::OpenChanges));
        let changes = app.shown_doc().unwrap().id;
        let order = |app: &App| app.session_files().unwrap().open.iter().map(OpenFile::label).collect::<Vec<_>>();
        let commit = "Commit abcdef0";
        let modified = format!("{long} ●");
        assert_eq!(order(&app), ["first.txt", long, commit, "Changes"]);

        interact(&mut app, |ui| {
            let terminal = ui.find("Terminals").unwrap().bounds();
            assert!(ui.find(commit).unwrap().bounds().y > terminal.y + terminal.height);
            drag(ui, commit, terminal.center());
        });
        assert_eq!(order(&app), [commit, "first.txt", long, "Changes"]);
        assert_eq!(app.shown_doc().unwrap().id, changes, "moving a background tab keeps the active tab");

        interact(&mut app, |ui| {
            let terminal = ui.find("Terminals").unwrap().bounds();
            assert!(terminal.x < ui.find(commit).unwrap().bounds().x);
            let last = ui.find("Changes").unwrap().bounds();
            let end = Point::new(last.x + last.width, last.center_y());
            drag(ui, "Terminals", end);
            drag(ui, &modified, Point::new(end.x, end.y + 80.0));
            drag(ui, commit, end);
        });
        assert_eq!(order(&app), ["first.txt", long, "Changes", commit]);
        assert_eq!(app.shown_doc().unwrap().id, changes);

        app.flush_pending();
        interact(&mut app, |ui| {
            let first = ui.find("first.txt").unwrap().bounds();
            drag(ui, &modified, Point::new(first.x, first.center_y()));
        });
        assert_eq!(order(&app), [long, "first.txt", "Changes", commit]);
        assert!(app.doc(dirty).unwrap().1.modified());
        assert!(app.open_files_dirty);
        interact(&mut app, |ui| {
            let terminal = ui.find("Terminals").unwrap().bounds();
            drag(ui, "Changes", terminal.center());
        });
        assert_eq!(order(&app), ["Changes", long, "first.txt", commit]);
        assert_eq!(app.shown_doc().unwrap().id, changes);
        app.flush_pending();
        let mut restored = App::new(app.core, None).0;
        assert_eq!(order(&restored), [long, "first.txt"], "restored files keep the reordered positions");
        interact(&mut restored, |ui| {
            ui.click(long).unwrap();
        });
        assert_eq!(restored.shown_doc().unwrap().path, root.join(long));
    }

    #[test]
    fn menu_moves_one_position_and_closes_tabs_in_the_new_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_a_project(dir.path(), dir.path());
        app.prefs.panel_open = false;
        for name in ["one.txt", "two.txt", "three.txt"] {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            open(&mut app, &path);
        }
        let menu = |app: &mut App, name: &str| {
            interact(app, |ui| {
                let tab = ui.find(name).unwrap().bounds();
                ui.point_at(tab.center());
                let _ = ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))]);
            })
        };
        menu(&mut app, "two.txt");
        interact(&mut app, |ui| {
            ui.click("Move tab left").unwrap();
        });
        assert_eq!(app.session_files().unwrap().open[0].label(), "two.txt");
        menu(&mut app, "two.txt");
        interact(&mut app, |ui| {
            assert!(ui.find("Move tab left").is_err());
            ui.click("Move tab right").unwrap();
        });
        assert_eq!(app.session_files().unwrap().open[1].label(), "two.txt");
        menu(&mut app, "three.txt");
        interact(&mut app, |ui| {
            assert!(ui.find("Move tab right").is_err());
            ui.click("Move tab left").unwrap();
        });
        menu(&mut app, "three.txt");
        interact(&mut app, |ui| {
            ui.click("Close tabs to the right").unwrap();
        });
        let files = app.session_files().unwrap();
        assert_eq!(files.open.iter().map(OpenFile::label).collect::<Vec<_>>(), ["one.txt", "three.txt"]);
        assert_eq!(files.shown, Some(files.open[1].id));
        interact(&mut app, |ui| {
            ui.click("Terminals").unwrap();
        });
        assert!(app.shown_doc().is_none());
        menu(&mut app, "Terminals");
        interact(&mut app, |ui| {
            assert!(ui.find("Move tab left").is_err() && ui.find("Move tab right").is_err());
            assert!(ui.find("Close all other tabs").is_ok());
        });
    }
}
