//! A terminal whose shell asks for an API key (see [`crate::agent::key`]).
//!
//! The line that asks is typed a moment after the shell started, and runs
//! once the shell has read its startup files. A key typed or pasted before
//! then would be shown, and could end up in the saved scrollback and in the
//! shell's history. So what the user types waits here until the shell says
//! that it asks.

use std::time::{Duration, Instant};

/// How long what is typed waits for a question that doesn't come, should the
/// shell not get to it: after that, typing goes through again.
const PATIENCE: Duration = Duration::from_secs(30);
/// Ctrl+C.
const INTERRUPT: u8 = 0x03;

#[derive(Debug, Default)]
pub(crate) struct KeyQuestion {
    stage: Stage,
    /// Typed before the question, for it.
    held: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    /// Nothing is asked.
    #[default]
    None,
    /// The shell will ask; what is typed waits, until then at the latest.
    /// `None`: it wasn't told to yet (it may still be starting), and until
    /// then all that is typed waits.
    Coming(Option<Instant>),
    /// The shell will ask, but the user didn't want to wait.
    ComingUnheld,
    Asked,
    /// Claude Code was given a key, and hasn't ended.
    Running,
}

impl KeyQuestion {
    /// A shell was started that will ask, or (`false`) one that won't.
    pub fn start(&mut self, asks: bool) {
        self.held.clear();
        self.stage = if asks { Stage::Coming(None) } else { Stage::None };
    }

    /// The shell was told to ask (`asks`), or got all it gets without that:
    /// then there is no question, and what was typed for it is dropped, as
    /// the shell would show it.
    pub fn line_typed(&mut self, asks: bool) {
        match self.stage {
            Stage::Coming(None) if asks => self.stage = Stage::Coming(Some(Instant::now() + PATIENCE)),
            Stage::Coming(None) | Stage::ComingUnheld if !asks => self.start(false),
            _ => {}
        }
    }

    /// What to send now of what the user typed.
    pub fn typed(&mut self, bytes: Vec<u8>, now: Instant) -> Vec<u8> {
        let interrupt = bytes == [INTERRUPT];
        match self.stage {
            Stage::Coming(until) if interrupt || until.is_some_and(|until| now > until) => {
                // Not sent late: it was meant for the question.
                self.held.clear();
                self.stage = Stage::ComingUnheld;
            }
            Stage::Coming(_) => {
                self.held.extend(bytes);
                return Vec::new();
            }
            Stage::Asked if interrupt => self.stage = Stage::None,
            _ => {}
        }
        bytes
    }

    /// The shell asks now, without showing what is typed: returns what
    /// waited for that.
    pub fn asked(&mut self) -> Vec<u8> {
        if !matches!(self.stage, Stage::Coming(_) | Stage::ComingUnheld) {
            return Vec::new();
        }
        self.stage = Stage::Asked;
        let held = String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned();
        // Pasted at the prompt, which marks the ends; the question doesn't.
        held.replace("\x1b[200~", "").replace("\x1b[201~", "").replace('\n', "\r").into_bytes()
    }

    /// The shell has a key, and runs Claude Code with it.
    pub fn answered(&mut self) {
        if self.is_open() {
            self.held.clear();
            self.stage = Stage::Running;
        }
    }

    /// An agent was seen running: the one with the key, or (`false`) another.
    pub fn agent_seen(&mut self, has_key: bool) {
        match self.stage {
            // One from before the shell started anew.
            Stage::Coming(_) => {}
            _ if has_key => self.stage = Stage::Running,
            _ => self.ended(),
        }
    }

    /// It is over: there was no key, or Claude Code ended.
    pub fn ended(&mut self) {
        self.start(false);
    }

    /// Whether what is typed is, or will be, the key.
    pub fn is_open(&self) -> bool {
        matches!(self.stage, Stage::Coming(_) | Stage::ComingUnheld | Stage::Asked)
    }

    pub fn is_running(&self) -> bool {
        self.stage == Stage::Running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_waits_for_the_question() {
        let now = Instant::now();
        let mut q = KeyQuestion::default();
        assert_eq!(q.typed(b"ls\r".to_vec(), now), b"ls\r", "a shell that doesn't ask");
        assert!(q.asked().is_empty() && !q.is_open(), "a program that says so isn't ours");

        q.start(true);
        q.line_typed(true);
        assert!(q.typed(b"\x1b[200~key\n\x1b[201~".to_vec(), now).is_empty());
        assert!(q.typed(b"\r".to_vec(), now).is_empty() && q.is_open());
        assert_eq!(q.asked(), b"key\r\r");
        assert_eq!(q.typed(b"x".to_vec(), now), b"x");
        assert!(q.is_open());
        q.answered();
        assert!(q.is_running() && !q.is_open());
        assert_eq!(q.typed(vec![INTERRUPT], now), [INTERRUPT]);
        assert!(q.is_running(), "Claude Code's own");
        q.ended();
        assert!(!q.is_running());
        q.answered();
        assert!(!q.is_running(), "it didn't ask");
    }

    #[test]
    fn a_shell_slow_to_start_shows_no_key() {
        let mut q = KeyQuestion::default();
        q.start(true);
        // However long it takes until it is told to ask.
        let much_later = Instant::now() + PATIENCE * 10;
        assert!(q.typed(b"key".to_vec(), much_later).is_empty());
        q.line_typed(true);
        assert!(q.typed(b"\r".to_vec(), Instant::now()).is_empty());
        assert_eq!(q.asked(), b"key\r");

        // It won't be: what was typed for the question goes nowhere.
        q.start(true);
        assert!(q.typed(b"key".to_vec(), Instant::now()).is_empty());
        q.line_typed(false);
        assert!(!q.is_open() && q.asked().is_empty());
        assert_eq!(q.typed(b"ls".to_vec(), Instant::now()), b"ls");
    }

    #[test]
    fn agents_seen_meanwhile() {
        let mut q = KeyQuestion::default();
        q.start(true);
        q.agent_seen(true);
        assert!(q.is_open() && q.typed(b"key".to_vec(), Instant::now()).is_empty(), "still held back");
        q.asked();
        q.agent_seen(true);
        assert!(q.is_running());
        q.agent_seen(false);
        assert!(!q.is_running());
    }

    #[test]
    fn typing_does_not_wait_forever() {
        for (bytes, later) in [(vec![INTERRUPT], Duration::ZERO), (b"y".to_vec(), PATIENCE * 2)] {
            let mut q = KeyQuestion::default();
            q.start(true);
            q.line_typed(true);
            assert!(q.typed(b"key".to_vec(), Instant::now()).is_empty());
            assert_eq!(q.typed(bytes.clone(), Instant::now() + later), bytes);
            assert_eq!(q.typed(b"z".to_vec(), Instant::now()), b"z");
            assert!(q.is_open(), "it may still come");
            assert!(q.asked().is_empty(), "what waited is gone");
            q.typed(vec![INTERRUPT], Instant::now());
            assert!(!q.is_open(), "cancelled");
        }
    }
}
