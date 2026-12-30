use std::path::Path;
use std::time::{Duration, Instant};

use iced::{Point, Size};
use termroost_core::code_map::commits;
use termroost_core::git::Rev;
use termroost_core::lsp::client::Hub;

use super::*;
use crate::editor::EditorMsg;
use crate::editor::tests::app_with_a_project;

const WINDOW: Size = Size::new(1500.0, 900.0);

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A program of two parts: `app`, whose `main` calls `draw` and `load`, and
/// `core`, whose `load` calls `read`.
fn shop(root: &Path) {
    write(root, "app/src/main.rs", "fn main() {\n    draw();\n    core::load();\n}\n");
    write(root, "app/src/view.rs", "pub fn draw() {}\n");
    write(root, "core/src/lib.rs", "pub fn load() -> Cart {\n    read()\n}\n\npub struct Cart;\n");
    write(root, "core/src/disk.rs", "pub fn read() -> Cart {\n    Cart\n}\n");
    write(root, "core/tests/all.rs", "#[test]\nfn works() {\n    load();\n}\n");
}

fn send(app: &mut App, msg: MapMsg) {
    let _ = app.update(Message::Map(msg));
}

fn shown(app: &App) -> (DocId, &MapDoc) {
    app.shown_map().expect("a map on screen")
}

/// The app's map, on screen or not.
fn the_map(app: &App) -> (DocId, &MapDoc) {
    let mut maps = app.editors.values().flat_map(|f| &f.open).filter_map(|d| match &d.kind {
        DocKind::Map(map) => Some((d.id, &**map)),
        _ => None,
    });
    maps.next().expect("a map")
}

/// Does what the app's tasks and subscriptions would do for a map next.
/// (Tests run no tasks.)
fn step(app: &mut App) {
    let servers = app.lsp.hub.incoming();
    let (id, map) = the_map(app);
    if let Ok(batch) = map.batches.try_recv() {
        send(app, MapMsg::Read(id, batch));
    }
    let (_, map) = the_map(app);
    if map.drawing {
        let graph = Graph::of(map.links.files(), &map.said, &map.now);
        send(app, MapMsg::Drawn(id, Arc::new(graph)));
    }
    let (_, map) = the_map(app);
    if let Some(compared) = map.compared.as_ref().filter(|c| c.reading && !c.is_done()) {
        let of = |rev: Rev| Arc::new(commits::graph(map.repo.as_ref().unwrap(), &rev, map.links.files()).unwrap());
        let graphs = match &compared.against {
            Against::Since(c) => (of(Rev::Commit(c.id.clone())), None),
            Against::Only(c) => (of(Rev::Before(c.id.clone())), Some(of(Rev::Commit(c.id.clone())))),
        };
        let against = compared.against.clone();
        send(app, MapMsg::Compared(id, against, Ok(graphs)));
    }
    let (_, map) = the_map(app);
    if map.reading {
        let texts = map.links.unread().into_iter().map(|(file, path)| {
            let text = std::fs::read_to_string(path).unwrap();
            (file, Arc::from(text))
        });
        let texts = texts.collect();
        send(app, MapMsg::Texts(id, texts));
    }
    let mut said = Vec::new();
    while let Ok(message) = servers.try_recv() {
        said.push(message);
    }
    if !said.is_empty() {
        let _ = app.update(Message::Editor(EditorMsg::Server(said)));
    }
    if app.map_waits() {
        send(app, MapMsg::Tick);
    }
}

/// Goes on until the map is complete.
fn settle(app: &mut App, limit: Duration) {
    let until = Instant::now() + limit;
    loop {
        step(app);
        if the_map(app).1.is_done() {
            return;
        }
        assert!(Instant::now() < until, "the map took too long: {:?}", the_map(app).1);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Settles once the project's scanner has heard of a change.
fn settle_after_a_change(app: &mut App) {
    let (id, map) = shown(app);
    let batches = map.batches.clone();
    // Not that it looked for an agent, and found nothing new.
    let batch = std::iter::from_fn(|| batches.recv_blocking().ok()).find(|batch| !batch.is_empty()).unwrap();
    send(app, MapMsg::Read(id, batch));
    settle(app, Duration::from_secs(10));
}

/// With the map of the whole project on screen, as it opens.
fn open_whole(root: &Path) -> App {
    let mut app = app_with_a_project(root, root);
    send(&mut app, MapMsg::Open);
    settle(&mut app, Duration::from_secs(10));
    app
}

/// With one part at a time on screen.
fn open(root: &Path) -> App {
    let mut app = open_whole(root);
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::ShowWhole(id, false));
    app
}

/// The parts shown, those outside in brackets, and the arrows.
fn seen(app: &App) -> (Vec<String>, Vec<String>) {
    let (_, map) = shown(app);
    let name = |i: usize| {
        let block = &map.scene.blocks[i];
        if block.outside { format!("({})", block.label) } else { block.label.clone() }
    };
    let blocks = (0..map.scene.blocks.len()).map(name).collect();
    (blocks, map.scene.arrows.iter().map(|a| format!("{} > {}", name(a.from), name(a.to))).collect())
}

#[test]
fn the_map_goes_from_the_whole_project_down_to_a_function() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    assert_eq!(seen(&app), (vec!["app".into(), "core".into()], vec!["app > core".into()]));
    assert!(shown(&app).1.scene.arrows[0].uses.is_guess(), "no language server said so");

    let (id, map) = shown(&app);
    let core = map.scene.blocks[1].part.clone();
    send(&mut app, MapMsg::Did(id, Did::Entered(core)));
    let (blocks, arrows) = seen(&app);
    assert_eq!(blocks, ["disk.rs", "lib.rs", "(app)"]);
    assert_eq!(arrows, ["lib.rs > disk.rs", "(app) > lib.rs"]);

    let load = Place { file: "core/src/lib.rs".into(), name: "load".into(), nth: 0 };
    send(&mut app, MapMsg::Go(id, Scope::Item(load)));
    let facts = &shown(&app).1.facts;
    let names = |ties: &[Tie]| ties.iter().map(|t| t.place.name.to_string()).collect::<Vec<_>>();
    assert_eq!((names(&facts.used_by), names(&facts.uses)), (vec!["main".into()], vec!["read".into()]));

    // With the mouse's back button, one step at a time.
    let _ = app.update(Message::BackButton { forward: false });
    assert_eq!(seen(&app).0, blocks);
    let _ = app.update(Message::BackButton { forward: false });
    assert_eq!(seen(&app).0, ["app", "core"]);
}

#[test]
fn tests_are_shown_when_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Go(id, Scope::Folder("core".into())));
    assert!(!seen(&app).0.contains(&"tests".to_owned()), "{:?}", seen(&app));
    send(&mut app, MapMsg::Tests(id, true));
    assert!(seen(&app).0.contains(&"tests".to_owned()), "{:?}", seen(&app));
}

#[test]
fn what_an_agent_changes_is_marked_until_it_is_cleared() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    let (id, map) = shown(&app);
    assert!(!map.has_changes());
    let places: HashMap<Part, Rectangle> =
        map.scene.blocks.iter().map(|b| b.part.clone()).zip(map.plan.places.iter().copied()).collect();

    write(dir.path(), "app/src/view.rs", "pub fn draw() {\n    read();\n}\n");
    write(dir.path(), "net/src/lib.rs", "pub fn fetch() {\n    load();\n}\n");
    settle_after_a_change(&mut app);
    let (_, map) = shown(&app);
    assert!(map.has_changes());
    let change = |label: &str| map.scene.blocks.iter().find(|b| b.label == label).unwrap().change;
    assert_eq!(change("app"), Some(Change::Changed));
    assert_eq!(change("core"), None);
    assert_eq!(change("net"), Some(Change::Added));
    for (block, place) in map.scene.blocks.iter().zip(&map.plan.places) {
        if let Some(before) = places.get(&block.part) {
            assert_eq!(place.size(), before.size(), "{} stays as it is", block.label);
        }
    }

    send(&mut app, MapMsg::ClearChanges(id));
    let (_, map) = shown(&app);
    assert!(!map.has_changes() && map.scene.blocks.iter().all(|b| b.change.is_none()));
}

/// Runs git in `dir`; `false` when there is none.
fn git(dir: &Path, args: &[&str]) -> bool {
    let who = ["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
    let out = std::process::Command::new("git").args(who).args(args).current_dir(dir).output();
    out.is_ok_and(|out| out.status.success())
}

#[test]
fn the_map_is_compared_with_commits() {
    let dir = tempfile::tempdir().unwrap();
    if !git(dir.path(), &["init", "-q"]) {
        return eprintln!("git not available; skipping");
    }
    let commit = |subject: &str| {
        assert!(git(dir.path(), &["add", "-A"]) && git(dir.path(), &["commit", "-q", "-m", subject]));
    };
    shop(dir.path());
    // Code the map passes over, though git has it.
    write(dir.path(), ".storybook/main.ts", "export function story() {}\n");
    write(dir.path(), "gen/made.ts", "export function made() {}\n");
    assert!(git(dir.path(), &["add", "-f", "gen/made.ts"]));
    write(dir.path(), ".gitignore", "gen/\n");
    commit("First");
    write(dir.path(), "app/src/view.rs", "pub fn draw() {\n    frame();\n}\n\nfn frame() {}\n");
    commit("Frame the view");
    write(dir.path(), "net/src/lib.rs", "pub fn fetch() {\n    load();\n}\n");
    std::fs::remove_file(dir.path().join("core/src/disk.rs")).unwrap();
    commit("Load over the network");
    let mut app = open(dir.path());
    let (id, map) = shown(&app);
    assert!(map.facts.changed.is_empty(), "nothing since it opened");
    let log = map.repo.as_ref().unwrap().log(false, 10).unwrap();
    let changed = |app: &App| -> Vec<String> {
        let (_, map) = shown(app);
        map.facts.changed.iter().map(|(place, change)| format!("{} {change:?}", place.name)).collect()
    };

    // What one changed, as it was then.
    send(&mut app, MapMsg::Compare(id, Some(Against::Only(log[1].clone()))));
    settle(&mut app, Duration::from_secs(10));
    assert_eq!(changed(&app), ["draw Changed", "frame Added"]);
    assert_eq!(seen(&app).0, ["app", "core"], "there was no `net` yet");
    // What changed since the first: that, and what came later.
    send(&mut app, MapMsg::Compare(id, Some(Against::Since(log[2].clone()))));
    settle(&mut app, Duration::from_secs(10));
    assert_eq!(changed(&app), ["draw Changed", "frame Added", "read Removed", "fetch Added"]);
    assert_eq!(seen(&app).0, ["app", "core", "net"]);
    let arrow = |app: &App, name: &str| {
        let (_, map) = shown(app);
        let at = seen(app).1.iter().position(|a| a == name).unwrap_or_else(|| panic!("{:?}", seen(app).1));
        map.scene.arrows[at].change
    };
    assert_eq!(arrow(&app, "net > core"), Some(Change::Added));
    // The first commit of all is all new.
    send(&mut app, MapMsg::Compare(id, Some(Against::Only(log[2].clone()))));
    settle(&mut app, Duration::from_secs(10));
    assert!(shown(&app).1.scene.blocks.iter().all(|b| b.change == Some(Change::Added)));

    send(&mut app, MapMsg::Compare(id, None));
    assert!(changed(&app).is_empty() && seen(&app).0.contains(&"net".to_owned()), "back to what is there");

    // From the Git tab, with the map of another folder on screen: that of
    // the commit's own repository shows.
    let place = dir.path().to_path_buf();
    let statuses = vec![((None, place.clone()), termroost_core::git::Status::of(&place))];
    let _ = app.update(Message::GitStatus { statuses, gone: vec![] });
    let elsewhere = tempfile::tempdir().unwrap();
    write(elsewhere.path(), "a.py", "def a(): pass\n");
    let _ = app.show_map_of(elsewhere.path().to_path_buf());
    settle(&mut app, Duration::from_secs(10));
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Compare(id, Some(Against::Only(log[1].clone()))));
    assert!(app.error.take().is_some() && shown(&app).1.compared.is_none(), "it has no commits");
    send(&mut app, MapMsg::OpenCommit(log[1].clone()));
    settle(&mut app, Duration::from_secs(10));
    assert_eq!(changed(&app), ["draw Changed", "frame Added"]);
}

/// What an agent is told the map says of `place`, once it is.
fn reads(app: &mut App, place: String) -> termroost_core::mcp::ToolResult {
    asks(app, termroost_core::mcp::Tool::ReadCodeMap { place })
}

/// What an agent is told that asks something of the map, once it is.
fn asks(app: &mut App, tool: termroost_core::mcp::Tool) -> termroost_core::mcp::ToolResult {
    let (call, answered) = termroost_core::mcp::Call::new(tool, Vec::new());
    let _ = app.update(Message::Mcp(crate::mcp::McpMsg::Call(call)));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(answer) = answered.try_recv() {
            return answer;
        }
        assert!(Instant::now() < until, "the agent never heard");
        step(app);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_agent_reads_the_map_as_it_is_now_though_nobody_looks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    shop(&root);
    let mut app = app_with_a_project(dir.path(), &root);
    send(&mut app, MapMsg::Open);
    settle(&mut app, Duration::from_secs(10));
    // The user goes back to the terminals, and an agent writes.
    send(&mut app, MapMsg::Open);
    assert!(app.shown_map().is_none());
    write(&root, "app/src/view.rs", "pub fn draw() {\n    frame();\n}\n\nfn frame() {}\n");
    let at = |end: &str| root.join(end).to_string_lossy().into_owned();
    let read = reads(&mut app, at("app/src/view.rs#frame"));
    assert!(!read.is_error && !read.text.contains("incomplete"), "{read:?}");
    let read: serde_json::Value = serde_json::from_str(&read.text).unwrap();
    assert_eq!(read["used_by"][0]["place"], "app/src/view.rs#draw");

    // A folder beside it, whose name only starts the same.
    let beside = dir.path().join("app-2/app/src/view.rs#frame");
    let refused = reads(&mut app, beside.to_string_lossy().into_owned());
    assert!(refused.is_error && refused.text.starts_with("No map of that project is open."), "{refused:?}");
}

/// The scanner waits for a project to be still before it reads on, which one
/// that is being built, say, isn't for a while.
#[test]
fn an_agent_reads_what_it_wrote_though_the_project_is_never_still() {
    use std::sync::mpsc::{self, RecvTimeoutError};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    shop(&root);
    let mut app = app_with_a_project(dir.path(), &root);
    send(&mut app, MapMsg::Open);
    settle(&mut app, Duration::from_secs(10));
    let (stop, stopped) = mpsc::channel::<()>();
    let log = root.join("log");
    let build = std::thread::spawn(move || {
        while stopped.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
            std::fs::write(&log, "building").unwrap();
        }
    });
    std::thread::sleep(Duration::from_millis(100));
    write(&root, "app/src/view.rs", "pub fn draw() {\n    frame();\n}\n\nfn frame() {}\n");
    let read = reads(&mut app, root.join("app/src/view.rs#frame").to_string_lossy().into_owned());
    drop(stop);
    build.join().unwrap();
    assert!(!read.is_error && read.text.contains("app/src/view.rs#draw"), "{read:?}");
}

/// With the rust-analyzer this computer has, if it has one.
#[test]
fn installing_a_language_is_no_change_to_the_project() {
    if !termroost_core::lsp::servers().contains_key("rust-analyzer") {
        return eprintln!("rust-analyzer not installed; skipping");
    }
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    write(dir.path(), "src/main.rs", "mod store;\n\nfn main() {\n    store::Disk.load();\n}\n");
    let store =
        "pub struct Disk;\npub struct Net;\nimpl Disk { pub fn load(&self) {} }\nimpl Net { pub fn load(&self) {} }\n";
    write(dir.path(), "src/store.rs", store);
    let mut app = open(dir.path());
    assert!(the_map(&app).1.now.uses.is_empty(), "two are called `load`: nothing is guessed");
    app.lsp.hub = Hub::new();
    app.map_languages_changed();
    settle(&mut app, Duration::from_secs(180));
    let (_, map) = the_map(&app);
    assert!(!map.now.uses.is_empty(), "now it is known which");
    assert!(!map.has_changes() && map.facts.changed_uses.is_empty() && map.facts.changed.is_empty());
    app.lsp.hub.shutdown();
}

#[test]
fn what_is_not_code_has_a_page_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let said = "{ \"links\": [\n{\"from\":\"app/src/view.rs#draw\",\"to\":\"Sentry\",\"outside\":true,\"label\":\"Reports errors\"}\n] }\n";
    write(dir.path(), termroost_core::code_map::said::FILE, said);
    let mut app = open(dir.path());
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Go(id, Scope::Item(Place::outside("Sentry"))));
    let (id, map) = shown(&app);
    assert_eq!(map.facts.used_by.len(), 1);
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), WINDOW, app.view_map(id, map));
    assert!(ui.find("Not code of this project").is_ok());
    assert!(ui.find("Show code").is_err(), "there is none to show");
}

#[test]
fn the_maps_of_a_folder_that_goes_are_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    shop(&root);
    let mut app = app_with_a_project(dir.path(), &root);
    send(&mut app, MapMsg::Open);
    let (id, _) = shown(&app);
    app.close_maps_in(&dir.path().join("rep"));
    assert!(app.doc(id).is_some(), "another folder");
    app.close_maps_in(dir.path());
    assert!(app.doc(id).is_none());
}

/// An agent's call, answered by a thread.
fn call(app: &mut App, tool: termroost_core::mcp::Tool) -> termroost_core::mcp::ToolResult {
    let (call, answered) = termroost_core::mcp::Call::new(tool, Vec::new());
    let _ = app.update(Message::Mcp(crate::mcp::McpMsg::Call(call)));
    answered.recv_blocking().expect("an answer")
}

#[test]
fn what_an_agent_says_of_the_code_is_on_the_map() {
    use termroost_core::mcp::Tool;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    let at = |end: &str| dir.path().join(end).to_string_lossy().into_owned();
    let link =
        |to: Option<String>, label: &str| Tool::LinkCode { from: at("app/src/view.rs#draw"), to, label: label.into() };
    let wrong = call(&mut app, link(Some(at("core/src/disk.rs#write")), "x"));
    assert!(wrong.is_error && wrong.text.contains("no function or type write"), "{wrong:?}");

    assert!(!call(&mut app, link(Some(at("core/src/disk.rs#read")), "Over a pipe")).is_error);
    assert!(!call(&mut app, link(Some("Sentry".into()), "Reports errors")).is_error);
    assert!(!call(&mut app, link(None, "Runs each frame")).is_error);
    while shown(&app).1.said.len() < 3 {
        settle_after_a_change(&mut app);
    }
    assert_eq!(seen(&app).0, ["app", "core", "(Sentry)"]);
    let (id, map) = shown(&app);
    let labels: Vec<_> = map.scene.arrows.iter().flat_map(|a| &a.notes).map(|n| n.label.as_str()).collect();
    assert_eq!(labels, ["Over a pipe", "Reports errors"]);

    // What it says of one function, to an agent that asks.
    let draw = Place { file: "app/src/view.rs".into(), name: "draw".into(), nth: 0 };
    send(&mut app, MapMsg::Go(id, Scope::Item(draw.clone())));
    assert_eq!(shown(&app).1.facts.notes.len(), 1);
    let read = reads(&mut app, at("app/src/view.rs#draw"));
    let read: serde_json::Value = serde_json::from_str(&read.text).unwrap();
    assert_eq!(read["used_by"][0]["place"], "app/src/main.rs#main");
    assert_eq!(read["uses"][0]["notes"][0], "Over a pipe");
    assert_eq!(read["notes"][0], "Runs each frame");

    // The user takes one back.
    send(&mut app, MapMsg::Unsay(id, draw, Some(Place::outside("Sentry")), "Reports errors".into()));
    settle_after_a_change(&mut app);
    assert_eq!(shown(&app).1.said.len(), 2);
}

#[test]
fn the_shortcut_shows_the_map_and_hides_it() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    let (id, _) = shown(&app);
    let _ = app.update(Message::Shortcut(crate::keymap::Action::CodeMap));
    assert!(app.shown_map().is_none(), "the terminals are back");
    let _ = app.update(Message::Shortcut(crate::keymap::Action::CodeMap));
    assert_eq!(shown(&app).0, id, "the same map");
    let _ = app.update(Message::Editor(EditorMsg::Close(id)));
    assert!(app.doc(id).is_none());
}

#[test]
fn a_click_picks_a_part_and_a_double_click_goes_into_it() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    // Clicks in the middle of part `at`, or beside the map without one.
    let click = |app: &mut App, at: Option<usize>, times: usize| {
        let (id, map) = shown(app);
        let space = Size::new(900.0, 600.0);
        let picture = canvas::Map {
            scene: &map.scene,
            plan: &map.plan,
            version: map.version,
            camera: map.camera,
            picked: map.picked.as_ref(),
        };
        let spot = at.map_or(Point::new(3.0, 3.0), |at| picture.spot(at, space));
        let page = iced::widget::canvas(picture).width(iced::Length::Fill).height(iced::Length::Fill);
        let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), space, page);
        ui.point_at(spot);
        for _ in 0..times {
            let _ = ui.simulate([
                iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)),
            ]);
        }
        for did in ui.into_messages().collect::<Vec<_>>() {
            send(app, MapMsg::Did(id, did));
        }
    };
    let core = shown(&app).1.scene.blocks[1].part.clone();
    click(&mut app, Some(1), 1);
    assert_eq!(shown(&app).1.picked, Some(core.clone()));
    assert_eq!(shown(&app).1.facts.used_by.len(), 1, "main");
    click(&mut app, None, 1);
    assert_eq!(shown(&app).1.picked, None);
    click(&mut app, Some(1), 2);
    assert_eq!(shown(&app).1.scope, Some(core.scope()));
}

/// Through the whole page, as in the window: what the first click does is
/// drawn before the second.
#[test]
fn a_double_click_goes_into_a_part_whatever_the_first_click_shows() {
    use iced::advanced::renderer::Headless as _;
    use iced::mouse::{Button, Cursor, Event as Mouse, Interaction};
    use iced_test::runtime::user_interface::{Cache, State, UserInterface};
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open(dir.path());
    let size = Size::new(900.0, 600.0);
    let new = iced::Renderer::new(crate::theme::UI, 14.into(), Some("tiny-skia"));
    let mut renderer = iced_test::futures::futures::executor::block_on(new).unwrap();
    let mut cache = Cache::default();
    // Does this at a place of the page, and what comes of it.
    let mut act = |app: &mut App, at: Point, events: &[Mouse]| -> Interaction {
        let mut messages = Vec::new();
        let interaction = {
            let (id, map) = shown(app);
            let mut ui = UserInterface::build(app.view_map(id, map), size, std::mem::take(&mut cache), &mut renderer);
            let events: Vec<_> = events.iter().map(|e| iced::Event::Mouse(*e)).collect();
            let mut clipboard = iced::advanced::clipboard::Null;
            let (state, _) = ui.update(&events, Cursor::Available(at), &mut renderer, &mut clipboard, &mut messages);
            cache = ui.into_cache();
            match state {
                State::Updated { mouse_interaction, .. } => mouse_interaction,
                State::Outdated => Interaction::None,
            }
        };
        for message in messages {
            let _ = app.update(message);
        }
        interaction
    };
    // A part is where the pointer says so, below the head and left of the
    // panel.
    let spots =
        (0..50).flat_map(|row| (0..58).map(move |col| Point::new(20.0 + 10.0 * col as f32, 60.0 + 10.0 * row as f32)));
    let mut spots =
        spots.filter(|at| act(&mut app, *at, &[Mouse::CursorMoved { position: *at }]) == Interaction::Pointer);
    let spot = spots.next().expect("a part on the map");
    drop(spots);
    let press = [Mouse::ButtonPressed(Button::Left), Mouse::ButtonReleased(Button::Left)];
    act(&mut app, spot, &press);
    let picked = shown(&app).1.picked.clone().expect("the first click picks it");
    act(&mut app, spot, &press);
    assert_eq!(shown(&app).1.scope, Some(picked.scope()), "the second goes in");
}

#[test]
fn the_first_load_shows_that_it_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = app_with_a_project(dir.path(), dir.path());
    send(&mut app, MapMsg::Open);
    let says = |app: &App, what: &str| {
        let (id, map) = shown(app);
        let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), WINDOW, app.view_map(id, map));
        ui.find(what).is_ok()
    };
    assert!(says(&app, "Reading…") && shown(&app).1.first_done().is_none());

    // Some is known, and the map is there to look at meanwhile.
    settle(&mut app, Duration::from_secs(10));
    let (id, _) = shown(&app);
    let map = app.map_mut(id).unwrap();
    map.since = None;
    map.progress = Progress { known: 30, unknown: 10, total: 80 };
    assert_eq!(map.first_done(), Some(0.5));
    map.read = false;
    assert!(map.first_done().is_none());
    assert!(says(&app, "Reading…"));
    // Once it is complete, it is gone.
    let map = app.map_mut(id).unwrap();
    (map.read, map.since) = (true, Some(map.now.clone()));
    assert!(!says(&app, "Reading…") && !says(&app, "Finding out what uses what…"));
}

/// Clicks `times` on the map of the whole project, at part `part` or beside
/// all of them, and lets the app hear of it.
fn click_whole(app: &mut App, part: Option<&Part>, times: usize) {
    let (id, map) = shown(app);
    let space = Size::new(900.0, 700.0);
    let map = map.overview(id);
    let spot = part.map_or(Point::new(2.0, 2.0), |part| map.spot(map.whole.find(part).expect("on the map"), space));
    let page = iced::widget::canvas(map).width(iced::Length::Fill).height(iced::Length::Fill);
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), space, page);
    ui.point_at(spot);
    for _ in 0..times {
        let _ = ui.simulate([
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)),
            iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)),
        ]);
    }
    for did in ui.into_messages().collect::<Vec<_>>() {
        send(app, MapMsg::DidOnWhole(id, did));
    }
}

fn item(file: &str, name: &str) -> Part {
    Part::Item(Place { file: file.into(), name: name.into(), nth: 0 })
}

/// The names on the way to where one is.
fn way(app: &App) -> Vec<&str> {
    shown(app).1.way.iter().skip(1).map(|(name, _)| name.as_str()).collect()
}

#[test]
fn the_whole_project_is_shown_at_once() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (_, map) = shown(&app);
    assert!(map.is_whole);
    for (file, name) in [("app/src/main.rs", "main"), ("core/src/disk.rs", "read"), ("core/src/lib.rs", "Cart")] {
        assert!(map.overall.parts.find(&item(file, name)).is_some(), "{name}");
    }
    let (core, read) = (Part::Folder("core/src".into()), item("core/src/disk.rs", "read"));
    assert!(map.overall.parts.find(&item("core/tests/all.rs", "works")).is_none(), "not asked for");

    // A click picks it, where it is.
    click_whole(&mut app, Some(&core), 1);
    let (_, map) = shown(&app);
    assert_eq!((map.picked.as_ref(), &map.overall.goal), (Some(&core), &Goal::All));
    assert_eq!((map.facts.used_by.len(), way(&app)), (1, vec!["core"]));
    click_whole(&mut app, None, 1);
    assert!(shown(&app).1.picked.is_none() && way(&app).is_empty());

    // A double click goes to it, and once there what is in it can be told
    // apart.
    let before = shown(&app).1.overall.flights;
    click_whole(&mut app, Some(&core), 2);
    let (_, map) = shown(&app);
    assert_eq!((&map.overall.goal, map.picked.as_ref()), (&Goal::Parts(vec![core.clone()]), Some(&core)));
    assert_eq!(map.overall.flights, before + 1);
    click_whole(&mut app, Some(&read), 2);
    assert_eq!(way(&app), ["core", "disk.rs", "read"]);
    // Again, at a function one is at: its code.
    click_whole(&mut app, Some(&read), 2);
    assert!(app.shown_map().is_none() && app.shown_doc().unwrap().path.ends_with("core/src/disk.rs"));

    // Back the way one came.
    send(&mut app, MapMsg::Open);
    let back = |app: &mut App| {
        let _ = app.update(Message::BackButton { forward: false });
    };
    back(&mut app);
    assert_eq!(way(&app), ["core"]);
    back(&mut app);
    assert_eq!(shown(&app).1.overall.goal, Goal::All);
}

/// No language server tells of a call from the window to the Rust side, or
/// of an event that comes back.
#[test]
fn the_two_sides_of_a_tauri_app_are_joined_and_apart_from_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let calls = "import { invoke } from '@tauri-apps/api/core';\nimport { listen } from '@tauri-apps/api/event';\n\
                 export function open() { invoke('load_cart'); }\nexport function hear() { listen('saved', open); }\n";
    write(dir.path(), "src/cart.ts", calls);
    let answers = "#[tauri::command]\nfn load_cart(app: AppHandle) {\n    app.emit(\"saved\", ()).unwrap();\n}\n";
    write(dir.path(), "src-tauri/src/lib.rs", answers);
    write(dir.path(), "pack/main.py", "def pack():\n    pass\n");
    let mut app = open_whole(dir.path());
    let (id, map) = shown(&app);
    let load = item("src-tauri/src/lib.rs", "load_cart");
    let parts =
        ["src", "src-tauri/src", "pack"].map(|folder| map.overall.parts.find(&Part::Folder(folder.into())).unwrap());
    let arrows: Vec<(usize, usize)> = map.overall.main.iter().map(|arrow| (arrow.from, arrow.to)).collect();
    assert!(arrows.contains(&(parts[0], parts[1])) && arrows.contains(&(parts[1], parts[0])), "{arrows:?}");
    assert!(map.overall.main.iter().all(|arrow| !arrow.uses.is_guess()));
    let isle = |at: usize| map.overall.parts.nodes[at].isle;
    assert!(isle(parts[0]) == isle(parts[1]) && isle(parts[1]) != isle(parts[2]));

    send(&mut app, MapMsg::Go(id, load.scope()));
    let facts = &shown(&app).1.facts;
    let names = |ties: &[Tie]| ties.iter().map(|tie| tie.place.name.to_string()).collect::<Vec<_>>();
    assert_eq!((names(&facts.used_by), names(&facts.uses)), (vec!["open".into()], vec!["hear".into()]));

    // The window calls something else now.
    write(dir.path(), "src/cart.ts", &calls.replace("load_cart", "load_list"));
    settle_after_a_change(&mut app);
    assert!(shown(&app).1.facts.used_by.iter().all(|tie| tie.change == Some(Change::Removed)));
}

/// Which of these folders belong together, each by the first of those.
fn isles<const N: usize>(app: &App, folders: [&'static str; N]) -> [&'static str; N] {
    let parts = &shown(app).1.overall.parts;
    let isle = |folder: &str| parts.nodes[parts.find(&Part::Folder(folder.into())).expect(folder)].isle;
    folders.map(|folder| *folders.iter().find(|first| isle(first) == isle(folder)).unwrap())
}

/// With no server for a language, it isn't known what uses what: folders that
/// may well have to do with each other don't look as if they didn't.
#[test]
fn folders_are_not_set_apart_for_want_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["cart", "user"] {
        let text = format!("package {name}\n\ntype Item struct{{ n int }}\n\nfunc New() Item {{ return Item{{}} }}\n");
        write(dir.path(), &format!("{name}/{name}.go"), &text);
    }
    let uses =
        "package main\n\nfunc main() { show(cart.New(), user.New()) }\n\nfunc show(c cart.Item, u user.Item) {}\n";
    write(dir.path(), "app/main.go", uses);
    write(dir.path(), "pack/pack.go", "package pack\n\nfunc pack() { pack() }\n");
    let mut app = open_whole(dir.path());
    let folders = ["app", "cart", "user", "pack"];
    assert_eq!(isles(&app, folders), ["app", "app", "app", "pack"]);

    // Nor once one of them was read again.
    write(dir.path(), "app/main.go", &format!("{uses}\nfunc more() {{}}\n"));
    settle_after_a_change(&mut app);
    assert_eq!(isles(&app, folders), ["app", "app", "app", "pack"]);
}

/// Nor do scripts with no server look as if they were one program, for what
/// any of them has: a `main`, the same libraries, and tests.
#[test]
fn scripts_are_set_apart_without_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let script = "import argparse\nimport numpy as np\n\ndef load(path):\n    return np.load(path)\n\n\
                  def main() -> None:\n    load(argparse.ArgumentParser().parse_args().path)\n\n\
                  if __name__ == '__main__':\n    main()\n";
    for folder in ["pack", "splash", "strip"] {
        write(dir.path(), &format!("{folder}/main.py"), script);
    }
    write(dir.path(), "tests/test_all.py", "def test_it():\n    load('a')\n    main()\n");
    let mut app = open_whole(dir.path());
    let folders = ["pack", "splash", "strip"];
    assert_eq!(isles(&app, folders), folders);
    // With the test shown, it may be of any of them.
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Tests(id, true));
    assert_eq!(isles(&app, folders), ["pack"; 3]);
}

/// A folder written while the map is open goes where it belongs, though the
/// map is drawn before its server says what uses it.
#[test]
fn a_new_folder_has_a_place_for_now_until_all_is_known() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    write(dir.path(), "net/src/lib.rs", "pub fn fetch() {}\n");
    write(dir.path(), "app/src/view.rs", "pub fn draw() {\n    fetch();\n}\n");
    // Both read, and nothing asked yet.
    let map = app.map_mut(id).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while map.links.is_done() {
        assert!(Instant::now() < until, "they were never read");
        let Ok(batch) = map.batches.try_recv() else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        map.links.update(batch.read, &batch.gone, &mut Hub::default());
    }
    let before = map.overall.nest.clone();
    map.now = Arc::new(Graph::of(map.links.files(), &map.said, &map.now));
    map.look(false);
    let net = Part::Folder("net/src".into());
    assert!(map.overall.parts.find(&net).is_some() && map.overall.nest.is_as_kept_in(&before));
    settle(&mut app, Duration::from_secs(10));
    assert!(!shown(&app).1.overall.nest.is_as_kept_in(&before), "now it has a place to keep");
}

#[test]
fn both_ways_to_look_at_it_stay_at_what_is_picked() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    let load = item("core/src/lib.rs", "load");
    click_whole(&mut app, Some(&Part::File("core/src/lib.rs".into())), 1);
    send(&mut app, MapMsg::ShowWhole(id, false));
    assert_eq!(shown(&app).1.scope, Some(Scope::File("core/src/lib.rs".into())));
    send(&mut app, MapMsg::Go(id, load.scope()));
    send(&mut app, MapMsg::ShowWhole(id, true));
    let (_, map) = shown(&app);
    assert_eq!((map.picked.as_ref(), &map.overall.goal), (Some(&load), &Goal::Parts(vec![load.clone()])));
    // The function by itself, and back.
    send(&mut app, MapMsg::Focus(id, load.scope()));
    assert!(!shown(&app).1.is_whole);
    assert_eq!(seen(&app).0, ["load", "(main)", "(read)"]);
    assert!(app.map_back() && shown(&app).1.is_whole);
    // The project's name leads to all of it.
    let top = shown(&app).1.way[0].1.clone();
    send(&mut app, MapMsg::Go(id, top));
    let (_, map) = shown(&app);
    assert!(map.is_whole && map.picked.is_none() && map.overall.goal == Goal::All);
}

#[test]
fn things_are_found_by_name() {
    use iced::keyboard::{Key, Modifiers, key::Code, key::Named, key::Physical};
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    let names = |app: &App| -> Vec<String> {
        let name = |part: &Part| part_name(part);
        shown(app).1.found.iter().map(name).collect()
    };
    send(&mut app, MapMsg::Query(id, "a".into()));
    assert!(shown(&app).1.found_at.len() > 3, "lit up as one types");
    send(&mut app, MapMsg::Query(id, "core r".into()));
    assert_eq!(names(&app), ["core", "read", "lib.rs", "disk.rs", "Cart"]);
    let (_, map) = shown(&app);
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), WINDOW, app.view_map(id, map));
    assert!(ui.find("Found").is_ok() && ui.find("disk.rs").is_ok());
    drop(ui);

    // Enter goes from one to the next, and round.
    send(&mut app, MapMsg::NextFound(id, false));
    assert_eq!(way(&app), ["core"]);
    let key = |app: &mut App, mods: Modifiers| app.map_key(&Key::Named(Named::F3), Physical::Code(Code::F3), mods);
    assert!(key(&mut app, Modifiers::empty()).is_some());
    assert_eq!(way(&app), ["core", "disk.rs", "read"]);
    assert!(key(&mut app, Modifiers::SHIFT).is_some() && key(&mut app, Modifiers::SHIFT).is_some());
    assert_eq!(way(&app), ["core", "lib.rs", "Cart"], "before the first is the last");

    // With one part at a time, they lead to its own page.
    send(&mut app, MapMsg::ShowWhole(id, false));
    assert_eq!(shown(&app).1.found.len(), 5, "still looked for");
    send(&mut app, MapMsg::NextFound(id, false));
    assert_eq!(shown(&app).1.scope, Some(Scope::Folder("core/src".into())));
    send(&mut app, MapMsg::ShowWhole(id, true));

    // Escape lets go of what is picked, then of what is looked for.
    let _ = app.update(Message::Escape);
    assert!(shown(&app).1.picked.is_none() && !shown(&app).1.query.is_empty());
    let _ = app.update(Message::Escape);
    assert!(shown(&app).1.query.is_empty() && shown(&app).1.found_at.is_empty());
    assert!(!app.map_escape(), "nothing is left to let go of");

    // What is new is found as it comes.
    send(&mut app, MapMsg::Query(id, "fetch".into()));
    assert!(names(&app).is_empty());
    write(dir.path(), "net/src/lib.rs", "pub fn fetch() {\n    load();\n}\n");
    settle_after_a_change(&mut app);
    assert_eq!(names(&app), ["fetch"]);
}

fn part_name(part: &Part) -> String {
    match part {
        Part::Folder(path) | Part::File(path) => {
            path.strip_suffix("/src").unwrap_or(path).rsplit('/').next().unwrap().to_owned()
        }
        Part::Item(place) | Part::Outside(place) => place.name.to_string(),
    }
}

#[test]
fn the_map_takes_the_shape_of_its_space_unless_one_is_looking_around() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    let shape = |app: &App| {
        let size = shown(app).1.overall.nest.size;
        size.width / size.height
    };
    send(&mut app, MapMsg::DidOnWhole(id, whole::Did::Shaped(0.7)));
    assert!((shape(&app) - 0.7).abs() < 0.01);
    click_whole(&mut app, Some(&Part::Folder("core/src".into())), 2);
    send(&mut app, MapMsg::DidOnWhole(id, whole::Did::Shaped(2.0)));
    write(dir.path(), "app/src/view.rs", "pub fn draw() {\n    read();\n}\n");
    settle_after_a_change(&mut app);
    assert!((shape(&app) - 0.7).abs() < 0.01, "it doesn't move under one's eyes");
    let change = |app: &App, part: &Part| {
        let whole = &shown(app).1.overall.parts;
        whole.nodes[whole.find(part).unwrap()].block.change
    };
    assert_eq!(change(&app, &item("app/src/view.rs", "draw")), Some(Change::Changed));
    let top = shown(&app).1.way[0].1.clone();
    send(&mut app, MapMsg::Go(id, top));
    assert!((shape(&app) - 2.0).abs() < 0.01, "once one is back");
}

/// What an agent is told that shows these places, `(place, note)`, in the
/// session on screen.
fn shows(app: &mut App, root: &Path, title: &str, places: &[(&str, &str)]) -> termroost_core::mcp::ToolResult {
    let stop = |(place, note): &(&str, &str)| termroost_core::mcp::Stop {
        place: root.join(place).to_string_lossy().into_owned(),
        note: Some((*note).to_owned()).filter(|note| !note.is_empty()),
    };
    let stops: Vec<_> = places.iter().map(stop).collect();
    let tool = termroost_core::mcp::Tool::ShowOnCodeMap { title: title.into(), stops: stops.clone() };
    let (call, answered) = termroost_core::mcp::Call::new(tool, Vec::new());
    let tab = app.active_tab_id().unwrap();
    // As the thread does that `agent_shows` starts.
    let located = Located::of(call, tab, title.into(), stops, None, root);
    send(app, MapMsg::Located(Box::new(located)));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(answer) = answered.try_recv() {
            return answer;
        }
        assert!(Instant::now() < until, "the agent never heard");
        step(app);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_agent_shows_where_something_happens() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    shop(dir.path());
    // The map isn't open yet.
    let mut app = app_with_a_project(dir.path(), dir.path());
    assert!(app.shown_map().is_none());
    let places = [
        ("app/src/main.rs#main", "The program starts."),
        ("core/src/lib.rs#load", "It asks for the cart."),
        ("app/src/view.rs#draw", ""),
    ];
    let told = shows(&mut app, dir.path(), "How a cart loads", &places);
    assert!(!told.is_error && told.text.starts_with("Showing 3 places on the code map"), "{told:?}");
    settle(&mut app, Duration::from_secs(10));
    let (id, map) = shown(&app);
    let joined: Vec<bool> = map.stops.iter().map(|stop| stop.joined).collect();
    assert_eq!(joined, [true, false, false], "`main` calls `load`, which has nothing to do with `draw`");
    assert!(matches!(&map.overall.goal, Goal::Parts(parts) if parts.len() == 3));
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), WINDOW, app.view_map(id, map));
    for text in ["How a cart loads", "Shown by an agent", "It asks for the cart.", "Start"] {
        assert!(ui.find(text).is_ok(), "{text}");
    }
    drop(ui);

    // From one to the next.
    let at = |app: &App| shown(app).1.trail.as_ref().unwrap().at;
    send(&mut app, MapMsg::Step(id, Some(0)));
    send(&mut app, MapMsg::Step(id, Some(1)));
    assert_eq!(at(&app), Some(1));
    assert_eq!(shown(&app).1.overall.goal, Goal::Parts(vec![item("core/src/lib.rs", "load")]));
    send(&mut app, MapMsg::Step(id, Some(7)));
    assert_eq!(at(&app), Some(1), "there is none");
    assert!(app.map_back());
    assert_eq!(at(&app), Some(0));
    // A closer look at one, and back to the list.
    send(&mut app, MapMsg::Go(id, item("core/src/lib.rs", "load").scope()));
    assert_eq!(shown(&app).1.facts.used_by.len(), 1);
    let _ = app.update(Message::Escape);
    assert!(shown(&app).1.picked.is_none() && shown(&app).1.trail.is_some());

    // Others take their place, also where the code doesn't join them: that
    // is said.
    let told = shows(&mut app, dir.path(), "Drawing", &[("app/src/view.rs", ""), ("core", "")]);
    assert!(told.text.contains("Nothing in the code joins these directly"), "{told:?}");
    assert!(told.text.contains("app/src/view.rs and core"), "{told:?}");
    assert_eq!(shown(&app).1.stops.len(), 2);
    // One that is there for tests brings those with it.
    let told = shows(&mut app, dir.path(), "Tests", &[("core/tests/all.rs#works", "")]);
    assert!(told.text.starts_with("Showing 1 place "), "{told:?}");
    assert!(shown(&app).1.options.tests && shown(&app).1.stops[0].node.is_some());
    // The place goes with its code.
    std::fs::remove_file(dir.path().join("core/tests/all.rs")).unwrap();
    settle_after_a_change(&mut app);
    send(&mut app, MapMsg::ClearChanges(id));
    assert_eq!(shown(&app).1.stops[0].node, None);
    send(&mut app, MapMsg::EndTrail(id));
    assert!(shown(&app).1.trail.is_none() && shown(&app).1.stops.is_empty());

    let wrong = shows(&mut app, dir.path(), "x", &[("core/src/lib.rs#save", "")]);
    assert!(wrong.is_error && wrong.text.contains("no function or type save"), "{wrong:?}");
    assert!(shown(&app).1.trail.is_none());
}

#[test]
fn the_top_of_a_file_is_the_file_on_the_whole_map() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "shop.py", "def load():\n    pass\n");
    write(dir.path(), "run.py", "load()\n");
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Go(id, item("shop.py", "load").scope()));
    let user = shown(&app).1.facts.used_by[0].place.clone();
    assert!(user.is_top());
    send(&mut app, MapMsg::Go(id, Scope::Item(user.clone())));
    let run = Part::File("run.py".into());
    let (_, map) = shown(&app);
    assert_eq!((map.picked.as_ref(), &map.overall.goal), (Some(&run), &Goal::Parts(vec![run.clone()])));
    assert!(matches!(map.overall.aim(), Aim::At(_)));
    // And from its own page.
    send(&mut app, MapMsg::Focus(id, Scope::Item(user)));
    send(&mut app, MapMsg::ShowWhole(id, true));
    assert_eq!(shown(&app).1.picked, Some(run));
}

#[test]
fn what_one_looks_at_stays_in_sight_as_tests_are_shown() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let many: String = (0..80).map(|i| format!("#[test]\nfn works_{i}() {{}}\n")).collect();
    write(dir.path(), "app/tests/all.rs", &many);
    let mut app = open_whole(dir.path());
    let (id, map) = shown(&app);
    let lib = Part::File("core/src/lib.rs".into());
    let place = |map: &MapDoc| map.overall.nest.places[map.overall.parts.find(&lib).unwrap()];
    let before = place(map);
    send(&mut app, MapMsg::DidOnWhole(id, whole::Did::Looked(Aim::Free(Look::at(before, WINDOW)))));
    send(&mut app, MapMsg::Tests(id, true));
    let (_, map) = shown(&app);
    assert_ne!(place(map), before, "there is more to make room for");
    let Goal::Free(look) = &map.overall.goal else { panic!("{:?}", map.overall.goal) };
    assert!(look.middle().distance(place(map).center()) < 1.0, "{look:?} is not at {:?}", place(map));
}

#[test]
fn it_is_arranged_by_what_is_known_once_one_is_back() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    let core = Part::Folder("core/src".into());
    let waits = |app: &App| shown(app).1.overall.is_unsettled;
    // By the mouse's back button, by Escape, and by letting go of a part.
    click_whole(&mut app, Some(&core), 2);
    app.map_mut(id).unwrap().overall.is_unsettled = true;
    app.map_mut(id).unwrap().look(false);
    assert!(waits(&app), "not while one is looking around");
    assert!(app.map_back() && !waits(&app));
    for escape in [true, false] {
        click_whole(&mut app, Some(&core), 1);
        app.map_mut(id).unwrap().overall.is_unsettled = true;
        let _ = if escape { app.update(Message::Escape) } else { app.update(Message::Map(MapMsg::Unpick(id))) };
        assert!(!waits(&app));
    }
}

#[test]
fn escape_is_first_for_a_name_being_typed() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    send(&mut app, MapMsg::Query(id, "load".into()));
    let tab = app.active_tab_id().unwrap();
    let _ = app.update(Message::StartRename(crate::app::RenameTarget::Tab(tab)));
    assert!(app.rename.is_some());
    let _ = app.update(Message::Escape);
    assert!(app.rename.is_none() && shown(&app).1.query == "load");
    let _ = app.update(Message::Escape);
    assert!(shown(&app).1.query.is_empty());
}

#[test]
fn the_next_thing_found_is_never_the_same_again() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "cart.rs", "pub struct Cart;\nimpl Cart {\n    pub fn total(&self) {}\n}\n");
    write(dir.path(), "main.rs", "fn main() {\n    total();\n}\n");
    let mut app = open(dir.path());
    let (id, _) = shown(&app);
    let cart = Scope::File("cart.rs".into());
    send(&mut app, MapMsg::Go(id, cart.clone()));
    send(&mut app, MapMsg::Query(id, "cart".into()));
    let found = &shown(&app).1.found;
    let file = found.iter().position(|part| part.scope() == cart).expect("the file");
    // What comes before it is picked in it.
    let before = found[file.checked_sub(1).expect("the type fits as well")].clone();
    assert!(found.len() == 3 && matches!(before, Part::Item(_)), "{found:?}");
    send(&mut app, MapMsg::Did(id, Did::Picked(Some(before))));
    send(&mut app, MapMsg::NextFound(id, false));
    assert!(shown(&app).1.picked.is_none() && shown(&app).1.scope.as_ref() == Some(&cart));
    send(&mut app, MapMsg::NextFound(id, false));
    assert_ne!(shown(&app).1.scope, Some(cart), "on to the next");
}

#[test]
fn an_agent_hears_the_truth_of_what_it_shows() {
    use termroost_core::code_map::graph::Uses;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    shop(dir.path());
    write(dir.path(), "examples/one.rs", "fn one() {}\n");
    write(dir.path(), "docs/map.md", "# The map\n");
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);

    // A folder the map has nothing of isn't shown; one of examples is.
    let none = shows(&mut app, dir.path(), "Docs", &[("docs", "")]);
    assert!(none.is_error && none.text.starts_with("None of it is on the map: docs."), "{none:?}");
    let told = shows(&mut app, dir.path(), "Examples", &[("examples", "")]);
    assert!(!told.is_error, "{told:?}");
    assert!(shown(&app).1.options.tests && shown(&app).1.stops[0].node.is_some());
    send(&mut app, MapMsg::Tests(id, false));

    // A use that only names a type joins the two, though it isn't drawn.
    let ends = [("app/src/view.rs", "draw"), ("core/src/lib.rs", "Cart")];
    let place = |(file, name): (&str, &str)| Place { file: file.into(), name: name.into(), nth: 0 };
    let map = app.map_mut(id).unwrap();
    let key = (place(ends[0]), place(ends[1]));
    Arc::make_mut(&mut map.now).uses.insert(key.clone(), Uses { types: 1, ..Uses::default() });
    assert!(!map.options.types);
    let told = shows(&mut app, dir.path(), "x", &[("app/src/view.rs#draw", ""), ("core/src/lib.rs#Cart", "")]);
    assert!(shown(&app).1.stops[0].joined && !told.text.contains("Nothing in the code joins"), "{told:?}");
    // One that is gone, though it is still drawn, doesn't.
    let map = app.map_mut(id).unwrap();
    map.since = Some(map.now.clone());
    Arc::make_mut(&mut map.now).uses.remove(&key);
    map.options.types = true;
    map.look(false);
    let gone = map.overall.parts.uses.iter().filter(|arrow| arrow.change == Some(Change::Removed)).count();
    assert!(gone == 1 && !map.stops[0].joined);
}

#[test]
fn an_agent_is_not_told_something_is_missing_before_the_map_could_have_it() {
    let dir = tempfile::tempdir().unwrap();
    shop(dir.path());
    let mut app = open_whole(dir.path());
    let (id, _) = shown(&app);
    let asked = Instant::now();
    let tool = termroost_core::mcp::Tool::ListProjects;
    let (call, answered) = termroost_core::mcp::Call::new(tool, Vec::new());
    let map = app.map_mut(id).unwrap();
    // It was read, and waits to be drawn: while a project is first mapped,
    // that isn't done at once.
    let looked = asked + Duration::from_millis(1);
    let find = Asked::Find("fetch".into());
    map.readers.push(Reader { call, asked: find, since: asked, look: 1, looked: Some(looked) });
    (map.stale, map.drawn_of) = (true, Some(asked));
    app.answer_readers(id);
    assert!(answered.try_recv().is_err(), "what is drawn is from before");
    app.map_mut(id).unwrap().drawn_of = Some(looked);
    app.answer_readers(id);
    assert!(answered.try_recv().is_ok());
}

#[test]
fn an_agent_searches_the_map() {
    use termroost_core::mcp::Tool;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    shop(&root);
    let mut app = app_with_a_project(dir.path(), &root);
    let search = |query: &str| Tool::SearchCodeMap { path: root.clone(), query: query.into() };
    let refused = call(&mut app, search("load"));
    assert!(refused.is_error && refused.text.contains("show_on_code_map opens it too"), "{refused:?}");
    send(&mut app, MapMsg::Open);
    settle(&mut app, Duration::from_secs(10));
    let told = asks(&mut app, search("load"));
    let told: serde_json::Value = serde_json::from_str(&told.text).unwrap();
    let found = &told["found"][0];
    let file = root.join("core").join("src").join("lib.rs");
    assert_eq!(found["place"], file.to_string_lossy().into_owned() + "#load");
    assert_eq!((&found["kind"], &found["line"]), (&json!("function"), &json!(1)));
    assert_eq!((&found["used_by"], &found["uses"]), (&json!(2), &json!(1)), "with the test");
    assert!(told["found"].as_array().unwrap().len() == 1 && told.get("more").is_none());
    let none = asks(&mut app, search("nothing like it"));
    assert!(!none.is_error && none.text.contains("\"found\": []"), "{none:?}");
}

/// Pictures of a real project's map, with its real servers: run by hand,
/// with `TR_SHOT_DIR` naming where they go and `TR_MAP_ROOT` the project.
#[test]
fn pictures_of_a_real_project() {
    let (Ok(out), Ok(root)) = (std::env::var("TR_SHOT_DIR"), std::env::var("TR_MAP_ROOT")) else { return };
    let (out, root) = (PathBuf::from(out), PathBuf::from(root));
    let data = tempfile::tempdir().unwrap();
    let mut app = app_with_a_project(data.path(), &root);
    app.lsp.hub = Hub::new();
    send(&mut app, MapMsg::Open);
    let start = Instant::now();
    settle(&mut app, Duration::from_secs(600));
    println!("complete after {:?}: {:?}", start.elapsed(), shown(&app).1.progress);
    let (id, _) = shown(&app);
    // The map takes the shape of the space the window has for it.
    let mut ui = iced_test::Simulator::with_size(iced::Settings::default(), WINDOW, app.view());
    let _ = ui.simulate([iced::Event::Window(iced::window::Event::RedrawRequested(Instant::now()))]);
    for message in ui.into_messages().collect::<Vec<_>>() {
        let _ = app.update(message);
    }
    let shot = |app: &App, name: &str| {
        let fonts = crate::theme::FONTS.iter().map(|f| (*f).into()).collect();
        let settings = iced::Settings { fonts, ..iced::Settings::default() };
        let start = Instant::now();
        let mut ui = iced_test::Simulator::with_size(settings, WINDOW, app.view());
        let picture = ui.snapshot(&app.theme()).unwrap();
        assert!(picture.matches_image(out.join(name)).unwrap());
        println!("{name}: drawn in {:?}", start.elapsed());
    };
    shot(&app, "whole");
    send(&mut app, MapMsg::ShowWhole(id, false));
    let scopes = std::env::var("TR_MAP_SCOPES").unwrap_or_default();
    for (at, scope) in scopes.split(';').filter(|s| !s.is_empty()).enumerate() {
        let (scope, pick) = scope.split_once('@').map_or((scope, None), |(scope, pick)| (scope, Some(pick)));
        let scope = match scope.split_once('#') {
            Some((file, name)) => Scope::Item(Place { file: file.into(), name: name.into(), nth: 0 }),
            None if scope.rsplit('/').next().is_some_and(|name| name.contains('.')) => Scope::File(scope.into()),
            None => Scope::Folder(scope.into()),
        };
        send(&mut app, MapMsg::Go(id, scope));
        let part = shown(&app).1.scene.blocks.iter().find(|b| Some(b.label.as_str()) == pick).map(|b| b.part.clone());
        send(&mut app, MapMsg::Did(id, Did::Picked(part)));
        shot(&app, &format!("scope{at}"));
    }
    // With `TR_MAP_COMMIT`, what that commit changed.
    if let Ok(commit) = std::env::var("TR_MAP_COMMIT") {
        let log = shown(&app).1.repo.as_ref().unwrap().log(false, 300).unwrap();
        let commit = log.into_iter().find(|c| c.id.starts_with(&commit)).expect("a commit of the log");
        send(&mut app, MapMsg::Go(id, Scope::Folder("".into())));
        let start = Instant::now();
        send(&mut app, MapMsg::Compare(id, Some(Against::Only(commit))));
        settle(&mut app, Duration::from_secs(60));
        println!("commit read in {:?}", start.elapsed());
        shot(&app, "commit");
        for (at, scope) in std::env::var("TR_MAP_IN").unwrap_or_default().split(';').enumerate() {
            send(&mut app, MapMsg::Go(id, Scope::Folder(scope.into())));
            shot(&app, &format!("commit-in{at}"));
        }
        let commits = shown(&app).1.repo.as_ref().unwrap().log(false, 100);
        let _ = app.update(Message::Map(MapMsg::Commits(id, true)));
        send(&mut app, MapMsg::CommitsRead(id, commits));
        shot(&app, "commits");
    }
    app.lsp.hub.shutdown();
}
