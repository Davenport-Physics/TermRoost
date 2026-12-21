//! Starting Claude Code with an API key of its own, for a model the user's
//! login has no access to (Mythos).
//!
//! The terminal's own shell asks for the key, with what is typed or pasted
//! hidden, and gives it to Claude Code alone. So Terminal Rooster never
//! keeps the key: it isn't in the database, the logs or the saved scrollback,
//! nor in the shell's history, which only gets the line that asks. What is
//! typed before the shell asks waits until it does (see
//! `session::key_question`). A terminal that starts anew asks again.
//!
//! The task is in a file, until Claude Code has the conversation: a line
//! typed into a shell that is still starting can be cut short, and the
//! terminal may start anew before it got the key.

use std::path::{Path, PathBuf};

use crate::agent::install::{InstallShell, Syntax};
use crate::run::{powershell_word, sh_word};
use crate::session::integration::write_if_changed;
use crate::session::shell::ShellCommand;

/// The model [`Permission`] and [`mythos_args`] are for.
pub const MYTHOS: &str = "claude-mythos-5-2";

/// Claude Code asks whether to use a key it hasn't seen, with "No" picked.
const PROMPT: &str = "API key (hidden; answer Yes if Claude asks to use it): ";
/// Without an apostrophe: it goes between single quotes.
const MISSING: &str =
    "Claude Code was not found. Install it with Start agent in another terminal, then press Up and Enter here.";

/// The terminal's user variable that says how far the question is.
pub(crate) const USER_VAR: &str = "terminalrooster_key";

/// The longest task, in UTF-16 units: it is an argument of Claude Code's, and
/// Windows has room for 32,767 in all, where `"` and `\` can take two.
pub const MAX_TASK: usize = 16_000;

/// Folder in the data directory with the tasks of sessions that have no
/// conversation yet, each named for its session.
const TASKS_DIR: &str = "agent-tasks";

/// What Claude Code may do without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Permission {
    /// Reads, then proposes a plan.
    Plan,
    /// Asks before it edits files or runs commands.
    Ask,
    /// Edits files, and asks before most commands.
    Edit,
    /// Does everything, with Claude Code's own checks in the background.
    #[default]
    Auto,
}

impl Permission {
    pub const ALL: [Permission; 4] = [Permission::Plan, Permission::Ask, Permission::Edit, Permission::Auto];

    /// As `--permission-mode` takes it.
    fn mode(self) -> &'static str {
        match self {
            Permission::Plan => "plan",
            Permission::Ask => "manual",
            Permission::Edit => "acceptEdits",
            Permission::Auto => "auto",
        }
    }
}

/// Claude Code's arguments for a Mythos session.
pub fn mythos_args(permission: Permission) -> String {
    format!("--model {MYTHOS} --permission-mode {}", permission.mode())
}

/// A shell that can ask for a key without showing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyShell {
    /// bash or zsh. Not any POSIX shell: `read -s` is unknown to dash, and
    /// makes ksh save what is read in its history.
    Posix,
    /// PowerShell, also Windows' own.
    PowerShell,
}

impl KeyShell {
    /// `None` for a shell that can't ask, cmd for one, and for one Claude
    /// Code isn't started from as from others: WSL's has its own.
    pub fn of(shell: &ShellCommand) -> Option<KeyShell> {
        match InstallShell::of(shell)?.syntax {
            Syntax::PowerShell => Some(KeyShell::PowerShell),
            Syntax::Posix => {
                let name = Path::new(shell.program.trim_matches('"')).file_stem()?.to_str()?.to_ascii_lowercase();
                matches!(name.as_str(), "bash" | "zsh").then_some(KeyShell::Posix)
            }
            Syntax::Cmd => None,
        }
    }

    fn script_name(self) -> &'static str {
        match self {
            KeyShell::Posix => "api-key.sh",
            KeyShell::PowerShell => "api-key.ps1",
        }
    }

    fn script(self) -> String {
        let (text, prompt) = match self {
            KeyShell::Posix => (include_str!("../session/integration/api-key.sh"), PROMPT),
            // Read-Host adds the colon and the space.
            KeyShell::PowerShell => (include_str!("../session/integration/api-key.ps1"), PROMPT.trim_end_matches(": ")),
        };
        // Git may have checked them out with Windows' line ends.
        text.replace("\r\n", "\n").replace("@PROMPT@", prompt).replace("@MISSING@", MISSING)
    }

    /// The line that asks for the key and runs `launch` with it, with what
    /// `task` holds as the first thing said to the agent. `dir`: where
    /// [`install`] put the scripts.
    ///
    /// A space goes before the task. It keeps it what it is, and Claude Code
    /// drops it: without one, Claude Code takes `--x` for an option and
    /// `update` for a command, Git Bash makes a Windows path of `/review`,
    /// and Windows PowerShell puts no quotes around a task that has its own.
    pub(crate) fn ask(self, launch: &str, dir: &Path, task: Option<&Path>) -> String {
        let script = dir.join(self.script_name());
        let word = |s: &str| if self == KeyShell::Posix { sh_word(s) } else { powershell_word(s) };
        let path = |p: &Path| {
            let p = p.display().to_string();
            word(&if cfg!(windows) && self == KeyShell::Posix { p.replace('\\', "/") } else { p })
        };
        let task = task.map(|t| format!(" {}", path(t))).unwrap_or_default();
        let (script, launch) = (path(&script), word(launch));
        match self {
            KeyShell::Posix => format!(". {script} {launch}{task}"),
            KeyShell::PowerShell => {
                format!("& ([scriptblock]::Create([IO.File]::ReadAllText({script}))) {launch}{task}")
            }
        }
    }
}

/// Writes the scripts that ask to `dir`.
pub(crate) fn install(dir: &Path) -> std::io::Result<()> {
    for shell in [KeyShell::Posix, KeyShell::PowerShell] {
        write_if_changed(&dir.join(shell.script_name()), &shell.script())?;
    }
    Ok(())
}

/// Whether `task` is longer than fits (see [`MAX_TASK`]), as it is kept:
/// with spaces for its tabs.
pub fn too_long(task: &str) -> bool {
    plain_text(task).encode_utf16().count() > MAX_TASK
}

/// The file that keeps the task of the session `id`. It is there as long as
/// the session may have to be told it again.
pub(crate) fn task_file(data_dir: &Path, id: &str) -> Option<PathBuf> {
    Some(data_dir.join(TASKS_DIR).join(format!("{id}.txt"))).filter(|f| f.is_file())
}

/// The task of a session that asks for a key, to keep in a file.
pub(crate) struct Task {
    pub file: PathBuf,
    text: String,
}

impl Task {
    /// The task of the session `id`; `None` for one that says nothing.
    pub fn new(data_dir: &Path, id: &str, task: &str) -> Option<Task> {
        let text = plain_text(task);
        (!text.is_empty()).then(|| Task { file: data_dir.join(TASKS_DIR).join(format!("{id}.txt")), text })
    }

    /// Writes its file.
    pub fn keep(self) -> std::io::Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.file, self.text)
    }
}

/// Deletes the tasks of sessions that no longer need them.
pub(crate) fn forget_tasks(data_dir: &Path, needs: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(data_dir.join(TASKS_DIR)) else { return };
    for file in entries.flatten().map(|e| e.path()) {
        if !file.file_stem().and_then(|id| id.to_str()).is_some_and(&needs)
            && let Err(e) = std::fs::remove_file(&file)
        {
            tracing::warn!(error = %e, file = %file.display(), "could not delete a session's task");
        }
    }
}

/// Text an argument can hold: no control characters but line breaks.
fn plain_text(s: &str) -> String {
    let s = s.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}'], "\n").replace('\t', "    ");
    s.chars().filter(|c| *c == '\n' || !c.is_control()).collect::<String>().trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(program: &str) -> Option<KeyShell> {
        KeyShell::of(&ShellCommand { program: program.into(), args: Vec::new() })
    }

    #[test]
    fn shells_that_can_ask_for_a_key() {
        let root = if cfg!(windows) { "C:/Program Files/Git" } else { "" };
        assert_eq!(shell(&format!("{root}/bin/bash")), Some(KeyShell::Posix));
        assert_eq!(shell(&format!("{root}/usr/bin/zsh")), Some(KeyShell::Posix));
        assert_eq!(shell("powershell.exe"), Some(KeyShell::PowerShell));
        assert_eq!(shell("pwsh"), Some(KeyShell::PowerShell));
        for no in ["cmd.exe", "/bin/sh", "dash", "ksh", "fish", "nu", "wsl.exe"] {
            assert_eq!(shell(no), None, "{no}");
        }
        if cfg!(windows) {
            assert_eq!(shell("bash"), None, "WSL's");
            let root = std::env::var("SystemRoot").unwrap();
            assert_eq!(shell(&format!(r"{root}\System32\bash.exe")), None, "WSL's");
        }
    }

    #[test]
    fn a_task_is_measured_as_claude_code_gets_it() {
        assert!(!too_long(&"x".repeat(MAX_TASK)));
        assert!(!too_long(&format!("{}\r\n\n", "x".repeat(MAX_TASK))), "without the blank lines at its end");
        assert!(too_long(&"x".repeat(MAX_TASK + 1)));
        let tabs = "\tx".repeat(MAX_TASK / 4);
        assert!(tabs.len() < MAX_TASK && too_long(&tabs), "each tab is four spaces");
    }

    #[test]
    fn the_line_names_files_and_not_the_task() {
        let dir = Path::new("/data/it's here");
        let (launch, task) = ("claude --model x", dir.join("1.txt"));
        let line = KeyShell::Posix.ask(launch, dir, Some(&task));
        assert_eq!(line, r". '/data/it'\''s here/api-key.sh' 'claude --model x' '/data/it'\''s here/1.txt'");
        let line = KeyShell::Posix.ask(launch, dir, None);
        assert!(line.ends_with("api-key.sh' 'claude --model x'"), "{line}");
        let line = KeyShell::PowerShell.ask(launch, dir, Some(&task)).replace('\\', "/");
        assert!(line.contains("ReadAllText('/data/it''s here/api-key.ps1')"), "{line}");
        assert!(line.ends_with(" 'claude --model x' '/data/it''s here/1.txt'"), "{line}");
        for shell in [KeyShell::Posix, KeyShell::PowerShell] {
            let text = shell.script();
            assert!(text.contains("API key (hidden;") && text.contains(MISSING), "{text}");
            assert!(!text.contains("@PROMPT@") && !text.contains("@MISSING@"), "{text}");
        }
    }

    #[test]
    fn tasks_are_kept_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Task::new(dir.path(), "none", " \t\n").is_none());
        let task = Task::new(dir.path(), "a", "\tit's\r\ntwo\u{7} lines \n").unwrap();
        let file = task.file.clone();
        assert!(!file.exists(), "not written by itself");
        task.keep().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "it's\ntwo lines");
        Task::new(dir.path(), "b", "other").unwrap().keep().unwrap();
        forget_tasks(dir.path(), |id| id == "a");
        assert_eq!(task_file(dir.path(), "a"), Some(file));
        assert_eq!(task_file(dir.path(), "b"), None);
        assert!(!too_long(&"ä".repeat(MAX_TASK)) && too_long(&"𝄞".repeat(MAX_TASK / 2 + 1)));
    }
}
