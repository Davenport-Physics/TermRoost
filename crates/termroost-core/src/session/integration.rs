//! Shell integration: makes bash, zsh and PowerShell report how each command
//! ended (`OSC 133 ; D ; <status>`), so failed commands can be noticed, and
//! their working directory (`OSC 633 ; P ; Cwd=<dir>`), so a restored
//! terminal starts there. Bash and zsh also report each command as it starts
//! (`OSC 133 ; C`), so programs that can't be seen from outside (Git Bash's
//! own tools) still show as running.
//!
//! Nothing in the user's own startup files changes. TerminalRooster writes
//! small scripts into its data directory, which the shells are started so
//! that they run after their usual startup:
//!
//! * **bash** gets `PROMPT_COMMAND` in its environment, which sources the
//!   script on the first prompt (so it works with `--login` too). If
//!   `~/.bashrc` replaces `PROMPT_COMMAND` instead of adding to it, this does
//!   nothing.
//! * **zsh** gets `ZDOTDIR` set to a folder whose only file is a `.zshenv`
//!   (zsh's first startup file). It puts the user's own `ZDOTDIR` back, passed
//!   in `TERMINALROOSTER_ZSH_ZDOTDIR` (or none), so zsh reads the user's
//!   files as always, and sources the script, whose hooks go in at the first
//!   prompt, after `~/.zshrc`. Not with `-f`, which reads no startup files,
//!   nor on Windows, where it was never tried.
//! * **PowerShell** (`pwsh`, `powershell`) gets `-NoExit -Command . <script>`
//!   added to its command line, unless the command line already runs a
//!   command or a file.
//!
//! Other shells (cmd, fish, WSL) are started unchanged; any shell
//! integration that sends `OSC 133 ; D ; <status>` itself works as well.
//!
//! The scripts also give each terminal its own command history, so Up in a
//! restored terminal brings back what was typed there, not what another
//! shell saved last. The file, named for the pane, is passed in
//! `TERMINALROOSTER_HISTFILE`. A new terminal's starts as a copy of the
//! shell's usual history (`~/.bash_history`, zsh's `$HISTFILE`, PSReadLine's
//! file), and each command is added as soon as it ran.
//!
//! The scripts that ask for an API key are there too, and only run when a
//! terminal is told to (see [`crate::agent::key`]).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use super::shell::ShellCommand;
use crate::model::PaneId;

/// Folder in the data directory that holds the scripts.
pub const DIR: &str = "shell-integration";
const BASH_FILE: &str = "terminalrooster.bash";
const ZSH_FILE: &str = "terminalrooster.zsh";
const PWSH_FILE: &str = "terminalrooster.ps1";
const BASH: &str = include_str!("integration/terminalrooster.bash");
const ZSH: &str = include_str!("integration/terminalrooster.zsh");
const ZSHENV: &str = include_str!("integration/terminalrooster.zshenv");
const PWSH: &str = include_str!("integration/terminalrooster.ps1");
/// Folder in [`DIR`] that zsh gets as its `ZDOTDIR`: its `.zshenv` is
/// [`ZSHENV`], which sources [`ZSH_FILE`] from the folder above.
const ZSH_DIR: &str = "zsh";
/// The user's own `ZDOTDIR`, for [`ZSHENV`] to put back.
const ZDOTDIR_ENV: &str = "TERMINALROOSTER_ZSH_ZDOTDIR";
/// Folder in [`DIR`] with each terminal's own command history.
const HISTORY_DIR: &str = "history";
/// Tells the scripts which history file is the terminal's.
const HISTORY_ENV: &str = "TERMINALROOSTER_HISTFILE";

/// Writes (or refreshes) the scripts; returns their folder.
pub(crate) fn install(data_dir: &Path) -> io::Result<PathBuf> {
    let dir = data_dir.join(DIR);
    // The shells create the history files, but not their folder.
    std::fs::create_dir_all(dir.join(HISTORY_DIR))?;
    std::fs::create_dir_all(dir.join(ZSH_DIR))?;
    write_if_changed(&dir.join(BASH_FILE), &script(BASH))?;
    write_if_changed(&dir.join(ZSH_FILE), &script(ZSH))?;
    write_if_changed(&dir.join(ZSH_DIR).join(".zshenv"), &script(ZSHENV))?;
    write_if_changed(&dir.join(PWSH_FILE), &script(PWSH))?;
    crate::agent::key::install(&dir)?;
    Ok(dir)
}

/// `text` with the line ends every shell takes. Git may have checked it out
/// with Windows', which bash and zsh trip over: also on a Mac or Linux host
/// whose helper was built on Windows.
fn script(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub(crate) fn write_if_changed(path: &Path, text: &str) -> io::Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::write(path, text)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bash,
    Zsh,
    PowerShell,
}

fn kind(program: &str) -> Option<Kind> {
    let name = program.trim_matches('"').rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "bash" => Some(Kind::Bash),
        "zsh" => Some(Kind::Zsh),
        "pwsh" | "powershell" => Some(Kind::PowerShell),
        _ => None,
    }
}

/// Whether zsh reads its startup files with these arguments: `-f` (also in
/// a cluster like `-if`) and `--no-rcs` keep it from reading any, the
/// integration's `.zshenv` among them.
fn zsh_reads_startup_files(args: &[String]) -> bool {
    !args.iter().any(|a| {
        if let Some(long) = a.strip_prefix("--") {
            // zsh takes option names in any case, with `-` and `_` anywhere.
            long.chars().filter(|c| !matches!(c, '-' | '_')).collect::<String>().eq_ignore_ascii_case("norcs")
        } else {
            a.strip_prefix('-')
                .is_some_and(|flags| flags.chars().all(|c| c.is_ascii_alphabetic()) && flags.contains('f'))
        }
    })
}

/// The pane's history file; `ext` tells the shells' formats apart.
fn history_file(dir: &Path, pane: PaneId, ext: &str) -> PathBuf {
    dir.join(HISTORY_DIR).join(format!("{pane}.{ext}"))
}

/// Deletes the history of terminals that are gone. Pane ids are handed out
/// again after a restart, and a new terminal must not get an old one's
/// commands. `dir` is where [`install`] put the scripts.
pub(crate) fn forget_history(dir: &Path, keep: impl Fn(PaneId) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir.join(HISTORY_DIR)) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.split('.').next()).and_then(|n| n.parse().ok()) else {
            continue;
        };
        if !keep(PaneId(id))
            && let Err(e) = std::fs::remove_file(entry.path())
        {
            tracing::warn!(error = %e, file = %entry.path().display(), "could not delete a closed terminal's history");
        }
    }
}

/// A path as bash sees it: forward slashes work for Git Bash and MSYS2 as well.
fn bash_path(path: &Path) -> String {
    let p = path.display().to_string();
    if cfg!(windows) { p.replace('\\', "/") } else { p }
}

/// Single-quotes a string for bash or PowerShell (same rules except the escape).
fn quote(s: &str, ps: bool) -> String {
    if ps { format!("'{}'", s.replace('\'', "''")) } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

/// Whether PowerShell's arguments leave room for ours: only switches, and
/// none that runs a command or a file (PowerShell accepts any prefix of a
/// parameter name, so `-c`, `-com` and `-Command` are all the same).
fn powershell_takes_command(args: &[String]) -> bool {
    args.iter().all(|a| {
        let Some(name) = a.strip_prefix('-').or_else(|| a.strip_prefix('/')) else { return false };
        let name = name.to_ascii_lowercase();
        !name.is_empty()
            && !["command", "file", "encodedcommand", "commandwithargs", "noninteractive"]
                .iter()
                .any(|p| p.starts_with(&name))
            && name != "ec"
            && name != "cwa"
    })
}

/// Sets up integration for `shell` in `pane`'s terminal, if it is a shell
/// this knows. `dir` is where [`install`] put the scripts.
pub(crate) fn apply(shell: &mut ShellCommand, env: &mut HashMap<String, String>, dir: &Path, pane: PaneId) {
    match kind(&shell.program) {
        Some(Kind::Bash) => {
            let script = quote(&bash_path(&dir.join(BASH_FILE)), false);
            let source = format!("[ -f {script} ] && . {script}");
            env.insert("PROMPT_COMMAND".into(), source.clone());
            // Tells the script which text to take out of PROMPT_COMMAND again.
            env.insert("TERMINALROOSTER_BASH_INTEGRATION".into(), source);
            env.insert(HISTORY_ENV.into(), bash_path(&history_file(dir, pane, "bash_history")));
        }
        // Not on Windows (MSYS2's zsh), where it was never tried: a folder
        // zsh couldn't read there would leave out the user's startup files.
        Some(Kind::Zsh) if !cfg!(windows) && zsh_reads_startup_files(&shell.args) => {
            // The user's own, which the shell would have had: from what it
            // is started with, or this program's environment.
            let own = env.get("ZDOTDIR").cloned().or_else(|| std::env::var("ZDOTDIR").ok()).filter(|d| !d.is_empty());
            if let Some(own) = own {
                env.insert(ZDOTDIR_ENV.into(), own);
            }
            env.insert("ZDOTDIR".into(), bash_path(&dir.join(ZSH_DIR)));
            env.insert(HISTORY_ENV.into(), bash_path(&history_file(dir, pane, "zsh_history")));
        }
        Some(Kind::PowerShell) if powershell_takes_command(&shell.args) => {
            if !shell.args.iter().any(|a| a.eq_ignore_ascii_case("-noexit")) {
                shell.args.push("-NoExit".into());
            }
            shell.args.push("-Command".into());
            shell.args.push(format!(". {}", quote(&dir.join(PWSH_FILE).display().to_string(), true)));
            env.insert(HISTORY_ENV.into(), history_file(dir, pane, "ps_history").display().to_string());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(line: &str) -> ShellCommand {
        super::super::shell::split_command_line(line).unwrap()
    }

    #[test]
    fn knows_bash_zsh_and_powershell() {
        assert_eq!(kind("/bin/bash"), Some(Kind::Bash));
        assert_eq!(kind(r"C:\Program Files\Git\bin\bash.exe"), Some(Kind::Bash));
        assert_eq!(kind("/usr/bin/zsh"), Some(Kind::Zsh));
        assert_eq!(kind("/opt/homebrew/bin/zsh"), Some(Kind::Zsh));
        assert_eq!(kind("pwsh.exe"), Some(Kind::PowerShell));
        assert_eq!(kind(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"), Some(Kind::PowerShell));
        assert_eq!(kind("cmd.exe"), None);
        assert_eq!(kind("wsl.exe"), None);
        assert_eq!(kind("/usr/bin/fish"), None);
    }

    #[test]
    fn zsh_starts_from_the_integrations_zdotdir() {
        let dir = Path::new("/data/shell-integration");
        let mut env = HashMap::new();
        if cfg!(windows) {
            apply(&mut cmd("zsh -l"), &mut env, dir, PaneId(7));
            assert!(env.is_empty(), "zsh starts unchanged on Windows");
            return;
        }
        let mut shell = cmd("zsh -l");
        let before = shell.clone();
        apply(&mut shell, &mut env, dir, PaneId(7));
        assert_eq!(shell, before, "the command line stays as it was");
        assert_eq!(Path::new(&env["ZDOTDIR"]), dir.join("zsh"));
        assert_eq!(Path::new(&env[HISTORY_ENV]), dir.join("history").join("7.zsh_history"));

        // A ZDOTDIR the shell was to get is passed on, for the .zshenv to put back.
        let mut env = HashMap::from([("ZDOTDIR".to_owned(), "/home/me/.config/zsh".to_owned())]);
        apply(&mut shell, &mut env, dir, PaneId(7));
        assert_eq!(env[ZDOTDIR_ENV], "/home/me/.config/zsh");
        assert_eq!(Path::new(&env["ZDOTDIR"]), dir.join("zsh"));

        // Without startup files there is no .zshenv to put it back.
        for line in ["zsh -f", "zsh -if", "zsh --no-rcs", "zsh --NO_RCS -i"] {
            let mut env = HashMap::new();
            apply(&mut cmd(line), &mut env, dir, PaneId(7));
            assert!(env.is_empty(), "{line}");
        }
        for line in ["zsh -i", "zsh -c 'ls -f'", "zsh --login"] {
            let mut env = HashMap::new();
            apply(&mut cmd(line), &mut env, dir, PaneId(7));
            assert!(env.contains_key("ZDOTDIR"), "{line}");
        }
    }

    #[test]
    fn powershell_gets_the_script_after_its_profile() {
        let dir = Path::new("/data/shell-integration");
        let mut env = HashMap::new();
        let mut shell = cmd("pwsh.exe -NoLogo");
        apply(&mut shell, &mut env, dir, PaneId(7));
        assert_eq!(shell.args[..3], ["-NoLogo", "-NoExit", "-Command"]);
        assert!(shell.args[3].starts_with(". '") && shell.args[3].ends_with("terminalrooster.ps1'"));
        assert_eq!(Path::new(&env[HISTORY_ENV]), dir.join("history").join("7.ps_history"));

        for line in ["pwsh -c Get-Date", "pwsh -Command x", "pwsh -File a.ps1", "pwsh a.ps1", "pwsh -NonInteractive"] {
            let mut shell = cmd(line);
            let before = shell.clone();
            let mut env = HashMap::new();
            apply(&mut shell, &mut env, dir, PaneId(7));
            assert_eq!(shell, before, "{line}");
            assert!(env.is_empty(), "{line}");
        }
        let mut shell = cmd("powershell -NoExit");
        apply(&mut shell, &mut env, dir, PaneId(7));
        assert_eq!(shell.args.iter().filter(|a| a.eq_ignore_ascii_case("-noexit")).count(), 1);
    }

    #[test]
    fn bash_sources_the_script_from_prompt_command() {
        let mut env = HashMap::new();
        let mut shell = cmd("bash --login -i");
        let before = shell.clone();
        apply(&mut shell, &mut env, Path::new("/data/it's here"), PaneId(7));
        assert_eq!(shell, before);
        let pc = &env["PROMPT_COMMAND"];
        assert!(pc.contains(r"'/data/it'\''s here/terminalrooster.bash'"), "{pc}");
        assert_eq!(env[HISTORY_ENV], "/data/it's here/history/7.bash_history");
    }

    #[test]
    fn closed_terminals_lose_their_history() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = install(tmp.path()).unwrap();
        let history = dir.join(HISTORY_DIR);
        for name in ["3.bash_history", "4.bash_history", "4.ps_history", "notes.txt"] {
            std::fs::write(history.join(name), "ls\n").unwrap();
        }
        forget_history(&dir, |p| p == PaneId(3));
        let mut left: Vec<_> =
            std::fs::read_dir(&history).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["3.bash_history", "notes.txt"]);
    }

    #[test]
    fn install_writes_and_refreshes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = install(tmp.path()).unwrap();
        let written = |file: &Path| std::fs::read_to_string(dir.join(file)).unwrap();
        let zshenv = Path::new(ZSH_DIR).join(".zshenv");
        for (file, text) in [(BASH_FILE.as_ref(), BASH), (ZSH_FILE.as_ref(), ZSH), (zshenv.as_path(), ZSHENV)] {
            assert_eq!(written(file), script(text));
            assert!(!written(file).contains('\r'), "{}", file.display());
        }
        std::fs::write(dir.join(PWSH_FILE), "old").unwrap();
        install(tmp.path()).unwrap();
        assert_eq!(written(PWSH_FILE.as_ref()), script(PWSH));
    }
}
