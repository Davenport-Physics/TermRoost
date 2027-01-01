//! End-to-end tests of the core with real PTYs and a real database.

use std::path::Path;
use std::time::{Duration, Instant};

use termroost_core::*;

/// Agent state directories inside the test's temp dir, never the user's real ones.
fn test_homes(dir: &Path) -> AgentHomes {
    let agents = dir.join("agent-homes");
    AgentHomes {
        claude: agents.join("claude"),
        codex: agents.join("codex"),
        grok: agents.join("grok"),
        antigravity: agents.join("antigravity"),
        vibe: agents.join("vibe"),
    }
}

fn open(dir: &Path) -> Core {
    Core::open(Config {
        data_dir: Some(dir.to_path_buf()),
        autosave_interval: Duration::from_millis(200),
        agent_homes: test_homes(dir),
        ..Default::default()
    })
    .expect("open core")
}

/// A shell command line that prints `text`, then stays alive (or exits with
/// `code`). Staying alive, it reads what is typed, so that shows on screen.
fn printer(text: &str, exit_code: Option<i32>) -> String {
    if cfg!(windows) {
        match exit_code {
            Some(c) => format!("cmd /c \"echo {text} & exit {c}\""),
            // The console echoes typed lines only to a program that reads them.
            None => format!("cmd /c \"echo {text} & more\""),
        }
    } else {
        match exit_code {
            Some(c) => format!("sh -c \"printf '{text}\\n'; exit {c}\""),
            None => format!("sh -c \"printf '{text}\\n'; exec cat\""),
        }
    }
}

fn wait_for(core: &mut Core, timeout: Duration, mut done: impl FnMut(&mut Core, Option<&Event>) -> bool) {
    let events = core.events();
    let deadline = Instant::now() + timeout;
    loop {
        let ev = events.try_recv().ok();
        if let Some(e) = &ev {
            core.apply_event(e);
        }
        if done(core, ev.as_ref()) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting");
        if ev.is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn screen_text(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    wait_for(core, Duration::from_secs(20), |c, _| {
        let text = screen_text(c, pane);
        assert!(Instant::now() < deadline, "timed out waiting for {needle:?} on the screen:\n{text}");
        text.contains(needle)
    });
}

fn only_pane(core: &Core) -> PaneId {
    core.state().active_tab().unwrap().layout.first_pane()
}

#[test]
fn terminal_runs_and_reports_exit() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("hello terminalrooster", Some(3))))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);

    let mut code = None;
    wait_for(&mut core, Duration::from_secs(15), |_, ev| {
        if let Some(Event::ProcessExited { pane: p, code: c }) = ev
            && *p == pane
        {
            code = Some(*c);
            return true;
        }
        false
    });
    assert_eq!(code, Some(Some(3)));
    let handle = core.terminal(pane).unwrap();
    assert!(!handle.is_running());
    assert_eq!(handle.exit_status(), Some(Some(3)));
    assert!(screen_text(&core, pane).contains("hello terminalrooster"));

    // Resizing updates the grid.
    handle.resize(GridSize { cols: 40, rows: 10, cell_width: 8, cell_height: 16 });
    handle.with_content(|c| assert_eq!((c.cols, c.rows), (40, 10)));
}

#[test]
fn state_and_scrollback_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (project, tab, panes, task) = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(printer("marker-123", None)))).unwrap();
        let Outcome::Project(project) = core
            .dispatch(Command::CreateProject {
                name: "api".into(),
                working_dir: dir.path().into(),
                shell: None,
                host: None,
            })
            .unwrap()
        else {
            panic!()
        };
        let tab = core.state().active_tab().unwrap().id;
        core.dispatch(Command::RenameTab { tab, title: "agents".into() }).unwrap();
        let first = only_pane(&core);
        let Outcome::Pane(second) = core.dispatch(Command::SplitPane { pane: first, axis: Axis::Vertical }).unwrap()
        else {
            panic!()
        };
        core.dispatch(Command::SetResumeCommand { pane: first, command: Some("echo resumed-ok".into()) }).unwrap();
        let Outcome::Task(task) =
            core.dispatch(Command::CreateTask { project, title: "fix auth".into(), tab: Some(tab) }).unwrap()
        else {
            panic!()
        };
        core.dispatch(Command::CreateTask { project, title: "write docs".into(), tab: None }).unwrap();
        core.dispatch(Command::SetTaskDone { task, done: true }).unwrap();
        wait_for_text(&mut core, first, "marker-123");
        wait_for_text(&mut core, second, "marker-123");
        // Only terminals someone typed in are saved; `second` stays untouched.
        core.terminal(first).unwrap().text("typed-ok\r");
        wait_for_text(&mut core, first, "typed-ok");
        // Clean shutdown saves scrollback.
        (project, tab, vec![first, second], task)
    };

    let mut core = open(dir.path());
    let s = core.state();
    assert_eq!(s.selected_project, Some(project));
    assert_eq!(s.project(project).unwrap().name, "api");
    let t = s.tab(tab).unwrap();
    assert_eq!(t.title, "agents");
    assert_eq!(t.layout.panes(), panes);
    assert_eq!(s.tasks_of(project).count(), 2);
    assert!(s.task(task).unwrap().done);
    assert_eq!(s.open_task_count(tab), 0);

    // The visible tab is started again with its old scrollback and resume command.
    wait_for_text(&mut core, panes[0], "typed-ok");
    let text = screen_text(&core, panes[0]);
    assert!(text.contains("marker-123"), "{text}");
    wait_for_text(&mut core, panes[0], "resumed-ok");
    // Nothing was typed in the other terminal, so it starts fresh: its
    // marker shows once, from its new shell. Once what is typed now shows,
    // the shell has printed.
    wait_for_text(&mut core, panes[1], "marker-123");
    core.terminal(panes[1]).unwrap().text("fresh-ok\r");
    wait_for_text(&mut core, panes[1], "fresh-ok");
    let text = screen_text(&core, panes[1]);
    assert_eq!(text.matches("marker-123").count(), 1, "{text}");
}

#[test]
fn agents_resume_their_exact_session() {
    let dir = tempfile::tempdir().unwrap();
    let pane;
    let session_id;
    {
        let mut core = open(dir.path());
        // `cat` echoes what is typed, so the launch line shows without running an agent.
        core.dispatch(Command::SetDefaultShell(Some(printer("ready", None)))).unwrap();
        core.dispatch(Command::CreateProject {
            name: "a".into(),
            working_dir: dir.path().into(),
            shell: None,
            host: None,
        })
        .unwrap();
        pane = only_pane(&core);
        wait_for_text(&mut core, pane, "ready");
        core.dispatch(Command::StartAgent { pane, kind: AgentKind::Claude, args: "--model opus".into() }).unwrap();
        let agent = core.state().pane(pane).unwrap().agent.clone().unwrap();
        session_id = agent.session_id.clone().unwrap();
        wait_for_text(&mut core, pane, &format!("claude --session-id {session_id}"));
    }
    // No conversation was saved for that session yet, so Claude starts fresh.
    let projects = test_homes(dir.path()).claude.join("projects/-tmp-a");
    std::fs::create_dir_all(&projects).unwrap();
    {
        let mut core = open(dir.path());
        wait_for_text(&mut core, pane, "\nclaude --model opus");
    }
    // Once the conversation exists on disk, the exact session is resumed.
    std::fs::write(projects.join(format!("{session_id}.jsonl")), "{}").unwrap();
    let mut core = open(dir.path());
    wait_for_text(&mut core, pane, &format!("claude --resume {session_id} --model opus"));
    // The agent shows its own conversation; the old screen is not replayed.
    let text = screen_text(&core, pane);
    assert!(!text.contains("--session-id"), "{text}");
    core.dispatch(Command::ClearAgent(pane)).unwrap();
    assert!(core.state().pane(pane).unwrap().agent.is_none());
}

#[test]
fn agents_are_installed_before_they_start() {
    use termroost_core::agent::install::{InstallShell, Syntax, install_line};
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    // The shell only shows what is typed; nothing is installed.
    core.dispatch(Command::SetDefaultShell(Some(printer("ready", None)))).unwrap();
    core.dispatch(Command::CreateProject { name: "a".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    wait_for_text(&mut core, pane, "ready");
    core.dispatch(Command::InstallAgent { pane, kind: AgentKind::Grok, args: "--yolo".into() }).unwrap();
    let id = core.state().pane(pane).unwrap().agent.clone().unwrap().session_id.unwrap();
    let windows = cfg!(windows);
    let shell = InstallShell { syntax: if windows { Syntax::Cmd } else { Syntax::Posix }, windows };
    let line = install_line(AgentKind::Grok, shell, &format!("grok --session-id {id} --yolo"));
    // The line wraps on screen.
    let squeeze = |s: &str| s.split_whitespace().collect::<String>();
    let deadline = Instant::now() + Duration::from_secs(15);
    wait_for(&mut core, Duration::from_secs(20), |c, _| {
        let text = screen_text(c, pane);
        assert!(Instant::now() < deadline, "timed out waiting for {line:?} on the screen:\n{text}");
        squeeze(&text).contains(&squeeze(&line))
    });
}

#[test]
fn second_instance_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let _core = open(dir.path());
    let config =
        Config { data_dir: Some(dir.path().into()), agent_homes: test_homes(dir.path()), ..Default::default() };
    let err = Core::open(config).err().unwrap();
    assert!(matches!(err, Error::AlreadyRunning(_)), "{err}");
}

#[test]
fn delete_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let Outcome::Project(p) = core
        .dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap()
    else {
        panic!()
    };
    let tab1 = core.state().active_tab().unwrap().id;
    let Outcome::Tab(tab2) = core.dispatch(Command::CreateTab { project: p, title: None, working_dir: None }).unwrap()
    else {
        panic!()
    };
    assert_eq!(core.state().tab(tab2).unwrap().title, "Session 2");
    let Outcome::Task(task) =
        core.dispatch(Command::CreateTask { project: p, title: "t".into(), tab: Some(tab2) }).unwrap()
    else {
        panic!()
    };
    let pane2 = core.state().tab(tab2).unwrap().layout.first_pane();
    assert!(core.terminal(pane2).is_some());

    // Last pane of a tab cannot be closed.
    assert!(core.dispatch(Command::ClosePane(pane2)).is_err());

    core.dispatch(Command::DeleteTab(tab2)).unwrap();
    assert!(core.terminal(pane2).is_none());
    assert_eq!(core.state().task(task).unwrap().tab, None, "task unlinked, not deleted");
    assert_eq!(core.state().active_tab().unwrap().id, tab1);

    core.dispatch(Command::DeleteTask(task)).unwrap();
    assert!(core.state().task(task).is_none());

    core.dispatch(Command::DeleteProject(p)).unwrap();
    assert!(core.state().projects.is_empty());
    assert!(core.state().tabs.is_empty());
    assert_eq!(core.state().selected_project, None);
    drop(core);
    let core = open(dir.path());
    assert!(core.state().projects.is_empty());
}

#[test]
fn notes_stay_until_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let project = |core: &mut Core, name: &str| match core
        .dispatch(Command::CreateProject { name: name.into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap()
    {
        Outcome::Project(id) => id,
        other => panic!("{other:?}"),
    };
    let (p, other) = (project(&mut core, "p"), project(&mut core, "other"));
    let create = |core: &mut Core, project, title: Option<&str>| match core
        .dispatch(Command::CreateNote { project, title: title.map(Into::into) })
        .unwrap()
    {
        Outcome::Note(id) => id,
        other => panic!("{other:?}"),
    };
    let first = create(&mut core, p, None);
    let elsewhere = create(&mut core, other, None);
    let second = create(&mut core, p, None);
    let named = create(&mut core, p, Some("  links  "));
    let titles = |core: &Core, project| core.state().notes_of(project).map(|n| n.title.clone()).collect::<Vec<_>>();
    assert_eq!(titles(&core, p), ["Note 1", "Note 2", "links"]);
    assert_eq!(titles(&core, other), ["Note 1"], "each project counts its own");
    assert!(core.dispatch(Command::CreateNote { project: ProjectId(9999), title: None }).is_err());

    core.dispatch(Command::SetNoteText { note: second, text: "token: abc\n  indented\n".into() }).unwrap();
    core.dispatch(Command::RenameNote { note: second, title: "keep".into() }).unwrap();
    assert!(core.dispatch(Command::RenameNote { note: second, title: " ".into() }).is_err());
    core.dispatch(Command::CloseNote(first)).unwrap();
    assert!(core.dispatch(Command::CloseNote(first)).is_err(), "already closed");
    let third = create(&mut core, p, None);
    assert_eq!(core.state().note(third).unwrap().title, "Note 1", "a closed note's name is free again");
    assert_eq!(titles(&core, p), ["keep", "links", "Note 1"], "new notes go last");
    drop(core);

    let mut core = open(dir.path());
    assert_eq!(titles(&core, p), ["keep", "links", "Note 1"]);
    assert_eq!(titles(&core, other), ["Note 1"]);
    assert_eq!(core.state().note(second).unwrap().text, "token: abc\n  indented\n");
    assert!(core.state().note(named).unwrap().text.is_empty());
    let after = create(&mut core, p, None);
    assert!(after > third, "ids of notes are not reused");

    core.dispatch(Command::CloseAllNotes(p)).unwrap();
    assert_eq!(core.state().notes_of(p).count(), 0);
    assert!(core.state().note(elsewhere).is_some(), "another project's notes stay");
    core.dispatch(Command::DeleteProject(other)).unwrap();
    assert!(core.state().notes.is_empty(), "a project's notes go with it");
    drop(core);
    assert!(open(dir.path()).state().notes.is_empty());
}

#[test]
fn reordering_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let mut project = |name: &str| match core
        .dispatch(Command::CreateProject { name: name.into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap()
    {
        Outcome::Project(p) => p,
        _ => panic!(),
    };
    let (a, b, c) = (project("a"), project("b"), project("c"));
    let tab1 = core.state().active_tab().unwrap().id;
    let Outcome::Tab(tab2) = core.dispatch(Command::CreateTab { project: c, title: None, working_dir: None }).unwrap()
    else {
        panic!()
    };
    let Outcome::Tab(tab3) = core.dispatch(Command::CreateTab { project: c, title: None, working_dir: None }).unwrap()
    else {
        panic!()
    };
    let projects = |core: &Core| core.state().projects.iter().map(|p| p.id).collect::<Vec<_>>();
    let tabs = |core: &Core| core.state().tabs_of(c).map(|t| t.id).collect::<Vec<_>>();

    // `to_index` is the place in the list without the moved item.
    core.dispatch(Command::MoveProject { project: c, to_index: 0, group: None }).unwrap();
    assert_eq!(projects(&core), [c, a, b]);
    core.dispatch(Command::MoveProject { project: a, to_index: 2, group: None }).unwrap();
    assert_eq!(projects(&core), [c, b, a]);
    core.dispatch(Command::MoveProject { project: b, to_index: 99, group: None }).unwrap();
    assert_eq!(projects(&core), [c, a, b], "past the end means last");

    core.dispatch(Command::MoveTab { tab: tab3, to_index: 0 }).unwrap();
    core.dispatch(Command::MoveTab { tab: tab1, to_index: 2 }).unwrap();
    assert_eq!(tabs(&core), [tab3, tab2, tab1]);
    assert_eq!(core.state().active_tab().unwrap().id, tab3, "moving doesn't change what is shown");

    drop(core);
    let core = open(dir.path());
    assert_eq!(projects(&core), [c, a, b]);
    assert_eq!(tabs(&core), [tab3, tab2, tab1]);
}

#[test]
fn added_sessions_leave_the_user_where_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let a = create_project(&mut core, "a", dir.path());
    let first = core.state().active_tab().unwrap().id;
    let Outcome::Tab(last) = core.dispatch(Command::CreateTab { project: a, title: None, working_dir: None }).unwrap()
    else {
        panic!()
    };
    let b = create_project(&mut core, "b", dir.path());
    let shown = core.state().active_tab().unwrap().id;
    let tabs = |core: &Core| core.state().tabs_of(a).map(|t| t.id).collect::<Vec<_>>();
    let add = |core: &mut Core, title: &str, after| {
        let added = Command::AddTab { project: a, title: Some(title.into()), working_dir: None, after, follow: None };
        match core.dispatch(added).unwrap() {
            Outcome::Tab(tab) => tab,
            other => panic!("{other:?}"),
        }
    };

    // Right after the one named, the others moving down; else last.
    let worker = add(&mut core, "worker", Some(first));
    let second = add(&mut core, "second worker", Some(worker));
    let other = add(&mut core, "other", None);
    assert_eq!(tabs(&core), [first, worker, second, last, other]);
    // Neither shown nor started.
    let s = core.state();
    assert_eq!((s.selected_project, s.active_tab().map(|t| t.id)), (Some(b), Some(shown)));
    assert_eq!(s.project(a).unwrap().active_tab, Some(last));
    let pane = s.tab(worker).unwrap().layout.first_pane();
    assert!(core.terminal(pane).is_none());
    assert_eq!(s.tab(worker).unwrap().title, "worker");
    // It starts once the user goes there.
    core.dispatch(Command::SelectTab(worker)).unwrap();
    assert!(core.terminal(pane).is_some());

    drop(core);
    let core = open(dir.path());
    assert_eq!(tabs(&core), [first, worker, second, last, other]);
}

/// Writes what Claude Code keeps of a sub-agent of `session` that ran
/// `command`, and whether it is done.
fn write_sub_agent(dir: &Path, session: &str, name: &str, command: &str, finished: bool) {
    let project = test_homes(dir).claude.join("projects").join("p");
    let folder = project.join(session).join("subagents");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(project.join(format!("{session}.jsonl")), "{}\n").unwrap();
    let meta = if finished { r#", "finished": true"# } else { "" };
    std::fs::write(folder.join("agent-1.meta.json"), format!(r#"{{"description": "{name}"{meta}}}"#)).unwrap();
    let command = command.replace('\\', "/");
    let entry = format!(
        r#"{{"parentUuid": null, "type":"assistant", "timestamp": "2026-12-21T20:03:08.000Z", "message": {{"content":
        [{{"type": "tool_use", "id": "1", "name": "Bash", "input": {{"command": "{command}"}}}}]}}}}"#
    );
    std::fs::write(folder.join("agent-1.jsonl"), entry.replace('\n', "") + "\n").unwrap();
}

#[test]
fn a_session_shows_what_sub_agents_do() {
    const SESSION: &str = "0b7e0c4e-1d8f-4a43-9a43-1f0c3f9b2a11";
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("app-fix");
    std::fs::create_dir(&worktree).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("a-shell", None)))).unwrap();
    let project = create_project(&mut core, "app", dir.path());
    let own = only_pane(&core);
    assert_eq!(core.sub_agents_of(own, &worktree), None, "no agent there");
    let args = format!("--resume {SESSION}");
    core.dispatch(Command::StartAgent { pane: own, kind: AgentKind::Codex, args: args.clone() }).unwrap();
    assert_eq!(core.sub_agents_of(own, &worktree), None, "Codex keeps no such record");
    core.dispatch(Command::StartAgent { pane: own, kind: AgentKind::Claude, args }).unwrap();
    let follow = core.sub_agents_of(own, &worktree).expect("Claude Code");
    let session = follow.session.clone();
    assert_eq!(follow.folder, worktree);

    let added = Command::AddTab {
        project,
        title: Some("fix".into()),
        working_dir: Some(worktree.clone()),
        after: None,
        follow: Some(Box::new(follow)),
    };
    let Outcome::Tab(tab) = core.dispatch(added).unwrap() else { panic!() };
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    assert_eq!(only_pane(&core), own, "not gone to");
    let handle = core.terminal(pane).expect("shows them though nobody looks");
    assert_eq!((handle.following(), handle.is_running()), (Some(vec![]), false));
    assert!(handle.activity().is_idle());

    // One comes, and works.
    write_sub_agent(dir.path(), &session, "Fix the login", &format!("cd {} && make it", worktree.display()), false);
    wait_for_text(&mut core, pane, "make it");
    let shown = screen_text(&core, pane);
    assert!(shown.contains("Fix the login") && !shown.contains("&&"), "that it goes there says nothing: {shown}");
    assert_eq!(handle.title().as_deref(), Some("Fix the login"));
    assert!(handle.activity().agent_working);
    write_sub_agent(dir.path(), &session, "Fix the login", &format!("cd {} && make it", worktree.display()), true);
    wait_for(&mut core, Duration::from_secs(10), |_, _| handle.activity().is_idle());
    // Typing does nothing to it, and it draws itself anew for its width.
    handle.text("x");
    handle.resize(GridSize { cols: 60, rows: 12, cell_width: 8, cell_height: 16 });
    wait_for(&mut core, Duration::from_secs(10), |c, _| screen_text(c, pane).matches("Fix the login").count() == 1);

    // It shows them again after a restart, once it is gone to.
    drop(handle);
    drop(core);
    let mut core = open(dir.path());
    assert!(core.terminal(pane).is_none());
    core.dispatch(Command::SelectTab(tab)).unwrap();
    wait_for_text(&mut core, pane, "make it");

    // A shell beside it leaves it; one started in it takes its place, for good.
    let Outcome::Pane(shell) = core.dispatch(Command::SplitPane { pane, axis: Axis::Horizontal }).unwrap() else {
        panic!()
    };
    wait_for_text(&mut core, shell, "a-shell");
    let handle = core.terminal(pane).unwrap();
    assert!(handle.following().is_some_and(|shown| shown.len() == 1));
    core.dispatch(Command::RestartPane(pane)).unwrap();
    wait_for_text(&mut core, pane, "a-shell");
    assert!(handle.following().is_none() && handle.is_running());
    assert_eq!(core.state().pane(pane).unwrap().follow, None);
    drop(handle);
    drop(core);
    let core = open(dir.path());
    assert_eq!(core.state().pane(pane).unwrap().follow, None);
}

/// Writes what Antigravity keeps of a sub-agent of `session` (`conversation_summaries.db`,
/// parent `invoke_subagent` `Role`, and sub-agent `transcript_full.jsonl`).
fn write_antigravity_sub_agent(
    dir: &Path,
    project_dir: &Path,
    session: &str,
    sub_id: &str,
    role: &str,
    command: &str,
    finished: bool,
) {
    let agy = test_homes(dir).antigravity;
    std::fs::create_dir_all(&agy).unwrap();
    let uri = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = if s.starts_with('/') { s } else { format!("/{s}") };
        serde_json::json!([format!("file://{s}")]).to_string()
    };
    let conn = rusqlite::Connection::open(agy.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (
            conversation_id text PRIMARY KEY,
            title text NOT NULL DEFAULT '',
            last_modified_time datetime NOT NULL DEFAULT '0001-01-01 00:00:00+00:00',
            workspace_uris text NOT NULL DEFAULT '[]',
            status text NOT NULL DEFAULT 'CASCADE_RUN_STATUS_RUNNING',
            agent_name text NOT NULL DEFAULT '',
            parent_conversation_id text NOT NULL DEFAULT '',
            not_fully_idle integer NOT NULL DEFAULT 1,
            killed integer NOT NULL DEFAULT 0
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO conversation_summaries \
         (conversation_id, title, workspace_uris, status, agent_name, parent_conversation_id, not_fully_idle, killed) \
         VALUES (?1, 'Main', ?2, 'CASCADE_RUN_STATUS_RUNNING', '', '', 1, 0)",
        rusqlite::params![session, uri(project_dir)],
    )
    .unwrap();
    let (status, not_fully_idle) =
        if finished { ("CASCADE_RUN_STATUS_IDLE", 0) } else { ("CASCADE_RUN_STATUS_RUNNING", 1) };
    conn.execute(
        "INSERT OR REPLACE INTO conversation_summaries \
         (conversation_id, title, workspace_uris, status, agent_name, parent_conversation_id, not_fully_idle, killed) \
         VALUES (?1, '', ?2, ?3, 'self', ?4, ?5, 0)",
        rusqlite::params![sub_id, uri(project_dir), status, session, not_fully_idle],
    )
    .unwrap();

    let parent_logs = agy.join("brain").join(session).join(".system_generated").join("logs");
    std::fs::create_dir_all(&parent_logs).unwrap();
    let spawn = serde_json::json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-12-21T20:03:00Z",
        "tool_calls": [{"name": "invoke_subagent", "args": {"TypeName": "self", "Role": role, "Prompt": "go"}}],
    });
    let spawned = serde_json::json!({
        "step_index": 2,
        "type": "GENERIC",
        "status": "DONE",
        "created_at": "2026-12-21T20:03:00Z",
        "content": format!("Created At: ...\nCreated the following subagent:\n{{\"conversationId\": \"{sub_id}\"}}"),
    });
    std::fs::write(parent_logs.join("transcript_full.jsonl"), format!("{spawn}\n{spawned}\n")).unwrap();

    let sub_logs = agy.join("brain").join(sub_id).join(".system_generated").join("logs");
    std::fs::create_dir_all(&sub_logs).unwrap();
    let sub_path = sub_logs.join("transcript_full.jsonl");
    if !sub_path.exists() {
        let task = serde_json::json!({
            "step_index": 0,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "status": "DONE",
            "created_at": "2026-12-21T20:03:01Z",
            "content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-21T20:03:01Z sender={session} priority=HIGH content=Fix the login bug\n</SYSTEM_MESSAGE>"),
        });
        let run = serde_json::json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-21T20:03:02Z",
            "tool_calls": [{"name": "run_command", "args": {"CommandLine": command, "toolSummary": "Run tests"}}],
        });
        let out = serde_json::json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "GENERIC",
            "status": "DONE",
            "exit_code": 0,
            "created_at": "2026-12-21T20:03:03Z",
            "content": "Created At: ...\nCompleted At: ...\nCommand exited with code 0.\n\nCommand output:\nall green\n",
        });
        let report = serde_json::json!({
            "step_index": 3,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-21T20:03:04Z",
            "tool_calls": [{"name": "send_message", "args": {"Recipient": session, "Message": "Login fixed."}}],
        });
        std::fs::write(&sub_path, format!("{task}\n{run}\n{out}\n{report}\n")).unwrap();
    }
}

#[test]
fn a_session_shows_what_antigravity_sub_agents_do() {
    const SESSION: &str = "6f641129-ea90-4277-82e1-8061aa6db358";
    const SUB: &str = "07e2cfb5-c9ce-447b-af7a-35e12a42c6b0";
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-fix");
    std::fs::create_dir(&project_dir).unwrap();
    std::fs::create_dir(&worktree).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("a-shell", None)))).unwrap();
    let project = create_project(&mut core, "app", &project_dir);
    let own = only_pane(&core);
    core.apply_event(&Event::AgentObserved {
        pane: own,
        agent: Some(ObservedAgent { kind: AgentKind::Antigravity, session_id: Some(SESSION.into()), pid: 0 }),
    });
    let follow = core.sub_agents_of(own, &worktree).expect("Antigravity");
    assert_eq!(follow.agent, AgentKind::Antigravity);
    assert_eq!(follow.folder, worktree);
    assert_eq!(follow.session, SESSION);

    let added = Command::AddTab {
        project,
        title: Some("fix".into()),
        working_dir: Some(worktree.clone()),
        after: None,
        follow: Some(Box::new(follow)),
    };
    let Outcome::Tab(tab) = core.dispatch(added).unwrap() else { panic!() };
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    assert_eq!(only_pane(&core), own, "not gone to");
    let handle = core.terminal(pane).expect("shows them though nobody looks");
    assert_eq!((handle.following(), handle.is_running()), (Some(vec![]), false));
    assert!(handle.activity().is_idle());

    // One comes and works in the worktree.
    let cmd = format!("Set-Location \"{}\"; make it", worktree.display());
    write_antigravity_sub_agent(dir.path(), &project_dir, SESSION, SUB, "Fix the login", &cmd, false);
    wait_for_text(&mut core, pane, "Login fixed.");
    let shown = screen_text(&core, pane);
    assert!(shown.contains("Fix the login") && shown.contains("make it") && shown.contains("all green"), "{shown}");
    assert!(!shown.contains("Set-Location"), "cd/Set-Location stripped: {shown}");
    assert_eq!(handle.title().as_deref(), Some("Fix the login"));
    let activity = handle.activity();
    assert!(activity.agent_working);
    assert_eq!(
        activity.programs,
        [Program {
            name: "Fix the login".into(),
            agent: Some(AgentKind::Antigravity),
            started_by: Some(AgentKind::Antigravity),
        }]
    );

    // Finishes -> activity becomes idle.
    write_antigravity_sub_agent(dir.path(), &project_dir, SESSION, SUB, "Fix the login", &cmd, true);
    wait_for(&mut core, Duration::from_secs(10), |_, _| handle.activity().is_idle());

    // Restores across a restart.
    drop(handle);
    drop(core);
    let mut core = open(dir.path());
    assert!(core.terminal(pane).is_none());
    core.dispatch(Command::SelectTab(tab)).unwrap();
    wait_for_text(&mut core, pane, "Login fixed.");

    // Splitting opens a shell beside it; RestartPane turns it into a shell for good.
    let Outcome::Pane(shell) = core.dispatch(Command::SplitPane { pane, axis: Axis::Horizontal }).unwrap() else {
        panic!()
    };
    wait_for_text(&mut core, shell, "a-shell");
    let handle = core.terminal(pane).unwrap();
    assert!(handle.following().is_some_and(|shown| shown.len() == 1));
    core.dispatch(Command::RestartPane(pane)).unwrap();
    wait_for_text(&mut core, pane, "a-shell");
    assert!(handle.following().is_none() && handle.is_running());
    assert_eq!(core.state().pane(pane).unwrap().follow, None);
}

/// Writes what Mistral Vibe keeps of a child session: its parent's child
/// registry, live listing, and one manifest-referenced history chunk.
fn write_vibe_sub_agent(
    dir: &Path,
    project_dir: &Path,
    session: &str,
    sub_id: &str,
    name: &str,
    command: &str,
    finished: bool,
) {
    let unified = test_homes(dir).vibe.join("logs").join("session").join("unified");
    let parent = unified.join(session);
    let child = unified.join(sub_id);
    let generation = parent.join("generations/0000000000000001");
    std::fs::create_dir_all(&generation).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let state = if finished {
        serde_json::json!({"type": "idle", "last_outcome": {"type": "completed"}})
    } else {
        serde_json::json!({"type": "running", "active": {"generation": 1}})
    };
    let mut children = serde_json::Map::new();
    children
        .insert(name.to_owned(), serde_json::json!({"agent_name": name, "child_session_id": sub_id, "state": state}));
    let runtime = serde_json::json!({
        "session_metadata": {"cwd": project_dir},
        "subagents": {"children": children},
    });
    std::fs::write(generation.join("runtime-state.json"), runtime.to_string()).unwrap();
    let parent_listing = serde_json::json!({"entry": {
        "session_id": session,
        "session": {"id": session, "rootSessionId": session, "createdAt": now, "updatedAt": now,
            "parentSessionId": null, "status": {"type": "idle"}},
        "metadata": {"cwd": project_dir, "root_session_id": session, "parent_session_id": null},
        "identity": {"kind": "root", "session_id": session, "root_session_id": session,
            "parent_session_id": null, "depth": 0}
    }});
    std::fs::write(parent.join("listing-summary.json"), parent_listing.to_string()).unwrap();

    std::fs::create_dir_all(&child).unwrap();
    let listing = serde_json::json!({"entry": {
        "session_id": sub_id,
        "session": {"id": sub_id, "rootSessionId": session, "createdAt": now, "updatedAt": now,
            "parentSessionId": session, "status": {"type": if finished { "idle" } else { "running" }}},
        "metadata": {"cwd": project_dir, "root_session_id": session, "parent_session_id": session},
        "identity": {"kind": "subagent", "session_id": sub_id, "root_session_id": session,
            "parent_session_id": session, "depth": 1}
    }});
    std::fs::write(child.join("listing-summary.json"), listing.to_string()).unwrap();

    let generation = child.join("generations/0000000000000001");
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::create_dir_all(child.join("chunks")).unwrap();
    std::fs::create_dir_all(child.join("journal")).unwrap();
    let hash = "a".repeat(64);
    let chunk = child.join("chunks").join(format!("{hash}.json"));
    if !chunk.exists() {
        let entries = serde_json::json!([
            {"type": "message", "id": "user-1", "sessionId": sub_id, "role": "user",
                "content": [{"type": "text", "text": name}], "createdAt": now - 4000,
                "updatedAt": now - 4000, "generationStatus": "completed"},
            {"type": "effect", "id": "effect-1", "sessionId": sub_id, "toolCallId": "call-1",
                "detail": {"kind": "tool", "toolName": "file_system.bash", "input": {"command": command}},
                "createdAt": now - 3000, "updatedAt": now - 2000, "generationStatus": "completed",
                "state": {"status": "completed", "display": {"success": true}, "output": {
                    "type": "success", "structured_content": {"stdout": "all green\n", "stderr": "",
                        "returncode": 0, "timed_out": false}
                }}}
        ]);
        std::fs::write(chunk, entries.to_string()).unwrap();
    }
    if !child.join("CURRENT").exists() {
        let manifest = serde_json::json!({
            "snapshot_sequence": 0,
            "projection_state": {"chunks": [hash]},
            "recovery_journal_segment": {"path": "journal/0000000000000001.jsonl"}
        });
        std::fs::write(generation.join("manifest.json"), manifest.to_string()).unwrap();
        let current = serde_json::json!({"generation": "0000000000000001", "manifest_sha256": "one",
            "snapshot_sequence": 0});
        std::fs::write(child.join("CURRENT"), current.to_string()).unwrap();
        std::fs::write(child.join("journal/0000000000000001.jsonl"), "").unwrap();
    }
}

#[test]
fn a_session_shows_what_vibe_sub_agents_do() {
    const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
    const SUB: &str = "child-3be34162b677ce9e02375a1a";
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-fix");
    std::fs::create_dir(&project_dir).unwrap();
    std::fs::create_dir(&worktree).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("a-shell", None)))).unwrap();
    let project = create_project(&mut core, "app", &project_dir);
    let own = only_pane(&core);
    core.apply_event(&Event::AgentObserved {
        pane: own,
        agent: Some(ObservedAgent { kind: AgentKind::Vibe, session_id: Some(SESSION.into()), pid: 0 }),
    });
    let follow = core.sub_agents_of(own, &worktree).expect("Vibe");
    assert_eq!(follow.agent, AgentKind::Vibe);
    assert_eq!(follow.folder, worktree);
    assert_eq!(follow.session, SESSION);

    let added = Command::AddTab {
        project,
        title: Some("fix".into()),
        working_dir: Some(worktree.clone()),
        after: None,
        follow: Some(Box::new(follow)),
    };
    let Outcome::Tab(tab) = core.dispatch(added).unwrap() else { panic!() };
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    assert_eq!(only_pane(&core), own, "not gone to");
    let handle = core.terminal(pane).expect("shows them though nobody looks");
    assert_eq!((handle.following(), handle.is_running()), (Some(vec![]), false));

    let command = format!("cd {} && make it", worktree.display());
    write_vibe_sub_agent(dir.path(), &project_dir, SESSION, SUB, "Fix the login", &command, false);
    wait_for_text(&mut core, pane, "all green");
    let shown = screen_text(&core, pane);
    assert!(shown.contains("Fix the login") && shown.contains("make it"), "{shown}");
    assert!(!shown.contains("cd "), "the change of directory is stripped: {shown}");
    assert_eq!(handle.title().as_deref(), Some("Fix the login"));
    assert!(handle.activity().agent_working);
    assert_eq!(
        handle.activity().programs,
        [Program { name: "Fix the login".into(), agent: Some(AgentKind::Vibe), started_by: Some(AgentKind::Vibe) }]
    );

    write_vibe_sub_agent(dir.path(), &project_dir, SESSION, SUB, "Fix the login", &command, true);
    wait_for(&mut core, Duration::from_secs(10), |_, _| handle.activity().is_idle());

    // The Vibe home and current history chunks rebuild the view after restart.
    drop(handle);
    drop(core);
    let mut core = open(dir.path());
    assert!(core.terminal(pane).is_none());
    core.dispatch(Command::SelectTab(tab)).unwrap();
    wait_for_text(&mut core, pane, "all green");

    let Outcome::Pane(shell) = core.dispatch(Command::SplitPane { pane, axis: Axis::Horizontal }).unwrap() else {
        panic!()
    };
    wait_for_text(&mut core, shell, "a-shell");
    let handle = core.terminal(pane).unwrap();
    assert!(handle.following().is_some_and(|shown| shown.len() == 1));
    core.dispatch(Command::RestartPane(pane)).unwrap();
    wait_for_text(&mut core, pane, "a-shell");
    assert!(handle.following().is_none() && handle.is_running());
    assert_eq!(core.state().pane(pane).unwrap().follow, None);
}

#[test]
fn groups_keep_their_projects_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let mut project = |name: &str| match core
        .dispatch(Command::CreateProject { name: name.into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap()
    {
        Outcome::Project(p) => p,
        _ => panic!(),
    };
    let (a, b, c, d) = (project("a"), project("b"), project("c"), project("d"));
    // Each project with its group, in list order.
    let list = |core: &Core| core.state().projects.iter().map(|p| (p.id, p.group)).collect::<Vec<_>>();

    // Dropped on a project without a group: the two make a new group where that project was.
    let Outcome::Group(g) = core.dispatch(Command::GroupProjects { project: c, with: a }).unwrap() else {
        panic!("expected a new group")
    };
    assert_eq!(list(&core), [(a, Some(g)), (c, Some(g)), (b, None), (d, None)]);
    assert_eq!(core.state().group(g).unwrap().name, NEW_GROUP_NAME);
    // Dropped on a project in a group: it joins that group, just after it.
    assert_eq!(core.dispatch(Command::GroupProjects { project: d, with: a }).unwrap(), Outcome::None);
    assert_eq!(list(&core), [(a, Some(g)), (d, Some(g)), (c, Some(g)), (b, None)]);
    assert!(core.dispatch(Command::GroupProjects { project: d, with: d }).is_err());

    // A group's projects can't be split up.
    let before = list(&core);
    assert!(core.dispatch(Command::MoveProject { project: b, to_index: 1, group: None }).is_err());
    assert!(core.dispatch(Command::MoveProject { project: a, to_index: 3, group: Some(g) }).is_err());
    assert_eq!(list(&core), before, "refused moves change nothing");
    // But a project can move in among them, or out next to them.
    core.dispatch(Command::MoveProject { project: b, to_index: 1, group: Some(g) }).unwrap();
    assert_eq!(list(&core), [(a, Some(g)), (b, Some(g)), (d, Some(g)), (c, Some(g))]);
    core.dispatch(Command::MoveProject { project: c, to_index: 3, group: None }).unwrap();
    assert_eq!(list(&core), [(a, Some(g)), (b, Some(g)), (d, Some(g)), (c, None)]);

    // A group moves with all its projects, and not into another group.
    core.dispatch(Command::MoveGroup { group: g, to_index: 1 }).unwrap();
    assert_eq!(list(&core), [(c, None), (a, Some(g)), (b, Some(g)), (d, Some(g))]);
    let Outcome::Group(h) = core.dispatch(Command::GroupProjects { project: d, with: c }).unwrap() else { panic!() };
    assert_eq!(list(&core), [(c, Some(h)), (d, Some(h)), (a, Some(g)), (b, Some(g))]);
    assert!(core.dispatch(Command::MoveGroup { group: g, to_index: 1 }).is_err());
    core.dispatch(Command::MoveGroup { group: g, to_index: 0 }).unwrap();
    assert_eq!(list(&core), [(a, Some(g)), (b, Some(g)), (c, Some(h)), (d, Some(h))]);

    core.dispatch(Command::RenameGroup { group: g, name: " work ".into() }).unwrap();
    assert!(core.dispatch(Command::RenameGroup { group: g, name: "  ".into() }).is_err());
    core.dispatch(Command::SetGroupCollapsed { group: g, collapsed: true }).unwrap();
    drop(core);
    let mut core = open(dir.path());
    assert_eq!(list(&core), [(a, Some(g)), (b, Some(g)), (c, Some(h)), (d, Some(h))]);
    let group = core.state().group(g).unwrap();
    assert_eq!((group.name.as_str(), group.collapsed), ("work", true));

    // A group goes away with its last project, whether moved out or deleted.
    core.dispatch(Command::MoveProject { project: c, to_index: 0, group: None }).unwrap();
    assert!(core.state().group(h).is_some());
    core.dispatch(Command::MoveProject { project: d, to_index: 0, group: None }).unwrap();
    assert!(core.state().group(h).is_none());
    core.dispatch(Command::DeleteProject(a)).unwrap();
    core.dispatch(Command::DeleteProject(b)).unwrap();
    assert!(core.state().groups.is_empty());
    assert_eq!(list(&core), [(d, None), (c, None)]);
    drop(core);
    let core = open(dir.path());
    assert!(core.state().groups.is_empty());
    assert_eq!(list(&core), [(d, None), (c, None)]);
}

fn create_project(core: &mut Core, name: &str, dir: &Path) -> ProjectId {
    match core
        .dispatch(Command::CreateProject { name: name.into(), working_dir: dir.into(), shell: None, host: None })
        .unwrap()
    {
        Outcome::Project(p) => p,
        other => panic!("{other:?}"),
    }
}

fn listed(core: &Core) -> Vec<ProjectId> {
    core.state().projects.iter().map(|p| p.id).collect()
}

fn archived(core: &Core) -> Vec<ProjectId> {
    core.state().archived.iter().map(|a| a.project.id).collect()
}

#[test]
fn archived_projects_come_back_as_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let (a, p, b, tab, pane) = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(printer("marker-arch", None)))).unwrap();
        let a = create_project(&mut core, "a", dir.path());
        let p = create_project(&mut core, "p", dir.path());
        let b = create_project(&mut core, "b", dir.path());
        core.dispatch(Command::SelectProject(p)).unwrap();
        let tab = core.state().active_tab().unwrap().id;
        let pane = only_pane(&core);
        core.dispatch(Command::CreateTab { project: p, title: Some("second".into()), working_dir: None }).unwrap();
        core.dispatch(Command::SelectTab(tab)).unwrap();
        core.dispatch(Command::SetResumeCommand { pane, command: Some("echo resumed-ok".into()) }).unwrap();
        core.dispatch(Command::CreateTask { project: p, title: "t".into(), tab: Some(tab) }).unwrap();
        core.dispatch(Command::CreateNote { project: p, title: None }).unwrap();
        wait_for_text(&mut core, pane, "marker-arch");
        core.terminal(pane).unwrap().text("typed-ok\r");
        wait_for_text(&mut core, pane, "typed-ok");

        core.dispatch(Command::ArchiveProject(p)).unwrap();
        assert_eq!(listed(&core), [a, b]);
        assert_eq!(archived(&core), [p]);
        assert!(core.terminal(pane).is_none(), "its terminals stop");
        assert_eq!(core.state().selected_project, Some(b), "the next one is selected");
        let s = core.state();
        assert!(s.tab(tab).is_none() && s.pane(pane).is_none() && s.tasks.is_empty() && s.notes.is_empty());
        let kept = s.archived(p).unwrap();
        assert_eq!((kept.tabs.len(), kept.tasks.len(), kept.notes.len()), (2, 1, 1));
        assert!(core.dispatch(Command::SelectProject(p)).is_err(), "not in the list");
        assert!(core.dispatch(Command::CreateTab { project: p, title: None, working_dir: None }).is_err());
        assert!(core.dispatch(Command::ArchiveProject(p)).is_err(), "archived already");
        (a, p, b, tab, pane)
    };

    let mut core = open(dir.path());
    assert_eq!(listed(&core), [a, b]);
    assert_eq!(archived(&core), [p]);
    assert_eq!(core.state().selected_project, Some(b));

    core.dispatch(Command::RestoreProject(p)).unwrap();
    assert_eq!(listed(&core), [a, p, b], "where it was");
    assert!(core.state().archived.is_empty());
    assert_eq!(core.state().selected_project, Some(p), "and selected");
    assert_eq!(core.state().active_tab().unwrap().id, tab);
    assert_eq!(core.state().tasks_of(p).count(), 1);
    assert_eq!(core.state().notes_of(p).count(), 1);
    // Its terminal starts as after a restart: its old screen, then its resume command.
    wait_for_text(&mut core, pane, "typed-ok");
    wait_for_text(&mut core, pane, "resumed-ok");
    assert!(core.dispatch(Command::RestoreProject(p)).is_err(), "restored already");
    drop(core);
    let core = open(dir.path());
    assert_eq!(listed(&core), [a, p, b]);
    assert!(core.state().archived.is_empty());
}

#[test]
fn archived_projects_whose_folder_is_gone_stay_archived() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let a = create_project(&mut core, "a", dir.path());
    let gone = create_project(&mut core, "gone", &folder);
    core.dispatch(Command::ArchiveProject(gone)).unwrap();
    assert_eq!(core.state().selected_project, Some(a), "the one before, when it was last");
    // Windows keeps the folder while the stopped shell is still on its way out.
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(e) = std::fs::remove_dir(&folder) {
        assert!(Instant::now() < deadline, "{e}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(core.dispatch(Command::RestoreProject(gone)).is_err());
    assert_eq!(archived(&core), [gone]);

    // It can still be deleted.
    core.dispatch(Command::DeleteProject(gone)).unwrap();
    assert!(core.state().archived.is_empty());
    assert_eq!(listed(&core), [a]);
    drop(core);
    let core = open(dir.path());
    assert!(core.state().archived.is_empty());
    assert_eq!(listed(&core), [a]);
}

#[test]
fn groups_are_archived_restored_and_deleted_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let [a, b, c, d, e, f] = ["a", "b", "c", "d", "e", "f"].map(|n| create_project(&mut core, n, dir.path()));
    let Outcome::Group(g) = core.dispatch(Command::GroupProjects { project: c, with: b }).unwrap() else { panic!() };
    let Outcome::Group(h) = core.dispatch(Command::GroupProjects { project: f, with: e }).unwrap() else { panic!() };
    core.dispatch(Command::SelectProject(c)).unwrap();

    core.dispatch(Command::ArchiveGroup(g)).unwrap();
    assert_eq!(listed(&core), [a, d, e, f]);
    assert_eq!(core.state().selected_project, Some(d), "the project after the group");
    assert!(core.state().group(g).is_some(), "the group stays, for its archived projects");
    assert!(core.dispatch(Command::ArchiveGroup(g)).is_err(), "nothing of it is listed");
    drop(core);

    let mut core = open(dir.path());
    assert_eq!(listed(&core), [a, d, e, f]);
    let mut kept = archived(&core);
    kept.sort();
    assert_eq!(kept, [b, c]);
    assert!(core.state().archived.iter().all(|x| x.project.group == Some(g)));
    core.dispatch(Command::RestoreGroup(g)).unwrap();
    assert_eq!(listed(&core), [a, b, c, d, e, f], "back where they were, together");
    assert!(core.state().projects_in(g).count() == 2);
    assert_eq!(core.state().selected_project, Some(b));

    // A group's archived projects stay when its listed ones are deleted.
    core.dispatch(Command::ArchiveProject(e)).unwrap();
    core.dispatch(Command::DeleteGroup { group: h, archived: false }).unwrap();
    assert_eq!(listed(&core), [a, b, c, d]);
    assert_eq!(archived(&core), [e]);
    assert!(core.state().group(h).is_some());
    // Restored, one comes back into its group.
    core.dispatch(Command::RestoreProject(e)).unwrap();
    assert_eq!(core.state().project(e).unwrap().group, Some(h));
    assert_eq!(listed(&core), [a, b, c, d, e]);

    core.dispatch(Command::ArchiveProject(e)).unwrap();
    core.dispatch(Command::DeleteGroup { group: h, archived: true }).unwrap();
    assert!(core.state().archived.is_empty());
    assert!(core.state().group(h).is_none(), "gone with its last project");
    core.dispatch(Command::DeleteGroup { group: g, archived: false }).unwrap();
    assert_eq!(listed(&core), [a, d]);
    assert!(core.state().groups.is_empty());
    drop(core);
    let core = open(dir.path());
    assert_eq!(listed(&core), [a, d]);
    assert!(core.state().groups.is_empty() && core.state().archived.is_empty());
}

const CRASH_CHILD_ENV: &str = "TERMINALROOSTER_TEST_CRASH_CHILD";

/// Runs in a child process: builds some state, then aborts without cleanup.
fn crash_child(dir: &Path) -> ! {
    let mut core = open(dir);
    core.dispatch(Command::SetDefaultShell(Some(printer("crash-marker", None)))).unwrap();
    let Outcome::Project(p) = core
        .dispatch(Command::CreateProject { name: "survivor".into(), working_dir: dir.into(), shell: None, host: None })
        .unwrap()
    else {
        panic!()
    };
    let tab = core.state().active_tab().unwrap().id;
    core.dispatch(Command::CreateTask { project: p, title: "persist me".into(), tab: Some(tab) }).unwrap();
    let pane = only_pane(&core);
    core.dispatch(Command::SplitPane { pane, axis: Axis::Horizontal }).unwrap();
    wait_for_text(&mut core, pane, "crash-marker");
    // Only terminals someone typed in are saved.
    core.terminal(pane).unwrap().text("typed-before-crash\r");
    wait_for_text(&mut core, pane, "typed-before-crash");
    // Wait for the periodic autosave rather than forcing a save.
    std::thread::sleep(Duration::from_millis(800));
    core.dispatch(Command::RenameTab { tab, title: "after-save".into() }).unwrap();
    core.flush();
    std::process::abort();
}

#[test]
fn state_survives_a_crash() {
    if let Some(dir) = std::env::var_os(CRASH_CHILD_ENV) {
        crash_child(Path::new(&dir));
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "state_survives_a_crash", "--nocapture", "--test-threads=1"])
        .env(CRASH_CHILD_ENV, dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "child should have aborted");

    // The crashed process's lock is gone, and everything it committed is back.
    let mut core = open(dir.path());
    let s = core.state();
    assert_eq!(s.projects.len(), 1);
    assert_eq!(s.projects[0].name, "survivor");
    let tab = s.active_tab().unwrap();
    assert_eq!(tab.title, "after-save");
    assert_eq!(tab.layout.panes().len(), 2);
    assert!(matches!(tab.layout, Layout::Split { axis: Axis::Horizontal, .. }));
    assert_eq!(s.tasks[0].title, "persist me");
    assert_eq!(s.open_task_count(tab.id), 1);
    let pane = tab.layout.first_pane();
    wait_for_text(&mut core, pane, "typed-before-crash");
    let text = screen_text(&core, pane);
    assert!(text.contains("crash-marker"), "{text}");
}

#[test]
fn closed_terminals_end_their_shells() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("x", None)))).unwrap();
    let Outcome::Project(p) = core
        .dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap()
    else {
        panic!()
    };
    // Closed as soon as they start: on Windows, closing a console before
    // its shell is up does not end the shell, which runs on without a
    // window (and keeps its folder from being deleted).
    let mut shells = Vec::new();
    for _ in 0..3 {
        let Outcome::Tab(tab) =
            core.dispatch(Command::CreateTab { project: p, title: None, working_dir: None }).unwrap()
        else {
            panic!()
        };
        let pane = core.state().tab(tab).unwrap().layout.first_pane();
        // A thread starts it.
        wait_for(&mut core, Duration::from_secs(15), |c, _| {
            let pid = c.terminal(pane).and_then(|h| h.shell_pid());
            shells.extend(pid);
            pid.is_some()
        });
        core.dispatch(Command::DeleteTab(tab)).unwrap();
    }
    assert_eq!(shells.len(), 3);
    // Dropping the core waits for them, as the process may exit right after.
    drop(core);
    let shells = LeftDir { pids: shells, ..Default::default() };
    assert!(shells.wait(Duration::from_secs(1)), "shells outlived their terminals");
}

#[test]
fn palette_can_change_at_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(printer("colors", None)))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    wait_for_text(&mut core, pane, "colors");
    let handle = core.terminal(pane).unwrap();
    let dark_bg = Palette::default().get(257);
    handle.with_content(|c| assert_eq!(c.default_bg, dark_bg));

    let white = Rgb::new(255, 255, 255);
    let black = Rgb::new(0, 0, 0);
    core.set_palette(Palette::new([black; 16], black, white, black, Rgb::new(200, 220, 255)));
    handle.with_content(|c| {
        assert_eq!(c.default_bg, white);
        assert_eq!(c.default_fg, black);
        assert!(c.cells.iter().all(|cell| cell.bg == white || cell.selected));
    });
}

/// A stand-in for Claude Code: registers `sessions/<pid>.json` the way the
/// real CLI does, then runs until interrupted.
#[cfg(unix)]
fn fake_claude(dir: &Path, homes: &AgentHomes) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let sessions = homes.claude.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("claude");
    let script = format!(
        "#!/bin/sh\nprintf '{{\"pid\": %s, \"sessionId\": \"%s\", \"kind\": \"interactive\"}}' $$ \"$1\" > \"{}/$$.json\"\n\
         echo \"FAKE-CLAUDE running $1\"\nwhile :; do sleep 1; done\n",
        sessions.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn agents_started_by_hand_are_detected_and_resumed_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let homes = AgentHomes {
        claude: dir.path().join("claude-home"),
        codex: dir.path().join("codex-home"),
        grok: dir.path().join("grok-home"),
        antigravity: dir.path().join("antigravity-home"),
        vibe: dir.path().join("vibe-home"),
    };
    let fake = fake_claude(dir.path(), &homes);
    let open_with_homes = || {
        Core::open(Config {
            data_dir: Some(dir.path().join("data")),
            autosave_interval: Duration::from_millis(200),
            agent_homes: homes.clone(),
            ..Default::default()
        })
        .unwrap()
    };
    let agent_of = |c: &Core, pane: PaneId| c.state().pane(pane).and_then(|p| p.agent.clone());
    let wait_agent = |c: &mut Core, pane: PaneId, want: Option<&str>| {
        wait_for(c, Duration::from_secs(20), |c, _| {
            agent_of(c, pane).and_then(|a| a.session_id).as_deref() == want
                && (want.is_none() || agent_of(c, pane).is_some_and(|a| a.kind == AgentKind::Claude))
        });
    };
    const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
    const C: &str = "cccccccc-0000-4000-8000-000000000003";

    let pane;
    {
        let mut core = open_with_homes();
        core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
        core.dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: dir.path().into(),
            shell: None,
            host: None,
        })
        .unwrap();
        pane = only_pane(&core);
        let term = core.terminal(pane).unwrap();
        std::thread::sleep(Duration::from_millis(500));

        // Typed by hand, not through "Start agent".
        term.text(&format!("{} {A}\r", fake.display()));
        wait_for_text(&mut core, pane, &format!("FAKE-CLAUDE running {A}"));
        wait_agent(&mut core, pane, Some(A));

        // `/clear` rewrites the registry with a new session id.
        let reg = std::fs::read_dir(homes.claude.join("sessions")).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(&reg).unwrap().replace(A, B);
        std::fs::write(&reg, text).unwrap();
        wait_agent(&mut core, pane, Some(B));

        // Quitting the agent clears it.
        term.write(vec![3u8]);
        wait_for(&mut core, Duration::from_secs(20), |c, _| agent_of(c, pane).is_none());

        term.text(&format!("{} {C}\r", fake.display()));
        wait_agent(&mut core, pane, Some(C));
        // C has a saved conversation, so it can be resumed.
        std::fs::create_dir_all(homes.claude.join("projects/p")).unwrap();
        std::fs::write(homes.claude.join(format!("projects/p/{C}.jsonl")), "{}").unwrap();
    }

    let mut core = open_with_homes();
    assert_eq!(agent_of(&core, pane).and_then(|a| a.session_id).as_deref(), Some(C));
    wait_for_text(&mut core, pane, &format!("claude --resume {C}"));
}

/// A stand-in `vibe` that takes a session lease like the real one: writes
/// `logs/session/active/<id>.lock.json` naming its own pid, then keeps running.
#[cfg(unix)]
fn fake_vibe(dir: &Path, homes: &AgentHomes) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let active = homes.vibe.join("logs/session/active");
    std::fs::create_dir_all(&active).unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("vibe");
    let script = format!(
        "#!/bin/sh\nid=\"$1\"\n\
         printf '{{\"acquired_at\":\"%s\",\"lease_version\":1,\"process_id\":%s,\"session_id\":\"%s\"}}' \
         \"$(date -u +%Y-%m-%dT%H:%M:%S.000Z)\" $$ \"$id\" > \"{}/$id.lock.json\"\n\
         echo \"FAKE-VIBE running $id\"\nwhile :; do sleep 1; done\n",
        active.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A stand-in `vibe` that has started but has not named a session yet: no
/// lease is written, so a detector sees a live Vibe with no session id.
#[cfg(unix)]
fn fake_vibe_without_a_session(dir: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("vibe");
    std::fs::write(&path, "#!/bin/sh\necho FAKE-VIBE unresolved\nwhile :; do sleep 1; done\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn vibe_follow_waits_for_a_live_session_id() {
    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    let fake = fake_vibe_without_a_session(dir.path());
    let mut core = Core::open(Config {
        data_dir: Some(dir.path().join("data")),
        autosave_interval: Duration::from_secs(3600),
        agent_homes: homes.clone(),
        ..Default::default()
    })
    .unwrap();
    core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    core.terminal(pane).unwrap().text(&format!("{}\r", fake.display()));
    wait_for_text(&mut core, pane, "FAKE-VIBE unresolved");
    // A record from before /clear must not stand in for the live session that
    // has not named itself yet.
    core.apply_event(&Event::AgentObserved {
        pane,
        agent: Some(ObservedAgent { kind: AgentKind::Vibe, session_id: Some(A.into()), pid: 0 }),
    });
    let shell = core.terminal(pane).unwrap().shell_pid().unwrap();
    let mut detector = detect::Detector::new(homes);
    let live = detector
        .scan(&[(pane, shell)])
        .into_iter()
        .find_map(|(p, agent)| (p == pane).then_some(agent))
        .flatten()
        .expect("the fake Vibe is visible");
    assert_eq!((live.kind, live.session_id), (AgentKind::Vibe, None), "the fixture must exercise an unnamed live Vibe");
    let worktree = dir.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    assert_eq!(core.follow_choice(pane, &worktree), FollowChoice::Unresolved(AgentKind::Vibe));
    assert_eq!(core.sub_agents_of(pane, &worktree), None, "the compatibility helper has no target yet");
}

#[test]
fn a_vibe_without_a_session_does_not_keep_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    const VIBE: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const CODEX: &str = "cccccccc-0000-4000-8000-000000000003";
    let observe = |core: &mut Core, kind, session_id| {
        core.apply_event(&Event::AgentObserved { pane, agent: Some(ObservedAgent { kind, session_id, pid: 0 }) });
    };
    observe(&mut core, AgentKind::Vibe, Some(VIBE.into()));
    observe(&mut core, AgentKind::Vibe, None);
    assert_eq!(core.state().pane(pane).unwrap().agent.as_ref().and_then(|a| a.session_id.as_deref()), None);
    // Codex still keeps the thread it was resumed into until it reports one.
    observe(&mut core, AgentKind::Codex, Some(CODEX.into()));
    observe(&mut core, AgentKind::Codex, None);
    assert_eq!(core.state().pane(pane).unwrap().agent.as_ref().and_then(|a| a.session_id.as_deref()), Some(CODEX));
}

#[cfg(unix)]
#[test]
fn vibe_follow_uses_the_live_session_after_clear() {
    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    let fake = fake_vibe(dir.path(), &homes);
    let mut core = Core::open(Config {
        data_dir: Some(dir.path().join("data")),
        autosave_interval: Duration::from_secs(3600),
        agent_homes: homes.clone(),
        ..Default::default()
    })
    .unwrap();
    core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
    core.terminal(pane).unwrap().text(&format!("{} {A}\r", fake.display()));
    wait_for_text(&mut core, pane, &format!("FAKE-VIBE running {A}"));
    let active = homes.vibe.join("logs/session/active");
    let lock = std::fs::read_to_string(active.join(format!("{A}.lock.json"))).unwrap();
    std::fs::remove_file(active.join(format!("{A}.lock.json"))).unwrap();
    std::fs::write(active.join(format!("{B}.lock.json")), lock.replace(A, B)).unwrap();
    // The periodic scan is disabled; this is the stale record left by /clear.
    core.apply_event(&Event::AgentObserved {
        pane,
        agent: Some(ObservedAgent { kind: AgentKind::Vibe, session_id: Some(A.into()), pid: 0 }),
    });
    let shell = core.terminal(pane).unwrap().shell_pid().unwrap();
    let mut detector = detect::Detector::new(homes);
    let live = detector
        .scan(&[(pane, shell)])
        .into_iter()
        .find_map(|(p, agent)| (p == pane).then_some(agent))
        .flatten()
        .expect("the fake Vibe is visible");
    assert_eq!(live.session_id.as_deref(), Some(B), "the fixture must exercise a live /clear");
    let worktree = dir.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    let follow = core.sub_agents_of(pane, &worktree).expect("live Vibe supports following");
    assert_eq!(follow.session, B, "the stale recorded session won over the live one");
}

#[cfg(unix)]
#[test]
fn vibe_follow_does_not_override_a_live_codex() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    std::fs::create_dir_all(&homes.codex).unwrap();
    std::fs::write(homes.codex.join("config.toml"), "").unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("codex");
    std::fs::write(&fake, "#!/bin/sh\necho FAKE-CODEX\nwhile :; do sleep 1; done\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut core = Core::open(Config {
        data_dir: Some(dir.path().join("data")),
        autosave_interval: Duration::from_secs(3600),
        agent_homes: homes.clone(),
        ..Default::default()
    })
    .unwrap();
    core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    core.terminal(pane).unwrap().text(&format!("{}\r", fake.display()));
    wait_for_text(&mut core, pane, "FAKE-CODEX");
    const STALE: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    core.apply_event(&Event::AgentObserved {
        pane,
        agent: Some(ObservedAgent { kind: AgentKind::Vibe, session_id: Some(STALE.into()), pid: 0 }),
    });
    let shell = core.terminal(pane).unwrap().shell_pid().unwrap();
    let mut detector = detect::Detector::new(homes);
    let live = detector
        .scan(&[(pane, shell)])
        .into_iter()
        .find_map(|(p, agent)| (p == pane).then_some(agent))
        .flatten()
        .expect("the fake Codex is visible");
    assert_eq!(live.kind, AgentKind::Codex, "the fixture must exercise a live unsupported agent");
    let worktree = dir.path().join("worktree");
    std::fs::create_dir(&worktree).unwrap();
    assert_eq!(core.sub_agents_of(pane, &worktree), None, "a stale Vibe record hid the live Codex");
}

#[cfg(unix)]
#[test]
fn vibe_started_by_hand_is_detected_and_resumed_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    let fake = fake_vibe(dir.path(), &homes);
    let active = homes.vibe.join("logs/session/active");
    let open_with_homes = || {
        Core::open(Config {
            data_dir: Some(dir.path().join("data")),
            autosave_interval: Duration::from_millis(200),
            agent_homes: homes.clone(),
            ..Default::default()
        })
        .unwrap()
    };
    let agent_of = |c: &Core, pane: PaneId| c.state().pane(pane).and_then(|p| p.agent.clone());
    let wait_agent = |c: &mut Core, pane: PaneId, want: Option<&str>| {
        wait_for(c, Duration::from_secs(20), |c, _| {
            agent_of(c, pane).and_then(|a| a.session_id).as_deref() == want
                && (want.is_none() || agent_of(c, pane).is_some_and(|a| a.kind == AgentKind::Vibe))
        })
    };
    const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
    const C: &str = "cccccccc-0000-4000-8000-000000000003";

    let pane;
    {
        let mut core = open_with_homes();
        core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
        core.dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: dir.path().into(),
            shell: None,
            host: None,
        })
        .unwrap();
        pane = only_pane(&core);
        let term = core.terminal(pane).unwrap();
        std::thread::sleep(Duration::from_millis(500));

        // Typed by hand, not through "Start agent".
        term.text(&format!("{} {A}\r", fake.display()));
        wait_for_text(&mut core, pane, &format!("FAKE-VIBE running {A}"));
        wait_agent(&mut core, pane, Some(A));

        // `/clear`: the old lease is released and a new one taken by the same process.
        let lock = std::fs::read_to_string(active.join(format!("{A}.lock.json"))).unwrap();
        std::fs::remove_file(active.join(format!("{A}.lock.json"))).unwrap();
        std::fs::write(active.join(format!("{B}.lock.json")), lock.replace(A, B)).unwrap();
        wait_agent(&mut core, pane, Some(B));

        // Quitting the agent clears it.
        term.write(vec![3u8]);
        wait_for(&mut core, Duration::from_secs(20), |c, _| agent_of(c, pane).is_none());

        term.text(&format!("{} {C}\r", fake.display()));
        wait_agent(&mut core, pane, Some(C));
        // C has a saved conversation, so it can be resumed.
        std::fs::create_dir_all(homes.vibe.join(format!("logs/session/unified/{C}"))).unwrap();
    }

    let mut core = open_with_homes();
    assert_eq!(agent_of(&core, pane).and_then(|a| a.session_id).as_deref(), Some(C));
    wait_for_text(&mut core, pane, &format!("vibe --resume {C}"));
}

#[cfg(unix)]
#[test]
fn codex_hook_reports_pin_threads_to_the_right_terminal() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    std::fs::create_dir_all(&homes.codex).unwrap();
    std::fs::write(homes.codex.join("config.toml"), "").unwrap();
    // A stand-in `codex` that just keeps running.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("codex");
    std::fs::write(&fake, "#!/bin/sh\necho FAKE-CODEX\nwhile :; do sleep 1; done\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut core = open(dir.path());
    assert!(core.codex_hook_status().codex_found);
    assert_eq!(core.codex_hook_status().installed_in, None);
    let hooks_file = core.install_codex_hook().unwrap();
    let hooks: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&hooks_file).unwrap()).unwrap();
    let command = hooks["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"].as_str().unwrap().to_owned();

    core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let one = only_pane(&core);
    let Outcome::Pane(two) = core.dispatch(Command::SplitPane { pane: one, axis: Axis::Vertical }).unwrap() else {
        panic!()
    };
    std::thread::sleep(Duration::from_millis(500));
    for pane in [one, two] {
        core.terminal(pane).unwrap().text(&format!("{}\r", fake.display()));
        wait_for_text(&mut core, pane, "FAKE-CODEX");
    }
    let codex_session = |c: &Core, pane: PaneId| {
        c.state().pane(pane).and_then(|p| p.agent.clone()).filter(|a| a.kind == AgentKind::Codex).map(|a| a.session_id)
    };
    wait_for(&mut core, Duration::from_secs(20), |c, _| {
        codex_session(c, one) == Some(None) && codex_session(c, two) == Some(None)
    });

    // What Codex does on a prompt: run the hook with the event on stdin.
    let enter = KeyInput { key: Key::Named(NamedKey::Enter), mods: Modifiers::NONE, text: None };
    let report = |thread: &str| {
        let event = serde_json::json!({
            "session_id": thread, "cwd": dir.path(), "hook_event_name": "UserPromptSubmit", "prompt": "hi"
        });
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(event.to_string().as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    };
    const X: &str = "01a1e20f-eb7a-7971-a81c-602f1b0f4201";
    const Y: &str = "01a1e20f-eb7a-7971-a81c-602f1b0f4202";
    core.terminal(two).unwrap().key(&enter);
    report(X);
    wait_for(&mut core, Duration::from_secs(20), |c, _| codex_session(c, two) == Some(Some(X.into())));
    std::thread::sleep(Duration::from_millis(600));
    core.terminal(one).unwrap().key(&enter);
    report(Y);
    wait_for(&mut core, Duration::from_secs(20), |c, _| codex_session(c, one) == Some(Some(Y.into())));
    assert_eq!(codex_session(&core, two), Some(Some(X.into())), "pinned threads stay put");
    assert!(core.codex_hook_last_report().is_some());

    core.remove_codex_hook().unwrap();
    assert!(!hooks_file.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn antigravity_started_by_hand_is_detected_and_resumed_exactly() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let homes = test_homes(dir.path());
    let presence = homes.antigravity.join("presence");
    let conversations = homes.antigravity.join("conversations");
    std::fs::create_dir_all(&presence).unwrap();
    std::fs::create_dir_all(&conversations).unwrap();

    // A stand-in `agy` that holds its presence lock open, just like the real CLI.
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("agy");
    let script = format!(
        "#!/bin/sh\nexec 9>\"{}/$1.lock\"\necho \"FAKE-AGY running $1\"\nwhile :; do sleep 1; done\n",
        presence.display()
    );
    std::fs::write(&fake, script).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let agent_of = |c: &Core, pane: PaneId| c.state().pane(pane).and_then(|p| p.agent.clone());
    const A: &str = "5b161d7d-f369-4bf2-a5f5-37aced5dee01";
    const B: &str = "5b161d7d-f369-4bf2-a5f5-37aced5dee02";

    let pane;
    {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some("sh".into()))).unwrap();
        core.dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: dir.path().into(),
            shell: None,
            host: None,
        })
        .unwrap();
        pane = only_pane(&core);
        let term = core.terminal(pane).unwrap();
        std::thread::sleep(Duration::from_millis(500));

        term.text(&format!("{} {A}\r", fake.display()));
        wait_for_text(&mut core, pane, &format!("FAKE-AGY running {A}"));
        wait_for(&mut core, Duration::from_secs(20), |c, _| {
            agent_of(c, pane).is_some_and(|a| a.kind == AgentKind::Antigravity && a.session_id.as_deref() == Some(A))
        });

        // Quitting `agy` clears it.
        term.write(vec![3u8]);
        wait_for(&mut core, Duration::from_secs(20), |c, _| agent_of(c, pane).is_none());

        // Start a second conversation with a saved `.db` file so it resumes.
        std::fs::write(conversations.join(format!("{B}.db")), "").unwrap();
        term.text(&format!("{} {B}\r", fake.display()));
        wait_for_text(&mut core, pane, &format!("FAKE-AGY running {B}"));
        wait_for(&mut core, Duration::from_secs(20), |c, _| {
            agent_of(c, pane).is_some_and(|a| a.kind == AgentKind::Antigravity && a.session_id.as_deref() == Some(B))
        });
    }

    let mut core = open(dir.path());
    assert_eq!(agent_of(&core, pane).and_then(|a| a.session_id).as_deref(), Some(B));
    wait_for_text(&mut core, pane, &format!("agy --resume {B}"));
}

/// Windows builds the command line by joining the program and its arguments:
/// a program under `C:\Program Files` and an argument with spaces must both
/// arrive intact. Uses Git Bash, so it is skipped where that is not installed.
#[cfg(windows)]
#[test]
fn windows_shell_paths_and_arguments_keep_their_spaces() {
    use termroost_core::session::shell;
    let Some(git_bash) = shell::detect_shells().into_iter().find(|o| o.name == "Git Bash") else {
        eprintln!("Git Bash is not installed; skipping");
        return;
    };
    let bash = shell::split_command_line(&git_bash.command).unwrap().program;
    // Before arguments were quoted, bash got `-c echo` and printed an empty line.
    let command = shell::join_command_line(&[bash.as_str(), "-c", "echo spaced  args-ok; exec cat"]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(command))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    wait_for_text(&mut core, pane, "spaced args-ok");
}

/// Moving a session (as after making a git worktree) restarts its idle shells
/// in the new directory and leaves a terminal that runs a program alone.
#[test]
fn a_saved_follow_view_resumes_when_it_is_asked_for_again() {
    const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-feature");
    for path in [&project_dir, &worktree] {
        std::fs::create_dir_all(path).unwrap();
    }
    let mut core = open(dir.path());
    let project = create_project(&mut core, "app", &project_dir);
    let follow = Follow { agent: AgentKind::Vibe, folder: worktree.clone(), session: SESSION.into() };
    let added = Command::AddTab {
        project,
        title: Some("feature".into()),
        working_dir: Some(worktree),
        after: None,
        follow: Some(Box::new(follow.clone())),
    };
    let Outcome::Tab(tab) = core.dispatch(added).unwrap() else { panic!() };
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    assert!(core.terminal(pane).unwrap().following().is_some());

    // A restart keeps the tab and its follow record, but not its reader.
    drop(core);
    let mut core = open(dir.path());
    assert!(core.terminal(pane).is_none());
    assert_eq!(core.state().pane(pane).unwrap().follow.as_deref(), Some(&follow));

    // A different session must not displace the saved one.
    let other = Follow { session: "another-session".into(), ..follow.clone() };
    let refused = core.dispatch(Command::FollowTab { tab, follow: Box::new(other) }).unwrap_err();
    assert!(refused.to_string().contains("another agent or session"), "{refused}");
    assert!(core.terminal(pane).is_none());

    // The same one starts again without selecting the session.
    core.dispatch(Command::FollowTab { tab, follow: Box::new(follow) }).unwrap();
    let handle = core.terminal(pane).expect("the saved follow view resumes");
    assert!(handle.following().is_some());
}

#[test]
fn relocating_a_session_moves_idle_shells_only() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let moved = dir.path().join("moved-here");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&moved).unwrap();
    // A plain interactive shell. The busy terminal runs a nested shell with a
    // command and no child process, so only its command line shows it is busy.
    // The typed commands print text that differs from the command line
    // itself, so echoed input never matches.
    let (shell, busy_line, show_dir) = if cfg!(windows) {
        ("cmd.exe", "powershell -NoProfile -Command \"Write-Output ('busy'+'-now'); Start-Sleep 60\"", "echo [%CD%]")
    } else {
        ("sh", "sh -c 'echo bu\"\"sy-now; read x'", "echo \"[$PWD]\"")
    };
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
    core.dispatch(Command::CreateProject {
        name: "p".into(),
        working_dir: project_dir.clone(),
        shell: None,
        host: None,
    })
    .unwrap();
    let tab = core.state().active_tab().unwrap().id;
    let idle = only_pane(&core);
    let Outcome::Pane(busy) = core.dispatch(Command::SplitPane { pane: idle, axis: Axis::Vertical }).unwrap() else {
        panic!()
    };
    core.terminal(busy).unwrap().write(format!("{busy_line}\r"));
    wait_for_text(&mut core, busy, "busy-now");
    std::thread::sleep(Duration::from_millis(500));
    // As if both shells had reported a directory of their own.
    for pane in [idle, busy] {
        core.apply_event(&Event::CwdChanged { pane, dir: Some(dir.path().into()) });
    }

    let outcome = core.dispatch(Command::RelocateTab { tab, working_dir: moved.clone() }).unwrap();
    assert_eq!(outcome, Outcome::Relocated { left_running: 1 });
    assert_eq!(core.state().tab(tab).unwrap().working_dir.as_deref(), Some(moved.as_path()));
    // The moved shell forgets where its old one was; the busy one is still there.
    assert_eq!(core.state().pane(idle).unwrap().cwd, None);
    assert_eq!(core.state().pane(busy).unwrap().cwd.as_deref(), Some(dir.path()));
    wait_for_text(&mut core, idle, "moved to");
    std::thread::sleep(Duration::from_millis(500));
    core.terminal(idle).unwrap().write(format!("{show_dir}\r"));
    wait_for_text(&mut core, idle, "moved-here]");
    assert!(!screen_text(&core, busy).contains("moved to"), "{}", screen_text(&core, busy));

    // Back in the project's directory, the session follows the project again.
    core.dispatch(Command::RelocateTab { tab, working_dir: project_dir }).unwrap();
    assert_eq!(core.state().tab(tab).unwrap().working_dir, None);
}

#[test]
fn a_follow_view_refuses_directory_changes() {
    const SESSION: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-feature");
    let elsewhere = dir.path().join("elsewhere");
    for path in [&project_dir, &worktree, &elsewhere] {
        std::fs::create_dir_all(path).unwrap();
    }
    let mut core = open(dir.path());
    let project = create_project(&mut core, "app", &project_dir);
    let follow = Follow { agent: AgentKind::Vibe, folder: worktree.clone(), session: SESSION.into() };
    let added = Command::AddTab {
        project,
        title: Some("feature".into()),
        working_dir: Some(worktree.clone()),
        after: None,
        follow: Some(Box::new(follow.clone())),
    };
    let Outcome::Tab(tab) = core.dispatch(added).unwrap() else { panic!() };
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    let handle = core.terminal(pane).expect("the follow view starts");
    assert_eq!(handle.following(), Some(vec![]));
    for command in [
        Command::SetTabDir { tab, working_dir: Some(elsewhere.clone()) },
        Command::RelocateTab { tab, working_dir: elsewhere.clone() },
    ] {
        let refused = core.dispatch(command).unwrap_err();
        assert!(refused.to_string().contains("showing sub-agents"), "{refused}");
        assert_eq!(core.state().tab(tab).unwrap().working_dir.as_deref(), Some(worktree.as_path()));
        assert_eq!(core.state().pane(pane).unwrap().follow.as_deref(), Some(&follow));
        assert_eq!(handle.following(), Some(vec![]), "the reader still shows its folder");
    }

    // A tab that inherits the project's folder cannot be moved out from under
    // its reader by changing the project directory either.
    let added = Command::AddTab {
        project,
        title: Some("implicit".into()),
        working_dir: None,
        after: None,
        follow: Some(Box::new(follow)),
    };
    let Outcome::Tab(_) = core.dispatch(added).unwrap() else { panic!() };
    let refused = core.dispatch(Command::SetProjectDir { project, working_dir: elsewhere }).unwrap_err();
    assert!(refused.to_string().contains("shows sub-agents"), "{refused}");
    assert_eq!(core.state().project(project).unwrap().working_dir, project_dir);
}

/// A restored terminal starts in the directory its shell last reported.
#[test]
fn restored_terminals_start_where_their_shell_was() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let inner = project_dir.join("restored-here");
    std::fs::create_dir_all(&inner).unwrap();
    let (shell, show_dir) = if cfg!(windows) { ("cmd.exe", "echo [%CD%]") } else { ("sh", "echo \"[$PWD]\"") };
    let pane = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
        core.dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: project_dir.clone(),
            shell: None,
            host: None,
        })
        .unwrap();
        let pane = only_pane(&core);
        // What the shell integration sends after a `cd`.
        core.apply_event(&Event::CwdChanged { pane, dir: Some(inner.clone()) });
        pane
    };

    let restart = || {
        let core = open(dir.path());
        std::thread::sleep(Duration::from_millis(500));
        core.terminal(pane).unwrap().write(format!("{show_dir}\r"));
        core
    };
    let mut core = restart();
    assert_eq!(core.state().pane(pane).unwrap().cwd.as_deref(), Some(inner.as_path()));
    wait_for_text(&mut core, pane, "restored-here]");
    drop(core);

    // Once that directory is gone, it starts in the project's directory.
    std::fs::remove_dir(&inner).unwrap();
    let mut core = restart();
    wait_for_text(&mut core, pane, "app]");
}

/// Anything printed in a terminal can name a folder: one on another
/// computer's share isn't taken, as looking at it logs in there.
#[cfg(windows)]
#[test]
fn network_folders_named_in_a_terminal_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some("cmd /c more".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let pane = only_pane(&core);
    let mut reported = |dir: &str| {
        core.apply_event(&Event::CwdChanged { pane, dir: Some(dir.into()) });
        (core.state().pane(pane).unwrap().cwd.clone(), core.state().pane_dir(pane).unwrap())
    };
    let windows = std::path::PathBuf::from(r"C:\Windows");
    assert_eq!(reported(r"C:\Windows"), (Some(windows.clone()), windows));
    assert_eq!(reported(r"\\not-a-server.invalid\share"), (None, dir.path().into()));
}

/// Waits until `needle` shows `count` times in the terminal.
fn wait_for_count(core: &mut Core, pane: PaneId, needle: &str, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(15);
    wait_for(core, Duration::from_secs(20), |c, _| {
        let text = screen_text(c, pane);
        assert!(Instant::now() < deadline, "timed out waiting for {needle:?} {count} times:\n{text}");
        text.matches(needle).count() >= count
    });
}

/// Each terminal has its own shell history: after a restart, Up brings back
/// the last command typed in that terminal, not the one typed in another.
/// `shell` starts the shell; `history` is the pane's history file;
/// `command(x)` prints `<x>-42`. Returns the two terminals' panes.
fn restored_terminals_keep_their_own_history(
    dir: &Path,
    shell: &str,
    history: impl Fn(PaneId) -> std::path::PathBuf,
    command: impl Fn(&str) -> String,
) -> [PaneId; 2] {
    let wait = Duration::from_secs(15);
    let (a, b) = {
        let mut core = open(dir);
        core.dispatch(Command::SetDefaultShell(Some(shell.to_owned()))).unwrap();
        core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None })
            .unwrap();
        let a = only_pane(&core);
        let Outcome::Pane(b) = core.dispatch(Command::SplitPane { pane: a, axis: Axis::Vertical }).unwrap() else {
            panic!()
        };
        for (pane, x) in [(a, "a"), (b, "b")] {
            // The file is there before the shell reads its first line: what
            // is typed can't end up in the user's own history.
            wait_for(&mut core, wait, |_, _| history(pane).is_file());
            core.terminal(pane).unwrap().write(format!("{}\r", command(x)));
            wait_for_text(&mut core, pane, &format!("{x}-42"));
            let saved = |_: &mut Core, _: Option<&Event>| {
                std::fs::read_to_string(history(pane)).is_ok_and(|t| t.trim_end().ends_with(&command(x)))
            };
            wait_for(&mut core, wait, saved);
        }
        (a, b)
    };

    let mut core = open(dir);
    for (pane, x) in [(a, "a"), (b, "b")] {
        // Typed before the shell reads lines, it waits for it.
        let before = screen_text(&core, pane).matches(&format!("{x}-42")).count();
        core.terminal(pane).unwrap().write("\x1b[A\r");
        wait_for_count(&mut core, pane, &format!("{x}-42"), before + 1);
    }
    [a, b]
}

#[test]
fn restored_terminals_keep_their_own_bash_history() {
    use termroost_core::session::shell;
    let Some(bash) = shell::detect_shells().into_iter().find(|o| o.name.to_lowercase().contains("bash")) else {
        eprintln!("no bash installed; skipping");
        return;
    };
    let bash = shell::split_command_line(&bash.command).unwrap().program;
    eprintln!("using {bash}");
    let dir = tempfile::tempdir().unwrap();
    let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
    // bash's usual history, in the test's folder instead of the user's.
    let shared = dir.path().join("bash_history");
    std::fs::write(&shared, "echo from-shared\n").unwrap();
    let rc = dir.path().join("bashrc");
    std::fs::write(&rc, format!("HISTFILE='{}'\n", slashes(&shared))).unwrap();
    let shell = shell::join_command_line(&[bash.as_str(), "--rcfile", &slashes(&rc), "-i"]);
    let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.bash_history"));
    let panes =
        restored_terminals_keep_their_own_history(dir.path(), &shell, history, |x| format!("echo {x}-$((6*7))"));
    // A new terminal's history starts as a copy of the usual one, which
    // stays as it was.
    for pane in panes {
        assert!(std::fs::read_to_string(history(pane)).unwrap().starts_with("echo from-shared\n"));
    }
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "echo from-shared\n");
}

/// The same for Windows PowerShell, and PowerShell 7 where installed. Their
/// usual history (PSReadLine's) can't be moved to the test's folder; it is
/// only read.
#[cfg(windows)]
#[test]
fn restored_terminals_keep_their_own_powershell_history() {
    use termroost_core::session::shell;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for exe in ["powershell", "pwsh"] {
        let Some(program) = shell::find_program(exe, &path) else {
            eprintln!("{exe} not installed; skipping it");
            continue;
        };
        eprintln!("using {}", program.display());
        let dir = tempfile::tempdir().unwrap();
        let shell = shell::join_command_line(&[program.display().to_string().as_str(), "-NoLogo", "-NoProfile"]);
        let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.ps_history"));
        restored_terminals_keep_their_own_history(dir.path(), &shell, history, |x| format!("echo \"{x}-$(6*7)\""));
    }
}

/// The lines on the screen that are a prompt with nothing typed at it.
#[cfg(windows)]
fn empty_prompts(core: &Core, pane: PaneId) -> usize {
    screen_text(core, pane).lines().filter(|l| l.trim_end().ends_with(['$', '>'])).count()
}

/// The title the tests' bash gives its window as it draws a prompt.
#[cfg(windows)]
const AT_PROMPT: &str = "at the prompt";

/// A `bashrc` for the tests: bash's usual history in `dir` instead of the
/// user's, and [`AT_PROMPT`].
#[cfg(windows)]
fn write_bashrc(dir: &Path) -> std::path::PathBuf {
    let rc = dir.join("bashrc");
    let history = dir.join("bash_history").display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("HISTFILE='{history}'\nPS1=\"$PS1\"'\\[\\e]0;{AT_PROMPT}\\a\\]'\n")).unwrap();
    rc
}

/// Whether `event` says that `pane`'s shell draws its first prompt. PowerShell
/// says where it is then; bash only from the next one on, so it has a title.
#[cfg(windows)]
fn is_at_prompt(event: &Event, pane: PaneId) -> bool {
    match event {
        Event::CwdChanged { pane: p, .. } => *p == pane,
        Event::TitleChanged { pane: p, title } => *p == pane && title == AT_PROMPT,
        _ => false,
    }
}

/// Restarts with the terminal's saved output, and waits until the new shell
/// has drawn its prompt and its output then stopped.
#[cfg(windows)]
fn restart_to_prompt(dir: &Path, pane: PaneId) -> Core {
    let mut core = open(dir);
    let mut drawn = false;
    let mut last = (None, Instant::now());
    wait_for(&mut core, Duration::from_secs(30), |c, e| {
        drawn |= e.is_some_and(|e| is_at_prompt(e, pane));
        let output = c.terminal(pane).map(|h| h.generation());
        if output != last.0 {
            last = (output, Instant::now());
        }
        drawn && last.1.elapsed() > Duration::from_secs(2)
    });
    core
}

/// A restored terminal's output ends with the old shell's prompt. The new
/// shell's prompt takes its place when nothing was typed at it, however
/// often the terminal is restored. `shell` starts the shell; `history` is the
/// pane's history file; `command(x)` prints `<x>-42`.
#[cfg(windows)]
fn restored_terminals_show_one_prompt(
    dir: &Path,
    shell: &str,
    history: impl Fn(PaneId) -> std::path::PathBuf,
    command: impl Fn(&str) -> String,
) {
    let wait = Duration::from_secs(15);
    // Typed as by the user (only then is the output saved), once the shell
    // has its own history file: nothing ends up in the user's.
    let run = |core: &mut Core, pane: PaneId, x: &str| {
        wait_for(core, wait, |_, _| history(pane).is_file());
        core.terminal(pane).unwrap().text(&format!("{}\r", command(x)));
        wait_for_text(core, pane, &format!("{x}-42"));
        wait_for(core, wait, |c, _| empty_prompts(c, pane) >= 1);
    };
    let pane = {
        let mut core = open(dir);
        core.dispatch(Command::SetDefaultShell(Some(shell.to_owned()))).unwrap();
        core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: None, host: None })
            .unwrap();
        let pane = only_pane(&core);
        run(&mut core, pane, "first");
        pane
    };
    // Nothing typed, twice over: the saved output stays as it was.
    for _ in 0..2 {
        let core = restart_to_prompt(dir, pane);
        let text = screen_text(&core, pane);
        assert!(text.contains("first-42"), "{text}");
        assert_eq!(empty_prompts(&core, pane), 1, "{text}");
    }
    // Typed at the restored terminal's prompt: saved without the old one.
    {
        let mut core = restart_to_prompt(dir, pane);
        run(&mut core, pane, "second");
    }
    let core = restart_to_prompt(dir, pane);
    let text = screen_text(&core, pane);
    assert!(text.contains("first-42") && text.contains("second-42"), "{text}");
    assert_eq!(empty_prompts(&core, pane), 1, "{text}");
}

#[cfg(windows)]
#[test]
fn restored_bash_shows_one_prompt() {
    use termroost_core::session::shell;
    let Some(bash) = shell::detect_shells().into_iter().find(|o| o.name.to_lowercase().contains("bash")) else {
        eprintln!("no bash installed; skipping");
        return;
    };
    let bash = shell::split_command_line(&bash.command).unwrap().program;
    eprintln!("using {bash}");
    let dir = tempfile::tempdir().unwrap();
    let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
    let rc = write_bashrc(dir.path());
    let shell = shell::join_command_line(&[bash.as_str(), "--rcfile", &slashes(&rc), "-i"]);
    let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.bash_history"));
    restored_terminals_show_one_prompt(dir.path(), &shell, history, |x| format!("echo {x}-$((6*7))"));
}

#[cfg(windows)]
#[test]
fn restored_powershell_shows_one_prompt() {
    use termroost_core::session::shell;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for exe in ["powershell", "pwsh"] {
        let Some(program) = shell::find_program(exe, &path) else {
            eprintln!("{exe} not installed; skipping it");
            continue;
        };
        eprintln!("using {}", program.display());
        let dir = tempfile::tempdir().unwrap();
        let shell = shell::join_command_line(&[program.display().to_string().as_str(), "-NoLogo", "-NoProfile"]);
        let history = |pane: PaneId| dir.path().join(format!("shell-integration/history/{pane}.ps_history"));
        restored_terminals_show_one_prompt(dir.path(), &shell, history, |x| format!("echo \"{x}-$(6*7)\""));
    }
}

/// Git Bash's `bin\bash.exe` runs the real bash as a child; an idle Git Bash
/// must still count as idle when its session moves. Skipped without Git Bash.
#[cfg(windows)]
#[test]
fn relocating_moves_an_idle_git_bash() {
    use termroost_core::session::shell;
    let shells = shell::detect_shells();
    let Some(bash) = shells.iter().find(|o| o.name == "Git Bash" || o.name.contains("bash")) else {
        eprintln!("no bash installed; skipping");
        return;
    };
    eprintln!("using {}", bash.command);
    let dir = tempfile::tempdir().unwrap();
    let moved = dir.path().join("moved-here");
    std::fs::create_dir_all(&moved).unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(bash.command.clone()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let tab = core.state().active_tab().unwrap().id;
    let pane = only_pane(&core);
    core.terminal(pane).unwrap().write("echo re\"\"ady\r");
    wait_for_text(&mut core, pane, "ready");
    // Git Bash's prompt runs git after each command; under load that child
    // can still be alive just after the output, which is busy, not idle.
    std::thread::sleep(Duration::from_millis(1500));

    let outcome = core.dispatch(Command::RelocateTab { tab, working_dir: moved }).unwrap();
    assert_eq!(outcome, Outcome::Relocated { left_running: 0 });
    wait_for_text(&mut core, pane, "moved to");
    std::thread::sleep(Duration::from_millis(1500));
    core.terminal(pane).unwrap().write("echo \"[$PWD]\"\r");
    wait_for_text(&mut core, pane, "moved-here]");
}

/// A new session can start in another directory, such as a git worktree.
#[test]
fn new_sessions_can_start_in_another_directory() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let other = dir.path().join("app-other");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let (shell, show_dir) = if cfg!(windows) { ("cmd.exe", "echo [%CD%]") } else { ("sh", "echo \"[$PWD]\"") };
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
    let Outcome::Project(project) = core
        .dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: project_dir.clone(),
            shell: None,
            host: None,
        })
        .unwrap()
    else {
        panic!()
    };
    let new = |core: &mut Core, working_dir: &Path| {
        let cmd = Command::CreateTab { project, title: Some("x".into()), working_dir: Some(working_dir.into()) };
        let Outcome::Tab(tab) = core.dispatch(cmd).unwrap() else { panic!() };
        tab
    };
    // The project's own directory means "follow the project".
    let same = new(&mut core, &project_dir);
    assert_eq!(core.state().tab(same).unwrap().working_dir, None);

    let tab = new(&mut core, &other);
    assert_eq!(core.state().tab(tab).unwrap().working_dir.as_deref(), Some(other.as_path()));
    assert_eq!(core.state().active_tab().map(|t| t.id), Some(tab));
    let pane = core.state().tab(tab).unwrap().layout.first_pane();
    std::thread::sleep(Duration::from_millis(500));
    core.terminal(pane).unwrap().write(format!("{show_dir}\r"));
    wait_for_text(&mut core, pane, "app-other]");
}

/// Leaving a folder (before deleting a git worktree) closes the sessions in
/// it and moves idle shells of other sessions out, so that once their
/// processes have exited the folder can be deleted, even on Windows.
#[test]
fn leaving_a_folder_frees_it_for_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-wt");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(worktree.join("sub")).unwrap();
    let (shell, busy_line) = if cfg!(windows) {
        ("cmd.exe", "powershell -NoProfile -Command \"Write-Output ('busy'+'-now'); Start-Sleep 60\"")
    } else {
        ("sh", "sh -c 'echo bu\"\"sy-now; read x'")
    };
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some(shell.into()))).unwrap();
    let Outcome::Project(project) = core
        .dispatch(Command::CreateProject {
            name: "p".into(),
            working_dir: project_dir.clone(),
            shell: None,
            host: None,
        })
        .unwrap()
    else {
        panic!()
    };
    let home = core.state().active_tab().unwrap().id;
    let idle = only_pane(&core);
    let Outcome::Pane(busy) = core.dispatch(Command::SplitPane { pane: idle, axis: Axis::Vertical }).unwrap() else {
        panic!()
    };
    core.terminal(busy).unwrap().write(format!("{busy_line}\r"));
    wait_for_text(&mut core, busy, "busy-now");
    let mut new = |working_dir: std::path::PathBuf| {
        let cmd = Command::CreateTab { project, title: None, working_dir: Some(working_dir) };
        let Outcome::Tab(tab) = core.dispatch(cmd).unwrap() else { panic!() };
        tab
    };
    let in_worktree = new(worktree.clone());
    let in_sub = new(worktree.join("sub"));
    // Both home terminals say they `cd`ed into the worktree (they did not:
    // only the closed sessions' shells really work there).
    for pane in [idle, busy] {
        core.apply_event(&Event::CwdChanged { pane, dir: Some(worktree.join("sub")) });
    }
    std::thread::sleep(Duration::from_millis(500));

    let left = core.leave_dir(None, &worktree);
    assert_eq!(left.closed, vec![in_worktree, in_sub]);
    assert_eq!(left.busy, vec![busy]);
    assert!(!left.pids.is_empty());
    let s = core.state();
    assert!(s.tab(in_worktree).is_none() && s.tab(in_sub).is_none());
    assert!(s.tab(home).is_some());
    assert_eq!(s.pane(idle).unwrap().cwd, None, "the idle terminal left");
    assert!(s.pane(busy).unwrap().cwd.is_some(), "the busy one stays");
    wait_for_text(&mut core, idle, "being removed");

    assert!(left.wait(Duration::from_secs(10)), "the stopped shells exit");
    std::fs::remove_dir_all(&worktree).unwrap();
}

/// A shell that leaves a file in the folder it starts in, named after its
/// terminal. (`%RANDOM%` would not tell two apart: it is the same in every
/// `cmd` that starts within the same second.)
const LEAVES_A_MARK: &str = if cfg!(windows) {
    "cmd /c \"type nul > started-%TERMINALROOSTER_PANE_ID%.mark & more\""
} else {
    "sh -c \"touch started-$TERMINALROOSTER_PANE_ID.mark; exec cat\""
};

/// Closing the sessions of a folder never shows one of them on the way:
/// a session not started yet would start its terminals there just as the
/// folder goes, and (on Windows) a shell closed while it starts keeps
/// running in it.
#[test]
fn leaving_a_folder_starts_none_of_its_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    let worktree = dir.path().join("app-wt");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    let marks = || {
        std::fs::read_dir(&worktree)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension() == Some("mark".as_ref()))
            .count()
    };
    let (project, shown, other) = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(LEAVES_A_MARK.into()))).unwrap();
        let Outcome::Project(project) = core
            .dispatch(Command::CreateProject {
                name: "p".into(),
                working_dir: project_dir.clone(),
                shell: None,
                host: None,
            })
            .unwrap()
        else {
            panic!()
        };
        let mut new = || {
            let cmd = Command::CreateTab { project, title: None, working_dir: Some(worktree.clone()) };
            let Outcome::Tab(tab) = core.dispatch(cmd).unwrap() else { panic!() };
            tab
        };
        let (shown, other) = (new(), new());
        core.dispatch(Command::SelectTab(shown)).unwrap();
        (project, shown, other)
    };
    for entry in std::fs::read_dir(&worktree).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    // After a restart only the shown session runs; the one after it in the
    // list, also in the folder, has not started.
    let mut core = open(dir.path());
    let deadline = Instant::now() + Duration::from_secs(15);
    while marks() == 0 {
        assert!(Instant::now() < deadline, "the shown session's shell starts");
        std::thread::sleep(Duration::from_millis(50));
    }

    let left = core.leave_dir(None, &worktree);
    assert_eq!(left.closed, vec![shown, other]);
    let s = core.state();
    assert_eq!(s.project(project).unwrap().active_tab, s.tabs_of(project).next().map(|t| t.id));
    assert!(left.wait(Duration::from_secs(10)), "the stopped shells exit");
    // Long enough for a shell started on the way to have left its mark.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(marks(), 1, "only the shown session's shell started");
    assert_eq!(termroost_core::detect::processes_in(&worktree, &[]), Vec::new());
    std::fs::remove_dir_all(&worktree).unwrap();
}

/// Closing all sessions of a project closes them together: one not started
/// yet isn't shown on the way, which would start its terminals.
#[test]
fn deleting_all_tabs_keeps_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("app");
    std::fs::create_dir_all(&project_dir).unwrap();
    let marks = || std::fs::read_dir(&project_dir).unwrap().count();
    let wait_for_marks = |n: usize| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while marks() < n {
            assert!(Instant::now() < deadline, "{n} shells start");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let (project, other, task, note) = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some(LEAVES_A_MARK.into()))).unwrap();
        let mut new = |name: &str, working_dir: &std::path::Path| {
            let cmd =
                Command::CreateProject { name: name.into(), working_dir: working_dir.into(), shell: None, host: None };
            let Outcome::Project(p) = core.dispatch(cmd).unwrap() else { panic!() };
            p
        };
        let (other, project) = (new("other", dir.path()), new("p", &project_dir));
        let first = core.state().active_tab().unwrap().id;
        for _ in 0..2 {
            core.dispatch(Command::CreateTab { project, title: None, working_dir: None }).unwrap();
        }
        let linked = Command::CreateTask { project, title: "t".into(), tab: Some(first) };
        let Outcome::Task(task) = core.dispatch(linked).unwrap() else { panic!() };
        let Outcome::Note(note) = core.dispatch(Command::CreateNote { project, title: None }).unwrap() else {
            panic!()
        };
        core.dispatch(Command::SelectTab(first)).unwrap();
        // Before they are closed, so none leaves its mark later.
        wait_for_marks(3);
        (project, other, task, note)
    };
    for entry in std::fs::read_dir(&project_dir).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }

    // After a restart only the shown session runs.
    let mut core = open(dir.path());
    wait_for_marks(1);
    let panes: Vec<PaneId> = core.state().tabs_of(project).flat_map(|t| t.layout.panes()).collect();
    assert_eq!(panes.len(), 3);
    core.dispatch(Command::DeleteAllTabs(project)).unwrap();
    assert!(panes.iter().all(|p| core.terminal(*p).is_none() && core.state().pane(*p).is_none()));
    // Long enough for a shell started on the way to have left its mark.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(marks(), 1, "only the shown session's shell started");

    let check = |core: &Core| {
        let s = core.state();
        assert_eq!(s.tabs_of(project).count(), 0);
        assert_eq!(s.tabs_of(other).count(), 1, "another project's stay");
        assert_eq!(s.selected_project, Some(project));
        assert_eq!(s.project(project).unwrap().active_tab, None);
        assert_eq!(s.task(task).unwrap().tab, None, "task unlinked, not deleted");
        assert!(s.note(note).is_some());
    };
    check(&core);
    core.dispatch(Command::DeleteAllTabs(project)).unwrap();
    drop(core);
    let mut core = open(dir.path());
    check(&core);
    core.dispatch(Command::CreateTab { project, title: None, working_dir: None }).unwrap();
    assert!(core.state().active_tab().is_some(), "a new one shows");
}

#[test]
fn programs_run_without_a_shell_and_end_their_terminal() {
    use termroost_core::session::shell::ShellCommand;
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let (program, args) = if cfg!(windows) { ("cmd.exe", ["/c", "exit 4"]) } else { ("sh", ["-c", "exit 4"]) };
    let command = ShellCommand { program: program.into(), args: args.map(Into::into).to_vec() };
    let handle = core.open_program_terminal(dir.path(), command, Vec::new(), GridSize::default());
    let pane = handle.pane();
    assert!(pane.0 < 0, "outside the projects");

    let mut code = None;
    wait_for(&mut core, Duration::from_secs(15), |_, ev| {
        if let Some(Event::ProcessExited { pane: p, code: c }) = ev
            && *p == pane
        {
            code = *c;
            return true;
        }
        false
    });
    assert_eq!(code, Some(4), "its own exit status, no shell around it");
    core.close_scratch_terminal(pane);

    let missing = ShellCommand { program: "no-such-program-terminalrooster".into(), args: Vec::new() };
    let pane = core.open_program_terminal(dir.path(), missing, Vec::new(), GridSize::default()).pane();
    wait_for(
        &mut core,
        Duration::from_secs(15),
        |_, ev| matches!(ev, Some(Event::ProcessExited { pane: p, code: None }) if *p == pane),
    );
    core.close_scratch_terminal(pane);
}
