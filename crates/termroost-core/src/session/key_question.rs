//! A terminal whose shell asks for an API key (see [`crate::agent::key`]).
//!
//! The line that asks is typed a moment after the shell started, and runs
//! once the shell has read its startup files. A key typed or pasted before
//! then would be shown, and could end up in the saved scrollback and in the
//! shell's history. So what the user types waits here until the shell says
//! that it asks.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long what is typed waits for a question that doesn't come, should the
/// shell not get to it: after that, typing goes through again.
const PATIENCE: Duration = Duration::from_secs(30);
/// Ctrl+C.
const INTERRUPT: u8 = 0x03;

/// How far the shell says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Said {
    /// It asks.
    Asks,
    /// It runs Claude Code with a key.
    Runs,
    /// Claude Code ended, or there was no key.
    Ended,
}

impl Said {
    /// From the value of [`crate::agent::key::USER_VAR`].
    pub fn parse(value: &str) -> Option<Said> {
        match value {
            "ask" => Some(Said::Asks),
            "run" => Some(Said::Runs),
            "end" => Some(Said::Ended),
            _ => None,
        }
    }

    /// Whether `typed` ends the question: the shell says nothing then.
    pub fn is_ended_by(self, typed: &[u8]) -> bool {
        self == Said::Asks && typed == [INTERRUPT]
    }
}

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
    /// The shell may still ask, but the user didn't want to wait. After
    /// that time it no longer counts as about to: the line that asks is
    /// gone, as with a Ctrl+C while the shell starts.
    ComingUnheld(Instant),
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
            Stage::Coming(None) | Stage::ComingUnheld(_) if !asks => self.start(false),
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
                self.stage = Stage::ComingUnheld(now + PATIENCE);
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
    /// waited for that. One line, the key: an Enter more would go to Claude
    /// Code, which asks whether to use the key, with "No" picked.
    pub fn asked(&mut self) -> Vec<u8> {
        if !matches!(self.stage, Stage::Coming(_) | Stage::ComingUnheld(_)) {
            return Vec::new();
        }
        self.stage = Stage::Asked;
        let held = String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned();
        // Pasted at the prompt, which marks the ends; the question doesn't.
        let held = held.replace("\x1b[200~", "").replace("\x1b[201~", "");
        let held = held.trim_start_matches(['\r', '\n']);
        match held.split_once(['\r', '\n']) {
            Some((key, _)) => format!("{key}\r").into_bytes(),
            None => held.as_bytes().to_vec(),
        }
    }

    /// The shell ran on under its helper, and said `said` last (`None`:
    /// nothing, or the helper is of a version that doesn't tell).
    /// `asks_key`: whether the terminal's agent gets a key; `None` without an
    /// agent. Returns what waited, which goes there now.
    pub fn ran_on(&mut self, said: Option<Said>, asks_key: Option<bool>, now: Instant) -> Vec<u8> {
        self.stage = match said.filter(|_| asks_key != Some(false)) {
            Some(Said::Asks) => {
                self.stage = Stage::Coming(Some(now));
                return self.asked();
            }
            Some(Said::Runs) => Stage::Running,
            // It may not have got to the line that asks yet.
            None if asks_key == Some(true) => Stage::ComingUnheld(now + PATIENCE),
            Some(Said::Ended) | None => Stage::None,
        };
        std::mem::take(&mut self.held)
    }

    /// The shell has a key, and runs Claude Code with it.
    pub fn answered(&mut self) {
        if matches!(self.stage, Stage::Coming(_) | Stage::ComingUnheld(_) | Stage::Asked) {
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
    pub fn is_open(&self, now: Instant) -> bool {
        match self.stage {
            Stage::Coming(_) | Stage::Asked => true,
            Stage::ComingUnheld(until) => now <= until,
            Stage::None | Stage::Running => false,
        }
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
        assert!(q.asked().is_empty() && !q.is_open(now), "a program that says so isn't ours");

        q.start(true);
        q.line_typed(true);
        assert!(q.typed(b"\x1b[200~key\n\x1b[201~".to_vec(), now).is_empty());
        assert!(q.typed(b"\r".to_vec(), now).is_empty() && q.is_open(now));
        assert_eq!(q.asked(), b"key\r", "one Enter");
        assert_eq!(q.typed(b"x".to_vec(), now), b"x");
        assert!(q.is_open(now));
        q.answered();
        assert!(q.is_running() && !q.is_open(now));
        assert_eq!(q.typed(vec![INTERRUPT], now), [INTERRUPT]);
        assert!(q.is_running(), "Claude Code's own");
        q.ended();
        assert!(!q.is_running());
        q.answered();
        assert!(!q.is_running(), "it didn't ask");
    }

    #[test]
    fn only_the_key_goes_to_the_question() {
        for (typed, key) in [
            ("key", "key"),
            ("key\r", "key\r"),
            ("\x1b[200~key\r\n\x1b[201~\r", "key\r"),
            ("\rkey\r", "key\r"),
            ("key\n\nmore\n", "key\r"),
            ("\r\r", ""),
        ] {
            let mut q = KeyQuestion::default();
            q.start(true);
            assert!(q.typed(typed.into(), Instant::now()).is_empty());
            assert_eq!(String::from_utf8(q.asked()).unwrap(), key, "{typed:?}");
        }
    }

    #[test]
    fn a_shell_that_ran_on_is_where_it_says() {
        let now = Instant::now();
        let ran_on = |said, asks_key| {
            let mut q = KeyQuestion::default();
            q.start(true);
            q.typed(b"a\nb\n".to_vec(), now);
            let held = String::from_utf8(q.ran_on(said, asks_key, now)).unwrap();
            (q.is_open(now), q.is_running(), held)
        };
        let typed = "a\nb\n".to_owned();
        // Without an agent too: its settings can have it forgotten while it asks.
        for asks_key in [Some(true), None] {
            assert_eq!(ran_on(Some(Said::Asks), asks_key), (true, false, "a\r".into()));
            assert_eq!(ran_on(Some(Said::Runs), asks_key), (false, true, typed.clone()));
            assert_eq!(ran_on(Some(Said::Ended), asks_key), (false, false, typed.clone()));
        }
        assert_eq!(ran_on(None, Some(true)), (true, false, typed.clone()), "it may still ask");
        assert_eq!(ran_on(None, None), (false, false, typed.clone()));
        assert_eq!(ran_on(Some(Said::Asks), Some(false)), (false, false, typed), "some other program's word");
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
        assert!(!q.is_open(Instant::now()) && q.asked().is_empty());
        assert_eq!(q.typed(b"ls".to_vec(), Instant::now()), b"ls");
    }

    #[test]
    fn agents_seen_meanwhile() {
        let mut q = KeyQuestion::default();
        q.start(true);
        q.agent_seen(true);
        let now = Instant::now();
        assert!(q.is_open(now) && q.typed(b"key".to_vec(), now).is_empty(), "still held back");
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
            let now = Instant::now() + later;
            assert_eq!(q.typed(bytes.clone(), now), bytes);
            assert_eq!(q.typed(b"z".to_vec(), now), b"z");
            assert!(q.is_open(now), "it may still come");
            assert!(!q.is_open(now + PATIENCE * 2), "the line that asks is gone");
            assert!(q.asked().is_empty(), "what waited is gone");
            assert!(q.is_open(now + PATIENCE * 2), "it came after all");
            q.typed(vec![INTERRUPT], now);
            assert!(!q.is_open(now), "cancelled");
        }
    }
}
