//! Commands run in sessions of their own, with real shells and PTYs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use termroost_core::session::shell::{self, join_command_line};
use termroost_core::*;

fn open(dir: &Path) -> Core {
    let agents = dir.join("agent-homes");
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
        ..Default::default()
    })
    .expect("open core")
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

/// Lets events in for `time`, as the front end would.
fn pass(core: &mut Core, time: Duration) {
    let until = Instant::now() + time;
    wait_for(core, time + Duration::from_secs(1), |_, _| Instant::now() >= until);
}

fn screen_text(core: &Core, pane: PaneId) -> String {
    core.terminal(pane).map(|h| h.with_content(|c| c.text())).unwrap_or_default()
}

fn wait_for_count(core: &mut Core, pane: PaneId, needle: &str, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    wait_for(core, Duration::from_secs(25), |c, _| {
        let text = screen_text(c, pane);
        assert!(Instant::now() < deadline, "timed out waiting for {count} of {needle:?} on the screen:\n{text}");
        text.matches(needle).count() >= count
    });
}

fn wait_for_exit(core: &mut Core, pane: PaneId) -> Option<i32> {
    let mut code = None;
    wait_for(core, Duration::from_secs(20), |_, ev| {
        if let Some(Event::ProcessExited { pane: p, code: c }) = ev
            && *p == pane
        {
            code = Some(*c);
        }
        code.is_some()
    });
    code.unwrap()
}

/// A shell to run commands with, and its way of saying things.
struct Shell {
    name: &'static str,
    line: String,
}

/// PowerShell and bash (the shells with Terminal Rooster's integration),
/// and cmd on Windows, where installed. Neither reads the user's profile.
fn shells() -> Vec<Shell> {
    let mut found = Vec::new();
    let path = std::env::var_os("PATH").unwrap_or_default();
    if cfg!(windows)
        && let Some(ps) = shell::find_program("powershell", &path)
    {
        let ps = ps.display().to_string();
        found.push(Shell { name: "powershell", line: join_command_line(&[ps.as_str(), "-NoLogo", "-NoProfile"]) });
    }
    let bash = if cfg!(windows) {
        shell::detect_shells()
            .into_iter()
            .find(|o| o.name.to_lowercase().contains("bash"))
            .and_then(|o| shell::split_command_line(&o.command))
            .map(|c| c.program)
    } else {
        Path::new("/bin/bash").is_file().then(|| "/bin/bash".to_owned())
    };
    match bash {
        Some(bash) => found.push(Shell { name: "bash", line: join_command_line(&[bash.as_str()]) }),
        None => eprintln!("no bash installed; skipping it"),
    }
    if cfg!(windows) {
        found.push(Shell { name: "cmd", line: "cmd.exe".into() });
    }
    found
}

fn project(core: &mut Core, dir: &Path, shell: &Shell) -> ProjectId {
    let Outcome::Project(p) = core
        .dispatch(Command::CreateProject {
            name: shell.name.into(),
            working_dir: dir.into(),
            shell: Some(shell.line.clone()),
            host: None,
        })
        .unwrap()
    else {
        panic!()
    };
    p
}

fn spec(key: &str, invocation: Invocation, cwd: &Path) -> Box<RunSpec> {
    Box::new(RunSpec {
        key: key.into(),
        name: format!("{key} command"),
        invocation,
        cwd: cwd.into(),
        env: vec![("TR_RUN_TEST".into(), "from-env".into())],
        stop_input: None,
        reload: None,
    })
}

fn run(core: &mut Core, project: ProjectId, spec: Box<RunSpec>) -> (TabId, PaneId) {
    let Outcome::Tab(tab) = core.dispatch(Command::Run { project, from: None, spec }).unwrap() else { panic!() };
    (tab, core.state().tab(tab).unwrap().layout.first_pane())
}

/// Prints `run-42`, worked out by the shell, and the environment's
/// `TR_RUN_TEST`, then ends with code 3.
fn prints_and_fails(shell: &str) -> Invocation {
    Invocation::Line(match shell {
        "powershell" => "Write-Output \"run-$(6*7) $env:TR_RUN_TEST\"; cmd /c exit 3".into(),
        "bash" => "echo \"run-$((6*7)) $TR_RUN_TEST\"; exit 3".into(),
        // Its line goes as it is, quotes and all.
        _ => "set /a 6*7 >nul & echo \"run-42 %TR_RUN_TEST%\"& exit 3".into(),
    })
}

#[test]
fn commands_run_in_sessions_of_their_own_and_again_in_the_same() {
    for shell in shells() {
        eprintln!("with {}", shell.name);
        let dir = tempfile::tempdir().unwrap();
        let mut core = open(dir.path());
        let p = project(&mut core, dir.path(), &shell);
        let (tab, pane) = run(&mut core, p, spec("build", prints_and_fails(shell.name), dir.path()));
        let s = core.state();
        assert_eq!(s.tab(tab).unwrap().title, "build command");
        assert_eq!(s.active_tab().map(|t| t.id), Some(tab), "its session is shown");
        assert_eq!(s.pane(pane).unwrap().run.as_ref().unwrap().key, "build");
        assert_eq!(wait_for_exit(&mut core, pane), Some(3), "{}: its exit code", shell.name);
        wait_for_count(&mut core, pane, "run-42 from-env", 1);

        // Again: in the same session, after what it printed before.
        let first = core.state().tabs_of(p).next().unwrap().id;
        core.dispatch(Command::SelectTab(first)).unwrap();
        let (again, same) = run(&mut core, p, spec("build", prints_and_fails(shell.name), dir.path()));
        assert_eq!((again, same), (tab, pane));
        assert_eq!(core.state().tabs_of(p).count(), 2);
        assert_eq!(core.state().active_tab().map(|t| t.id), Some(tab));
        assert_eq!(wait_for_exit(&mut core, pane), Some(3));
        wait_for_count(&mut core, pane, "run-42 from-env", 2);

        // Another command: another session.
        let (other, _) = run(&mut core, p, spec("test", prints_and_fails(shell.name), dir.path()));
        assert_ne!(other, tab);
    }
}

#[test]
fn programs_are_quoted_for_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    let odd = "it's \"odd\" & $HOME %PATH%";
    for shell in shells() {
        eprintln!("with {}", shell.name);
        let mut core = open(&dir.path().join(shell.name));
        let p = project(&mut core, dir.path(), &shell);
        let (program, args) = if cfg!(windows) {
            let script = "Write-Output ('quoted' + '-ok')".to_owned();
            ("powershell.exe".to_owned(), vec!["-NoProfile".to_owned(), "-Command".to_owned(), script])
        } else {
            ("printf".to_owned(), vec!["%s\\n".to_owned(), odd.to_owned()])
        };
        let (_, pane) = run(&mut core, p, spec("q", Invocation::Program { program, args }, dir.path()));
        assert_eq!(wait_for_exit(&mut core, pane), Some(0), "{}", shell.name);
        let expected = if cfg!(windows) { "quoted-ok" } else { odd };
        wait_for_count(&mut core, pane, expected, 1);
    }
}

/// A program that waits for `q`, or (`stubborn`) ignores Ctrl+C and
/// everything else, in a program it started (one the test can find).
fn waits(shell: &str, stubborn: bool) -> Invocation {
    Invocation::Line(match (shell, stubborn) {
        // Ctrl+C is only a key then, for ping too.
        ("powershell", true) => {
            "[Console]::TreatControlCAsInput = $true; Write-Output waiting; ping -n 600 127.0.0.1 | Out-Null".into()
        }
        ("powershell", false) => {
            "Write-Output waiting; while ([Console]::ReadKey($true).KeyChar -ne 'q') {}; Write-Output quit-ok".into()
        }
        // What bash ignores, its children do.
        (_, true) => "trap '' INT; echo waiting; sleep 600".into(),
        (_, false) => "echo waiting; while IFS= read -rsn1 k; do [ \"$k\" = q ] && break; done; echo quit-ok".into(),
    })
}

#[test]
fn stopping_asks_gently_then_ends_the_processes() {
    let Some(shell) = shells().into_iter().find(|s| s.name == if cfg!(windows) { "powershell" } else { "bash" }) else {
        eprintln!("no shell to test with; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut core = open(dir.path());
    let p = project(&mut core, dir.path(), &shell);

    // One that quits on its stop input.
    let mut gentle = spec("gentle", waits(shell.name, false), dir.path());
    gentle.stop_input = Some("q".into());
    let (_, pane) = run(&mut core, p, gentle);
    wait_for_count(&mut core, pane, "waiting", 1);
    let asked = Instant::now();
    core.dispatch(Command::StopRun(pane)).unwrap();
    assert_eq!(core.run_status(pane).map(|s| s.stopped), Some(true));
    assert_eq!(wait_for_exit(&mut core, pane), Some(0), "it ended by itself");
    assert!(asked.elapsed() < Duration::from_secs(3), "at once: {:?}", asked.elapsed());
    wait_for_count(&mut core, pane, "quit-ok", 1);

    // One that ignores Ctrl+C: its processes are ended. It works in a
    // folder of its own, to tell its processes by.
    let own = dir.path().join("stubborn");
    std::fs::create_dir(&own).unwrap();
    let (_, pane) = run(&mut core, p, spec("stubborn", waits(shell.name, true), &own));
    wait_for_count(&mut core, pane, "waiting", 1);
    // It says so before it starts the program that shows there.
    let runs = Instant::now() + Duration::from_secs(15);
    while termroost_core::detect::processes_in(&own, &[]).is_empty() {
        assert!(Instant::now() < runs, "it runs there");
        std::thread::sleep(Duration::from_millis(100));
    }
    let asked = Instant::now();
    core.dispatch(Command::StopRun(pane)).unwrap();
    assert_eq!(wait_for_exit(&mut core, pane), None, "ended, with no code of its own");
    assert!(asked.elapsed() >= Duration::from_secs(3), "after a while: {:?}", asked.elapsed());
    wait_for_count(&mut core, pane, "─── stopped ───", 1);
    let gone = Instant::now() + Duration::from_secs(15);
    while !termroost_core::detect::processes_in(&own, &[]).is_empty() {
        assert!(Instant::now() < gone, "its processes end");
        std::thread::sleep(Duration::from_millis(100));
    }

    // Asked twice, it ends at once.
    core.dispatch(Command::RestartPane(pane)).unwrap();
    wait_for_count(&mut core, pane, "waiting", 2);
    assert_eq!(core.run_status(pane).map(|s| s.stopped), Some(false), "a new run");
    let asked = Instant::now();
    core.dispatch(Command::StopRun(pane)).unwrap();
    core.dispatch(Command::StopRun(pane)).unwrap();
    assert_eq!(wait_for_exit(&mut core, pane), None);
    assert!(asked.elapsed() < Duration::from_secs(3), "at once: {:?}", asked.elapsed());
}

#[test]
fn restored_commands_show_what_they_printed_and_wait_to_be_run() {
    let Some(shell) = shells().into_iter().next() else {
        eprintln!("no shell to test with; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let pane = {
        let mut core = open(dir.path());
        let p = project(&mut core, dir.path(), &shell);
        let (_, pane) = run(&mut core, p, spec("build", prints_and_fails(shell.name), dir.path()));
        assert_eq!(wait_for_exit(&mut core, pane), Some(3));
        wait_for_count(&mut core, pane, "run-42", 1);
        pane
    };
    let mut core = open(dir.path());
    // It is shown (its session was), and not run.
    wait_for_count(&mut core, pane, "run-42", 1);
    pass(&mut core, Duration::from_millis(1500));
    let handle = core.terminal(pane).unwrap();
    assert!(!handle.is_running());
    assert_eq!(handle.exit_status(), Some(None));
    assert_eq!(screen_text(&core, pane).matches("run-42").count(), 1, "not run again");
    core.dispatch(Command::RestartPane(pane)).unwrap();
    assert_eq!(wait_for_exit(&mut core, pane), Some(3));
    wait_for_count(&mut core, pane, "run-42", 2);
    assert!(core.dispatch(Command::SetKeepRunning { pane, on: true }).is_err(), "it stops on quitting");
}

/// A program that reloads on `r` the way Flutter does, saying so.
fn reloader(shell: &str) -> Invocation {
    Invocation::Line(match shell {
        "powershell" => "Write-Output 'Flutter run key commands.'; \
                         while ($true) { $k = [Console]::ReadKey($true).KeyChar; \
                           if ($k -eq 'q') { break }; \
                           if ($k -eq 'r') { Write-Output 'Performing hot reload...'; Start-Sleep -Milliseconds 300; \
                             Write-Output 'Reloaded 1 of 2 libraries in 300ms.' } }"
            .into(),
        _ => "echo 'Flutter run key commands.'; \
              while IFS= read -rsn1 k; do [ \"$k\" = q ] && break; \
                if [ \"$k\" = r ]; then echo 'Performing hot reload...'; sleep 0.3; \
                  echo 'Reloaded 1 of 2 libraries in 300ms.'; fi; done"
            .into(),
    })
}

fn reload_spec(dir: &Path, shell: &str) -> Box<RunSpec> {
    let mut spec = spec("app", reloader(shell), dir);
    spec.stop_input = Some("q".into());
    spec.reload = Some(Reload {
        extensions: vec!["dart".into()],
        skip: vec!["build".into()],
        input: "r".into(),
        ready: Some("Flutter run key commands.".into()),
        started: vec!["Performing hot reload".into()],
        done: vec!["Reloaded ".into()],
        failed: vec!["Try again after fixing".into()],
    });
    spec
}

fn reload_state(core: &Core, pane: PaneId) -> Option<ReloadState> {
    core.run_status(pane).and_then(|s| s.reload)
}

fn touch(path: &PathBuf) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("// {:?}\n", Instant::now())).unwrap();
}

#[test]
fn commands_reload_when_their_files_change() {
    let Some(shell) = shells().into_iter().find(|s| s.name == if cfg!(windows) { "powershell" } else { "bash" }) else {
        eprintln!("no shell to test with; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("app");
    let main = app.join("lib").join("main.dart");
    touch(&main);
    let mut core = open(dir.path());
    let p = project(&mut core, dir.path(), &shell);
    let (_, pane) = run(&mut core, p, reload_spec(&app, shell.name));
    wait_for(&mut core, Duration::from_secs(20), |c, _| reload_state(c, pane) == Some(ReloadState::Ready));

    touch(&main);
    let mut seen = Vec::new();
    wait_for(&mut core, Duration::from_secs(10), |c, ev| {
        if let Some(Event::RunChanged(p)) = ev
            && *p == pane
        {
            seen.push(reload_state(c, pane));
        }
        seen.ends_with(&[Some(ReloadState::Reloading), Some(ReloadState::Ready)])
    });
    wait_for_count(&mut core, pane, "Reloaded 1 of 2", 1);

    // Files elsewhere, or of other kinds, don't count; a burst counts once.
    touch(&app.join("build").join("gen.dart"));
    touch(&app.join(".dart_tool").join("x.dart"));
    touch(&app.join("lib").join("notes.txt"));
    pass(&mut core, Duration::from_millis(1500));
    assert_eq!(screen_text(&core, pane).matches("Reloaded 1 of 2").count(), 1);
    for _ in 0..3 {
        touch(&main);
        std::thread::sleep(Duration::from_millis(50));
    }
    wait_for_count(&mut core, pane, "Reloaded 1 of 2", 2);
    pass(&mut core, Duration::from_millis(1500));
    assert_eq!(screen_text(&core, pane).matches("Reloaded 1 of 2").count(), 2);

    // One asked for in the terminal shows too.
    core.terminal(pane).unwrap().write("r");
    wait_for(&mut core, Duration::from_secs(10), |c, _| reload_state(c, pane) == Some(ReloadState::Reloading));
    wait_for(&mut core, Duration::from_secs(10), |c, _| reload_state(c, pane) == Some(ReloadState::Ready));

    core.dispatch(Command::StopRun(pane)).unwrap();
    assert_eq!(wait_for_exit(&mut core, pane), Some(0));
    assert_eq!(reload_state(&core, pane), None, "no reloading once it ended");
    touch(&main);
    pass(&mut core, Duration::from_millis(1000));
}

#[test]
fn projects_keep_their_own_commands() {
    let dir = tempfile::tempdir().unwrap();
    let (p, build, test) = {
        let mut core = open(dir.path());
        let shell = Shell { name: "any", line: "sh".into() };
        let p = project(&mut core, dir.path(), &shell);
        let create = |core: &mut Core, name: &str, line: &str, folder: Option<&str>| {
            let folder = folder.map(PathBuf::from);
            match core.dispatch(Command::CreateCommand { project: p, name: name.into(), line: line.into(), folder }) {
                Ok(Outcome::Command(id)) => Ok(id),
                Ok(other) => panic!("{other:?}"),
                Err(e) => Err(e),
            }
        };
        let build = create(&mut core, " Build ", " flutter build apk ", None).unwrap();
        let test = create(&mut core, "Test", "cargo test", Some("crates/core")).unwrap();
        assert!(create(&mut core, "", "x", None).is_err(), "a name");
        assert!(create(&mut core, "x", "  ", None).is_err(), "a line");
        for outside in ["..", "../other", "/etc", "a/../../b"] {
            assert!(create(&mut core, "x", "x", Some(outside)).is_err(), "{outside} leads out of the folder");
        }
        let names = |core: &Core| core.state().commands_of(p).map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&core), ["Build", "Test"]);
        let c = core.state().command(build).unwrap();
        assert_eq!((c.line.as_str(), c.folder.as_ref()), ("flutter build apk", None));
        core.dispatch(Command::MoveCommand { command: test, to_index: 0 }).unwrap();
        assert_eq!(names(&core), ["Test", "Build"]);
        core.dispatch(Command::EditCommand {
            command: test,
            name: "Tests".into(),
            line: "cargo test --workspace".into(),
            folder: Some(".".into()),
        })
        .unwrap();
        let c = core.state().command(test).unwrap();
        assert_eq!((c.name.as_str(), c.folder.as_ref()), ("Tests", None), "`.` is the session's folder");
        (p, build, test)
    };

    // They are kept, archived with their project and back with it.
    let mut core = open(dir.path());
    let names = |core: &Core| core.state().commands_of(p).map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&core), ["Tests", "Build"]);
    assert_eq!(core.state().command(test).unwrap().line, "cargo test --workspace");
    core.dispatch(Command::ArchiveProject(p)).unwrap();
    assert!(core.state().commands.is_empty());
    assert_eq!(core.state().archived(p).unwrap().commands.len(), 2);
    core.dispatch(Command::RestoreProject(p)).unwrap();
    assert_eq!(names(&core), ["Tests", "Build"]);
    core.dispatch(Command::DeleteCommand(build)).unwrap();
    assert!(core.dispatch(Command::DeleteCommand(build)).is_err());
    assert_eq!(names(&core), ["Tests"]);
    core.dispatch(Command::DeleteProject(p)).unwrap();
    assert!(core.state().commands.is_empty());
    drop(core);
    let core = open(dir.path());
    assert!(core.state().commands.is_empty(), "gone with their project");
}
