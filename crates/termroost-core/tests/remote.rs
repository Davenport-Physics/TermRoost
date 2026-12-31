//! Projects on a remote host. The host is this computer: the core reaches it
//! by running this test binary as the remote helper (its `remote_entry`
//! test, with `REMOTE_ENV` set) instead of over SSH, and that helper starts
//! terminals' helpers the same way (`host_entry`, with `HOST_ENV` set).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use termroost_core::*;

const REMOTE_ENV: &str = "TERMROOST_TEST_REMOTE";
const HOST_ENV: &str = "TERMROOST_TEST_REMOTE_HOST";
const MCP_ENV: &str = "TERMROOST_TEST_REMOTE_MCP";
const HOST: &str = "testhost";
/// A folder only the host's `PATH` has.
const HOST_PATH: &str = if cfg!(windows) { r"C:\only\on\the\host\bin" } else { "/only/on/the/host/bin" };
/// The shell of the tests' projects: one that runs no profile and keeps no
/// history, so nothing typed here ends up in the user's own.
const SHELL: &str = if cfg!(windows) { "cmd.exe" } else { "sh" };

#[test]
fn remote_entry() {
    if std::env::var_os(REMOTE_ENV).is_some() {
        let helper = HostCommand {
            program: std::env::current_exe().unwrap(),
            args: ["host_entry", "--exact", "--nocapture", "--test-threads=1"].map(String::from).to_vec(),
            env: vec![(HOST_ENV.to_owned(), "1".to_owned())],
        };
        std::process::exit(remote::serve(helper));
    }
}

#[test]
fn host_entry() {
    if std::env::var_os(HOST_ENV).is_some() {
        std::process::exit(host::serve());
    }
}

/// The MCP server an agent on the host starts.
#[test]
fn mcp_entry() {
    if std::env::var_os(MCP_ENV).is_some() {
        std::process::exit(mcp::serve_stdio(None));
    }
}

/// Where the remote helper keeps its files, in the test's folder.
fn remote_root(dir: &Path) -> PathBuf {
    dir.join("remote-root")
}

fn open(dir: &Path) -> Core {
    let agents = dir.join("agent-homes");
    let daemon = HostCommand {
        program: std::env::current_exe().unwrap(),
        args: ["remote_entry", "--exact", "--nocapture", "--test-threads=1"].map(String::from).to_vec(),
        env: vec![
            (REMOTE_ENV.to_owned(), "1".to_owned()),
            ("TERMINALROOSTER_REMOTE_DIR".to_owned(), remote_root(dir).display().to_string()),
            ("CLAUDE_CONFIG_DIR".to_owned(), agents.join("claude").display().to_string()),
            ("CODEX_HOME".to_owned(), agents.join("codex").display().to_string()),
            ("GROK_HOME".to_owned(), agents.join("grok").display().to_string()),
            // The host's own `PATH`, which its terminals keep.
            ("PATH".to_owned(), host_path()),
        ],
    };
    Core::open(Config {
        data_dir: Some(dir.join("data")),
        autosave_interval: Duration::from_millis(200),
        agent_homes: AgentHomes {
            claude: agents.join("claude"),
            codex: agents.join("codex"),
            grok: agents.join("grok"),
            antigravity: agents.join("antigravity"),
            vibe: agents.join("vibe"),
        },
        remote: remote::Transport::Command(daemon),
        ..Default::default()
    })
    .expect("open core")
}

/// The folder the remote helper keeps for this Terminal Rooster's terminals
/// of the host, once it is there: `clients/<client>/<host>`.
fn client_dir(dir: &Path) -> Option<PathBuf> {
    let clients = std::fs::read_dir(remote_root(dir).join("clients")).ok()?;
    clients.flatten().map(|client| client.path().join(HOST)).find(|there| there.is_dir())
}

/// This process's `PATH` and a folder only the host has, without the folders
/// cargo adds for a test run: on Windows those can make it too long for cmd
/// to find programs.
fn host_path() -> String {
    let exe = std::env::current_exe().unwrap();
    let target = exe.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "target"));
    let here = std::env::var_os("PATH").unwrap_or_default();
    let kept = std::env::split_paths(&here).filter(|dir| !target.is_some_and(|target| dir.starts_with(target)));
    let all = std::env::join_paths(kept.chain([PathBuf::from(HOST_PATH)])).expect("a PATH");
    all.into_string().expect("a PATH in Unicode")
}

/// Ends the terminals' helpers a test leaves behind, failed or not.
struct Helpers(PathBuf);

impl Drop for Helpers {
    fn drop(&mut self) {
        let Ok(clients) = std::fs::read_dir(remote_root(&self.0).join("clients")) else { return };
        // clients/<client>/<host>/hosts/<pane>.json
        let hosts = clients.flatten().filter_map(|client| std::fs::read_dir(client.path()).ok()).flatten().flatten();
        for host in hosts {
            let Ok(entries) = std::fs::read_dir(host.path().join("hosts")) else { continue };
            for entry in entries.flatten() {
                let Ok(info) = std::fs::read(entry.path()) else { continue };
                let pid = serde_json::from_slice::<serde_json::Value>(&info).ok().and_then(|v| v["pid"].as_u64());
                let Some(pid) = pid.map(|pid| pid.to_string()) else { continue };
                // With their programs: on Windows those don't end with them.
                #[cfg(windows)]
                let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &pid]).output();
                #[cfg(unix)]
                let _ = std::process::Command::new("kill").args(["-9", &pid]).output();
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn pump(core: &mut Core) -> Vec<Event> {
    let events = core.events();
    let mut seen = Vec::new();
    while let Ok(e) = events.try_recv() {
        core.apply_event(&e);
        seen.push(e);
    }
    seen
}

fn screen_text(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for_text(core: &mut Core, pane: PaneId, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        pump(core);
        let text = screen_text(core, pane);
        if text.contains(needle) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {needle:?} on the screen:\n{text}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn wait_until(core: &mut Core, what: &str, mut done: impl FnMut(&mut Core) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(core) {
        pump(core);
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits for `needle` on the screen, where it may wrap from one line to
/// the next (a long path does).
fn wait_for_wrapped(core: &mut Core, pane: PaneId, needle: &str) {
    let squeeze = |text: &str| text.split_whitespace().collect::<String>();
    let needle = squeeze(needle);
    wait_until(core, &format!("{needle:?} on the screen"), |core| squeeze(&screen_text(core, pane)).contains(&needle));
}

/// A remote project in `work`, with [`SHELL`] as its shell; its first terminal.
fn remote_project(core: &mut Core, work: &Path) -> (ProjectId, PaneId) {
    remote_project_with(core, work, SHELL)
}

/// A remote project in `work`, whose terminals start `shell`; its first terminal.
fn remote_project_with(core: &mut Core, work: &Path, shell: &str) -> (ProjectId, PaneId) {
    let project = match core
        .dispatch(Command::CreateProject {
            name: "remote".into(),
            working_dir: work.to_path_buf(),
            shell: Some(shell.into()),
            host: Some(HOST.into()),
        })
        .unwrap()
    {
        Outcome::Project(p) => p,
        other => panic!("{other:?}"),
    };
    let pane = *core.state().panes.keys().next().unwrap();
    (project, pane)
}

/// The home folder, as the helper finds it.
fn directories_home() -> PathBuf {
    PathBuf::from(std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default())
}

/// Whether the program `name` is in `dir`, under one of the names it can
/// have there: on Windows a script counts too (npm installs those).
fn has_program(dir: &Path, name: &str) -> bool {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat", "com", "ps1"].iter().map(|ext| format!("{name}.{ext}")).collect()
    } else {
        vec![name.to_owned()]
    };
    names.iter().any(|name| dir.join(name).is_file())
}

/// Whether `program` is on `PATH`.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| has_program(&dir, program)))
}

fn type_line(core: &Core, pane: PaneId, line: &str) {
    core.terminal(pane).unwrap().write(format!("{line}\r"));
}

/// A line that prints `text`, written so that the line doesn't hold it:
/// what is typed shows on the screen too.
fn say(text: &str) -> String {
    let (start, end) = text.split_at(text.len() / 2);
    if cfg!(windows) { format!("echo {start}^{end}") } else { format!("echo {start}\"\"{end}") }
}

/// A line that sets the shell's variable `name`.
fn set_var(name: &str, value: &str) -> String {
    if cfg!(windows) { format!("set {name}={value}") } else { format!("{name}={value}") }
}

/// A line that prints `before`, then what the shell's variable `name`
/// holds, or `unset`.
fn say_var(before: &str, name: &str) -> String {
    if cfg!(windows) {
        format!("if defined {name} (echo {before}%{name}%) else (echo {before}^unset)")
    } else {
        format!("echo {before}${{{name}:-unset}}")
    }
}

/// A line that prints `text` if a folder on the shell's `PATH` ends with `end`.
fn say_if_on_path(end: &str, text: &str) -> String {
    if cfg!(windows) {
        // `set` prints it whole: put on the line itself, a long `PATH`
        // is more than cmd takes.
        format!("set PATH | findstr /i /l /c:\"{end}\" >nul && {}", say(text))
    } else {
        format!("case \":$PATH:\" in *{end}:*) {};; esac", say(text))
    }
}

#[test]
fn a_remote_project_runs_its_terminals_and_files_on_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("notes.txt"), "from the host").unwrap();
    let mut core = open(dir.path());
    let (project, pane) = remote_project(&mut core, &work);
    assert_eq!(core.state().project(project).unwrap().host.as_deref(), Some(HOST));

    let where_it_is = if cfg!(windows) {
        "echo pane=%TERMINALROOSTER_PANE_ID%& cd"
    } else {
        "echo \"pane=$TERMINALROOSTER_PANE_ID\"; pwd"
    };
    type_line(&core, pane, where_it_is);
    wait_for_text(&mut core, pane, &format!("pane={pane}"));
    wait_for_wrapped(&mut core, pane, &work.display().to_string());
    assert_eq!(core.remote_status(HOST), RemoteStatus::Connected);
    let handle = core.terminal(pane).unwrap();
    assert_eq!(handle.remote().map(|h| h.name()), Some(HOST));
    assert_eq!(handle.shell_pid(), None, "its shell is not a process of this computer");

    // It has the host's `PATH`, not this computer's, with the folders
    // agents install themselves in.
    type_line(&core, pane, &say_if_on_path(HOST_PATH, "host-path-kept"));
    wait_for_text(&mut core, pane, "host-path-kept");
    let installs = Path::new(".local").join("bin");
    type_line(&core, pane, &say_if_on_path(&installs.display().to_string(), "install-folder-there"));
    wait_for_text(&mut core, pane, "install-folder-there");
    assert_eq!(
        core.agent_install_check(pane, AgentKind::Claude)().is_some(),
        !has_program(&directories_home().join(installs), "claude") && !on_path("claude")
    );

    // What runs in it is seen by the host.
    let (waits, program) = if cfg!(windows) { ("ping -n 30 127.0.0.1 >nul", "ping") } else { ("sleep 30", "sleep") };
    type_line(&core, pane, waits);
    wait_until(&mut core, &format!("the host to see {program} running"), |core| {
        core.terminal(pane).unwrap().activity().programs.iter().any(|p| p.name.eq_ignore_ascii_case(program))
    });

    // Its files, through the host.
    let machine = core.project_machine(project);
    assert_eq!(machine.host(), Some(HOST));
    let listed = machine.list_dirs(vec![work.clone()]);
    let names: Vec<String> = listed[0].entries.as_ref().unwrap().iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["notes.txt"]);
    let (meta, bytes) = machine.read_file(&work.join("notes.txt"), 1000).unwrap();
    assert_eq!((meta.len, bytes.as_slice()), (13, &b"from the host"[..]));
    machine.write_file(&work.join("new.txt"), b"written there").unwrap();
    assert_eq!(std::fs::read(work.join("new.txt")).unwrap(), b"written there");
    assert_eq!(machine.read_file(&work.join("gone.txt"), 10), Err(files::FsError::NotFound));
    assert_eq!(machine.resolve_dir(&work.join(".")).unwrap(), work);
    // Its folders, for picking one.
    std::fs::create_dir_all(work.join("sub/deep")).unwrap();
    let browsed = machine.browse(&work).unwrap();
    assert_eq!((&browsed.dir, browsed.parent.as_deref()), (&work, work.parent()));
    assert_eq!(browsed.folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["sub"]);
    assert_eq!(machine.browse(&browsed.folders[0].path).unwrap().folders[0].name, "deep");
    assert!(machine.browse(&work.join("gone")).unwrap_err().contains("does not exist"));
    assert_eq!(machine.are_dirs(&[work.clone(), work.join("notes.txt")]), Some(vec![true, false]));
    machine.create_file(&work.join("sub/made.txt")).unwrap();
    assert!(work.join("sub/made.txt").is_file());

    // How busy the host is, as it says itself.
    let busy = machine.utilization().expect("the host says how busy it is");
    assert!(busy.memory > 0 && busy.memory_used <= busy.memory && busy.processors >= 1, "{busy:?}");
    assert!((0.0..=100.0).contains(&busy.cpu), "{busy:?}");

    // Its git, through the host.
    let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&work).args(args).output();
    if git(&["init", "-q", "-b", "main"]).is_ok_and(|o| o.status.success()) {
        let status = machine.git_status(&work).expect("a repository");
        assert_eq!(status.head, Some(git::Head::Branch("main".into())));
        assert_eq!(status.repo.machine, machine);
        let changes = status.repo.working_changes().unwrap();
        let mut untracked: Vec<&str> = changes.untracked.iter().map(|f| f.path.as_str()).collect();
        untracked.sort();
        assert_eq!(untracked, ["new.txt", "notes.txt", "sub/made.txt"]);
        status.repo.stage_paths(["notes.txt"]).unwrap();
        let who = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
        assert!(git(&[&who[..], &["commit", "-q", "-m", "first"]].concat()).unwrap().status.success());
        let log = status.repo.log(false, 10).unwrap();
        assert_eq!(log.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["first"]);
    }
}

#[test]
fn projects_are_made_from_kept_connections() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let mut core = open(dir.path());
    let add = |core: &mut Core, name: &str, host: &str| {
        let added = core.dispatch(Command::AddConnection { name: name.into(), host: host.into() });
        added.map(|outcome| match outcome {
            Outcome::Connection(connection) => connection,
            other => panic!("{other:?}"),
        })
    };
    let labels = |core: &Core| core.state().connections.iter().map(|c| c.label().to_owned()).collect::<Vec<String>>();
    assert!(core.state().connections.is_empty());

    let there = add(&mut core, " Work box ", &format!(" {HOST} ")).unwrap();
    let other = add(&mut core, "", "beta").unwrap();
    assert_eq!(labels(&core), ["beta", "Work box"], "by what they are shown as");
    assert_eq!(core.state().connection(there).unwrap().host, HOST);
    assert_eq!(core.remote_status(HOST), RemoteStatus::Idle, "kept, not connected to");
    assert!(add(&mut core, "again", HOST).is_err(), "one for each host");
    assert!(add(&mut core, "", "-oProxyCommand=x").is_err() && add(&mut core, "", " ").is_err());
    let edit = |connection, name: &str, host: &str| Command::EditConnection {
        connection,
        name: name.into(),
        host: host.into(),
    };
    assert!(core.dispatch(edit(other, "", HOST)).is_err(), "that host has one");
    core.dispatch(edit(other, "Zeta", "me@beta")).unwrap();
    assert_eq!(labels(&core), ["Work box", "Zeta"]);

    // A project there: the connection stays, on the host it has.
    let (project, pane) = remote_project(&mut core, dir.path());
    assert_eq!(labels(&core), ["Work box", "Zeta"], "its host has a connection");
    type_line(&core, pane, &say("it-runs"));
    wait_for_text(&mut core, pane, "it-runs");
    assert!(core.dispatch(edit(there, "Work box", "elsewhere")).is_err());
    core.dispatch(edit(there, "Office", HOST)).unwrap();
    assert!(core.dispatch(Command::RemoveConnection(there)).is_err());
    core.dispatch(Command::ArchiveProject(project)).unwrap();
    assert!(core.dispatch(Command::RemoveConnection(there)).is_err(), "it may be restored");
    core.dispatch(Command::RemoveConnection(other)).unwrap();

    // Kept over a restart. A project made without one brings its own, and
    // so does one an older version made.
    let kept = core.state().connections.clone();
    assert_eq!(labels(&core), ["Office"]);
    core.shutdown();
    drop(core);
    let db = rusqlite::Connection::open(dir.path().join("data").join("terminalrooster.db")).unwrap();
    let mut core = open(dir.path());
    assert_eq!(core.state().connections, kept);
    core.shutdown();
    drop(core);
    assert_eq!(db.execute("DELETE FROM connections", []).unwrap(), 1);
    drop(db);
    let mut core = open(dir.path());
    assert_eq!(labels(&core), [HOST]);
    let adopted = core.state().connections[0].id;
    core.dispatch(Command::DeleteProject(project)).unwrap();
    core.dispatch(Command::RemoveConnection(adopted)).unwrap();
    assert!(core.state().connections.is_empty());
    let (_, pane) = remote_project(&mut core, dir.path());
    assert_eq!(labels(&core), [HOST]);
    type_line(&core, pane, &say("it-runs"));
    wait_for_text(&mut core, pane, "it-runs");
}

#[test]
fn a_remote_terminal_runs_on_through_a_broken_connection() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let mut core = open(dir.path());
    let (_, pane) = remote_project(&mut core, &work);
    type_line(&core, pane, &set_var("KEPT", "still-here"));
    type_line(&core, pane, &say("set-42"));
    wait_for_text(&mut core, pane, "set-42");

    pump(&mut core);
    core.reconnect(HOST);
    // Typed while it is down, it goes out once the terminal is back (as
    // with SSH, which sends what was typed while it stalled).
    type_line(&core, pane, &say("typed-7-meanwhile"));
    // The terminal connects again by itself (a notice says so meanwhile,
    // which the screen from the host then replaces).
    let mut seen = Vec::new();
    wait_until(&mut core, "the connection to break and come back", |core| {
        seen.extend(pump(core).into_iter().filter_map(|e| match e {
            Event::Remote { status, .. } => Some(status),
            _ => None,
        }));
        seen.ends_with(&[RemoteStatus::Lost, RemoteStatus::Connecting, RemoteStatus::Connected])
    });
    wait_for_text(&mut core, pane, "typed-7-meanwhile");
    // It is the same shell, with what it had.
    type_line(&core, pane, &say_var("got-", "KEPT"));
    wait_for_text(&mut core, pane, "got-still-here");
    assert_eq!(screen_text(&core, pane).matches("set-42").count(), 1, "the screen is the host's, once");
}

#[test]
fn remote_terminals_that_keep_running_outlive_terminalrooster() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (kept, ended) = {
        let mut core = open(dir.path());
        let (_, kept) = remote_project(&mut core, &work);
        let ended = match core.dispatch(Command::SplitPane { pane: kept, axis: Axis::Vertical }).unwrap() {
            Outcome::Pane(p) => p,
            other => panic!("{other:?}"),
        };
        core.dispatch(Command::SetKeepRunning { pane: kept, on: true }).unwrap();
        for (pane, mine, said) in [(kept, "kept", "before-2"), (ended, "lost", "other-4")] {
            type_line(&core, pane, &set_var("MINE", mine));
            type_line(&core, pane, &say(said));
            wait_for_text(&mut core, pane, said);
        }
        core.shutdown();
        (kept, ended)
    };

    let mut core = open(dir.path());
    // The one that keeps running is shown as it was, and is the same shell.
    wait_for_text(&mut core, kept, "before-2");
    type_line(&core, kept, &say_var("again-", "MINE"));
    wait_for_text(&mut core, kept, "again-kept");
    // The other one ended with Terminal Rooster: a new shell.
    type_line(&core, ended, &say_var("now-", "MINE"));
    wait_for_text(&mut core, ended, "now-unset");
}

/// A terminal of a host whose shell has shell integration (bash,
/// PowerShell) gets it there: its own command history is in the helper's
/// folder on the host. `shell` starts the shell, `ext` ends the name of its
/// history file, and `command` prints `there-42`.
fn a_hosts_shell_keeps_its_history_there(shell: &str, ext: &str, command: &str) {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let mut core = open(dir.path());
    let (_, pane) = remote_project_with(&mut core, &work, shell);
    let history = || {
        let file = Path::new("shell-integration").join("history").join(format!("{pane}.{ext}"));
        client_dir(dir.path()).map(|client| client.join(file)).filter(|file| file.is_file())
    };
    // The file is there before the shell reads its first line: what is
    // typed can't end up in the user's own history.
    wait_until(&mut core, "the terminal's own history on the host", |_| history().is_some());
    type_line(&core, pane, command);
    wait_for_text(&mut core, pane, "there-42");
    wait_until(&mut core, "the command in the terminal's history", |_| {
        std::fs::read_to_string(history().unwrap()).is_ok_and(|text| text.trim_end().ends_with(command))
    });
}

#[test]
fn bash_on_the_host_keeps_its_history_there() {
    use termroost_core::session::shell;
    let Some(bash) = shell::detect_shells().into_iter().find(|o| o.name.to_lowercase().contains("bash")) else {
        eprintln!("no bash installed; skipping");
        return;
    };
    let bash = shell::split_command_line(&bash.command).unwrap().program;
    eprintln!("using {bash}");
    let own = tempfile::tempdir().unwrap();
    let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
    // bash's usual history, in the test's folder instead of the user's.
    let rc = own.path().join("bashrc");
    std::fs::write(&rc, format!("HISTFILE='{}'\n", slashes(&own.path().join("bash_history")))).unwrap();
    let shell = shell::join_command_line(&[bash.as_str(), "--rcfile", &slashes(&rc), "-i"]);
    a_hosts_shell_keeps_its_history_there(&shell, "bash_history", "echo there-$((6*7))");
}

/// The same for zsh, with the startup files of a home of the test's own: a
/// stand-in named `zsh` (so it gets zsh's integration) starts the real one
/// with that `HOME`, whose `.zshrc` keeps history as users' do.
#[cfg(unix)]
#[test]
fn zsh_on_the_host_keeps_its_history_there() {
    use std::os::unix::fs::PermissionsExt;
    let Some(real) = ["/bin/zsh", "/usr/bin/zsh", "/usr/local/bin/zsh"].into_iter().find(|p| Path::new(p).is_file())
    else {
        return eprintln!("no zsh installed; skipping");
    };
    let own = tempfile::tempdir().unwrap();
    let home = own.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".zshrc"), "HISTFILE=~/.zsh_history SAVEHIST=100 HISTSIZE=100\n").unwrap();
    let zsh = own.path().join("zsh");
    std::fs::write(&zsh, format!("#!/bin/sh\nHOME='{}' exec '{real}' \"$@\"\n", home.display())).unwrap();
    std::fs::set_permissions(&zsh, std::fs::Permissions::from_mode(0o755)).unwrap();
    a_hosts_shell_keeps_its_history_there(&zsh.display().to_string(), "zsh_history", "echo there-$((6*7))");
}

/// The same for Windows PowerShell, and PowerShell 7 where installed: what
/// a Windows host's terminals start when their project names no shell.
#[cfg(windows)]
#[test]
fn powershell_on_the_host_keeps_its_history_there() {
    use termroost_core::session::shell;
    let path = std::env::var_os("PATH").unwrap_or_default();
    for exe in ["powershell", "pwsh"] {
        let Some(program) = shell::find_program(exe, &path) else {
            eprintln!("{exe} not installed; skipping it");
            continue;
        };
        eprintln!("using {}", program.display());
        let shell = shell::join_command_line(&[program.display().to_string().as_str(), "-NoLogo", "-NoProfile"]);
        a_hosts_shell_keeps_its_history_there(&shell, "ps_history", "echo \"there-$(6*7)\"");
    }
}

/// What master's Files tab and Git tab ask, of a host: each runs there, and
/// comes back as it does for a folder on this computer.
#[test]
fn files_are_moved_and_git_is_run_on_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let mut core = open(dir.path());
    let (project, pane) = remote_project(&mut core, &work);
    type_line(&core, pane, "echo ready");
    wait_for_text(&mut core, pane, "ready");
    let machine = core.project_machine(project);

    // Folders, names, moves and copies.
    machine.create_folder(&work.join("docs/deep")).unwrap();
    assert!(work.join("docs/deep").is_dir());
    assert!(machine.create_folder(&work.join("docs")).is_err(), "it is there");
    assert_eq!(machine.rename(&work.join("a.txt"), "b.txt"), Ok(work.join("b.txt")));
    assert!(machine.rename(&work.join("b.txt"), "docs").is_err(), "the name is taken");
    let (moved, errors) = machine.move_all(&[work.join("b.txt"), work.join("gone.txt")], &work.join("docs"));
    assert_eq!(moved, [(work.join("b.txt"), work.join("docs/b.txt"))]);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (copies, errors) = machine.copy_all(&[work.join("docs")], &work.join("docs/deep"));
    assert!(copies.is_empty() && errors.len() == 1, "a folder can't go inside itself: {errors:?}");
    let (copies, errors) = machine.copy_all(&[work.join("docs/b.txt")], &work);
    assert_eq!((copies, errors), (vec![work.join("b.txt")], vec![]));
    machine.delete_for_good(&work.join("docs")).unwrap();
    assert!(!work.join("docs").exists());

    // Files of this computer go there over the connection, folders too.
    let here = dir.path().join("here");
    std::fs::create_dir_all(here.join("pack/inner")).unwrap();
    std::fs::write(here.join("pack/inner/x.bin"), [0u8, 159, 255]).unwrap();
    std::fs::write(here.join("lone.txt"), "lone").unwrap();
    let (copies, errors) = machine.copy_in(&[here.join("pack"), here.join("lone.txt")], &work);
    assert_eq!((copies.len(), errors), (2, vec![]));
    assert_eq!(std::fs::read(work.join("pack/inner/x.bin")).unwrap(), [0u8, 159, 255]);
    let (copies, errors) = machine.copy_in(&[here.join("lone.txt")], &work);
    assert!(copies.is_empty() && errors[0].contains("already"), "nothing is replaced: {errors:?}");
    let (moved, errors) = machine.move_in(&[here.join("pack")], &work.join("pack"));
    assert_eq!((moved.len(), errors), (1, vec![]));
    assert!(!here.join("pack").exists() && work.join("pack/pack/inner/x.bin").is_file());
    machine.delete_for_good(&work.join("pack")).unwrap();
    machine.delete_for_good(&work.join("lone.txt")).unwrap();

    // Git, as the Git tab and the editor ask it.
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(&work).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    if std::process::Command::new("git").arg("--version").output().is_err() {
        return;
    }
    git(&["init", "-q", "-b", "main"]);
    // (Files are compared as written, whatever the machine's setting.)
    let settings = [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")];
    for (key, value) in settings {
        git(&["config", key, value]);
    }
    git(&["add", "b.txt"]);
    git(&["commit", "-q", "-m", "first"]);
    let first = git(&["rev-parse", "HEAD"]);
    std::fs::write(work.join("b.txt"), "one\n2\nthree\n").unwrap();
    git(&["commit", "-q", "-am", "second"]);

    let repo = machine.repo_of(&work).expect("a repository there");
    assert_eq!(repo.machine, machine);
    assert_eq!(repo.head_id(), Some(git(&["rev-parse", "HEAD"])));
    assert_eq!(repo.changed().unwrap().count().changes, 0);

    // The editor's marks: the file as committed, and where a line is now.
    let committed = repo.committed(&work.join("b.txt")).expect("the file as committed");
    assert_eq!(committed.commit, git(&["rev-parse", "HEAD"]));
    assert_eq!(repo.line_now(&git::Version::Commit(first.clone()), "b.txt", 3), Ok(3));
    let blob = git(&["rev-parse", "HEAD:b.txt"]);
    let blobs = repo.blobs(&[&blob], 1 << 20).unwrap();
    assert_eq!(blobs.get(&blob).map(Vec::as_slice), Some(&b"one\n2\nthree\n"[..]));

    // Changes: ignored, reverted, put back, stashed.
    std::fs::write(work.join("b.txt"), "one\n2\nTHREE\n").unwrap();
    let changes = repo.working_changes().unwrap();
    assert_eq!(changes.unstaged.len(), 1);
    // File by file, for the Files tab's marks; the folder is a repository's top.
    std::fs::create_dir(work.join("fresh")).unwrap();
    std::fs::write(work.join("fresh/new.txt"), "new").unwrap();
    let changed = repo.changed().unwrap();
    assert_eq!(changed.count().changes, 2);
    assert_eq!(changed.at(&work.join("b.txt")).map(|c| c.status), Some(git::FileStatus::Modified));
    assert_eq!(changed.at(&work.join("fresh")).map(|c| c.status), Some(git::FileStatus::Untracked));
    assert_eq!(changed.at(&work.join("gone.txt")), None);
    let read = machine.list_dirs(vec![work.clone(), work.join("fresh")]);
    assert_eq!((read[0].own_git, read[1].own_git), (true, false));
    std::fs::remove_dir_all(work.join("fresh")).unwrap();
    repo.ignore_change(&changes.unstaged[0]).unwrap();
    assert_eq!(repo.changed().unwrap().count(), git::Uncommitted { changes: 1, ignored: 1 });
    repo.stop_ignoring(["b.txt"]).unwrap();
    assert_eq!(repo.changed().unwrap().count().ignored, 0);
    let patch = repo.revert_hunk(&changes.unstaged[0], 0, None).unwrap();
    assert_eq!(std::fs::read_to_string(work.join("b.txt")).unwrap(), "one\n2\nthree\n");
    repo.unrevert(&patch).unwrap();
    assert_eq!(std::fs::read_to_string(work.join("b.txt")).unwrap(), "one\n2\nTHREE\n");
    repo.stash().unwrap();
    let stashes = repo.stashes().unwrap();
    assert_eq!(stashes.len(), 1);
    assert_eq!(repo.changed().unwrap().count().changes, 0);
    repo.unstash(&stashes[0].id, false).unwrap();
    assert!(repo.stashes().unwrap().is_empty());
    git(&["checkout", "-q", "--", "b.txt"]);

    // Branches: listed, marked, checked out, deleted.
    git(&["branch", "side", &first]);
    let list = repo.branch_list(None).unwrap();
    let names: Vec<&str> = list.branches.iter().map(|b| b.branch.name.as_str()).collect();
    assert!(names.contains(&"main") && names.contains(&"side"), "{names:?}");
    let marks = git::BranchMarks { keep: vec!["side".into()], ..repo.branch_marks().unwrap() };
    repo.set_branch_marks(&marks).unwrap();
    assert_eq!(repo.branch_marks().unwrap().keep, ["side"]);
    assert!(repo.branch_standing("side").is_ok());
    repo.check_out_branch("side", false).unwrap();
    assert_eq!(repo.head(), Some(git::Head::Branch("side".into())));
    repo.check_out_commit(&git(&["rev-parse", "main"]), false).unwrap();
    assert_eq!(repo.detached_from().as_deref(), Some("side"));
    assert!(repo.detached(Some("side"), 50).unwrap().is_some());
    repo.check_out_branch("main", false).unwrap();
    assert!(repo.branches_elsewhere().is_empty());
    let side = list.branches.iter().find(|b| b.branch.name == "side").unwrap();
    repo.delete_branches(&[(side.branch.clone(), side.commit.clone())]).unwrap();
    assert_eq!(git(&["branch", "--list", "side"]), "");

    // A commit is reverted there.
    repo.revert(&git(&["rev-parse", "HEAD"])).unwrap();
    assert_eq!(std::fs::read_to_string(work.join("b.txt")).unwrap(), "one\ntwo\nthree\n");
    assert!(repo.unmerged_stamp() != 0);
    assert!(repo.unmerged().is_ok());
}

/// A search of a host's folder runs there: what it finds comes as it is
/// found, the lines around a match and replacing it are asked of the host,
/// and a search that is stopped stops there too.
#[test]
fn a_folder_on_the_host_is_searched_there() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use termroost_core::search::engine::{Event, Query};
    use termroost_core::search::replace::Replacement;

    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("src/a.rs"), "let total = 1;\nlet other = total + 1;\n").unwrap();
    std::fs::write(work.join("notes.md"), "The Total is here.\n").unwrap();
    let mut core = open(dir.path());
    let (project, pane) = remote_project(&mut core, &work);
    type_line(&core, pane, "echo ready");
    wait_for_text(&mut core, pane, "ready");
    let machine = core.project_machine(project);

    let search = |query: &Query| {
        let (mut files, mut done) = (Vec::new(), None);
        machine
            .search(&work, query, &AtomicBool::new(false), |event| {
                match event {
                    Event::Found(found) => files.extend(found),
                    Event::Done(summary) => done = Some(summary),
                }
                true
            })
            .unwrap();
        (files, done)
    };
    let query = Query { text: "total".into(), ..Query::default() };
    let (files, done) = search(&query);
    let found: Vec<(&Path, usize)> =
        files.iter().map(|f| (f.path.strip_prefix(&work).unwrap(), f.hits.len())).collect();
    assert_eq!(found, [(Path::new("notes.md"), 1), (Path::new("src/a.rs"), 2)]);
    assert_eq!(done.map(|d| d.files), Some(2));
    let only_rust = Query { include: "*.rs".into(), match_case: true, ..query.clone() };
    assert_eq!(search(&only_rust).0.len(), 1);
    assert!(
        machine
            .search(
                &work,
                &Query { regex: true, text: "(".into(), ..Query::default() },
                &AtomicBool::new(false),
                |_| true
            )
            .is_err()
    );

    // The lines around a match, and replacing one, there.
    let hit = &files[1].hits[1];
    let around = machine.search_context(&files[1].path, &query, hit.line as usize, hit.column as usize, 2).unwrap();
    assert!(!around.lines.is_empty());
    let with = Replacement { text: "sum".into(), preserve_case: false };
    let ranges: Vec<_> = files[1].hits.iter().map(|h| h.range.clone()).collect();
    let kept = machine.replace_in_file(&files[1].path, &query, &with, &ranges[..1], &ranges[1..]).unwrap();
    assert_eq!(std::fs::read_to_string(work.join("src/a.rs")).unwrap(), "let sum = 1;\nlet other = total + 1;\n");
    assert_eq!(kept.len(), 1, "the other match, where it is now");
    assert!(machine.replace_in_file(&files[1].path, &query, &with, &ranges[..1], &[]).is_err(), "it changed since");

    // Stopped after the first news of it: no more comes.
    let stop = AtomicBool::new(false);
    let mut news = 0;
    machine
        .search(&work, &query, &stop, |_| {
            news += 1;
            stop.store(true, Ordering::Relaxed);
            true
        })
        .unwrap();
    assert_eq!(news, 1);
}

/// An agent on the host reaches Terminal Rooster's tools: the MCP server
/// it starts there finds the helper serving the connection through its
/// terminal's environment, and the call arrives here with its host.
#[test]
fn an_agent_on_the_host_calls_terminalroosters_tools() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command as Process, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let _helpers = Helpers(dir.path().to_path_buf());
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    // The app's MCP server is on.
    let (_listener, calls) = mcp::Listener::start(&dir.path().join("app")).unwrap();
    let mut core = open(dir.path());
    let (_, pane) = remote_project(&mut core, &work);

    // Where the helper there listens: in this client's folder for the
    // host, which the terminal's environment names.
    let listening = || client_dir(dir.path()).filter(|there| there.join("mcp.json").is_file());
    wait_until(&mut core, "the helper to listen for agents", |_| listening().is_some());
    let there = listening().unwrap();
    let var = mcp::DIR_ENV;
    type_line(&core, pane, &if cfg!(windows) { format!("echo dir=%{var}%") } else { format!("echo \"dir=${var}\"") });
    wait_for_wrapped(&mut core, pane, &format!("dir={}", there.display()));
    let shell = core.terminal(pane).unwrap().remote_shell_pid();

    // What agents there are told to start as their MCP server: a script,
    // or on Windows a copy of the helper.
    let server = if cfg!(windows) {
        remote_root(dir.path()).join("mcp").join(mcp::COPY_NAME)
    } else {
        let script = remote_root(dir.path()).join("terminalrooster-mcp");
        assert!(std::fs::read_to_string(&script).unwrap().contains("mcp \"$@\""));
        std::env::current_exe().unwrap()
    };
    assert!(server.is_file(), "{}", server.display());

    let answering = std::thread::spawn(move || {
        // As it starts, the server there asks what to tell the agent.
        let asked = calls.recv_blocking().unwrap();
        assert_eq!((&asked.tool, asked.host.as_deref()), (&mcp::Tool::Guidance, Some(HOST)));
        asked.answer(mcp::Guidance::Instructive.answer());
        let call = calls.recv_blocking().unwrap();
        let (tool, host, ancestors) = (call.tool.clone(), call.host.clone(), call.ancestors.clone());
        call.answer(mcp::ToolResult::ok("two sessions, said the app"));
        (tool, host, ancestors)
    });
    let mut agent = Process::new(server)
        .args(["mcp_entry", "--exact", "--nocapture", "--test-threads=1"])
        .env(MCP_ENV, "1")
        .env(mcp::DIR_ENV, &there)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = agent.stdin.take().unwrap();
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_sessions","arguments":{}}}"#;
    writeln!(stdin, "{init}\n{call}").unwrap();
    stdin.flush().unwrap();
    let mut lines = BufReader::new(agent.stdout.take().unwrap()).lines().map_while(|line| line.ok());
    let started = lines.find(|line| line.contains("\"id\":1")).expect("it starts");
    assert!(started.contains("on your own"), "told as the app says: {started}");
    let answer = lines.find(|line| line.contains("\"id\":2")).expect("the call is answered");
    assert!(answer.contains("two sessions, said the app"), "{answer}");
    drop(stdin);
    let _ = agent.wait();
    let (tool, host, ancestors) = answering.join().unwrap();
    assert_eq!((tool, host.as_deref()), (mcp::Tool::ListSessions, Some(HOST)));
    assert!(!ancestors.is_empty(), "the processes above the MCP server, on the host");
    assert!(shell.is_some(), "the shell's process id there is known, to tell whose agent calls");
}
