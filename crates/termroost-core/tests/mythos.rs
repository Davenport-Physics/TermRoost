//! Mythos sessions, with real shells: the terminal asks for the API key
//! without showing it, and Claude Code gets the key and the task as given.
//!
//! This program stands in for Claude Code too (so it has no test harness):
//! copied as `claude` into a folder at the front of `PATH`, it writes down
//! what it was started with. The real one is never started. Told to
//! [`STAY`], it runs on as the real one does, listed in Claude Code's folder
//! under the session in [`SESSION`] (else its own), until [`LEAVE`] is there.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use termroost_core::agent::AgentKind;
use termroost_core::agent::key::Permission;
use termroost_core::session::shell;
use termroost_core::*;

const KEY: &str = "made-up-key-0123456789";
const CALLS: &str = "claude-calls";
const STAY: &str = "stay";
const SESSION: &str = "claude-session";
const LEAVE: &str = "claude-leave";
/// Set to the name of a shell, to test only that one: each takes a while, and
/// they can run at the same time.
const ONLY: &str = "MYTHOS_TEST_SHELL";
/// Where Claude Code's folder is for the stand-in.
const HOME: &str = "claude-home";

/// Text that shells, and Windows PowerShell's way with arguments, trip over.
const TASKS: &[&str] = &[
    "Research X and write a summary to notes/summary.md",
    "it's a \"quoted\" $HOME `tick` !! %PATH% 100% & | < > ; # (x) {y} ‘curly’ “double”",
    "\"all of it is quoted\"",
    "ends with a \\",
    "ends with a \"quoted\\\"",
    "two lines:\n- it's one!\n- \"two\" C:\\x\\",
    "/code-review high",
    "/usr/bin:/bin is on the path, and so is /etc/hosts=/x",
    "x=/usr/bin is what (/usr) is",
    "update",
    "--version of what?",
    "Grüße, 漢字",
];

fn main() {
    let exe = std::env::current_exe().unwrap();
    if exe.file_stem().is_some_and(|s| s == "claude") {
        return stand_in(&exe);
    }
    // `cargo test <name>` hands the name on to every test program.
    if std::env::args().skip(1).find(|a| !a.starts_with('-')).is_some_and(|name| !"mythos".contains(&name)) {
        return;
    }
    let bin = tempfile::tempdir().unwrap();
    let claude = bin.path().join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(&exe, &claude).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path));
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        std::env::remove_var("ANTHROPIC_API_KEY");
    }
    let mut shells = shells();
    if let Ok(only) = std::env::var(ONLY) {
        shells.retain(|s| s.name == only);
        assert!(!shells.is_empty(), "no {only} here");
    }
    assert!(!shells.is_empty() || !cfg!(windows), "Windows has PowerShell");
    for shell in shells {
        eprintln!("mythos in {}", shell.name);
        starts_with_the_key_and_the_task(&shell, bin.path());
        asks_again_after_a_restart(&shell, bin.path());
        a_long_task_survives_a_restart_before_the_key(&shell, bin.path());
        a_key_typed_too_early_waits(&shell, bin.path());
        other_agents_do_not_get_the_key(&shell, bin.path());
        ones_own_claude_is_not_mythos(&shell, bin.path());
        one_not_to_be_resumed_keeps_its_key(&shell, bin.path());
        says_when_claude_is_missing(&shell, &claude);
    }
    let dir = tempfile::tempdir().unwrap();
    if cfg!(windows) {
        refuses_a_shell_that_cannot_ask(dir.path());
    }
    eprintln!("mythos: ok");
}

/// What the stand-in for Claude Code was started with.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Call {
    args: Vec<String>,
    key: Option<String>,
}

fn stand_in(exe: &Path) {
    let call = Call { args: std::env::args().skip(1).collect(), key: std::env::var("ANTHROPIC_API_KEY").ok() };
    let file = exe.with_file_name(CALLS);
    let mut calls = read_calls(&file);
    calls.push(call);
    // In one go: the test reads it meanwhile.
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_string(&calls).unwrap()).unwrap();
    std::fs::rename(new, file).unwrap();
    println!("stand-in ran");
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a.trim() == STAY) {
        return;
    }
    let read = |name: &str| std::fs::read_to_string(exe.with_file_name(name)).ok();
    let home = PathBuf::from(read(HOME).unwrap()).join("sessions");
    std::fs::create_dir_all(&home).unwrap();
    let own = args.iter().skip_while(|a| *a != "--session-id" && *a != "--resume").nth(1).cloned();
    let own = own.unwrap_or_else(|| "one-of-the-users".into());
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut listed = None;
    while Instant::now() < deadline && read(LEAVE).is_none() {
        let id = Some(read(SESSION).unwrap_or_else(|| own.clone()));
        if listed != id {
            let entry = serde_json::json!({ "sessionId": id });
            std::fs::write(home.join(format!("{}.json", std::process::id())), entry.to_string()).unwrap();
            listed = id;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn read_calls(file: &Path) -> Vec<Call> {
    std::fs::read_to_string(file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

struct Shell {
    name: &'static str,
    line: String,
    history: &'static str,
    _rc: tempfile::TempDir,
}

/// The shells that can ask for a key, where installed, without the user's
/// startup files; bash with a history file of its own.
fn shells() -> Vec<Shell> {
    let mut found = Vec::new();
    let path = std::env::var_os("PATH").unwrap_or_default();
    for name in ["powershell", "pwsh"] {
        if let Some(program) = shell::find_program(name, &path).filter(|_| cfg!(windows)) {
            let line = shell::join_command_line(&[program.display().to_string().as_str(), "-NoLogo", "-NoProfile"]);
            found.push(Shell { name, line, history: "ps_history", _rc: tempfile::tempdir().unwrap() });
        }
    }
    let bash = shell::detect_shells().into_iter().find(|o| o.name.to_lowercase().contains("bash"));
    match bash.and_then(|o| shell::split_command_line(&o.command)) {
        Some(bash) => {
            let rc = tempfile::tempdir().unwrap();
            let slashes = |p: PathBuf| p.display().to_string().replace('\\', "/");
            let file = rc.path().join("bashrc");
            std::fs::write(&file, format!("HISTFILE='{}'\n", slashes(rc.path().join("history")))).unwrap();
            let line = shell::join_command_line(&[bash.program.as_str(), "--rcfile", &slashes(file), "-i"]);
            found.push(Shell { name: "bash", line, history: "bash_history", _rc: rc });
        }
        None => eprintln!("no bash installed; skipping it"),
    }
    let zsh = shell::detect_shells().into_iter().find(|o| o.name == "zsh");
    match zsh.and_then(|o| shell::split_command_line(&o.command)) {
        Some(zsh) => {
            let line = shell::join_command_line(&[zsh.program.as_str(), "-f", "-i"]);
            found.push(Shell { name: "zsh", line, history: "zsh_history", _rc: tempfile::tempdir().unwrap() });
        }
        None => eprintln!("no zsh installed; skipping it"),
    }
    found
}

fn open(dir: &Path) -> Core {
    let homes = dir.join("agent-homes");
    Core::open(Config {
        data_dir: Some(dir.into()),
        autosave_interval: Duration::from_millis(200),
        agent_homes: AgentHomes {
            claude: homes.join("claude"),
            codex: homes.join("codex"),
            grok: homes.join("grok"),
            antigravity: homes.join("antigravity"),
            vibe: homes.join("vibe"),
        },
        ..Default::default()
    })
    .unwrap()
}

fn screen(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for(core: &mut Core, pane: PaneId, what: &str, mut done: impl FnMut(&Core) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let events = core.events();
    while !done(core) {
        while let Ok(e) = events.try_recv() {
            core.apply_event(&e);
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}:\n{}", screen(core, pane));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether the terminal asks for the key: the line that is typed has the
/// words in it as well, in quotes.
fn asked(core: &Core, pane: PaneId) -> bool {
    screen(core, pane).lines().any(|l| l.starts_with("API key (hidden"))
}

fn new_project(core: &mut Core, dir: &Path, shell: &str) -> ProjectId {
    let new =
        Command::CreateProject { name: "p".into(), working_dir: dir.into(), shell: Some(shell.into()), host: None };
    let Outcome::Project(project) = core.dispatch(new).unwrap() else { panic!() };
    project
}

fn new_pane(core: &mut Core, project: ProjectId) -> PaneId {
    let Outcome::Tab(tab) = core.dispatch(Command::CreateTab { project, title: None, working_dir: None }).unwrap()
    else {
        panic!()
    };
    core.state().tab(tab).unwrap().layout.first_pane()
}

/// Starts `task` and gives the key it asks for; returns what was started.
fn start(core: &mut Core, project: ProjectId, task: &str, key: &str, bin: &Path) -> (PaneId, Option<Call>) {
    let calls = bin.join(CALLS);
    let before = read_calls(&calls).len();
    let pane = new_pane(core, project);
    core.dispatch(Command::StartMythos { pane, permission: Permission::Auto, task: task.into() }).unwrap();
    wait_for(core, pane, "the question", |c| asked(c, pane));
    let terminal = core.terminal(pane).unwrap();
    terminal.paste(key);
    terminal.text("\r");
    if key.is_empty() {
        std::thread::sleep(Duration::from_secs(2));
    } else {
        wait_for(core, pane, "Claude Code", |_| read_calls(&calls).len() > before);
    }
    let call = read_calls(&calls).into_iter().nth(before);
    (pane, call)
}

fn starts_with_the_key_and_the_task(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let mut wrong = Vec::new();
    for task in TASKS {
        let (pane, call) = start(&mut core, project, task, KEY, bin);
        let call = call.unwrap();
        assert_eq!(call.key.as_deref(), Some(KEY), "{}: {task:?}", shell.name);
        assert!(!screen(&core, pane).contains(KEY), "{}: the key shows", shell.name);
        let id = core.state().pane(pane).unwrap().agent.clone().unwrap().session_id.unwrap();
        let expected = ["--session-id", &id, "--model", "claude-mythos-5-2", "--permission-mode", "auto"];
        let (args, said) = call.args.split_at(expected.len().min(call.args.len()));
        // After a space, and before one if it ends with a `\` (see `KeyShell::ask`).
        let said: Vec<&str> = said.iter().map(|s| s.trim_end()).collect();
        if args != expected || said != [format!(" {task}")] {
            wrong.push(format!("{}: {task:?} arrived as {:?}", shell.name, call.args));
        }
        let history = dir.path().join(format!("shell-integration/history/{pane}.{}", shell.history));
        let history = std::fs::read_to_string(history).unwrap_or_default();
        assert!(!history.contains(KEY), "{}: the key is in the history", shell.name);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let (_, call) = start(&mut core, project, "not without a key", "", bin);
    assert!(call.is_none(), "{}: started without a key: {call:?}", shell.name);
}

fn asks_again_after_a_restart(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let (pane, id) = {
        let mut core = open(dir.path());
        let project = new_project(&mut core, dir.path(), &shell.line);
        let (pane, _) = start(&mut core, project, "only once", KEY, bin);
        (pane, core.state().pane(pane).unwrap().agent.clone().unwrap().session_id.unwrap())
    };
    let projects = dir.path().join("agent-homes/claude/projects/p");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(projects.join(format!("{id}.jsonl")), "{}").unwrap();
    let mut core = open(dir.path());
    let before = read_calls(&bin.join(CALLS)).len();
    wait_for(&mut core, pane, "the question after a restart", |c| asked(c, pane));
    core.terminal(pane).unwrap().text(&format!("{KEY}\r"));
    wait_for(&mut core, pane, "Claude Code", |_| read_calls(&bin.join(CALLS)).len() > before);
    let call = read_calls(&bin.join(CALLS)).pop().unwrap();
    assert_eq!(call.args, ["--resume", &id, "--model", "claude-mythos-5-2", "--permission-mode", "auto"]);
    assert_eq!(call.key.as_deref(), Some(KEY));
    // Nothing Terminal Rooster keeps has the key.
    drop(core);
    for file in files(dir.path()) {
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(!bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()), "the key is in {}", file.display());
    }
}

/// The key is typed before the shell is even up, and with Enter: nothing of
/// it shows, and it gets to the question all the same.
fn a_key_typed_too_early_waits(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let before = read_calls(&bin.join(CALLS)).len();
    let pane = new_pane(&mut core, project);
    core.dispatch(Command::StartMythos { pane, permission: Permission::Plan, task: "early".into() }).unwrap();
    let terminal = core.terminal(pane).unwrap();
    terminal.paste(KEY);
    terminal.text("\r");
    let mut shown = false;
    wait_for(&mut core, pane, "Claude Code", |c| {
        shown |= screen(c, pane).contains(&KEY[..8]);
        read_calls(&bin.join(CALLS)).len() > before
    });
    assert!(!shown && !screen(&core, pane).contains(KEY), "{}: the key showed", shell.name);
    assert_eq!(read_calls(&bin.join(CALLS)).pop().unwrap().key.as_deref(), Some(KEY), "{}", shell.name);
}

/// Longer than a line some systems let one type into a shell that is still
/// starting, and Terminal Rooster quits before the key is given.
fn a_long_task_survives_a_restart_before_the_key(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let task = "It's \"long\" — a\\b\n".repeat(700).trim().to_owned();
    let tasks = dir.path().join("agent-tasks");
    let (pane, agent) = {
        let mut core = open(dir.path());
        let project = new_project(&mut core, dir.path(), &shell.line);
        let pane = new_pane(&mut core, project);
        core.dispatch(Command::StartMythos { pane, permission: Permission::Auto, task: task.clone() }).unwrap();
        wait_for(&mut core, pane, "the question", |c| asked(c, pane));
        std::fs::write(tasks.join("of-a-closed-terminal.txt"), "old").unwrap();
        (pane, core.state().pane(pane).unwrap().agent.clone())
    };
    // Claude Code has no conversations yet (bash), or not this one.
    if shell.name != "bash" {
        std::fs::create_dir_all(dir.path().join("agent-homes/claude/projects/p")).unwrap();
    }
    let before = read_calls(&bin.join(CALLS)).len();
    let mut core = open(dir.path());
    assert_eq!(files(&tasks).len(), 1, "{}: only the one that is needed", shell.name);
    wait_for(&mut core, pane, "the question after a restart", |c| asked(c, pane));
    core.terminal(pane).unwrap().text(&format!("{KEY}\r"));
    wait_for(&mut core, pane, "Claude Code", |_| read_calls(&bin.join(CALLS)).len() > before);
    let call = read_calls(&bin.join(CALLS)).pop().unwrap();
    assert!(call.args.last().unwrap().trim() == task, "{}: arrived as {:?}", shell.name, call.args.last());
    assert_eq!(core.state().pane(pane).unwrap().agent, agent, "{}: still the same session", shell.name);
}

/// Starts the user's own Claude Code by typing `line`; returns what it got.
fn start_own(core: &mut Core, pane: PaneId, line: &str, bin: &Path) -> Call {
    let before = read_calls(&bin.join(CALLS)).len();
    core.terminal(pane).unwrap().text(&format!("{line}\r"));
    wait_for(core, pane, "the user's own Claude Code", |_| read_calls(&bin.join(CALLS)).len() > before);
    read_calls(&bin.join(CALLS)).pop().unwrap()
}

fn other_agents_do_not_get_the_key(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let (pane, call) = start(&mut core, project, "first", KEY, bin);
    assert_eq!(call.unwrap().key.as_deref(), Some(KEY));
    let call = start_own(&mut core, pane, "claude mine", bin);
    assert_eq!((call.args, call.key), (vec!["mine".to_owned()], None), "{}: after Mythos ended", shell.name);

    // Started while the terminal asks: not taken for the key.
    for wait in [true, false] {
        let before = read_calls(&bin.join(CALLS)).len();
        let pane = new_pane(&mut core, project);
        core.dispatch(Command::StartMythos { pane, permission: Permission::Auto, task: "not this".into() }).unwrap();
        if wait {
            wait_for(&mut core, pane, "the question", |c| asked(c, pane));
        }
        core.dispatch(Command::StartAgent { pane, kind: AgentKind::Claude, args: "--model mine".into() }).unwrap();
        wait_for(&mut core, pane, "Claude Code", |_| read_calls(&bin.join(CALLS)).len() > before);
        std::thread::sleep(Duration::from_secs(1));
        let calls = read_calls(&bin.join(CALLS));
        assert_eq!(calls.len(), before + 1, "{}: only the one", shell.name);
        let call = calls.last().unwrap();
        assert!(call.key.is_none() && call.args.ends_with(&["--model".into(), "mine".into()]), "{call:?}");
        assert!(!core.state().pane(pane).unwrap().agent.as_ref().unwrap().asks_key);
        let screen = screen(&core, pane);
        let new = screen.rsplit("restarted").next().unwrap();
        assert!(!new.contains("API key (hidden"), "{}: asks in the new shell:\n{screen}", shell.name);
    }
}

/// Which agent the terminal is in, followed by what it runs.
fn ones_own_claude_is_not_mythos(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(bin.join(HOME), dir.path().join("agent-homes/claude").display().to_string()).unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let agent = |c: &Core, pane| c.state().pane(pane).unwrap().agent.clone();
    let is_in = |c: &Core, pane, id: &str| agent(c, pane).is_some_and(|a| a.session_id.as_deref() == Some(id));
    let leave = |core: &mut Core, pane| {
        std::fs::write(bin.join(LEAVE), "").unwrap();
        wait_for(core, pane, "Claude Code to be gone", |c| agent(c, pane).is_none());
        std::fs::remove_file(bin.join(LEAVE)).unwrap();
        let _ = std::fs::remove_file(bin.join(SESSION));
    };

    // Mythos, also in another session (after /clear).
    let (pane, _) = start(&mut core, project, STAY, KEY, bin);
    std::fs::write(bin.join(SESSION), "after-a-clear").unwrap();
    wait_for(&mut core, pane, "the other session", |c| is_in(c, pane, "after-a-clear"));
    let mythos = agent(&core, pane).unwrap();
    assert!(mythos.asks_key && mythos.args.contains("claude-mythos-5-2"), "{}: {mythos:?}", shell.name);

    // Starting the terminal anew ends it, and asks again: that the old one is
    // gone doesn't make it another terminal.
    core.dispatch(Command::RestartPane(pane)).unwrap();
    wait_for(&mut core, pane, "the question again", |c| asked(c, pane));
    let until = Instant::now() + Duration::from_secs(3);
    wait_for(&mut core, pane, "a few scans", |_| Instant::now() > until);
    assert_eq!(agent(&core, pane), Some(mythos), "{}", shell.name);

    // No key, but the user's own Claude Code.
    let _ = std::fs::remove_file(bin.join(SESSION));
    core.terminal(pane).unwrap().text("\x03");
    std::thread::sleep(Duration::from_secs(1));
    let call = start_own(&mut core, pane, &format!("claude {STAY}"), bin);
    assert_eq!(call.key, None, "{}", shell.name);
    wait_for(&mut core, pane, "the user's own session", |c| is_in(c, pane, "one-of-the-users"));
    let own = agent(&core, pane).unwrap();
    assert!(!own.asks_key && own.args.is_empty(), "{}: {own:?}", shell.name);
    leave(&mut core, pane);

    // Mythos ended, as the terminal notices.
    let (pane, _) = start(&mut core, project, STAY, KEY, bin);
    wait_for(&mut core, pane, "Mythos", |c| c.terminal(pane).is_some_and(|h| !h.activity().programs.is_empty()));
    std::thread::sleep(Duration::from_secs(1));
    leave(&mut core, pane);
}

/// Taken out of the terminal's settings while it asks, then given the key
/// after all: it runs, and is never taken for one with the user's login.
fn one_not_to_be_resumed_keeps_its_key(shell: &Shell, bin: &Path) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(bin.join(HOME), dir.path().join("agent-homes/claude").display().to_string()).unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let pane = new_pane(&mut core, project);
    core.dispatch(Command::StartMythos { pane, permission: Permission::Auto, task: STAY.into() }).unwrap();
    wait_for(&mut core, pane, "the question", |c| asked(c, pane));
    let agent = |c: &Core| c.state().pane(pane).unwrap().agent.clone();
    let mythos = agent(&core);
    core.dispatch(Command::ClearAgent(pane)).unwrap();
    assert_eq!(agent(&core), None, "{}", shell.name);
    core.terminal(pane).unwrap().text(&format!("{KEY}\r"));
    wait_for(&mut core, pane, "the agent to be seen", |c| agent(c).is_some());
    assert_eq!(agent(&core), mythos, "{}: with its arguments and its key", shell.name);
    std::fs::write(bin.join(LEAVE), "").unwrap();
    wait_for(&mut core, pane, "Claude Code to be gone", |c| agent(c).is_none());
    std::fs::remove_file(bin.join(LEAVE)).unwrap();
}

/// The shell's own `PATH` counts, not Terminal Rooster's.
fn says_when_claude_is_missing(shell: &Shell, claude: &Path) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let project = new_project(&mut core, dir.path(), &shell.line);
    let pane = new_pane(&mut core, project);
    let posix = matches!(shell.name, "bash" | "zsh");
    let none = if posix { "PATH=/usr/bin:/bin" } else { "$env:PATH = $env:SystemRoot" };
    core.terminal(pane).unwrap().text(&format!("{none}\r"));
    std::thread::sleep(Duration::from_secs(2));
    core.dispatch(Command::StartMythos { pane, permission: Permission::Auto, task: String::new() }).unwrap();
    wait_for(&mut core, pane, "the message", |c| {
        screen(c, pane).lines().any(|l| l.starts_with("Claude Code was not found"))
    });
    assert!(!asked(&core, pane), "{} and {}", shell.name, claude.display());
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() { out.extend(files(&path)) } else { out.push(path) }
    }
    out
}

fn refuses_a_shell_that_cannot_ask(dir: &Path) {
    let mut core = open(dir);
    let project = new_project(&mut core, dir, "cmd.exe");
    assert!(core.key_shell(project).is_err());
    let pane = new_pane(&mut core, project);
    let start = Command::StartMythos { pane, permission: Permission::Plan, task: String::new() };
    assert!(core.dispatch(start).is_err());
    assert!(core.state().pane(pane).unwrap().agent.is_none());
}
