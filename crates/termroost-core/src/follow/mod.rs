//! Terminals that show what an agent's sub-agents do in a folder, instead
//! of running a shell ([`Follow`]).
//!
//! A sub-agent has no terminal to look at: the coding agent runs it inside its
//! own process, and offers no way to watch it from another. Both Claude Code
//! and Antigravity write each sub-agent's conversation down as it goes:
//!
//! * **Claude Code** writes `<claude home>/projects/<folder>/<session>/subagents/agent-<id>.jsonl`
//!   and `agent-<id>.meta.json` (which says what the sub-agent is called and
//!   has `finished` while it doesn't work; seen with 2.1.354).
//! * **Antigravity** (`agy`) records sub-agents in `<agy home>/conversation_summaries.db`
//!   (`parent_conversation_id`, `workspace_uris`, `agent_name`, `status`,
//!   `not_fully_idle`, `killed`), and appends their steps to
//!   `<agy home>/brain/<id>/.system_generated/logs/transcript_full.jsonl`
//!   (and `transcript.jsonl`; seen with `cli-1.6.0`).
//! * **Mistral Vibe** (`vibe`) records child sessions under
//!   `<vibe home>/logs/session/unified/<id>`, with manifest-referenced history
//!   chunks and a live projection journal (unified-session-store v1, minor 10).
//!
//! A sub-agent may be started in the worktree directly (Antigravity's
//! `Workspace: "branch"` / `"share"`), or in its parent's folder and told to
//! work in the worktree. The latter is shown once it runs a command or opens a
//! file there, and then from its start.

mod antigravity;
mod names;
mod page;
mod transcript;
mod vibe;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::AgentKind;
use crate::detect;
use crate::session::TerminalHandle;
use crate::subagents::{find_claude_transcript, millis, read_added};
use antigravity::{AgyReader, Roles};
use names::Names;
use page::Page;
use transcript::Reader;
use vibe::{Children, VibeReader};

/// How often the transcripts are looked at.
const TICK: Duration = Duration::from_millis(300);
/// Every how many ticks new sub-agents are looked for, and whether those
/// known still work.
const LIST_TICKS: u32 = 5;

/// How many verified listings a Vibe child may be missing from before it is
/// taken to have stopped. A torn listing or a briefly unreadable one must not
/// invent a terminal stage.
const MISSING_TICKS: u32 = 8;
/// A sub-agent whose transcript changed this recently works, whatever is
/// known of its agent: that can go on under another session id (`/clear`).
const FRESH: Duration = Duration::from_secs(60);

fn default_agent() -> AgentKind {
    AgentKind::Claude
}

/// Where a supported agent keeps the records a follow view reads. Unsupported
/// agents and remote hosts stay on the ordinary-shell path.
pub(crate) fn home(kind: AgentKind, homes: &detect::AgentHomes) -> Option<&Path> {
    match kind {
        AgentKind::Claude => Some(&homes.claude),
        AgentKind::Antigravity => Some(&homes.antigravity),
        AgentKind::Vibe => Some(&homes.vibe),
        AgentKind::Codex | AgentKind::Grok => None,
    }
}

/// What a terminal follows: the sub-agents an agent runs in a folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    /// Which agent runs them (Claude Code when saved by an earlier version).
    #[serde(default = "default_agent")]
    pub agent: AgentKind,
    /// Where the sub-agents work: a git worktree.
    pub folder: PathBuf,
    /// The session (or conversation) of the agent that runs them. Those of its
    /// other sessions in the same project are shown too.
    pub session: String,
}

/// What a terminal opening a worktree session can follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowChoice {
    /// A supported agent with a session that can be followed now.
    Follow(Follow),
    /// There is nothing to follow: the agent is unsupported or absent, or the
    /// session is remote. The terminal takes its ordinary-shell path.
    OrdinaryShell,
    /// A supported agent is running but its current session is not known yet.
    /// Opening an ordinary shell would hide the work it is about to do, so the
    /// caller should ask again rather than create a session it cannot follow.
    Unresolved(AgentKind),
}

/// A sub-agent a terminal shows (see [`TerminalHandle::following`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Followed {
    /// What the agent called it, in a few words.
    pub name: String,
    pub stage: Stage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Working,
    Finished,
    /// It was stopped, or its agent ended before it was done.
    Stopped,
}

/// How the sub-agents a terminal shows stand, in a few words.
pub fn summary(shown: &[Followed]) -> String {
    let mut working = shown.iter().filter(|f| f.stage == Stage::Working);
    match (working.next(), working.count(), shown.last()) {
        (Some(one), 0, _) => format!("{}: working", one.name),
        (Some(_), more, _) => format!("{} sub-agents working", more + 1),
        (None, _, Some(last)) if last.stage == Stage::Finished => format!("{}: finished", last.name),
        (None, _, Some(last)) => format!("{}: stopped", last.name),
        (None, _, None) => "waiting for a sub-agent".to_owned(),
    }
}

/// Has `terminal`, which runs nothing, show what `follow` says, on a thread
/// of its own, until something is started in it or it is gone.
pub(crate) fn start(follow: Follow, home: PathBuf, terminal: &TerminalHandle) {
    let run = terminal.start_following(follow.agent);
    let weak = terminal.downgrade();
    let pane = terminal.pane();
    let spawned = std::thread::Builder::new().name("terminalrooster-follow".into()).spawn(move || {
        let mut view = View::new(&follow, home);
        loop {
            let Some(terminal) = weak.upgrade() else { return };
            view.look();
            let drawn = view.page.draw(terminal.size().cols as usize);
            if !terminal.show_followed(run, &drawn, view.shown()) {
                return;
            }
            drop(terminal);
            std::thread::sleep(TICK);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(%pane, error = %e, "can't follow sub-agents");
    }
}

/// The sub-agents of one folder, as their transcripts have them.
struct View {
    agent: AgentKind,
    names: Names,
    session: String,
    home: PathBuf,
    /// When the folder was made: what was written before is of another one
    /// that had its name.
    since: SystemTime,
    /// Claude Code's folder for the project, once found.
    project: Option<PathBuf>,
    /// Antigravity parent transcripts read so far for sub-agent `Role` names.
    roles: Roles,
    /// Vibe children found in the parent's registry and live projection.
    vibe_children: Children,
    known: HashSet<PathBuf>,
    agents: Vec<Agent>,
    ticks: u32,
    page: Page,
}

enum TranscriptReader {
    Claude(Reader),
    Antigravity(AgyReader),
    Vibe(Box<VibeReader>),
}

struct Agent {
    /// Sub-agent conversation id (Antigravity and Vibe) or empty (Claude Code).
    id: String,
    transcript: PathBuf,
    /// Sub-agent's own workspace directory, for relative-path matching.
    workspace: Option<PathBuf>,
    name: String,
    stage: Stage,
    /// It was in the folder, so it is shown.
    shown: bool,
    /// Consecutive successful listings that did not verify this Vibe child.
    missed: u32,
    offset: u64,
    reader: TranscriptReader,
}

impl View {
    fn new(follow: &Follow, home: PathBuf) -> View {
        let made = std::fs::metadata(&follow.folder).and_then(|m| m.created());
        View {
            agent: follow.agent,
            names: Names::new(&follow.folder),
            session: follow.session.clone(),
            home,
            since: made.unwrap_or(SystemTime::UNIX_EPOCH),
            project: None,
            roles: Roles::default(),
            vibe_children: Children::default(),
            known: HashSet::new(),
            agents: Vec::new(),
            ticks: 0,
            page: Page::default(),
        }
    }

    /// Reads what the sub-agents did since the last look.
    fn look(&mut self) {
        if self.ticks.is_multiple_of(LIST_TICKS) {
            match self.agent {
                AgentKind::Claude => {
                    self.list_claude();
                    for agent in &mut self.agents {
                        agent.stage = claude_stage(&agent.transcript, &self.home);
                    }
                }
                AgentKind::Antigravity => self.list_antigravity(),
                AgentKind::Vibe => self.list_vibe(),
                AgentKind::Codex | AgentKind::Grok => {}
            }
        }
        self.ticks = self.ticks.wrapping_add(1);
        let mut new = Vec::new();
        for (who, agent) in self.agents.iter_mut().enumerate() {
            agent.read(&self.names, |entry| new.push((who, entry)));
        }
        // Side by side, as it went (each one's own order is kept).
        new.sort_by_key(|(_, entry)| entry.at);
        for (who, entry) in new {
            self.page.add(who, &self.agents[who].name, entry.item);
        }
    }

    /// Looks for Claude Code transcripts written since the folder was made.
    fn list_claude(&mut self) {
        if self.project.is_none() {
            let session = find_claude_transcript(&self.home, &self.session);
            self.project = session.and_then(|file| Some(file.parent()?.to_path_buf()));
        }
        let Some(project) = &self.project else { return };
        let mut found = Vec::new();
        for session in std::fs::read_dir(project).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(session.path().join("subagents")).into_iter().flatten().flatten() {
                let path = file.path();
                if path.extension().is_none_or(|e| e != "jsonl") || self.known.contains(&path) {
                    continue;
                }
                // (A listing's own times are old while a file is written to.)
                if std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t >= self.since) {
                    found.push(path);
                }
            }
        }
        for path in found {
            tracing::debug!(transcript = %path.display(), "a sub-agent's transcript");
            self.known.insert(path.clone());
            self.agents.push(Agent {
                id: String::new(),
                name: claude_name(&path),
                stage: Stage::Working,
                shown: false,
                missed: 0,
                offset: 0,
                reader: TranscriptReader::Claude(Reader::default()),
                workspace: None,
                transcript: path,
            });
        }
    }

    /// Looks for Antigravity sub-agents written since the folder was made,
    /// refreshing their stages and `Role` names.
    fn list_antigravity(&mut self) {
        self.roles.scan_parent(&self.home, &self.session);
        let Some(listed) = antigravity::list_subagents(&self.home, &self.session, &self.names, self.since) else {
            return;
        };
        let mut parents: HashSet<String> = HashSet::new();
        for info in &listed {
            if info.parent_id != self.session && parents.insert(info.parent_id.clone()) {
                self.roles.scan_parent(&self.home, &info.parent_id);
            }
        }
        let mut stages: HashMap<&str, (&antigravity::SubagentInfo, String)> = HashMap::new();
        for info in &listed {
            let name = antigravity::pick_name(self.roles.get(&info.id), &info.title, &info.agent_name);
            stages.insert(info.id.as_str(), (info, name));
        }
        for agent in &mut self.agents {
            if let Some((info, name)) = stages.get(agent.id.as_str()) {
                agent.stage = info.stage;
                if !name.is_empty() {
                    agent.name = name.clone();
                }
            } else {
                agent.stage = Stage::Stopped;
            }
        }
        for info in listed {
            if self.agents.iter().any(|a| a.id == info.id) {
                continue;
            }
            tracing::debug!(transcript = %info.transcript.display(), "an Antigravity sub-agent's transcript");
            let name = antigravity::pick_name(self.roles.get(&info.id), &info.title, &info.agent_name);
            let compact = antigravity::is_compact(&info.transcript);
            self.agents.push(Agent {
                id: info.id,
                name,
                stage: info.stage,
                shown: info.in_folder_workspace,
                missed: 0,
                offset: 0,
                reader: TranscriptReader::Antigravity(AgyReader::new(info.parent_id, compact)),
                workspace: info.workspace,
                transcript: info.transcript,
            });
        }
    }

    /// Looks for Vibe child sessions in the parent's registry and live tail.
    fn list_vibe(&mut self) {
        let Some(listed) = vibe::list_subagents(&mut self.vibe_children, &self.home, &self.session, self.since) else {
            return;
        };
        let mut stages = HashMap::new();
        for info in &listed {
            stages.insert(info.id.as_str(), info);
        }
        for agent in &mut self.agents {
            if let Some(info) = stages.get(agent.id.as_str()) {
                agent.stage = info.stage;
                agent.missed = 0;
                if !info.name.is_empty() {
                    agent.name = info.name.clone();
                }
                if agent.workspace != info.workspace {
                    // VibeReader rescans a hidden projection when its relative
                    // path base changes; an already shown reader is not replayed.
                    agent.workspace = info.workspace.clone();
                }
            } else if agent.stage == Stage::Working {
                // A torn or briefly unreadable listing is not proof that a
                // working child stopped. Only a sustained absence from
                // listings that otherwise read successfully is.
                agent.missed = agent.missed.saturating_add(1);
                if agent.missed >= MISSING_TICKS {
                    agent.stage = Stage::Stopped;
                }
            }
        }
        drop(stages);
        for info in listed {
            if self.agents.iter().any(|a| a.id == info.id) {
                continue;
            }
            self.agents.push(Agent {
                reader: TranscriptReader::Vibe(Box::new(VibeReader::new(info.id.clone()))),
                id: info.id,
                name: info.name,
                stage: info.stage,
                shown: false,
                missed: 0,
                offset: 0,
                workspace: info.workspace,
                transcript: info.transcript,
            });
        }
    }

    fn shown(&self) -> Vec<Followed> {
        let shown = self.agents.iter().filter(|a| a.shown);
        shown.map(|a| Followed { name: a.name.clone(), stage: a.stage }).collect()
    }
}

impl Agent {
    /// Gives `add` what the sub-agent did since the last time, once it was
    /// in the folder.
    fn read(&mut self, names: &Names, mut add: impl FnMut(transcript::Entry)) {
        if let TranscriptReader::Vibe(reader) = &mut self.reader {
            let (entries, there) = reader.read(&self.transcript, names, self.workspace.as_deref(), self.shown);
            self.shown |= there;
            entries.into_iter().for_each(&mut add);
            return;
        }
        if !self.shown {
            let mut there = false;
            let compact = antigravity::is_compact(&self.transcript);
            let cwd = self.workspace.as_deref();
            let is_agy = matches!(self.reader, TranscriptReader::Antigravity(_));
            let read = read_added(&self.transcript, &mut self.offset, |line| {
                there = there
                    || if is_agy {
                        antigravity::was_there(line, names, cwd, compact)
                    } else {
                        transcript::was_there(line, names)
                    };
            });
            if read.is_err() || !there {
                return;
            }
            self.shown = true;
            self.offset = 0;
        }
        let mut new = Vec::new();
        let read = read_added(&self.transcript, &mut self.offset, |line| match &mut self.reader {
            TranscriptReader::Claude(r) => r.read(line, names, &mut new),
            TranscriptReader::Antigravity(r) => r.read(line, names, &mut new),
            TranscriptReader::Vibe(_) => unreachable!("Vibe reads its projection above"),
        });
        match read {
            Ok(true) => {}
            // Written anew: what it says is shown already, up to here.
            Ok(false) => {
                self.offset = std::fs::metadata(&self.transcript).map(|m| m.len()).unwrap_or_default();
            }
            Err(e) => tracing::debug!(error = %e, "could not read a sub-agent's transcript"),
        }
        new.into_iter().for_each(&mut add);
    }
}

/// What Claude Code keeps on a sub-agent beside its transcript.
fn claude_meta(transcript: &Path) -> Value {
    let file = transcript.with_extension("meta.json");
    std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn claude_name(transcript: &Path) -> String {
    let meta = claude_meta(transcript);
    let said = ["description", "agentType"].iter().filter_map(|key| meta[*key].as_str());
    let mut said = said.map(|s| transcript::clean(s).split_whitespace().collect::<Vec<_>>().join(" "));
    said.find(|s| !s.is_empty()).unwrap_or_else(|| "Sub-agent".to_owned())
}

fn claude_stage(transcript: &Path, claude_home: &Path) -> Stage {
    let meta = claude_meta(transcript);
    if meta["finished"] == true {
        return Stage::Finished;
    }
    if meta["stoppedByUser"] == true || meta["sweptByStop"] == true {
        return Stage::Stopped;
    }
    let Ok(written) = std::fs::metadata(transcript).and_then(|m| m.modified()) else { return Stage::Stopped };
    if written.elapsed().unwrap_or_default() < FRESH {
        return Stage::Working;
    }
    // It may be busy with something long, unless its agent is gone, or
    // started anew since.
    let session = transcript.ancestors().nth(2).and_then(Path::file_name).unwrap_or_default().to_string_lossy();
    let started = detect::claude_session_started(claude_home, &session);
    if started.is_some_and(|started| started <= millis(written)) { Stage::Working } else { Stage::Stopped }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A Claude Code home with a session, and a folder its sub-agents work in.
    struct Setup {
        dir: tempfile::TempDir,
    }

    const SESSION: &str = "0b7e0c4e-1d8f-4a43-9a43-1f0c3f9b2a11";

    impl Setup {
        fn new() -> Setup {
            let dir = tempfile::tempdir().unwrap();
            let setup = Setup { dir };
            std::fs::create_dir(setup.folder()).unwrap();
            std::fs::create_dir_all(setup.subagents()).unwrap();
            std::fs::write(setup.home().join("projects/p").join(format!("{SESSION}.jsonl")), "{}\n").unwrap();
            setup
        }

        fn home(&self) -> PathBuf {
            self.dir.path().join("claude")
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("app-fix")
        }

        fn subagents(&self) -> PathBuf {
            self.home().join("projects/p").join(SESSION).join("subagents")
        }

        fn view(&self) -> View {
            View::new(&Follow { agent: AgentKind::Claude, folder: self.folder(), session: SESSION.into() }, self.home())
        }

        fn meta(&self, id: &str, meta: Value) {
            std::fs::write(self.subagents().join(format!("agent-{id}.meta.json")), meta.to_string()).unwrap();
        }

        /// Adds to a transcript what a sub-agent said at second `at`, or
        /// (`run`) the command it ran.
        fn write(&self, id: &str, at: u32, text: &str, run: bool) {
            use std::io::Write;
            let part = if run {
                json!({"type": "tool_use", "id": "1", "name": "Bash", "input": {"command": text}})
            } else {
                json!({"type": "text", "text": text})
            };
            let entry = json!({
                "type": "assistant", "cwd": self.dir.path(), "timestamp": format!("2026-12-21T20:03:{at:02}.000Z"),
                "message": {"content": [part]},
            });
            let file = self.subagents().join(format!("agent-{id}.jsonl"));
            let mut file = std::fs::File::options().create(true).append(true).open(file).unwrap();
            writeln!(file, "{entry}").unwrap();
        }
    }

    /// Looks as often as it takes to look for new ones.
    fn look(view: &mut View) -> String {
        (0..LIST_TICKS).for_each(|_| view.look());
        view.page.draw(80)
    }

    fn working(name: &str) -> Followed {
        Followed { name: name.into(), stage: Stage::Working }
    }

    #[test]
    fn sub_agents_show_once_they_work_in_the_folder() {
        let setup = Setup::new();
        let mut view = setup.view();
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));

        // Two start; what they say doesn't tell where they work.
        setup.meta("a", json!({"description": "Fix the login"}));
        setup.write("a", 1, "Let me look", false);
        setup.meta("b", json!({"description": "Something else"}));
        setup.write("b", 1, "Elsewhere", false);
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));

        // One goes there: it shows from its start.
        setup.write("a", 2, &format!("cd {} && ls", setup.folder().display()), true);
        setup.write("b", 2, "ls", true);
        let drawn = look(&mut view);
        assert!(drawn.contains("Fix the login") && drawn.contains("Let me look") && drawn.contains("  ls"), "{drawn}");
        assert!(!drawn.contains("lsewhere"), "{drawn}");
        assert_eq!(view.shown(), [working("Fix the login")]);

        // Then as it goes on, and with others beside it, in order.
        setup.write("b", 5, "ls ../nowhere ./app-fix/src", true);
        setup.write("a", 4, "Found it", false);
        setup.write("a", 6, "Fixed it", false);
        let drawn = look(&mut view);
        let at = |text: &str| drawn.find(text).unwrap_or_else(|| panic!("no {text} in {drawn}"));
        assert!(!drawn.contains("Let me look"), "drawn before");
        assert!(at("Elsewhere") < at("Found it") && at("Found it") < at("ls ../nowhere"));
        assert!(at("ls ../nowhere") < at("Fixed it"));
        assert_eq!(view.shown(), [working("Fix the login"), working("Something else")]);

        setup.meta("a", json!({"description": "Fix the login", "finished": true}));
        setup.meta("b", json!({"description": "Something else", "stoppedByUser": true}));
        look(&mut view);
        let stages: Vec<Stage> = view.shown().iter().map(|f| f.stage).collect();
        assert_eq!(stages, [Stage::Finished, Stage::Stopped]);
    }

    #[test]
    fn those_of_an_earlier_folder_of_that_name_stay_away() {
        let setup = Setup::new();
        setup.write("old", 1, &format!("ls {}", setup.folder().display()), true);
        let mut view = setup.view();
        view.since = SystemTime::now() + Duration::from_secs(60);
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));
        view.since = SystemTime::UNIX_EPOCH;
        assert!(look(&mut view).contains("Bash"));
        assert_eq!(view.shown(), [working("Sub-agent")], "nothing says what it is called");
    }

    #[test]
    fn one_whose_agent_is_gone_no_longer_works() {
        let setup = Setup::new();
        setup.write("a", 1, "Hi", false);
        let transcript = setup.subagents().join("agent-a.jsonl");
        assert_eq!(claude_stage(&transcript, &setup.home()), Stage::Working, "it just wrote");
        let quiet = SystemTime::now() - FRESH * 2;
        std::fs::File::options().write(true).open(&transcript).unwrap().set_modified(quiet).unwrap();
        assert_eq!(claude_stage(&transcript, &setup.home()), Stage::Stopped);
        // This process stands in for the agent; it started after that.
        let pid = std::process::id();
        std::fs::create_dir(setup.home().join("sessions")).unwrap();
        let registered = json!({"pid": pid, "sessionId": SESSION});
        std::fs::write(setup.home().join(format!("sessions/{pid}.json")), registered.to_string()).unwrap();
        assert_eq!(claude_stage(&transcript, &setup.home()), Stage::Stopped);
        let started = detect::claude_session_started(&setup.home(), SESSION).expect("runs");
        assert!(started > millis(quiet) && started <= millis(SystemTime::now()));
        assert_eq!(detect::claude_session_started(&setup.home(), "another"), None);
    }

    #[test]
    fn how_they_stand_in_a_few_words() {
        let one = |name: &str, stage| Followed { name: name.into(), stage };
        assert_eq!(summary(&[]), "waiting for a sub-agent");
        assert_eq!(summary(&[one("Fix", Stage::Finished), one("Review", Stage::Working)]), "Review: working");
        assert_eq!(summary(&[one("Fix", Stage::Working), one("Review", Stage::Working)]), "2 sub-agents working");
        assert_eq!(summary(&[one("Fix", Stage::Stopped), one("Review", Stage::Finished)]), "Review: finished");
        assert_eq!(summary(&[one("Fix", Stage::Stopped)]), "Fix: stopped");
    }

    #[test]
    fn follow_defaults_agent_to_claude_and_round_trips_supported_agents() {
        let legacy: Follow = serde_json::from_str(r#"{"folder":"/work/app-fix","session":"abc"}"#).expect("old format");
        assert_eq!(
            legacy,
            Follow { agent: AgentKind::Claude, folder: PathBuf::from("/work/app-fix"), session: "abc".into() }
        );
        for agent in [AgentKind::Antigravity, AgentKind::Vibe] {
            let follow = Follow { agent, folder: PathBuf::from("/work/app-fix"), session: "xyz".into() };
            let round: Follow = serde_json::from_str(&serde_json::to_string(&follow).unwrap()).unwrap();
            assert_eq!(round, follow);
        }
    }

    /// An Antigravity home with `conversation_summaries.db`, a main session,
    /// and a worktree folder its sub-agents work in.
    struct AgySetup {
        dir: tempfile::TempDir,
    }

    const AGY_PARENT: &str = "6f641129-ea90-4277-82e1-8061aa6db358";
    const AGY_SIBLING: &str = "7a741129-ea90-4277-82e1-8061aa6db359";

    impl AgySetup {
        fn new() -> AgySetup {
            let dir = tempfile::tempdir().unwrap();
            let setup = AgySetup { dir };
            std::fs::create_dir(setup.project()).unwrap();
            std::fs::create_dir(setup.folder()).unwrap();
            std::fs::create_dir_all(setup.home()).unwrap();
            let conn = rusqlite::Connection::open(setup.home().join("conversation_summaries.db")).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id text PRIMARY KEY,
                    title text NOT NULL DEFAULT '',
                    last_modified_time datetime NOT NULL DEFAULT '0001-01-01 00:00:00+00:00',
                    workspace_uris text NOT NULL DEFAULT '[]',
                    status text NOT NULL DEFAULT 'CASCADE_RUN_STATUS_RUNNING',
                    agent_name text NOT NULL DEFAULT '',
                    parent_conversation_id text NOT NULL DEFAULT '',
                    not_fully_idle integer NOT NULL DEFAULT 1,
                    killed integer NOT NULL DEFAULT 0
                );",
            )
            .unwrap();
            setup.upsert_row(AGY_PARENT, "Main", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "", "", 1, 0);
            setup
        }

        fn home(&self) -> PathBuf {
            self.dir.path().join("agy")
        }

        fn project(&self) -> PathBuf {
            self.dir.path().join("app")
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("app-fix")
        }

        fn view(&self) -> View {
            View::new(
                &Follow { agent: AgentKind::Antigravity, folder: self.folder(), session: AGY_PARENT.into() },
                self.home(),
            )
        }

        fn uri(path: &Path) -> String {
            let s = path.to_string_lossy().replace('\\', "/");
            let s = if s.starts_with('/') { s } else { format!("/{s}") };
            json!([format!("file://{s}")]).to_string()
        }

        #[allow(clippy::too_many_arguments)]
        fn upsert_row(
            &self,
            id: &str,
            title: &str,
            workspace: &Path,
            status: &str,
            agent_name: &str,
            parent_id: &str,
            not_fully_idle: i64,
            killed: i64,
        ) {
            let conn = rusqlite::Connection::open(self.home().join("conversation_summaries.db")).unwrap();
            conn.execute(
                "INSERT OR REPLACE INTO conversation_summaries \
                 (conversation_id, title, workspace_uris, status, agent_name, parent_conversation_id, not_fully_idle, killed) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![id, title, Self::uri(workspace), status, agent_name, parent_id, not_fully_idle, killed],
            )
            .unwrap();
        }

        fn transcript(&self, id: &str) -> PathBuf {
            let logs = self.home().join("brain").join(id).join(".system_generated").join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            logs.join("transcript_full.jsonl")
        }

        fn append(&self, id: &str, entry: Value) {
            use std::io::Write;
            let mut file = std::fs::File::options().create(true).append(true).open(self.transcript(id)).unwrap();
            writeln!(file, "{entry}").unwrap();
        }

        fn record_spawn(&self, parent: &str, step_index: i64, sub_id: &str, role: &str) {
            self.append(
                parent,
                json!({
                    "step_index": step_index,
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "created_at": "2026-12-21T20:03:00Z",
                    "tool_calls": [{"name": "invoke_subagent", "args": {"TypeName": "self", "Role": role, "Prompt": "go"}}],
                }),
            );
            self.append(
                parent,
                json!({
                    "step_index": step_index + 1,
                    "type": "GENERIC",
                    "status": "DONE",
                    "created_at": "2026-12-21T20:03:00Z",
                    "content": format!("Created At: ...\nCreated the following subagent:\n{{\"conversationId\": \"{sub_id}\"}}"),
                }),
            );
        }

        fn say(&self, id: &str, step_index: i64, at: u32, text: &str) {
            self.append(
                id,
                json!({
                    "step_index": step_index,
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "created_at": format!("2026-12-21T20:03:{at:02}Z"),
                    "content": text,
                }),
            );
        }

        fn run(&self, id: &str, step_index: i64, at: u32, cmd: &str) {
            self.append(
                id,
                json!({
                    "step_index": step_index,
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "created_at": format!("2026-12-21T20:03:{at:02}Z"),
                    "tool_calls": [{"name": "run_command", "args": {"CommandLine": cmd, "toolSummary": "Run cmd"}}],
                }),
            );
        }
    }

    #[test]
    fn antigravity_sub_agents_show_once_they_work_in_the_folder() {
        let setup = AgySetup::new();
        let mut view = setup.view();
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));

        let (sub_a, sub_b) = ("aaaaaaaa-1111-4000-8000-000000000001", "bbbbbbbb-2222-4000-8000-000000000002");
        setup.record_spawn(AGY_PARENT, 1, sub_a, "Fix the login");
        setup.record_spawn(AGY_PARENT, 3, sub_b, "Something else");
        setup.upsert_row(sub_a, "", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "self", AGY_PARENT, 1, 0);
        setup.upsert_row(sub_b, "", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "self", AGY_PARENT, 1, 0);
        setup.say(sub_a, 1, 1, "Let me look");
        setup.say(sub_b, 1, 1, "Elsewhere");
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));

        // One runs a command in the worktree: it shows from its start, with Set-Location stripped.
        setup.run(sub_a, 2, 2, &format!("Set-Location \"{}\"; cargo test", setup.folder().display()));
        setup.run(sub_b, 2, 2, "ls");
        let drawn = look(&mut view);
        assert!(
            drawn.contains("Fix the login") && drawn.contains("Let me look") && drawn.contains("cargo test"),
            "{drawn}"
        );
        assert!(!drawn.contains("Set-Location"), "{drawn}");
        assert!(!drawn.contains("Elsewhere"), "{drawn}");
        assert_eq!(view.shown(), [working("Fix the login")]);

        // Second sub-agent touches the worktree via relative path from project workspace: interleaves in order.
        setup.run(sub_b, 3, 5, "ls ../app-fix/src");
        setup.say(sub_a, 3, 4, "Found it");
        setup.say(sub_a, 4, 6, "Fixed it");
        let drawn = look(&mut view);
        let at = |text: &str| drawn.find(text).unwrap_or_else(|| panic!("no {text} in {drawn}"));
        assert!(!drawn.contains("Let me look"), "drawn before");
        assert!(at("Elsewhere") < at("Found it") && at("Found it") < at("ls ../app-fix/src"));
        assert!(at("ls ../app-fix/src") < at("Fixed it"));
        assert_eq!(view.shown(), [working("Fix the login"), working("Something else")]);

        // Status transitions: IDLE + !not_fully_idle -> Finished; killed -> Stopped.
        setup.upsert_row(sub_a, "", &setup.project(), "CASCADE_RUN_STATUS_IDLE", "self", AGY_PARENT, 0, 0);
        setup.upsert_row(sub_b, "", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "self", AGY_PARENT, 1, 1);
        look(&mut view);
        let stages: Vec<Stage> = view.shown().iter().map(|f| f.stage).collect();
        assert_eq!(stages, [Stage::Finished, Stage::Stopped]);
    }

    #[test]
    fn antigravity_isolated_workspace_sub_agent_shows_immediately() {
        let setup = AgySetup::new();
        let mut view = setup.view();
        let sub = "cccccccc-3333-4000-8000-000000000003";
        setup.record_spawn(AGY_PARENT, 1, sub, "Branch Worker");
        // Sub-agent's own workspace IS the worktree (Workspace: "branch" / "share").
        setup.upsert_row(sub, "", &setup.folder(), "CASCADE_RUN_STATUS_RUNNING", "self", AGY_PARENT, 1, 0);
        setup.append(
            sub,
            json!({
                "step_index": 0,
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "created_at": "2026-12-21T20:03:01Z",
                "content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-21T20:03:01Z sender={AGY_PARENT} priority=HIGH content=Implement feature\n</SYSTEM_MESSAGE>"),
            }),
        );
        // No tool call naming the folder yet — still shown immediately from step 0.
        let drawn = look(&mut view);
        assert!(drawn.contains("Branch Worker") && drawn.contains("Implement feature"), "{drawn}");
        assert_eq!(view.shown(), [working("Branch Worker")]);
    }

    #[test]
    fn antigravity_earlier_folder_stays_away_and_sibling_sessions_show() {
        let setup = AgySetup::new();
        let old = "dddddddd-4444-4000-8000-000000000004";
        setup.upsert_row(old, "", &setup.folder(), "CASCADE_RUN_STATUS_RUNNING", "research", AGY_PARENT, 1, 0);
        setup.say(old, 1, 1, "Old work");
        let mut view = setup.view();
        view.since = SystemTime::now() + Duration::from_secs(60);
        assert_eq!((look(&mut view), view.shown()), (String::new(), vec![]));

        // Another Antigravity session in the same project spawns a sub-agent working in the folder.
        view.since = SystemTime::UNIX_EPOCH;
        let sibling_sub = "eeeeeeee-5555-4000-8000-000000000005";
        setup.upsert_row(AGY_SIBLING, "Second", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "", "", 1, 0);
        setup.record_spawn(AGY_SIBLING, 1, sibling_sub, "Reviewer");
        setup.upsert_row(sibling_sub, "", &setup.project(), "CASCADE_RUN_STATUS_RUNNING", "self", AGY_SIBLING, 1, 0);
        setup.run(sibling_sub, 1, 2, &format!("cd {} && git status", setup.folder().display()));
        let drawn = look(&mut view);
        assert!(drawn.contains("Reviewer") && drawn.contains("git status"), "{drawn}");
        assert!(view.shown().iter().any(|f| f.name == "Reviewer"));
    }
}
