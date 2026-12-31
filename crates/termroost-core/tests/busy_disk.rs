//! The front end goes on while the disk is busy. A named pipe stands in for a
//! file such a disk holds back: reading it waits until something is written.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use termroost_core::*;

fn open(dir: &Path) -> Core {
    let agents = dir.join("agent-homes");
    Core::open(Config {
        data_dir: Some(dir.to_path_buf()),
        autosave_interval: Duration::from_millis(100),
        agent_homes: AgentHomes {
            claude: agents.join("claude"),
            codex: agents.join("codex"),
            grok: agents.join("grok"),
            antigravity: agents.join("antigravity"),
            vibe: agents.join("vibe"),
        },
        // It looks at the helpers' files too.
        resource_record: Duration::ZERO,
        ..Default::default()
    })
    .expect("open core")
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) -> String {
    let events = core.events();
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        while let Ok(e) = events.try_recv() {
            core.apply_event(&e);
        }
        let text = core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(Instant::now() < until, "timed out waiting for {needle:?}:\n{text}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn first_pane(core: &Core, tab: TabId) -> PaneId {
    core.state().tab(tab).unwrap().layout.first_pane()
}

#[test]
fn sessions_show_and_take_input_while_the_disk_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (quick, slow) = {
        let mut core = open(dir.path());
        let shell = "sh -c \"echo hello; exec cat\"".to_owned();
        core.dispatch(Command::SetDefaultShell(Some(shell))).unwrap();
        core.dispatch(Command::CreateProject { name: "p".into(), working_dir: work, shell: None, host: None }).unwrap();
        let quick = core.state().active_tab().unwrap().id;
        let project = core.state().selected_project.unwrap();
        core.dispatch(Command::CreateTab { project, title: None, working_dir: None }).unwrap();
        let slow = core.state().active_tab().unwrap().id;
        let pane = first_pane(&core, slow);
        // So that the next start looks for the helper that kept it running.
        core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
        wait_for_text(&mut core, pane, "hello");
        core.terminal(pane).unwrap().text("typed before\r");
        wait_for_text(&mut core, pane, "typed before");
        core.dispatch(Command::SetResumeCommand { pane, command: Some("resume-it".into()) }).unwrap();
        core.dispatch(Command::SelectTab(quick)).unwrap();
        (quick, slow)
    };

    let mut core = open(dir.path());
    let pane = first_pane(&core, slow);
    let hosts = dir.path().join("hosts");
    std::fs::create_dir_all(&hosts).unwrap();
    let stuck = hosts.join(format!("{pane}.json"));
    assert!(std::process::Command::new("mkfifo").arg(&stuck).status().unwrap().success());

    let asked = Instant::now();
    core.dispatch(Command::SelectTab(slow)).unwrap();
    core.terminal(pane).unwrap().text("typed meanwhile\r");
    core.dispatch(Command::SelectTab(quick)).unwrap();
    let other = first_pane(&core, quick);
    wait_for_text(&mut core, other, "hello");
    core.dispatch(Command::SelectTab(slow)).unwrap();
    assert!(asked.elapsed() < Duration::from_secs(5), "waited for the disk: {:?}", asked.elapsed());
    assert!(core.terminal(pane).unwrap().is_running());

    // The disk answers: there is no helper.
    std::fs::write(&stuck, "none").unwrap();
    let text = wait_for_text(&mut core, pane, "typed meanwhile");
    assert!(text.find("typed before") < text.find("resume-it"), "{text}");
    assert!(text.find("resume-it") < text.find("typed meanwhile"), "typed for what is resumed:\n{text}");
}

#[test]
fn a_session_told_not_to_resume_while_it_starts_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let pane = {
        let mut core = open(dir.path());
        core.dispatch(Command::SetDefaultShell(Some("sh -c \"echo hello; exec cat\"".into()))).unwrap();
        let created =
            Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None };
        core.dispatch(created).unwrap();
        let tab = core.state().active_tab().unwrap().id;
        let pane = first_pane(&core, tab);
        core.dispatch(Command::SetKeepRunning { pane, on: true }).unwrap();
        core.dispatch(Command::SetResumeCommand { pane, command: Some("resume-it".into()) }).unwrap();
        pane
    };
    let stuck = dir.path().join("hosts").join(format!("{pane}.json"));
    std::fs::create_dir_all(stuck.parent().unwrap()).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&stuck).status().unwrap().success());

    let mut core = open(dir.path());
    let start = Command::StartAgent { pane, kind: AgentKind::Claude, args: String::new() };
    assert!(core.dispatch(start).is_err(), "something may still run there");
    core.dispatch(Command::SetResumeCommand { pane, command: None }).unwrap();
    core.terminal(pane).unwrap().text("typed meanwhile\r");
    std::fs::write(&stuck, "none").unwrap();
    let text = wait_for_text(&mut core, pane, "typed meanwhile");
    assert!(!text.contains("resume-it"), "{text}");
}

#[test]
fn a_task_is_kept_though_the_terminal_never_started_and_said_if_it_cant_be() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    core.dispatch(Command::SetDefaultShell(Some("bash --norc".into()))).unwrap();
    core.dispatch(Command::CreateProject { name: "p".into(), working_dir: dir.path().into(), shell: None, host: None })
        .unwrap();
    let project = core.state().selected_project.unwrap();
    let start = |core: &mut Core, task: &str| {
        core.dispatch(Command::CreateTab { project, title: None, working_dir: None }).unwrap();
        let tab = core.state().active_tab().unwrap().id;
        let pane = first_pane(core, tab);
        let permission = agent::key::Permission::Auto;
        core.dispatch(Command::StartMythos { pane, permission, task: task.into() }).unwrap();
        pane
    };
    let pane = start(&mut core, "a long task");
    let session = core.state().pane(pane).unwrap().agent.clone().unwrap().session_id.unwrap();
    // Quitting at once.
    core.shutdown();
    drop(core);
    let tasks = dir.path().join("agent-tasks");
    let kept = std::fs::read_to_string(tasks.join(format!("{session}.txt"))).unwrap();
    assert_eq!(kept, "a long task");

    // A file where the folder for them goes: none can be kept.
    std::fs::remove_dir_all(&tasks).unwrap();
    let mut core = open(dir.path());
    std::fs::write(&tasks, "").unwrap();
    let pane = start(&mut core, "another");
    wait_for_text(&mut core, pane, "could not save the task");
    let events = core.events();
    let until = Instant::now() + Duration::from_secs(10);
    while core.state().pane(pane).unwrap().agent.is_some() {
        assert!(Instant::now() < until, "it still counts as a session of Claude Code");
        if let Ok(e) = events.try_recv() {
            core.apply_event(&e);
        }
    }
}
