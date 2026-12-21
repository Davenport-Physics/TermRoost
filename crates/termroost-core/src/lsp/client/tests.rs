use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;

/// A Rust project in a folder of its own, with one file.
struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
}

fn project(text: &str) -> Project {
    let dir = tempfile::tempdir().unwrap();
    // The folder as the system spells it, which is how servers name it.
    let root = dir.path().canonicalize().unwrap();
    let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
        .unwrap();
    let file = root.join("src").join("main.rs");
    std::fs::write(&file, text).unwrap();
    Project { _dir: dir, root, file }
}

fn nothing_installed() -> BTreeMap<&'static str, crate::lsp::Server> {
    BTreeMap::new()
}

/// A hub with a server for `project` that is no process: what the hub
/// sends it comes out of the receiver.
fn hub_with_fake(project: &Project) -> (Hub, ServerId, Receiver<Value>) {
    let mut hub = Hub::with(nothing_installed);
    let id = ServerId(1);
    let (server, sent) = Server::fake(id, "rust-analyzer", &project.root);
    hub.next_server = 1;
    hub.started(server, None);
    (hub, id, sent)
}

fn from(server: ServerId, message: Value) -> Incoming {
    Incoming { server, what: Received::Message(message) }
}

/// The next thing sent to a server, which must be `method`: its params.
fn sent(to: &Receiver<Value>, method: &str) -> Value {
    let message = to.try_recv().unwrap_or_else(|_| panic!("nothing sent, expected {method}"));
    assert_eq!(message["method"], method, "{message}");
    message["params"].clone()
}

fn nothing_sent(to: &Receiver<Value>) {
    if let Ok(message) = to.try_recv() {
        panic!("sent {message}");
    }
}

/// Answers the server's first question (how it works) with `capabilities`.
fn make_ready(hub: &mut Hub, id: ServerId, to: &Receiver<Value>, capabilities: Value) {
    let asked = sent(to, "initialize");
    assert_eq!(asked["capabilities"]["general"]["positionEncodings"], json!(["utf-8", "utf-16"]));
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 1, "result": { "capabilities": capabilities } })));
    assert_eq!(events, [Event::Changed]);
    sent(to, "initialized");
    sent(to, "workspace/didChangeConfiguration");
}

fn range(from: (u32, u32), to: (u32, u32)) -> Value {
    json!({ "start": { "line": from.0, "character": from.1 }, "end": { "line": to.0, "character": to.1 } })
}

#[test]
fn a_tailwind_file_tracks_both_servers_through_open_edit_and_close() {
    let p = project("");
    let path = p.root.join("index.html");
    std::fs::write(p.root.join("tailwind.config.js"), "").unwrap();
    let mut hub = Hub::idle();
    let html = ServerId(1);
    let tailwind = ServerId(2);
    let (primary, html_messages) = Server::fake(html, "html", &p.root);
    let (classes, class_messages) = Server::fake(tailwind, "tailwind", &p.root);
    hub.started(primary, None);
    hub.started(classes, None);
    hub.open(&path, "<div".into());
    for (id, messages) in [(html, &html_messages), (tailwind, &class_messages)] {
        make_ready(&mut hub, id, messages, json!({"completionProvider": {}}));
        assert_eq!(sent(messages, "textDocument/didOpen")["textDocument"]["languageId"], "html");
    }
    let typed = "<div class=\"";
    hub.change(&path, typed.into());
    for messages in [&html_messages, &class_messages] {
        assert_eq!(sent(messages, "textDocument/didChange")["contentChanges"][0]["text"], typed);
    }
    let at = (0, typed.len());
    hub.secondary_completion(&path, at, None).unwrap();
    sent(&class_messages, "textDocument/completion");
    nothing_sent(&html_messages);
    hub.request(&path, Request::Completion { at, typed: None }).unwrap();
    sent(&html_messages, "textDocument/completion");
    hub.close(&path);
    for messages in [&html_messages, &class_messages] {
        assert_eq!(sent(messages, "textDocument/didClose")["textDocument"]["uri"], uri::from_path(&path));
    }
    assert!(hub.servers.iter().all(|server| server.idle_since.is_some()));
}

#[test]
fn completions_use_server_triggers_positions_defaults_and_edits() {
    let p = project("/*😀*/ use tracing::");
    let (mut hub, id, to) = hub_with_fake(&p);
    make_ready(&mut hub, id, &to, json!({ "completionProvider": { "triggerCharacters": [":"] } }));
    let text = std::fs::read_to_string(&p.file).unwrap();
    hub.open(&p.file, text.clone());
    sent(&to, "textDocument/didOpen");
    for (typed, kind) in [(Some(':'), 2), (Some('i'), 1), (None, 1)] {
        let req = hub.request(&p.file, Request::Completion { at: (0, text.len()), typed }).unwrap();
        let message = to.try_recv().unwrap();
        assert_eq!(message["method"], "textDocument/completion");
        let params = &message["params"];
        assert_eq!(params["position"]["character"], text.encode_utf16().count());
        assert_eq!(params["context"]["triggerKind"], kind);
        assert_eq!(params["context"].get("triggerCharacter").is_some(), kind == 2);
        let caret = text.encode_utf16().count() as u32;
        let span = range((0, caret), (0, caret));
        let item = json!({
            "label":"info!", "filterText":"info", "sortText":"001", "textEditText":"info",
            "additionalTextEdits":[{"range":range((0,0), (0,0)), "newText":"// log\n"}]
        });
        let result = json!({"items":[item], "itemDefaults":{"editRange":{"insert":span,"replace":span}}});
        let events = hub.handle(from(id, json!({"id":message["id"], "result":result})));
        let [Event::Answered { id, answer: Ok(Answer::Completion(items, Encoding::Utf16)) }] = &events[..] else {
            panic!("{events:?}")
        };
        assert_eq!(*id, req);
        let [item] = &items[..] else { panic!("{items:?}") };
        assert_eq!(item.range, Range::of(&span));
        assert_eq!(item.new_text, "info");
        assert_eq!(item.additional_edits[0].new_text, "// log\n");
    }
    let items = completion::items(&json!([
        {"label":"info"}, {"label":"warn!", "insertText":"warn"},
        {"label":"error", "textEdit":{"range":range((0,1),(0,2)), "newText":"error"}},
        {"label":"snippet", "insertTextFormat":2, "insertText":"${1:symbol}"}
    ]));
    assert_eq!(items.iter().map(|i| i.new_text.as_str()).collect::<Vec<_>>(), ["info", "warn", "error", "${1:symbol}"]);
    assert!(items[3].snippet);
    assert!(completion::items(&Value::Null).is_empty());
}

#[test]
fn a_file_is_opened_changed_and_closed_in_its_server() {
    let p = project("fn main() {}\n");
    let (mut hub, id, to) = hub_with_fake(&p);
    assert_eq!(hub.status(&p.file), Status::None, "not open");

    // Opened while the server starts: it hears of the file once it is ready.
    hub.open(&p.file, "fn main() {}\n".into());
    assert_eq!(hub.status(&p.file), Status::Starting("rust-analyzer"));
    assert_eq!(hub.request(&p.file, Request::Hover((0, 3))), Err(Refused::Starting("rust-analyzer")));
    make_ready(&mut hub, id, &to, json!({ "textDocumentSync": { "openClose": true, "change": 1, "save": {} } }));
    let opened = sent(&to, "textDocument/didOpen");
    assert_eq!(opened["textDocument"]["uri"], uri::from_path(&p.file));
    assert_eq!(opened["textDocument"]["languageId"], "rust");
    assert_eq!(opened["textDocument"]["version"], 1);
    assert_eq!(opened["textDocument"]["text"], "fn main() {}\n");
    assert_eq!(hub.status(&p.file), Status::Ready("rust-analyzer"));

    hub.change(&p.file, "fn main() { }\n".into());
    let changed = sent(&to, "textDocument/didChange");
    assert_eq!(changed["textDocument"]["version"], 2);
    assert_eq!(changed["contentChanges"], json!([{ "text": "fn main() { }\n" }]));
    hub.change(&p.file, "fn main() { }\n".into());
    hub.open(&p.file, "fn main() { }\n".into());
    nothing_sent(&to);

    hub.saved(&p.file);
    assert_eq!(sent(&to, "textDocument/didSave")["textDocument"]["uri"], uri::from_path(&p.file));

    hub.close(&p.file);
    sent(&to, "textDocument/didClose");
    assert_eq!(hub.status(&p.file), Status::None);
    assert!(hub.servers[0].idle_since.is_some(), "kept for a while, for the next file of the project");
    // A file of the same project goes to the same server.
    let other = p.root.join("src").join("lib.rs");
    hub.open(&other, String::new());
    sent(&to, "textDocument/didOpen");
    assert!(hub.servers[0].idle_since.is_none());
    assert_eq!(hub.servers.len(), 1);
}

#[test]
fn files_without_a_server_are_left_alone() {
    let p = project("");
    let mut hub = Hub::with(nothing_installed);
    hub.open(&p.file, String::new());
    assert_eq!(hub.status(&p.file), Status::NotInstalled(Package::Rust));
    assert_eq!(hub.missing(&p.file), Some(Package::Rust));
    assert_eq!(hub.request(&p.file, Request::Hover((0, 0))), Err(Refused::NotInstalled(Package::Rust)));
    let notes = p.root.join("notes.txt");
    hub.open(&notes, "x".into());
    assert_eq!(hub.status(&notes), Status::None);
    assert_eq!(hub.request(&notes, Request::Hover((0, 0))), Err(Refused::NotServed));
    assert!(!hub.is_running());
}

#[test]
fn places_are_counted_as_the_server_counts() {
    let text = "let é = wörld;\n";
    let p = project(text);
    let (mut hub, id, to) = hub_with_fake(&p);
    hub.open(&p.file, text.into());
    // This one counts in UTF-16, as servers do unless they say otherwise.
    make_ready(&mut hub, id, &to, json!({ "definitionProvider": true, "hoverProvider": true }));
    sent(&to, "textDocument/didOpen");

    // The byte after "let é = w" is the 9th character.
    let asked = hub.request(&p.file, Request::Definition((0, 10))).unwrap();
    let params = sent(&to, "textDocument/definition");
    assert_eq!(params["position"], json!({ "line": 0, "character": 9 }));
    let place = json!({ "uri": uri::from_path(&p.file), "range": range((0, 4), (0, 5)) });
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 2, "result": [place] })));
    let there = Location {
        path: p.file.clone(),
        range: Range { start: Pos { line: 0, character: 4 }, end: Pos { line: 0, character: 5 } },
        encoding: Encoding::Utf16,
    };
    assert_eq!(events, [Event::Answered { id: asked, answer: Ok(Answer::Definition(vec![there.clone()])) }]);

    // A link to the name in another file, and no answer at all.
    let asked = hub.request(&p.file, Request::Definition((0, 4))).unwrap();
    sent(&to, "textDocument/definition");
    let link = json!({
        "targetUri": uri::from_path(&p.file),
        "targetRange": range((0, 0), (9, 0)),
        "targetSelectionRange": range((0, 4), (0, 5)),
    });
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 3, "result": [link] })));
    assert_eq!(events, [Event::Answered { id: asked, answer: Ok(Answer::Definition(vec![there])) }]);
    let asked = hub.request(&p.file, Request::Definition((0, 0))).unwrap();
    sent(&to, "textDocument/definition");
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 4, "result": null })));
    assert_eq!(events, [Event::Answered { id: asked, answer: Ok(Answer::Definition(vec![])) }]);

    // What refers to it, where it is declared included: file by file, down
    // each file, a place the server lists twice once.
    assert_eq!(hub.request(&p.file, Request::References((0, 4))), Err(Refused::Unsupported("rust-analyzer")));
    hub.servers[0].capabilities["referencesProvider"] = json!(true);
    let asked = hub.request(&p.file, Request::References((0, 10))).unwrap();
    let params = sent(&to, "textDocument/references");
    assert_eq!(params["position"], json!({ "line": 0, "character": 9 }));
    assert_eq!(params["context"], json!({ "includeDeclaration": true }));
    let other = p.root.join("src").join("lib.rs");
    let at = |path: &Path, line: u32| json!({ "uri": uri::from_path(path), "range": range((line, 4), (line, 5)) });
    let listed = json!([at(&p.file, 3), at(&other, 1), at(&p.file, 0), at(&p.file, 3), { "uri": "untitled:1" }]);
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 5, "result": listed })));
    let place = |path: &Path, line| Location {
        path: path.to_path_buf(),
        range: Range { start: Pos { line, character: 4 }, end: Pos { line, character: 5 } },
        encoding: Encoding::Utf16,
    };
    let places = vec![place(&other, 1), place(&p.file, 0), place(&p.file, 3)];
    assert_eq!(events, [Event::Answered { id: asked, answer: Ok(Answer::References(places)) }]);
    assert_eq!(answer(Kind::References, &Value::Null, Encoding::Utf16, None), Answer::References(vec![]));

    // Where else the file names it: in bytes, down the file, each place
    // once, and whether it is written to there.
    assert_eq!(hub.request(&p.file, Request::Occurrences((0, 4))), Err(Refused::Unsupported("rust-analyzer")));
    hub.servers[0].capabilities["documentHighlightProvider"] = json!(true);
    let asked = hub.request(&p.file, Request::Occurrences((0, 10))).unwrap();
    let params = sent(&to, "textDocument/documentHighlight");
    assert_eq!(params["position"], json!({ "line": 0, "character": 9 }));
    assert_eq!(params["textDocument"]["uri"], uri::from_path(&p.file));
    let named = |from: u32, to: u32, kind: u32| json!({ "range": range((0, from), (0, to)), "kind": kind });
    let listed = json!([named(8, 13, 2), named(4, 5, 3), { "range": range((0, 8), (0, 13)) }, { "kind": 2 }]);
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 6, "result": listed })));
    let found = vec![
        Occurrence { start: (0, 4), end: (0, 6), write: true },
        Occurrence { start: (0, 9), end: (0, 15), write: false },
    ];
    assert_eq!(events, [Event::Answered { id: asked, answer: Ok(Answer::Occurrences(found)) }]);

    // What it can't do isn't asked; what it fails at says why.
    assert_eq!(
        hub.request(&p.file, Request::Format { tab_size: 4, spaces: true }),
        Err(Refused::Unsupported("rust-analyzer"))
    );
    assert_eq!(hub.request(&p.file, Request::PrepareRename((0, 4))), Err(Refused::Unsupported("rust-analyzer")));
    let asked = hub.request(&p.file, Request::Hover((0, 4))).unwrap();
    sent(&to, "textDocument/hover");
    let failed = json!({ "jsonrpc": "2.0", "id": 7, "error": { "code": -32603, "message": "no such thing" } });
    assert_eq!(hub.handle(from(id, failed)), [Event::Answered { id: asked, answer: Err("no such thing".into()) }]);
    nothing_sent(&to);
}

#[test]
fn a_file_is_looked_into_beside_the_editor() {
    let p = project("fn main() {}\r\n");
    let mut hub = Hub::idle();
    // Nobody has it open: it is open for as long as it is looked into.
    assert!(hub.look_into(&p.file, "fn main() {}\r\n"));
    hub.leave(&p.file);
    assert_eq!(hub.status(&p.file), Status::None);

    // The editor has it open too, with line breaks of its own.
    hub.open(&p.file, "fn main() {}\n".into());
    assert!(hub.look_into(&p.file, "fn main() {}\r\n"));
    hub.close(&p.file);
    assert_ne!(hub.status(&p.file), Status::None, "still looked into");
    hub.leave(&p.file);
    assert_eq!(hub.status(&p.file), Status::None);

    // With changes not saved, what the file holds can't be asked about: also
    // when they are made while it is looked into.
    hub.open(&p.file, "fn changed() {}\n".into());
    assert!(!hub.look_into(&p.file, "fn main() {}\r\n"));
    hub.change(&p.file, "fn main() {}\n".into());
    assert!(hub.look_into(&p.file, "fn main() {}\r\n") && hub.still_as_looked_into(&p.file));
    hub.change(&p.file, "\nfn main() {}\n".into());
    assert!(!hub.still_as_looked_into(&p.file));
    hub.leave(&p.file);
    assert!(hub.is_edited(&p.file), "the editor keeps it");
    hub.close(&p.file);
    assert_eq!(hub.status(&p.file), Status::None);

    // Two look into it: it stays open for the second.
    assert!(hub.look_into(&p.file, "fn main() {}\r\n") && hub.look_into(&p.file, "fn main() {}\r\n"));
    hub.leave(&p.file);
    assert!(hub.still_as_looked_into(&p.file));
    hub.leave(&p.file);
    assert_eq!(hub.status(&p.file), Status::None);
}

/// A server's word that it is in trouble, or that what it was at goes on.
#[test]
fn a_server_says_what_keeps_it_from_loading() {
    let p = project("fn main() {}\n");
    let mut hub = Hub::idle();
    let (server, _to) = Server::fake(ServerId(1), "rust-analyzer", &p.root);
    hub.servers.push(server);
    let status = |health: &str, message: Value| {
        let params = json!({ "health": health, "quiescent": true, "message": message });
        from(ServerId(1), json!({ "jsonrpc": "2.0", "method": "experimental/serverStatus", "params": params }))
    };
    let said = Event::Said { server: "rust-analyzer", message: "Failed to load workspaces.".into(), error: true };
    assert_eq!(hub.handle(status("error", json!("Failed to load workspaces."))), [Event::Changed, said]);
    assert_eq!(hub.handle(status("error", json!("Failed to load workspaces."))), [Event::Changed], "said once");
    assert_eq!(hub.handle(status("ok", Value::Null)), [Event::Changed]);
    assert_eq!(hub.handle(status("warning", json!("Some crates have no build data."))), [Event::Changed]);
}

#[test]
fn a_progress_nobody_hears_of_again_is_not_waited_for() {
    let p = project("fn main() {}\n");
    let (mut server, _to) = Server::fake(ServerId(1), "gopls", &p.root);
    server.state = State::Ready;
    server.progress.push(("1".into(), "Error loading workspace".into()));
    assert_eq!(server.quiet_for(), None, "it is at something");
    let checks = ("rust-analyzer/flycheck/0".to_owned(), "cargo clippy".to_owned());
    let at_something = std::mem::replace(&mut server.progress, vec![checks]);
    assert!(server.quiet_for().is_some(), "looking for mistakes holds nothing up");
    server.progress = at_something;
    // A while ago (if the computer runs that long).
    let Some(then) = Instant::now().checked_sub(Duration::from_secs(200)) else { return };
    server.heard = then;
    assert!(server.quiet_for().is_some());
}

/// With the rust-analyzer this computer has, if it has one: the user hears
/// that a project can't be loaded.
#[test]
fn a_project_that_cannot_be_loaded_is_told_of() {
    if !crate::lsp::servers().contains_key("rust-analyzer") {
        return eprintln!("rust-analyzer not installed; skipping");
    }
    let p = project("fn main() {}\n");
    std::fs::write(p.root.join("Cargo.toml"), "[package\nname = demo\n").unwrap();
    let mut hub = Hub::new();
    hub.open(&p.file, "fn main() {}\n".into());
    let said = wait_for(&mut hub, 120, "hearing of the mistake", |event| match event {
        Event::Said { message, error: true, .. } => Some(message.clone()),
        _ => None,
    });
    assert!(!said.trim().is_empty());
    println!("told: {said}");
    hub.shutdown();
}

#[test]
fn what_was_looked_up_before_an_install_is_looked_up_again() {
    let p = project("fn main() {}\n");
    let mut hub = Hub::with(nothing_installed);
    let found = hub.look_up()(&p.file);
    assert!(hub.is_current(&found));
    hub.installed_changed();
    assert!(!hub.is_current(&found), "it may be there now");
    assert!(hub.is_current(&hub.look_up()(&p.file)));
}

/// With the rust-analyzer this computer has, if it has one: the folder it
/// works in can be deleted once it is ended there.
#[test]
fn a_folder_is_let_go_of() {
    if !crate::lsp::servers().contains_key("rust-analyzer") {
        return eprintln!("rust-analyzer not installed; skipping");
    }
    let p = project("fn main() {}\n");
    let mut hub = Hub::new();
    assert!(hub.look_into(&p.file, "fn main() {}\n"));
    wait_for(&mut hub, 120, "starting", |event| (*event == Event::Changed).then_some(()));
    let beside = p.root.with_extension("other");
    assert!(hub.end_in(&beside).is_empty() && hub.is_running(), "not its folder");
    let ended = hub.end_in(p.root.parent().unwrap());
    assert!(!ended.is_empty() && !hub.is_running());
    assert!(crate::detect::wait_for_exit(&ended, Duration::from_secs(20)), "{ended:?}");
    std::fs::remove_dir_all(&p.root).expect("nothing works in it");
    assert_eq!(hub.status(&p.file), Status::Stopped("rust-analyzer"));
}

#[test]
fn answers_are_read_in_each_of_their_forms() {
    let p = project("fn main() {}\n");
    let doc = Doc {
        path: p.file.clone(),
        uri: uri::from_path(&p.file),
        target: target(&p.file).unwrap(),
        edited: true,
        lookers: 0,
        other_text: false,
        version: 1,
        text: "fn mäin() {}\n".into(),
        with: With::Failed,
        secondary: None,
        found: BTreeMap::new(),
        answers: BTreeMap::new(),
        told: Vec::new(),
    };
    let hover = |contents: Value| match answer(Kind::Hover, &json!({ "contents": contents }), Encoding::Utf16, None) {
        Answer::Hover(text) => text,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        hover(json!({ "kind": "markdown", "value": "# main\n\nStarts it.\n" })).as_deref(),
        Some("# main\n\nStarts it.")
    );
    assert_eq!(hover(json!("plain")).as_deref(), Some("plain"));
    let parts = json!([{ "language": "rust", "value": "fn main()" }, "Starts it.", ""]);
    assert_eq!(hover(parts).as_deref(), Some("```rust\nfn main()\n```\n\nStarts it."));
    assert_eq!(hover(json!("  ")), None);
    assert_eq!(answer(Kind::Hover, &Value::Null, Encoding::Utf16, None), Answer::Hover(None));

    // What can be renamed: a range, a range with a name, or nothing.
    let rename = |result: Value| match answer(Kind::PrepareRename, &result, Encoding::Utf16, Some(&doc)) {
        Answer::PrepareRename(at) => at,
        other => panic!("{other:?}"),
    };
    let main = RenameAt { start: (0, 3), end: (0, 8), name: "mäin".into() };
    assert_eq!(rename(range((0, 3), (0, 7))), Some(main.clone()), "ä is one character, two bytes");
    let named = json!({ "range": range((0, 3), (0, 7)), "placeholder": "main_" });
    assert_eq!(rename(named), Some(RenameAt { name: "main_".into(), ..main }));
    assert_eq!(rename(Value::Null), None);
    assert_eq!(rename(json!({ "defaultBehavior": true })), None, "the editor's own idea of a word");

    // A rename's changes, by file, in either form.
    let (a, b) = (uri::from_path(&p.file), uri::from_path(&p.root.join("src").join("b.rs")));
    let edit = |line: u32, text: &str| json!({ "range": range((line, 0), (line, 1)), "newText": text });
    let by_file = json!({ "changes": { a.clone(): [edit(0, "x"), edit(2, "y")], b.clone(): [edit(1, "z")] } });
    let Answer::Rename(changes) = answer(Kind::Rename, &by_file, Encoding::Utf8, None) else { panic!() };
    assert_eq!(changes.files.len(), 2);
    assert_eq!(changes.encoding, Encoding::Utf8);
    assert!(!changes.more);
    let own = changes.files.iter().find(|f| f.path == p.file).unwrap();
    assert_eq!(own.edits.len(), 2);
    let versioned = json!({ "documentChanges": [
        { "textDocument": { "uri": a, "version": 1 }, "edits": [edit(0, "x")] },
        { "kind": "rename", "oldUri": b, "newUri": "file:///c.rs" },
        { "textDocument": { "uri": a, "version": 1 }, "edits": [edit(2, "y")] },
    ] });
    let Answer::Rename(changes) = answer(Kind::Rename, &versioned, Encoding::Utf16, None) else { panic!() };
    assert_eq!(changes.files.len(), 1, "one file's changes together");
    assert_eq!(changes.files[0].edits.len(), 2);
    assert!(changes.more, "a file to be renamed, which isn't done");
    let Answer::Rename(none) = answer(Kind::Rename, &Value::Null, Encoding::Utf16, None) else { panic!() };
    assert!(none.files.is_empty());

    let formatted = answer(Kind::Format, &json!([edit(0, "x")]), Encoding::Utf16, None);
    assert!(matches!(formatted, Answer::Format(edits, Encoding::Utf16) if edits.len() == 1));

    // Where else a file names something: counted in its text, which a file
    // closed meanwhile no longer has.
    let named = json!([{ "range": range((0, 3), (0, 7)) }, { "range": range((0, 3), (0, 99)), "kind": 3 }]);
    let found = vec![
        Occurrence { start: (0, 3), end: (0, 8), write: false },
        Occurrence { start: (0, 3), end: (0, 13), write: true },
    ];
    assert_eq!(answer(Kind::Occurrences, &named, Encoding::Utf16, Some(&doc)), Answer::Occurrences(found));
    assert_eq!(answer(Kind::Occurrences, &named, Encoding::Utf16, None), Answer::Occurrences(vec![]));
    assert_eq!(answer(Kind::Occurrences, &Value::Null, Encoding::Utf16, Some(&doc)), Answer::Occurrences(vec![]));
}

#[test]
fn what_a_server_finds_comes_with_each_change() {
    let text = "let é = 1;\nlet y = ;\n";
    let p = project(text);
    let (mut hub, id, to) = hub_with_fake(&p);
    hub.open(&p.file, text.into());
    make_ready(&mut hub, id, &to, json!({}));
    sent(&to, "textDocument/didOpen");
    let uri = uri::from_path(&p.file);
    let found = |line: u32, from: u32, to: u32, severity: u32, message: &str| json!({ "range": range((line, from), (line, to)), "severity": severity, "message": message, "source": "rustc", "code": "E0001" });

    // Sent unasked, in the order of the text, with columns in bytes.
    let said = json!({ "uri": uri, "version": 1, "diagnostics": [found(1, 8, 9, 1, "expected expression\n"), found(0, 4, 5, 2, "unused")] });
    let events =
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": said })));
    let unused = Diagnostic {
        start: (0, 4),
        end: (0, 6),
        severity: Severity::Warning,
        message: "unused".into(),
        source: Some("rustc".into()),
        code: Some("E0001".into()),
    };
    let expected = Diagnostic {
        start: (1, 8),
        end: (1, 9),
        severity: Severity::Error,
        message: "expected expression".into(),
        ..unused.clone()
    };
    assert_eq!(events, [Event::Diagnostics { path: p.file.clone(), items: vec![unused.clone(), expected] }]);

    // Of a text that has changed since: not shown.
    hub.change(&p.file, "let é = 1;\n".into());
    sent(&to, "textDocument/didChange");
    let stale = json!({ "uri": uri, "version": 1, "diagnostics": [] });
    let events =
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": stale })));
    assert_eq!(events, []);
    let now = json!({ "uri": uri, "version": 2, "diagnostics": [found(0, 4, 5, 2, "unused")] });
    let events =
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": now })));
    assert_eq!(events, [Event::Diagnostics { path: p.file.clone(), items: vec![unused.clone()] }]);

    // A server that gives them when asked says so, and is asked: for each
    // open file now, and after every change.
    let register = json!({ "registrations": [
        { "id": "syntax", "method": "textDocument/diagnostic", "registerOptions": { "identifier": "syntax" } },
        { "id": "other", "method": "workspace/didChangeWatchedFiles" },
    ] });
    hub.handle(from(
        id,
        json!({ "jsonrpc": "2.0", "id": "r1", "method": "client/registerCapability", "params": register }),
    ));
    assert_eq!(to.try_recv().unwrap(), json!({ "jsonrpc": "2.0", "id": "r1", "result": null }));
    let asked = sent(&to, "textDocument/diagnostic");
    assert_eq!(asked, json!({ "textDocument": { "uri": uri }, "identifier": "syntax" }));
    let full = json!({ "kind": "full", "resultId": "first", "items": [found(0, 0, 3, 3, "a note")] });
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 2, "result": full })));
    let note =
        Diagnostic { start: (0, 0), end: (0, 3), severity: Severity::Info, message: "a note".into(), ..unused.clone() };
    assert_eq!(
        events,
        [Event::Diagnostics { path: p.file.clone(), items: vec![note.clone(), unused.clone()] }],
        "with what was sent unasked"
    );

    // The same again, as servers send it: nothing new to say.
    let again = json!({ "uri": uri, "version": 2, "diagnostics": [found(0, 4, 5, 2, "unused")] });
    assert_eq!(
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": again }))),
        []
    );

    hub.change(&p.file, "let é = 2;\n".into());
    sent(&to, "textDocument/didChange");
    // Asked again with the name of its last answer, so it can say "unchanged".
    let asked = sent(&to, "textDocument/diagnostic");
    assert_eq!(asked["previousResultId"], "first");
    // "Nothing changed" keeps what was found; so does an answer for a text
    // that has changed since.
    assert_eq!(hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 3, "result": { "kind": "unchanged" } }))), []);
    hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": "r2", "method": "workspace/diagnostic/refresh" })));
    assert_eq!(to.try_recv().unwrap()["id"], "r2");
    sent(&to, "textDocument/diagnostic");
    hub.change(&p.file, "let é = 3;\n".into());
    sent(&to, "textDocument/didChange");
    sent(&to, "textDocument/diagnostic");
    assert_eq!(
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 4, "result": { "kind": "full", "items": [] } }))),
        []
    );
    let events = hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 5, "result": { "kind": "full", "items": [] } })));
    assert_eq!(events, [Event::Diagnostics { path: p.file.clone(), items: vec![unused] }]);

    // The server ends by itself: what it found goes with it.
    let events = hub.handle(Incoming { server: id, what: Received::Closed });
    assert_eq!(
        events,
        [
            Event::Changed,
            Event::Stopped { server: "rust-analyzer", root: p.root.clone() },
            Event::Diagnostics { path: p.file.clone(), items: vec![] },
        ]
    );
    assert_eq!(hub.status(&p.file), Status::Stopped("rust-analyzer"));
    assert_eq!(hub.request(&p.file, Request::Hover((0, 0))), Err(Refused::Stopped("rust-analyzer")));
}

#[test]
fn a_server_is_answered_what_it_asks() {
    let p = project("");
    let (mut hub, id, to) = hub_with_fake(&p);
    hub.servers[0].settings = json!({ "rust-analyzer": { "check": { "command": "clippy" } } });
    make_ready(&mut hub, id, &to, json!({}));
    let ask = |hub: &mut Hub, method: &str, params: Value| {
        hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })));
        to.try_recv().unwrap()
    };
    let items = json!({ "items": [{ "section": "rust-analyzer" }, { "section": "rust-analyzer.check.command" }, { "section": "nope" }] });
    let answer = ask(&mut hub, "workspace/configuration", items);
    assert_eq!(answer["result"], json!([{ "check": { "command": "clippy" } }, "clippy", null]));
    assert_eq!(ask(&mut hub, "window/workDoneProgress/create", json!({ "token": "t" }))["result"], Value::Null);
    assert_eq!(ask(&mut hub, "workspace/applyEdit", json!({}))["result"]["applied"], false);
    assert_eq!(ask(&mut hub, "workspace/workspaceFolders", Value::Null)["result"][0]["uri"], uri::from_path(&p.root));
    assert_eq!(ask(&mut hub, "something/else", Value::Null)["error"]["code"], -32601);

    // What it is busy with shows, until it says it is done.
    let file = p.root.join("src").join("main.rs");
    hub.open(&file, String::new());
    sent(&to, "textDocument/didOpen");
    let progress = |kind: &str| json!({ "jsonrpc": "2.0", "method": "$/progress", "params": { "token": "i", "value": { "kind": kind, "title": "Indexing" } } });
    assert_eq!(hub.handle(from(id, progress("begin"))), [Event::Changed]);
    assert_eq!(hub.status(&file), Status::Busy("rust-analyzer", "Indexing".into()));
    assert_eq!(hub.handle(from(id, progress("report"))), []);
    assert_eq!(hub.handle(from(id, progress("end"))), [Event::Changed]);
    assert_eq!(hub.status(&file), Status::Ready("rust-analyzer"));

    let warned = json!({ "jsonrpc": "2.0", "method": "window/showMessage", "params": { "type": 1, "message": "no Cargo.toml" } });
    assert_eq!(
        hub.handle(from(id, warned)),
        [Event::Said { server: "rust-analyzer", message: "no Cargo.toml".into(), error: true }]
    );
    let logged = json!({ "jsonrpc": "2.0", "method": "window/showMessage", "params": { "type": 3, "message": "fyi" } });
    assert_eq!(hub.handle(from(id, logged)), []);
}

#[test]
fn a_server_no_file_needs_is_asked_to_end() {
    let p = project("");
    let (mut hub, id, to) = hub_with_fake(&p);
    make_ready(&mut hub, id, &to, json!({}));
    hub.open(&p.file, String::new());
    sent(&to, "textDocument/didOpen");
    hub.close(&p.file);
    sent(&to, "textDocument/didClose");
    hub.tick();
    nothing_sent(&to);
    assert!(hub.is_running(), "kept for a while");

    hub.servers[0].idle_since = Some(Instant::now() - LINGER - Duration::from_secs(1));
    hub.tick();
    assert_eq!(to.try_recv().unwrap()["method"], "shutdown");
    // It agrees, is told to go, and goes: nobody is told it stopped.
    assert_eq!(hub.handle(from(id, json!({ "jsonrpc": "2.0", "id": 2, "result": null }))), []);
    assert_eq!(to.try_recv().unwrap()["method"], "exit");
    assert_eq!(hub.handle(Incoming { server: id, what: Received::Closed }), [Event::Changed]);
    assert!(!hub.is_running());
}

/// The next events from the servers of `hub`, waited for up to `seconds`.
fn wait_for<T>(hub: &mut Hub, seconds: u64, what: &str, mut is: impl FnMut(&Event) -> Option<T>) -> T {
    let incoming = hub.incoming();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        assert!(Instant::now() < deadline, "{what} took too long");
        match incoming.try_recv() {
            Ok(message) => {
                for event in hub.handle(message) {
                    if let Some(found) = is(&event) {
                        return found;
                    }
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The answer to what was `asked`, or why there is none.
fn try_answer_to(hub: &mut Hub, asked: RequestId, what: &str) -> Result<Answer, String> {
    wait_for(hub, 120, what, |event| match event {
        Event::Answered { id, answer } if *id == asked => Some(answer.clone()),
        _ => None,
    })
}

/// Asks `request` about `file` until the answer is one `is` takes. A
/// server still taking in a project (rust-analyzer does so more than once
/// as it starts) answers with little, with nothing, or that things changed
/// under it.
fn ask_until<T>(
    hub: &mut Hub,
    file: &Path,
    request: Request,
    what: &str,
    mut is: impl FnMut(Answer) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let asked = hub.request(file, request.clone()).unwrap();
        if let Ok(answer) = try_answer_to(hub, asked, what)
            && let Some(found) = is(answer)
        {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}: rust-analyzer never said");
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// With the rust-analyzer this computer has, if it has one: a file is
/// opened in a project of its own, and asked about.
#[test]
fn rust_analyzer_answers() {
    if !crate::lsp::servers().contains_key("rust-analyzer") {
        return eprintln!("rust-analyzer not installed; skipping");
    }
    let text = "fn double(n: u32) -> u32 {\n    n * 2\n}\n\nfn main() {\n    let four = double(2);\n    println!(\"{four}\");\n}\n";
    let p = project(text);
    let mut hub = Hub::new();
    hub.open(&p.file, text.into());
    assert_eq!(hub.status(&p.file), Status::Starting("rust-analyzer"));
    wait_for(&mut hub, 120, "starting", |event| (*event == Event::Changed).then_some(()));
    assert!(matches!(hub.status(&p.file), Status::Ready(_) | Status::Busy(..)), "{:?}", hub.status(&p.file));

    // What `double` on line 6 is.
    let said = ask_until(&mut hub, &p.file, Request::Hover((5, 17)), "what double is", |answer| match answer {
        Answer::Hover(said) => said,
        _ => None,
    });
    assert!(said.contains("fn double(n: u32) -> u32"), "{said}");

    // Where it is defined: its name on the first line.
    let places = ask_until(&mut hub, &p.file, Request::Definition((5, 17)), "where double is", |answer| match answer {
        Answer::Definition(places) if !places.is_empty() => Some(places),
        _ => None,
    });
    assert_eq!(places.len(), 1, "{places:?}");
    assert_eq!(path_key(&places[0].path), path_key(&p.file));
    let name = places[0].range;
    assert_eq!((name.start.line, name.start.character, name.end.character), (0, 3, 9));

    // What refers to it: where it is defined, and where it is called.
    let usages =
        ask_until(&mut hub, &p.file, Request::References((5, 17)), "what uses double", |answer| match answer {
            Answer::References(places) if places.len() > 1 => Some(places),
            _ => None,
        });
    let at: Vec<_> =
        usages.iter().map(|u| (u.range.start.line, u.range.start.character, u.range.end.character)).collect();
    assert_eq!(at, [(0, 3, 9), (5, 15, 21)], "{usages:?}");
    assert!(usages.iter().all(|u| path_key(&u.path) == path_key(&p.file)), "{usages:?}");
    let listed = crate::lsp::usages::of_places("double", &usages, &std::collections::HashMap::new());
    assert_eq!(listed.symbol, "double");
    assert_eq!(listed.usages[1].around_name(), ("let four = ", "double", "(2);"));

    // Where else the file names `n`, from where it is used.
    let here = ask_until(&mut hub, &p.file, Request::Occurrences((1, 4)), "where n is", |answer| match answer {
        Answer::Occurrences(places) if places.len() > 1 => Some(places),
        _ => None,
    });
    let at: Vec<_> = here.iter().map(|o| (o.start, o.end)).collect();
    assert_eq!(at, [((0, 10), (0, 11)), ((1, 4), (1, 5))], "{here:?}");
    // And `four`, in the string it is printed in too.
    let four = ask_until(&mut hub, &p.file, Request::Occurrences((5, 8)), "where four is", |answer| match answer {
        Answer::Occurrences(places) if places.len() > 1 => Some(places),
        _ => None,
    });
    let at: Vec<_> = four.iter().map(|o| (o.start, o.end)).collect();
    assert_eq!(at, [((5, 8), (5, 12)), ((6, 15), (6, 19))], "{four:?}");

    // Renamed: where it is defined and where it is called.
    let can = Request::PrepareRename((5, 17));
    let at = ask_until(&mut hub, &p.file, can, "whether double can be renamed", |answer| match answer {
        Answer::PrepareRename(at) => at,
        _ => None,
    });
    assert_eq!((at.start, at.end, at.name.as_str()), ((5, 15), (5, 21), "double"));
    let rename = Request::Rename((5, 17), "twice".into());
    let changes = ask_until(&mut hub, &p.file, rename, "renaming double", |answer| match answer {
        Answer::Rename(changes) if !changes.files.is_empty() => Some(changes),
        _ => None,
    });
    assert_eq!(changes.files.len(), 1, "{changes:?}");
    let renamed = apply_edits(text, &changes.files[0].edits, changes.encoding);
    assert_eq!(renamed, text.replace("double", "twice"));

    // What it finds wrong arrives by itself.
    let broken = text.replace("n * 2", "n * ");
    hub.change(&p.file, broken);
    let found = wait_for(&mut hub, 120, "finding the mistake", |event| match event {
        Event::Diagnostics { items, .. } if !items.is_empty() => Some(items.clone()),
        _ => None,
    });
    assert!(found.iter().any(|d| d.severity == Severity::Error && d.start.0 == 1), "{found:?}");

    // Formatted: the file as rustfmt would have it.
    let crowded = "fn main(){let x=1;println!(\"{x}\");}\n";
    hub.change(&p.file, crowded.into());
    let format = Request::Format { tab_size: 4, spaces: true };
    let (edits, encoding) = ask_until(&mut hub, &p.file, format, "formatting", |answer| match answer {
        Answer::Format(edits, encoding) if !edits.is_empty() => Some((edits, encoding)),
        _ => None,
    });
    let formatted = apply_edits(crowded, &edits, encoding);
    assert_eq!(formatted, "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n");

    // Where a variable is written to: given a new value, and (to
    // rust-analyzer) declared `mut` with one, unlike `four` above.
    let assigned = "fn main() {\n    let mut x = 1;\n    x += 1;\n    x = 2;\n    println!(\"{x}\");\n}\n";
    hub.change(&p.file, assigned.into());
    let x = ask_until(&mut hub, &p.file, Request::Occurrences((2, 4)), "where x is", |answer| match answer {
        Answer::Occurrences(places) if places.len() > 3 => Some(places),
        _ => None,
    });
    let at: Vec<_> = x.iter().map(|o| (o.start.0, o.write)).collect();
    assert_eq!(at, [(1, true), (2, true), (3, true), (4, false)], "{x:?}");
    hub.shutdown();
}
