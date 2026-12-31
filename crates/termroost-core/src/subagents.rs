//! Sub-agents still at work when a coding agent ends its turn.
//!
//! Claude Code and Grok can start sub-agents in the background, end their
//! turn while those work, and start another turn by themselves each time one
//! reports back. Such a turn end looks like any other in the terminal (Claude
//! Code's title, Grok's bell), so this reads what the agent writes down:
//!
//! * **Claude Code**'s transcript (`<claude home>/projects/<folder>/<session>.jsonl`)
//!   records each sub-agent it starts in the background (a tool result with
//!   `toolUseResult.status` `async_launched` and the sub-agent's `agentId`),
//!   and its end: its report handed back to the session (`origin.handback`),
//!   or a `<task-notification>` naming it. A notification marked
//!   `resultEndsInWaitingNote` only says the sub-agent waits for background
//!   work of its own, so it still runs. Claude Code (2.1.336) keeps its title
//!   busy while a sub-agent works; the title goes idle when the ones left
//!   only wait, e.g. for a build they run in the background.
//! * **Grok** (1.0) writes `<grok home>/sessions/<folder>/<session>/subagents/<id>/meta.json`,
//!   whose `status` is `running` until the sub-agent ends. Grok rings the
//!   bell at the end of every turn while its terminal is out of focus.
//!
//! Codex (0.169) does not start a turn by itself when its sub-agents finish
//! (unless its `wake_on_agent_messages` feature is turned on), and
//! Antigravity (1.5) reports that it works until they have, so their turn
//! ends need no second look.
//!
//! Mistral Vibe (3.2.10) has sub-agents on by default, and a sub-agent's
//! result can open a new turn in the parent session. Whether its turn-end
//! signal while background sub-agents still run needs a second look is
//! unverified, so it gets none for now, like Codex and Antigravity: a
//! premature turn-end alert is possible, and adding a watcher is a follow-up.
//!
//! Only sub-agents started since the agent's process did count: one that an
//! earlier process left unfinished never reports back.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::agent::AgentKind;
use crate::detect::{AgentHomes, ObservedAgent};

/// How long to wait for Claude Code to write the end of the turn to its
/// transcript. It is usually there before the title changes.
const FLUSH_WAIT: Duration = Duration::from_secs(2);

/// Claude Code records a turn's end (`turn_duration`) with a time just
/// before its title goes idle; one recorded this much earlier belongs to an
/// earlier turn.
const TURN_END_SLACK_MS: i64 = 1000;

/// One agent session whose sub-agents can be looked up.
pub(crate) struct Watch {
    kind: AgentKind,
    session_id: String,
    pid: u32,
    homes: AgentHomes,
    /// When the agent's process started, in milliseconds since the epoch.
    started_ms: OnceLock<Option<i64>>,
    claude: Mutex<ClaudeLog>,
    /// The Grok session's folder, once found.
    grok_dir: Mutex<Option<PathBuf>>,
}

impl Watch {
    /// `None` for agents whose turn ends need no second look, or a session
    /// not known yet.
    pub fn new(agent: &ObservedAgent, homes: &AgentHomes) -> Option<Watch> {
        if !matches!(agent.kind, AgentKind::Claude | AgentKind::Grok) {
            return None;
        }
        Some(Watch {
            kind: agent.kind,
            session_id: agent.session_id.clone()?,
            pid: agent.pid,
            homes: homes.clone(),
            started_ms: OnceLock::new(),
            claude: Mutex::new(ClaudeLog::default()),
            grok_dir: Mutex::new(None),
        })
    }

    pub fn kind(&self) -> AgentKind {
        self.kind
    }

    /// Watches this agent session already.
    pub fn is_for(&self, agent: &ObservedAgent) -> bool {
        self.kind == agent.kind && self.pid == agent.pid && agent.session_id.as_deref() == Some(&self.session_id)
    }

    /// Whether sub-agents the session started are still running, after a
    /// turn that ended at `ended`. May wait a moment for Claude Code's
    /// transcript. `false` when it cannot tell.
    pub fn running(&self, ended: SystemTime) -> bool {
        let Some(since) = *self.started_ms.get_or_init(|| process_started_ms(self.pid)) else { return false };
        match self.kind {
            AgentKind::Claude => self.claude_running(since, millis(ended)),
            AgentKind::Grok => self.grok_running(since),
            AgentKind::Codex | AgentKind::Antigravity | AgentKind::Vibe => false,
        }
    }

    fn claude_running(&self, since: i64, ended: i64) -> bool {
        let deadline = Instant::now() + FLUSH_WAIT;
        loop {
            let mut log = self.claude.lock().unwrap();
            if log.path.is_none() {
                log.path = find_claude_transcript(&self.homes.claude, &self.session_id);
            }
            let Some(path) = log.path.clone() else { return false };
            if let Err(e) = log.read(&path) {
                tracing::debug!(error = %e, path = %path.display(), "could not read Claude Code's transcript");
                return false;
            }
            let written = log.turn_ended.is_some_and(|t| t >= ended - TURN_END_SLACK_MS);
            if written || Instant::now() >= deadline {
                return log.running(since) > 0;
            }
            drop(log);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn grok_running(&self, since: i64) -> bool {
        let mut dir = self.grok_dir.lock().unwrap();
        if dir.is_none() {
            *dir = find_grok_session(&self.homes.grok.join("sessions"), &self.session_id);
        }
        dir.as_deref().is_some_and(|d| grok_running(&d.join("subagents"), since) > 0)
    }
}

pub(crate) fn millis(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub(crate) fn parse_time_ms(s: &str) -> Option<i64> {
    Some(chrono::DateTime::parse_from_rfc3339(s).ok()?.timestamp_millis())
}

/// When process `pid` started (to the second), in milliseconds since the epoch.
pub(crate) fn process_started_ms(pid: u32) -> Option<i64> {
    let mut sys = System::new().ok()?;
    let pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, ProcessRefreshKind::nothing());
    let secs = sys.process(pid)?.start_time();
    (secs > 0).then(|| secs as i64 * 1000)
}

/// `<claude home>/projects/<folder>/<session>.jsonl`.
pub(crate) fn find_claude_transcript(claude_home: &Path, session_id: &str) -> Option<PathBuf> {
    let name = format!("{session_id}.jsonl");
    std::fs::read_dir(claude_home.join("projects")).ok()?.flatten().map(|e| e.path().join(&name)).find(|p| p.is_file())
}

/// `<grok home>/sessions/<folder>/<session>`.
fn find_grok_session(sessions: &Path, session_id: &str) -> Option<PathBuf> {
    std::fs::read_dir(sessions).ok()?.flatten().map(|e| e.path().join(session_id)).find(|p| p.is_dir())
}

/// Sub-agents in a Grok session's `subagents` folder that run and were
/// started at or after `since`.
fn grok_running(subagents: &Path, since: i64) -> usize {
    let Ok(entries) = std::fs::read_dir(subagents) else { return 0 };
    entries
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("meta.json")).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|meta| meta["status"] == "running")
        .filter(|meta| meta["started_at"].as_str().and_then(parse_time_ms).is_some_and(|t| t >= since))
        .count()
}

/// Gives `line` each whole line added to the file at `path` since `offset`,
/// which moves past them. `false`, with `offset` at the start and nothing
/// read, when the file got shorter: it was written anew.
pub(crate) fn read_added(path: &Path, offset: &mut u64, mut line: impl FnMut(&str)) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len < *offset {
        *offset = 0;
        return Ok(false);
    }
    if len == *offset {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(*offset))?;
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let n = reader.read_until(b'\n', &mut bytes)?;
        // A line still being written is read again next time.
        if n == 0 || bytes.last() != Some(&b'\n') {
            return Ok(true);
        }
        *offset += n as u64;
        if let Ok(text) = std::str::from_utf8(&bytes) {
            line(text);
        }
    }
}

/// What a Claude Code transcript says about the session's background
/// sub-agents, read so far.
#[derive(Debug, Default)]
struct ClaudeLog {
    path: Option<PathBuf>,
    /// Bytes read, up to the end of the last whole line.
    offset: u64,
    /// Sub-agents started in the background, with when.
    launched: Vec<(String, i64)>,
    /// Sub-agents that ended.
    ended: HashSet<String>,
    /// When the last turn ended.
    turn_ended: Option<i64>,
}

impl ClaudeLog {
    /// Reads what was added to the transcript since the last call.
    fn read(&mut self, path: &Path) -> std::io::Result<()> {
        let mut offset = self.offset;
        if !read_added(path, &mut offset, |line| self.line(line))? {
            // Rewritten: start over.
            *self = ClaudeLog { path: self.path.take(), ..ClaudeLog::default() };
            read_added(path, &mut offset, |line| self.line(line))?;
        }
        self.offset = offset;
        Ok(())
    }

    fn line(&mut self, line: &str) {
        // Copies of what was sent to the model, which repeat everything below.
        if line.starts_with(r#"{"type":"api-request"#) {
            return;
        }
        let launch = line.contains(r#""async_launched""#);
        let notice = line.contains("<task-notification>");
        let handback = line.contains(r#""handback":true"#);
        let turn_end = line.contains(r#""subtype":"turn_duration""#);
        if !(launch || notice || handback || turn_end) {
            return;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else { return };
        let time = entry["timestamp"].as_str().and_then(parse_time_ms);
        if entry["type"] == "system" && entry["subtype"] == "turn_duration" {
            self.turn_ended = time.or(self.turn_ended);
            return;
        }
        if entry["type"] != "user" {
            return;
        }
        let result = &entry["toolUseResult"];
        if result["status"] == "async_launched"
            && let (Some(id), Some(time)) = (result["agentId"].as_str(), time)
        {
            self.launched.push((id.to_owned(), time));
        }
        if entry["origin"]["handback"] == true
            && let Some(id) = entry["origin"]["senderTaskId"].as_str()
        {
            self.ended.insert(id.to_owned());
        }
        if notice
            && entry["resultEndsInWaitingNote"] != true
            && let Some(id) = task_id(&entry["message"]["content"])
        {
            self.ended.insert(id);
        }
    }

    /// Sub-agents started at or after `since` that have not ended.
    fn running(&self, since: i64) -> usize {
        self.launched.iter().filter(|(id, t)| *t >= since && !self.ended.contains(id)).count()
    }
}

/// The `<task-id>` of a `<task-notification>` message, whose content is
/// either text or a list of parts.
fn task_id(content: &Value) -> Option<String> {
    let find = |text: &str| {
        let start = text.find("<task-notification>")?;
        let rest = &text[start..];
        let id = rest.split_once("<task-id>")?.1.split_once("</task-id>")?.0.trim();
        (!id.is_empty()).then(|| id.to_owned())
    };
    match content {
        Value::String(text) => find(text),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).find_map(find),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: &str = "2026-12-04T14:48:00.000Z";

    fn at(secs: u32) -> String {
        format!("2026-12-04T14:48:{secs:02}.000Z")
    }

    fn launch(id: &str, secs: u32) -> String {
        serde_json::json!({
            "type": "user",
            "timestamp": at(secs),
            "message": {"role": "user", "content": [{"type": "tool_result", "content": "Async agent launched successfully."}]},
            "toolUseResult": {"isAsync": true, "status": "async_launched", "agentId": id},
        })
        .to_string()
    }

    fn notification(id: &str, secs: u32, waiting: bool, as_parts: bool) -> String {
        let text = format!(
            "<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n<summary>Agent finished</summary>\n</task-notification>"
        );
        let content = if as_parts { serde_json::json!([{"type": "text", "text": text}]) } else { text.into() };
        let mut entry = serde_json::json!({
            "type": "user",
            "timestamp": at(secs),
            "origin": {"kind": "task-notification"},
            "message": {"role": "user", "content": content},
        });
        if waiting {
            entry["resultEndsInWaitingNote"] = true.into();
        }
        entry.to_string()
    }

    fn handback(id: &str, secs: u32) -> String {
        serde_json::json!({
            "type": "user",
            "timestamp": at(secs),
            "origin": {"kind": "peer", "from": id, "senderTaskId": id, "handback": true},
            "message": {"role": "user", "content": "Another Claude session sent a message"},
        })
        .to_string()
    }

    fn turn_end(secs: u32) -> String {
        serde_json::json!({"type": "system", "subtype": "turn_duration", "timestamp": at(secs)}).to_string()
    }

    fn log(lines: &[String]) -> ClaudeLog {
        let mut log = ClaudeLog::default();
        for l in lines {
            log.line(l);
        }
        log
    }

    #[test]
    fn claude_sub_agents_run_until_they_report() {
        let since = parse_time_ms(T0).unwrap();
        // Two started; one waits for a background command of its own.
        let mut lines = vec![launch("a", 3), launch("b", 3), turn_end(4), notification("b", 9, true, false)];
        assert_eq!(log(&lines).running(since), 2);
        // `a` hands its report back, then its notification follows.
        lines.push(handback("a", 26));
        assert_eq!(log(&lines).running(since), 1);
        lines.push(turn_end(27));
        lines.push(notification("a", 27, false, false));
        let l = log(&lines);
        assert_eq!(l.running(since), 1, "b still runs");
        assert_eq!(l.turn_ended, Some(since + 27_000));
        // `b` ends; a notification given as a list of parts counts too.
        lines.push(notification("b", 56, false, true));
        assert_eq!(log(&lines).running(since), 0);
    }

    #[test]
    fn claude_sub_agents_of_an_earlier_process_do_not_count() {
        let l = log(&[launch("old", 1), launch("new", 30)]);
        assert_eq!(l.running(parse_time_ms(&at(20)).unwrap()), 1);
    }

    #[test]
    fn claude_ignores_copies_of_requests_and_queued_notices() {
        let copy = format!(r#"{{"type":"api-request-blob","message":{}}}"#, launch("x", 5));
        let queued = serde_json::json!({
            "type": "queue-operation",
            "operation": "enqueue",
            "timestamp": at(6),
            "content": "<task-notification>\n<task-id>a</task-id>\n</task-notification>",
        })
        .to_string();
        let l = log(&[copy, launch("a", 5), queued]);
        assert_eq!(l.running(0), 1);
    }

    #[test]
    fn claude_transcript_is_read_as_it_grows() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("projects").join("D--work");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("s1.jsonl");
        assert_eq!(find_claude_transcript(dir.path(), "s1"), None);
        std::fs::write(&path, format!("{}\n{}", launch("a", 3), &turn_end(4)[..10])).unwrap();
        assert_eq!(find_claude_transcript(dir.path(), "s1").as_deref(), Some(path.as_path()));

        let mut l = ClaudeLog::default();
        l.read(&path).unwrap();
        assert_eq!((l.running(0), l.turn_ended), (1, None), "half a line waits");
        std::fs::write(&path, format!("{}\n{}\n{}\n", launch("a", 3), turn_end(4), handback("a", 8))).unwrap();
        l.read(&path).unwrap();
        assert_eq!((l.running(0), l.turn_ended), (0, Some(parse_time_ms(&at(4)).unwrap())));
        // Rewritten shorter: read from the start.
        std::fs::write(&path, format!("{}\n", launch("b", 9))).unwrap();
        l.read(&path).unwrap();
        assert_eq!(l.running(0), 1);
    }

    #[test]
    fn grok_sub_agents_run_while_their_status_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("sessions").join("C%3A%5Cwork").join("s1");
        let meta = |id: &str, status: &str, secs: u32| {
            let d = session.join("subagents").join(id);
            std::fs::create_dir_all(&d).unwrap();
            let text = serde_json::json!({"subagent_id": id, "status": status, "started_at": at(secs)}).to_string();
            std::fs::write(d.join("meta.json"), text).unwrap();
        };
        meta("a", "completed", 10);
        meta("b", "running", 10);
        meta("old", "running", 1);
        assert_eq!(find_grok_session(&dir.path().join("sessions"), "s1").as_deref(), Some(session.as_path()));
        let subagents = session.join("subagents");
        assert_eq!(grok_running(&subagents, parse_time_ms(&at(5)).unwrap()), 1);
        meta("b", "completed", 10);
        assert_eq!(grok_running(&subagents, parse_time_ms(&at(5)).unwrap()), 0);
    }
}
