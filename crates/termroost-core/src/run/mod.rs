//! Commands run in a session of their own ([`crate::Command::Run`]).
//!
//! Whatever a command came from, it is a [`RunSpec`]: what to run, where,
//! how to stop it gently, and, for a program that reloads code it is asked
//! to (Flutter's `r`), when to ask. The session's terminal runs it with the
//! project's shell, which ends when the command does, so how it ended is
//! known exactly ([`crate::Event::ProcessExited`]). Nothing here knows
//! Flutter or any other program: the sources of commands describe them.

mod jsonc;
mod live;
mod output;
pub mod plan;
pub mod vscode;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::install::{InstallShell, Syntax};
use crate::session::shell::ShellCommand;

pub(crate) use live::{Live, Runs};
pub use live::{ReloadState, RunStatus};
pub use plan::{Choice, ChoiceOption, Fill, Lister, Options, Plan, Runnable, Source, list, own};

/// A command to run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    /// Which command it is (`own:12`, `launch:app`): running it again in its
    /// project and folder takes its session again.
    pub key: String,
    /// What it is called, as its session is.
    pub name: String,
    pub invocation: Invocation,
    /// Where it runs.
    pub cwd: PathBuf,
    /// Added to the terminal's environment.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// Typed to end it gently, before Ctrl+C is (Flutter quits on `q`).
    #[serde(default)]
    pub stop_input: Option<String>,
    #[serde(default)]
    pub reload: Option<Reload>,
}

/// What a [`RunSpec`] runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Invocation {
    /// A command line in the language of the shell it runs in.
    Line(String),
    /// A program and its arguments, quoted for whatever shell runs them.
    Program { program: String, args: Vec<String> },
}

impl Invocation {
    /// How it reads, for showing: a line as it is, a program with its
    /// arguments quoted where they need it.
    pub fn display(&self) -> String {
        match self {
            Invocation::Line(line) => line.clone(),
            Invocation::Program { program, args } => {
                let parts: Vec<&str> =
                    std::iter::once(program.as_str()).chain(args.iter().map(String::as_str)).collect();
                crate::session::shell::join_command_line(&parts)
            }
        }
    }
}

/// Asking a running program to load the code again when its files change,
/// as Flutter does on `r` (its hot reload).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reload {
    /// Files with these extensions count (`dart`), below the run's folder.
    pub extensions: Vec<String>,
    /// Folders whose files don't count, by name (`build`). Hidden ones
    /// (`.dart_tool`) never do.
    #[serde(default)]
    pub skip: Vec<String>,
    /// Typed to reload.
    pub input: String,
    /// The program reads what is typed once this is in its output; changes
    /// before then are in what it starts with anyway.
    pub ready: Option<String>,
    /// Output that says a reload began, also one asked for in the terminal.
    #[serde(default)]
    pub started: Vec<String>,
    /// Output that says a reload is done.
    #[serde(default)]
    pub done: Vec<String>,
    /// Output that says it failed.
    #[serde(default)]
    pub failed: Vec<String>,
}

/// How a terminal starts a [`RunSpec`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    pub command: ShellCommand,
    /// The arguments go to Windows as they are, not quoted the usual way:
    /// cmd reads its command line by rules of its own.
    pub raw_args: bool,
}

/// The shell, told to run `invocation` and end, that a terminal of `shell`
/// (the project's shell) starts for it. A shell whose language isn't known
/// (fish, WSL's) gives way to the platform's own.
pub(crate) fn launch(invocation: &Invocation, shell: &ShellCommand) -> Launch {
    let (shell, syntax) = match InstallShell::of(shell) {
        Some(s) => (shell.clone(), s.syntax),
        None => fallback_shell(),
    };
    let line = match invocation {
        Invocation::Line(line) => line.clone(),
        Invocation::Program { program, args } => program_line(syntax, program, args),
    };
    let program = shell.program.clone();
    match syntax {
        Syntax::Posix => {
            // A login shell (Git Bash's `-l`) reads the profile that sets PATH up.
            let login = shell.args.iter().any(|a| a == "--login" || (is_short_flags(a) && a.contains('l')));
            let mut args: Vec<String> = login.then(|| "-l".to_owned()).into_iter().collect();
            args.extend(["-c".to_owned(), line]);
            Launch { command: ShellCommand { program, args }, raw_args: false }
        }
        Syntax::PowerShell => {
            // The flags that only change how it starts; `-NoExit` and the
            // like would keep it from ending.
            let mut args: Vec<String> = Vec::new();
            let mut given = shell.args.iter();
            while let Some(arg) = given.next() {
                let lower = arg.to_ascii_lowercase();
                if lower == "-nologo" || lower == "-noprofile" {
                    args.push(arg.clone());
                } else if lower == "-executionpolicy"
                    && let Some(policy) = given.next()
                {
                    args.extend([arg.clone(), policy.clone()]);
                }
            }
            if !args.iter().any(|a| a.eq_ignore_ascii_case("-nologo")) {
                args.insert(0, "-NoLogo".to_owned());
            }
            args.extend(["-EncodedCommand".to_owned(), encoded(&powershell_script(&line))]);
            Launch { command: ShellCommand { program, args }, raw_args: false }
        }
        Syntax::Cmd => {
            // `/s`: the quotes around the line are taken off, and nothing else.
            let args = vec!["/d".to_owned(), "/s".to_owned(), "/c".to_owned(), format!("\"{line}\"")];
            Launch { command: ShellCommand { program, args }, raw_args: true }
        }
    }
}

/// `-il` and the like: short flags together.
fn is_short_flags(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-') && !arg.starts_with("--") && arg[1..].chars().all(|c| c.is_ascii_alphabetic())
}

/// The shell a command runs in when the project's language isn't known.
fn fallback_shell() -> (ShellCommand, Syntax) {
    if cfg!(windows) {
        let shell = crate::session::shell::default_shell();
        match InstallShell::of(&shell) {
            Some(s) => (shell, s.syntax),
            None => (ShellCommand { program: "cmd.exe".into(), args: Vec::new() }, Syntax::Cmd),
        }
    } else {
        (ShellCommand { program: "/bin/sh".into(), args: Vec::new() }, Syntax::Posix)
    }
}

/// Runs `line` in PowerShell and ends with its exit code: a program's own,
/// or 1 when a command of PowerShell's failed.
fn powershell_script(line: &str) -> String {
    // The line goes on its own: a comment at its end ends there.
    format!("{line}\n$ok = $?; if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}; if (-not $ok) {{ exit 1 }}")
}

/// A script as `-EncodedCommand` takes it: base64 of UTF-16, which needs no quoting.
fn encoded(script: &str) -> String {
    use base64::Engine;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// `program` with `args`, as a line of `syntax`, each part one word.
fn program_line(syntax: Syntax, program: &str, args: &[String]) -> String {
    let parts = std::iter::once(program).chain(args.iter().map(String::as_str));
    match syntax {
        Syntax::Posix => parts.map(sh_word).collect::<Vec<_>>().join(" "),
        // `&` runs what the first word names, quoted or not.
        Syntax::PowerShell => format!("& {}", parts.map(powershell_word).collect::<Vec<_>>().join(" ")),
        Syntax::Cmd => parts.map(cmd_word).collect::<Vec<_>>().join(" "),
    }
}

/// `s` as one word for `sh`.
pub(crate) fn sh_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
    if !s.is_empty() && s.chars().all(plain) { s.to_owned() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

/// `s` as one word for PowerShell. Single quotes take everything as it is
/// but themselves, which are doubled; PowerShell ends such a string at
/// typographic single quotes as well, so those are doubled too.
pub(crate) fn powershell_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:\\=+,".contains(c);
    if !s.is_empty() && s.chars().all(plain) && !s.starts_with('-') {
        return format!("'{s}'");
    }
    let mut out = String::from("'");
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// `s` as one word for cmd: in double quotes when it has spaces or signs
/// cmd reads (a `"` in it doubled, as programs built with Microsoft's C
/// runtime read it).
fn cmd_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:\\=+,@".contains(c);
    if !s.is_empty() && s.chars().all(plain) { s.to_owned() } else { format!("\"{}\"", s.replace('"', "\"\"")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(line: &str) -> ShellCommand {
        crate::session::shell::split_command_line(line).unwrap()
    }

    fn decoded(b64: &str) -> String {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn posix_shells_run_the_line_and_keep_logging_in() {
        let bash = if cfg!(windows) { r#""C:\Program Files\Git\bin\bash.exe" -i -l"# } else { "/bin/bash -il" };
        let l = launch(&Invocation::Line("flutter run -d windows".into()), &shell(bash));
        assert_eq!(l.command.args, ["-l", "-c", "flutter run -d windows"]);
        assert!(!l.raw_args);
        let zsh = if cfg!(windows) { r"C:\msys64\usr\bin\zsh.exe" } else { "/usr/bin/zsh" };
        let l = launch(&Invocation::Line("make".into()), &shell(zsh));
        assert_eq!(l.command.args, ["-c", "make"], "not a login shell: none here");
    }

    #[test]
    fn programs_are_quoted_for_each_shell() {
        let args = vec!["run".to_owned(), "it's here".to_owned(), String::new()];
        assert_eq!(program_line(Syntax::Posix, "flutter", &args), r"flutter run 'it'\''s here' ''");
        assert_eq!(program_line(Syntax::PowerShell, "flutter", &args), "& 'flutter' 'run' 'it''s here' ''");
        assert_eq!(program_line(Syntax::Cmd, "flutter", &args), r#"flutter run "it's here" """#);
        let typographic = vec!["Emma\u{2019}s".to_owned(), "-d".to_owned()];
        assert_eq!(program_line(Syntax::PowerShell, "x", &typographic), "& 'x' 'Emma\u{2019}\u{2019}s' '-d'");
        assert_eq!(
            program_line(Syntax::Cmd, r"C:\a b\x.exe", &["say \"hi\"".to_owned()]),
            r#""C:\a b\x.exe" "say ""hi""""#
        );
    }

    #[test]
    fn powershell_runs_an_encoded_script_that_ends_with_the_exit_code() {
        let ps = shell("powershell.exe -NoLogo -NoProfile -NoExit -File integration.ps1");
        let l = launch(&Invocation::Line("flutter run # comment".into()), &ps);
        assert_eq!(l.command.program, "powershell.exe");
        assert_eq!(&l.command.args[..3], ["-NoLogo", "-NoProfile", "-EncodedCommand"]);
        assert_eq!(l.command.args.len(), 4, "no -NoExit or -File: it ends with the command");
        let script = decoded(&l.command.args[3]);
        assert!(script.starts_with("flutter run # comment\n"), "{script}");
        assert!(script.contains("exit $LASTEXITCODE"));
        let pwsh = launch(&Invocation::Line("x".into()), &shell("pwsh -ExecutionPolicy Bypass"));
        assert_eq!(&pwsh.command.args[..3], ["-NoLogo", "-ExecutionPolicy", "Bypass"]);
    }

    #[cfg(windows)]
    #[test]
    fn cmd_gets_its_line_in_quotes_as_it_is() {
        let l = launch(&Invocation::Line(r#"echo "a b" & exit 3"#.into()), &shell(r"C:\Windows\system32\cmd.exe"));
        assert_eq!(l.command.args, ["/d", "/s", "/c", r#""echo "a b" & exit 3""#]);
        assert!(l.raw_args);
    }

    #[test]
    fn an_unknown_shell_gives_way() {
        let l = launch(&Invocation::Line("go run .".into()), &shell("fish"));
        assert_ne!(l.command.program, "fish");
    }

    #[test]
    fn programs_read_back_as_they_were_given() {
        let i = Invocation::Program {
            program: "flutter".into(),
            args: vec!["run".into(), "--flavor".into(), "a b".into()],
        };
        assert_eq!(i.display(), r#"flutter run --flavor "a b""#);
    }
}
