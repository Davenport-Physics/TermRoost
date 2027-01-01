//! Mistral Vibe (`vibe`) sub-agent discovery and transcript reading.
//!
//! A parent's runtime state lists its children under `subagents.children`,
//! and its live projection records new `agents.spawn` effects. Each child has
//! a folder under `logs/session/unified/<id>`. The current manifest's chunks
//! hold its history; its recovery journal supplies live projection entries.
//! Messages and tool effects carry timestamps. Persistent occurrence slots
//! reconcile snapshots with the journal without assuming unique entry ids or
//! strictly increasing update times.
//!
//! The format is Vibe's own (seen with unified-session-store v1, minor 10)
//! and may change with a version; entries that aren't understood are left out.

mod projection;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::Stage;
use super::names::Names;
use super::transcript::{Entry, Item, Line, about, clean, counted, excerpt, told};
use crate::subagents::millis;
use projection::{AccessCursor, Event, Op, Projection, RevisionKey, read_json, revision_key};

/// One Vibe child session found through its parent.
#[derive(Clone, Debug)]
pub(super) struct SubagentInfo {
    pub id: String,
    pub name: String,
    /// The child's unified-session folder.
    pub transcript: PathBuf,
    /// The child's own launch directory, for relative-path matching.
    pub workspace: Option<PathBuf>,
    pub stage: Stage,
}

/// Live projection and registry state retained independently for every
/// accepted root/fork parent. Depth-one subagents are never traversed.
#[derive(Default)]
pub(super) struct Children {
    parents: HashMap<String, Parent>,
}

#[derive(Clone, Debug, Default)]
struct ChildRecord {
    id: String,
    key: Option<String>,
    name: Option<String>,
    discovered_at: Option<i64>,
    discovery_id: Option<String>,
    state: Value,
}

impl ChildRecord {
    fn new(id: &str) -> ChildRecord {
        ChildRecord { id: id.to_owned(), ..ChildRecord::default() }
    }

    fn merge_runtime(&mut self, key: &str, child: &Value) {
        self.key = Some(key.to_owned());
        if let Some(name) = child["agent_name"].as_str() {
            self.name = Some(name.to_owned());
        }
        self.state = lifecycle_state(&child["state"]);
    }
}

/// Only the lifecycle fields used by `stage`; final answers, tool output, and
/// message bodies never become persistent discovery metadata.
fn lifecycle_state(state: &Value) -> Value {
    fn outcome(value: &Value) -> Value {
        if !value.is_object() {
            return Value::Null;
        }
        serde_json::json!({
            "type": value["type"].clone(),
            "turn_id": value["turn_id"].clone(),
            "completed_at_unix_ms": value["completed_at_unix_ms"].clone(),
        })
    }
    serde_json::json!({
        "type": state["type"].clone(),
        "status": state["status"].clone(),
        "last_outcome": outcome(&state["last_outcome"]),
        "outcome": outcome(&state["outcome"]),
    })
}

#[derive(Default)]
struct Parent {
    cursor: AccessCursor,
    records: HashMap<String, ChildRecord>,
    order: Vec<String>,
    cwd: Option<PathBuf>,
    runtime_ids: HashSet<String>,
}

pub(super) struct ChildList {
    cwd: Option<PathBuf>,
    children: Vec<ChildRecord>,
}

impl Children {
    fn list(&mut self, vibe_home: &Path, session: &str) -> Option<ChildList> {
        let unified = vibe_home.join("logs").join("session").join("unified");
        let dir = session_dir(&unified, session)?;
        let parent = self.parents.entry(session.to_owned()).or_default();
        let Parent { cursor, records, order, cwd, runtime_ids } = parent;
        cursor.read(&dir, |event| {
            match event {
                Event::Reset => {
                    records.clear();
                    order.clear();
                    *cwd = None;
                    runtime_ids.clear();
                }
                Event::Entry(entry) => Self::discover(session, records, order, &entry),
                Event::Ops(ops) => {
                    for op in ops {
                        match op {
                            Op::Append(entry) | Op::Replace { entry, .. } => {
                                Self::discover(session, records, order, &entry);
                            }
                            Op::Remove(id) => {
                                records.retain(|_, child| child.discovery_id.as_deref() != Some(id.as_str()));
                                order.retain(|child| records.contains_key(child));
                            }
                            Op::SetHistory(entries) => {
                                records.clear();
                                order.clear();
                                for entry in entries {
                                    Self::discover(session, records, order, &entry);
                                }
                            }
                            Op::Envelope => {}
                        }
                    }
                }
            }
            true
        });

        if let Some(runtime) = latest_generation_json(&dir, "runtime-state.json") {
            *cwd = runtime["session_metadata"]["cwd"].as_str().map(PathBuf::from);
            let previous = std::mem::take(runtime_ids);
            let mut current = HashSet::new();
            for (key, child) in runtime["subagents"]["children"].as_object().into_iter().flatten() {
                let Some(id) = child["child_session_id"].as_str() else { continue };
                if !valid_id(id) {
                    continue;
                }
                current.insert(id.to_owned());
                let mut merged = records.get(id).cloned().unwrap_or_else(|| ChildRecord::new(id));
                merged.merge_runtime(key, child);
                Self::upsert(records, order, id, merged);
            }
            for id in previous.difference(&current) {
                // A live projection record is independent evidence; a record
                // known only to an older runtime is revoked with that runtime.
                if records.get(id).is_some_and(|child| child.discovery_id.is_some()) {
                    continue;
                }
                records.remove(id);
                order.retain(|child| child != id);
            }
            *runtime_ids = current;
        }
        let children = order.iter().filter_map(|id| records.get(id).cloned()).collect();
        Some(ChildList { cwd: cwd.clone(), children })
    }

    fn upsert(records: &mut HashMap<String, ChildRecord>, order: &mut Vec<String>, id: &str, child: ChildRecord) {
        if !records.contains_key(id) {
            order.push(id.to_owned());
        }
        records.insert(id.to_owned(), child);
    }

    /// A live `agents.spawn` or `agent_result` projection entry belonging to
    /// this exact parent session.
    fn discover(session: &str, records: &mut HashMap<String, ChildRecord>, order: &mut Vec<String>, entry: &Value) {
        if entry["sessionId"].as_str() != Some(session) {
            return;
        }
        let detail = &entry["detail"];
        let meta = &entry["state"]["output"]["_meta"]["mistral.vibe.subagent"];
        let id = detail["childSessionId"]
            .as_str()
            .or_else(|| meta["childSessionId"].as_str())
            .or_else(|| entry["childSessionId"].as_str());
        let Some(id) = id.filter(|id| valid_id(id)) else { return };
        if detail["kind"] != "subagent" && entry["type"] != "agent_result" && !meta.is_object() {
            return;
        }
        let mut child = records.get(id).cloned().unwrap_or_else(|| ChildRecord::new(id));
        child.discovery_id = entry["id"].as_str().map(str::to_owned);
        if let Some(name) = detail["agentName"].as_str().or_else(|| entry["agentName"].as_str()) {
            child.name = Some(name.to_owned());
            if child.key.is_none() {
                child.key = Some(name.to_owned());
            }
        }
        if child.key.is_none() {
            child.key = Some(id.to_owned());
        }
        if child.discovered_at.is_none()
            && let Some(at) = entry["createdAt"].as_i64()
        {
            child.discovered_at = Some(at);
        }
        if entry["state"].is_object() {
            child.state = lifecycle_state(&entry["state"]);
        }
        Self::upsert(records, order, id, child);
    }
}

#[derive(Clone, Debug)]
struct ParentRef {
    id: String,
    root: String,
}

/// Children of every accepted root/fork parent in the recorded session's
/// project. Current Vibe permits depth-one subagents only, so subagents are
/// never traversed as parents themselves.
pub(super) fn list_subagents(
    children: &mut Children,
    vibe_home: &Path,
    session: &str,
    since: SystemTime,
) -> Option<Vec<SubagentInfo>> {
    let unified = vibe_home.join("logs").join("session").join("unified");
    let parents = root_sessions(children, vibe_home, session)?;
    let mut seen = HashSet::new();
    let mut found: Vec<(i64, SubagentInfo)> = Vec::new();

    for parent in parents {
        // One disappeared or unreadable parent must not hide its siblings.
        let Some(listed) = children.list(vibe_home, &parent.id) else { continue };
        for child in listed.children {
            let id = child.id.as_str();
            let Some(dir) = session_dir(&unified, id) else { continue };
            let Some(listing) = verified_listing(&dir, &parent, id) else { continue };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            let created = listing["entry"]["session"]["createdAt"]
                .as_i64()
                .or(child.discovered_at)
                .unwrap_or_else(|| created(&dir));
            if created < millis(since) {
                continue;
            }
            let child_runtime = latest_generation_json(&dir, "runtime-state.json");
            // Only the child's own metadata establishes its launch directory.
            // Parent cwd is never inherited as evidence of work in the folder.
            let workspace = listing["entry"]["metadata"]["cwd"]
                .as_str()
                .or_else(|| child_runtime.as_ref().and_then(|r| r["session_metadata"]["cwd"].as_str()))
                .map(PathBuf::from);
            let stage = stage(&child.state, Some(&listing), &dir);
            let key = child.key.as_deref().unwrap_or(id);
            let name = pick_name(child.name.as_deref().unwrap_or_default(), key);
            tracing::debug!(session = %id, parent = %parent.id, root = %parent.root, "a Vibe sub-agent's session");
            found.push((created, SubagentInfo { id: id.to_owned(), name, transcript: dir.clone(), workspace, stage }));
        }
    }
    found.sort_by(|(ta, a), (tb, b)| ta.cmp(tb).then_with(|| a.id.cmp(&b.id)));
    Some(found.into_iter().map(|(_, info)| info).collect())
}

#[derive(Clone, Debug)]
struct ListingIdentity {
    kind: String,
    session: String,
    root: String,
    parent: Option<String>,
    cwd: Option<PathBuf>,
}

/// Parses and cross-checks the camelCase and snake_case identity copies in a
/// real minor-10 listing. Missing or conflicting identity is not accepted.
fn listing_identity(listing: &Value) -> Option<ListingIdentity> {
    let entry = &listing["entry"];
    let identity = &entry["identity"];
    let session = &entry["session"];
    let metadata = &entry["metadata"];
    let kind = identity["kind"].as_str()?.to_owned();
    if !matches!(kind.as_str(), "root" | "fork" | "subagent") {
        return None;
    }
    let id = identity["session_id"].as_str().filter(|id| valid_id(id))?;
    let root = identity["root_session_id"].as_str().filter(|id| valid_id(id))?;
    let parent = nullable_id(identity, "parent_session_id")?;
    let depth = identity["depth"].as_u64()?;
    let expected_depth = if kind == "subagent" { 1 } else { 0 };
    if depth != expected_depth
        || entry["session_id"].as_str()? != id
        || session["id"].as_str()? != id
        || session["rootSessionId"].as_str()? != root
        || nullable_id(session, "parentSessionId")? != parent
        || metadata["root_session_id"].as_str()? != root
        || nullable_id(metadata, "parent_session_id")? != parent
    {
        return None;
    }
    match kind.as_str() {
        "root" if parent.is_some() || id != root => return None,
        "fork" if parent.as_deref() == Some(id) || parent.is_none() => return None,
        "subagent" if parent.is_none() || id == root || Some(id) == parent.as_deref() => return None,
        _ => {}
    }
    let cwd = match metadata.get("cwd") {
        Some(Value::String(cwd)) => Some(PathBuf::from(cwd)),
        None | Some(Value::Null) => None,
        _ => return None,
    };
    Some(ListingIdentity { kind, session: id.to_owned(), root: root.to_owned(), parent, cwd })
}

/// A present nullable id field. Missing, wrongly typed, and invalid ids are
/// different from an explicit JSON null and are not accepted.
fn nullable_id(value: &Value, key: &str) -> Option<Option<String>> {
    match value.get(key)? {
        Value::Null => Some(None),
        Value::String(id) if valid_id(id) => Some(Some(id.clone())),
        _ => None,
    }
}

/// Positive identity checks prevent a stale or hostile registry record from
/// opening another parent's transcript. Root and immediate parent must match
/// the accepted depth-zero parent being traversed.
fn verified_listing(dir: &Path, parent: &ParentRef, id: &str) -> Option<Value> {
    let listing = read_json(&dir.join("listing-summary.json"))?;
    let identity = listing_identity(&listing)?;
    if identity.kind != "subagent"
        || identity.session != id
        || identity.root != parent.root
        || identity.parent.as_deref() != Some(parent.id.as_str())
    {
        return None;
    }
    Some(listing)
}

/// Accepted depth-zero parents. Independent roots require the anchor project's
/// cwd; forks require an accepted root and immediate parent chain. A fork's cwd
/// alone never proves membership, and subagents are never independent roots.
fn root_sessions(children: &mut Children, vibe_home: &Path, session: &str) -> Option<Vec<ParentRef>> {
    let unified = vibe_home.join("logs").join("session").join("unified");
    let initial = children.list(vibe_home, session)?;
    let anchor_listing = read_json(&session_dir(&unified, session)?.join("listing-summary.json"))?;
    let anchor = listing_identity(&anchor_listing)?;
    if anchor.session != session || anchor.kind == "subagent" {
        return Some(Vec::new());
    }
    let project = initial.cwd.or_else(|| anchor.cwd.clone());

    let mut listings = HashMap::new();
    for entry in std::fs::read_dir(&unified).ok()?.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) || !entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink()) {
            continue;
        }
        let Some(listing) = read_json(&entry.path().join("listing-summary.json")) else { continue };
        let Some(identity) = listing_identity(&listing) else { continue };
        if identity.session == id {
            listings.insert(id, identity);
        }
    }

    // Unlike independent roots, the recorded fork is accepted through its
    // explicit ancestry, not through its cwd. Every link must exist and agree
    // on both the root and the immediate parent; cycles fail closed.
    let mut accepted: HashMap<String, ParentRef> = HashMap::new();
    let mut current = anchor.clone();
    let mut chain = HashSet::new();
    loop {
        if !chain.insert(current.session.clone()) {
            return None;
        }
        accepted.insert(current.session.clone(), ParentRef { id: current.session.clone(), root: current.root.clone() });
        if current.kind == "root" {
            if current.session != anchor.root || current.root != anchor.root {
                return None;
            }
            break;
        }
        if current.kind != "fork" || current.root != anchor.root {
            return None;
        }
        let parent_id = current.parent.clone()?;
        current = listings.get(&parent_id)?.clone();
        if current.root != anchor.root || current.kind == "subagent" {
            return None;
        }
    }

    // Root links can form a chain, so accept other forks to a fixed point.
    // Both ends of every new link must belong to the same accepted root.
    loop {
        let mut changed = false;
        for identity in listings.values() {
            if accepted.contains_key(&identity.session) {
                continue;
            }
            let parent = match identity.kind.as_str() {
                "root"
                    if identity
                        .cwd
                        .as_deref()
                        .is_some_and(|cwd| project.as_deref().is_some_and(|project| same_workspace(cwd, project))) =>
                {
                    Some(ParentRef { id: identity.session.clone(), root: identity.root.clone() })
                }
                "fork" => {
                    let root_accepted = accepted.get(&identity.root).is_some_and(|parent| parent.root == identity.root);
                    let parent_accepted = identity
                        .parent
                        .as_ref()
                        .and_then(|id| accepted.get(id))
                        .is_some_and(|parent| parent.root == identity.root);
                    (root_accepted && parent_accepted)
                        .then(|| ParentRef { id: identity.session.clone(), root: identity.root.clone() })
                }
                _ => None,
            };
            if let Some(parent) = parent {
                accepted.insert(identity.session.clone(), parent);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut parents: Vec<ParentRef> = accepted.into_values().collect();
    parents.sort_by(|a, b| a.id.cmp(&b.id));
    Some(parents)
}

fn same_workspace(a: &Path, b: &Path) -> bool {
    crate::git::same_path(a, b)
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => crate::git::same_path(&a, &b),
            _ => false,
        }
}

/// A session folder name is one path component, not a path supplied by a
/// transcript. This is Vibe's own id grammar: 1–128 characters, starting with
/// an alphanumeric and continuing with alphanumerics, `_`, or `-`.
fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && id.len() <= 128
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn session_dir(unified: &Path, id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| unified.join(id))
}

/// The newest complete generation file, skipping a generation still written.
fn latest_generation_json(session: &Path, name: &str) -> Option<Value> {
    let mut generations: Vec<PathBuf> = std::fs::read_dir(session.join("generations"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().bytes().all(|b| b.is_ascii_digit())))
        .collect();
    generations.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    generations.into_iter().find_map(|dir| read_json(&dir.join(name)))
}

fn created(dir: &Path) -> i64 {
    std::fs::metadata(dir).and_then(|m| m.created().or_else(|_| m.modified())).map(millis).unwrap_or_default()
}

fn pick_name(agent_name: &str, key: &str) -> String {
    [agent_name, key]
        .into_iter()
        .map(|s| clean(s).split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "Sub-agent".to_owned())
}

fn stage(child: &Value, listing: Option<&Value>, dir: &Path) -> Stage {
    let state = &child["state"];
    let outcome = if state["last_outcome"].is_object() { &state["last_outcome"] } else { &state["outcome"] };
    let outcome_stage = match outcome["type"].as_str() {
        Some("completed") => Some(Stage::Finished),
        Some("failed" | "interrupted" | "cancelled" | "canceled" | "stopped" | "error") => Some(Stage::Stopped),
        _ => None,
    };
    let outcome_turn = outcome["turn_id"].as_str();
    let outcome_at = outcome["completed_at_unix_ms"].as_i64();
    let listed = listing.and_then(|l| l["entry"]["session"]["status"]["type"].as_str());
    let active_turn = listing.and_then(|l| {
        l["entry"]["session"]["status"]["activeTurnId"]
            .as_str()
            .or_else(|| l["entry"]["session"]["status"]["active_turn_id"].as_str())
    });
    let status_updated = listing.and_then(|l| l["entry"]["session"]["updatedAt"].as_i64());
    let running_listing = matches!(listed, Some("running" | "blocked"));

    // Turn identity is stronger than wall-clock timestamps, which can be equal
    // or move backwards. An old outcome must not finish a newer active turn.
    // Without turn ids, retain the timestamp fallback for older recordings.
    let outcome_wins = outcome_stage.is_some()
        && if running_listing {
            match (active_turn, outcome_turn) {
                (Some(active), Some(outcome)) => active == outcome,
                _ => outcome_at.is_some_and(|at| status_updated.is_none_or(|listed| at >= listed)),
            }
        } else if listing.is_some() {
            outcome_at.is_none_or(|at| status_updated.is_none_or(|listed| at >= listed))
        } else {
            true
        };
    if outcome_wins {
        return outcome_stage.expect("checked above");
    }
    if matches!(
        state["type"].as_str(),
        Some("creation_failed" | "creation-failed" | "creation_cleanup_pending" | "tombstone")
    ) {
        return Stage::Stopped;
    }

    match listed {
        Some("idle") => return Stage::Finished,
        Some("failed" | "cancelled" | "canceled" | "stopped" | "error" | "archived") => {
            return Stage::Stopped;
        }
        Some("running" | "blocked") => {}
        Some(_) => {
            return match state["type"].as_str() {
                Some("running" | "reserved" | "deleting_running") => fresh_stage(listing, dir),
                Some("idle" | "deleting_idle") => Stage::Finished,
                _ => Stage::Stopped,
            };
        }
        None => match state["type"].as_str().or_else(|| state["status"].as_str()) {
            Some("running" | "reserved" | "deleting_running") => {}
            Some("idle" | "deleting_idle") => return Stage::Finished,
            _ => return Stage::Stopped,
        },
    }
    fresh_stage(listing, dir)
}

/// Fresh evidence must come from the child's own public listing, projection,
/// or runtime files. A parent-held lease or spawn event is not child liveness.
fn fresh_stage(listing: Option<&Value>, dir: &Path) -> Stage {
    let status_updated = listing.and_then(|l| l["entry"]["session"]["updatedAt"].as_i64());
    let journal_ms = listing.and_then(|l| {
        let value = &l["entry"]["key"]["journal_mtime_ns"];
        value
            .as_str()
            .and_then(|n| n.parse::<u64>().ok())
            .or_else(|| value.as_u64())
            .map(|n| (n / 1_000_000).min(i64::MAX as u64) as i64)
    });
    let journal_updated = listing.and_then(|listing| {
        let relative = listing["entry"]["key"]["journal_path"].as_str()?;
        let relative = Path::new(relative);
        if relative.as_os_str().is_empty()
            || relative.components().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return None;
        }
        modified_ms(&dir.join(relative))
    });
    let updated = [
        status_updated,
        journal_ms,
        journal_updated,
        modified_ms(&dir.join("CURRENT")),
        latest_generation_modified(dir, "runtime-state.json"),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or_else(|| created(dir));
    let fresh = millis(SystemTime::now()).saturating_sub(updated) < super::FRESH.as_millis() as i64;
    if fresh { Stage::Working } else { Stage::Stopped }
}

fn modified_ms(path: &Path) -> Option<i64> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return None;
    }
    metadata.modified().ok().map(millis)
}

fn latest_generation_modified(session: &Path, name: &str) -> Option<i64> {
    let mut generations: Vec<PathBuf> = std::fs::read_dir(session.join("generations"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().bytes().all(|b| b.is_ascii_digit())))
        .collect();
    generations.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    generations.into_iter().find_map(|dir| modified_ms(&dir.join(name)))
}

#[derive(Clone)]
struct Call {
    id: String,
    to: String,
    tool: String,
}

struct Emitted {
    key: RevisionKey,
    call: Option<Call>,
    answered: bool,
    visible: bool,
}

/// The compact current occurrences used only to decide whether a hidden child
/// has accessed the folder. Entry payloads are reduced to id and access before
/// they are retained; journal records are applied atomically.
#[derive(Default)]
struct AccessState {
    occurrences: Vec<(String, bool)>,
}

impl AccessState {
    fn clear(&mut self) {
        self.occurrences.clear();
    }

    fn any(&self) -> bool {
        self.occurrences.iter().any(|(_, access)| *access)
    }

    fn push(&mut self, entry: &Value, access: bool) {
        self.occurrences.push((entry["id"].as_str().unwrap_or_default().to_owned(), access));
    }

    fn apply(&mut self, ops: Vec<Op>, mut access: impl FnMut(&Value) -> bool) -> bool {
        let mut staged = self.occurrences.clone();
        for op in ops {
            match op {
                Op::Append(entry) => {
                    let allowed = access(&entry);
                    staged.push((entry["id"].as_str().unwrap_or_default().to_owned(), allowed));
                }
                Op::Replace { id, entry } => {
                    let Some(at) = staged.iter().position(|(old, _)| old == &id) else { return false };
                    let allowed = access(&entry);
                    staged[at] = (entry["id"].as_str().unwrap_or_default().to_owned(), allowed);
                }
                Op::Remove(id) => {
                    let before = staged.len();
                    staged.retain(|(old, _)| old != &id);
                    if staged.len() == before {
                        return false;
                    }
                }
                Op::SetHistory(entries) => {
                    staged = entries
                        .iter()
                        .map(|entry| {
                            let allowed = access(entry);
                            (entry["id"].as_str().unwrap_or_default().to_owned(), allowed)
                        })
                        .collect();
                }
                Op::Envelope => {}
            }
        }
        self.occurrences = staged;
        true
    }
}

/// Watches a hidden child without retaining its transcript. Once tool activity
/// establishes worktree access, a materialized projection is reconciled and the
/// current history is shown from its start.
pub(super) struct VibeReader {
    session: String,
    scanner: AccessCursor,
    access: AccessState,
    projection: Option<Projection>,
    revision: u64,
    emitted: HashMap<u64, Emitted>,
    emitted_ids: HashSet<u64>,
    /// Compact metadata for drawn occurrences absent from the current history.
    /// It prevents a later snapshot from drawing the same logical entry again.
    retired: HashMap<RevisionKey, Vec<Emitted>>,
    cwd: Option<PathBuf>,
    stale_reported: bool,
}

impl VibeReader {
    pub fn new(session: String) -> VibeReader {
        VibeReader {
            session,
            scanner: AccessCursor::default(),
            access: AccessState::default(),
            projection: None,
            revision: 0,
            emitted: HashMap::new(),
            emitted_ids: HashSet::new(),
            retired: HashMap::new(),
            cwd: None,
            stale_reported: false,
        }
    }

    /// Returns display entries and whether a tool has established work in the
    /// followed folder. Initial revelation fails closed; later transient read
    /// failures preserve only a view that was already established.
    pub fn read(&mut self, dir: &Path, names: &Names, cwd: Option<&Path>, shown: bool) -> (Vec<Entry>, bool) {
        if self.cwd.as_deref() != cwd {
            self.cwd = cwd.map(PathBuf::from);
            if self.projection.is_none() {
                // Relative paths must be reconsidered with corrected metadata.
                self.scanner.reset();
                self.access.clear();
            }
        }
        let initializing = self.projection.is_none();
        if initializing {
            let session = &self.session;
            let access = &mut self.access;
            let outcome = self.scanner.read(dir, |event| match event {
                Event::Reset => {
                    access.clear();
                    true
                }
                Event::Entry(entry) => {
                    let allowed = tool_access(session, &entry, names, cwd);
                    access.push(&entry, allowed);
                    true
                }
                Event::Ops(ops) => access.apply(ops, |entry| tool_access(session, entry, names, cwd)),
            });
            if !outcome.valid || !outcome.checked || !self.access.any() {
                return (Vec::new(), false);
            }
            self.projection = Some(Projection::default());
            self.revision = 0;
        }

        let (valid, stale, revision, materialized_access) = {
            let projection = self.projection.as_mut().expect("initialized above");
            let valid = projection.read(dir, &self.emitted_ids);
            let materialized = initializing
                && projection.state().iter().any(|slot| tool_access(&self.session, &slot.value, names, cwd));
            (valid, projection.stale(), projection.revision(), materialized)
        };
        if stale {
            if !self.stale_reported {
                tracing::warn!(session = %self.session, "Vibe follow stopped at an ambiguous snapshot");
                self.stale_reported = true;
            }
            return (Vec::new(), shown);
        }
        if initializing && (!valid || revision == 0 || !materialized_access) {
            // The scan and the materialized read are separate observations. A
            // removal or failure between them must not reveal pending history.
            self.projection = None;
            self.revision = 0;
            return (Vec::new(), false);
        }
        if !valid {
            return (Vec::new(), shown);
        }
        if revision == self.revision {
            return (Vec::new(), true);
        }

        let live: HashSet<u64> = self.projection.as_ref().expect("above").state().iter().map(|slot| slot.id).collect();
        let absent: Vec<u64> = self.emitted.keys().filter(|id| !live.contains(id)).copied().collect();
        for id in absent {
            if let Some(saved) = self.emitted.remove(&id)
                && saved.visible
            {
                self.retired.entry(saved.key.clone()).or_default().push(saved);
            }
        }
        self.emitted_ids.retain(|id| live.contains(id));
        let projection = self.projection.as_mut().expect("above");
        let mut out = Vec::new();
        for slot in projection.state() {
            let value = &slot.value;
            if value["id"].as_str().is_none() {
                continue;
            }
            let key = slot.id;
            if !self.emitted.contains_key(&key) {
                let restored = self.retired.get_mut(&revision_key(value)).and_then(|saved| saved.pop());
                if let Some(saved) = restored {
                    self.emitted.insert(key, saved);
                    self.emitted_ids.insert(key);
                }
            }
            if let Some(saved) = self.emitted.get_mut(&key) {
                revise(saved, value, &self.session, names, &mut out);
            } else {
                let (items, emitted) = render_new(value, &self.session, names);
                out.extend(items);
                self.emitted.insert(key, emitted);
                self.emitted_ids.insert(key);
            }
        }
        self.revision = revision;
        (out, true)
    }
}

/// Whether an entry belongs to this child and is a displayable message/tool.
fn supported(entry: &Value, session: &str) -> bool {
    if entry["sessionId"].as_str() != Some(session) {
        return false;
    }
    match entry["type"].as_str() {
        Some("message") => true,
        Some("effect") => entry["detail"]["kind"].as_str() == Some("tool"),
        _ => false,
    }
}

/// Renders an occurrence not drawn before. Completed tools keep their call and
/// answer together at the occurrence's stored position.
fn render_new(value: &Value, session: &str, names: &Names) -> (Vec<Entry>, Emitted) {
    let mut emitted = Emitted { key: revision_key(value), call: None, answered: false, visible: false };
    if !supported(value, session) {
        return (Vec::new(), emitted);
    }
    let created = value["createdAt"].as_i64().unwrap_or_default();
    if value["type"] == "message" {
        let text = message_text(&value["content"]);
        let item = match value["role"].as_str() {
            Some("user") if !text.is_empty() => Item::Told(told(&text)),
            Some("assistant") if !text.is_empty() => Item::Said(text),
            _ => return (Vec::new(), emitted),
        };
        emitted.visible = true;
        return (vec![Entry { at: created, item }], emitted);
    }

    let id = value["id"].as_str().unwrap_or_default();
    let input = &value["detail"]["input"];
    let raw_tool = value["detail"]["toolName"].as_str().or_else(|| value["title"].as_str()).unwrap_or_default();
    let (tool, input) = normalize_tool(raw_tool, input);
    let label = tool_label(raw_tool, &tool);
    let (about, body) = about(&tool, &input, names);
    let call = Call {
        id: value["toolCallId"].as_str().unwrap_or(id).to_owned(),
        to: [label.as_str(), about.as_str()].join(" ").trim().to_owned(),
        tool,
    };
    let mut out = vec![Entry { at: created, item: Item::Called { call: call.id.clone(), tool: label, about, body } }];
    emitted.visible = true;
    emitted.call = Some(call.clone());
    if finished(value) {
        emitted.answered = true;
        if let Some(item) = answer(value, &call) {
            out.push(Entry { at: created, item });
        }
    }
    (out, emitted)
}

/// Reconciles a new revision with an occurrence already drawn. Drawn terminal
/// items remain append-only; a newly completed tool still gets its one answer,
/// even when its timestamp equals the running revision's timestamp.
fn revise(saved: &mut Emitted, value: &Value, session: &str, names: &Names, out: &mut Vec<Entry>) {
    if !supported(value, session) {
        return;
    }
    if !saved.visible {
        let (items, new) = render_new(value, session, names);
        out.extend(items);
        *saved = new;
        return;
    }
    saved.key = revision_key(value);
    if value["type"] != "effect" || saved.answered || !finished(value) {
        return;
    }
    saved.answered = true;
    let Some(call) = saved.call.clone() else { return };
    if let Some(item) = answer(value, &call) {
        let created = value["createdAt"].as_i64().unwrap_or_default();
        let at = value["updatedAt"].as_i64().unwrap_or(created);
        out.push(Entry { at, item });
    }
}

fn answer(entry: &Value, call: &Call) -> Option<Item> {
    let tool = call.tool.as_str();
    let failed = failed(entry, tool);
    if matches!(tool, "Edit" | "Write" | "NotebookEdit") && !failed {
        return None;
    }
    let lines = if tool == "Read" && !failed {
        let output = &entry["state"]["output"]["structured_content"];
        let n = output["lines_read"].as_u64().unwrap_or_else(|| {
            output["content"].as_str().unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).count() as u64
        });
        vec![Line::Plain(counted(n as usize, "line"))]
    } else {
        excerpt(&output_text(entry, tool))
    };
    Some(Item::Answered { call: call.id.clone(), to: call.to.clone(), lines, failed })
}

/// Whether a tool entry establishes actual work in the followed folder. Text
/// such as prompts, descriptions, patterns, and edit contents is not access.
fn tool_access(session: &str, entry: &Value, names: &Names, cwd: Option<&Path>) -> bool {
    if !supported(entry, session) || entry["type"] != "effect" || pre_execution_denied(entry) {
        return false;
    }
    let raw = entry["detail"]["toolName"].as_str().or_else(|| entry["title"].as_str()).unwrap_or_default();
    tool_input_names_folder(raw, &entry["detail"]["input"], names, cwd)
}

/// Approval denial and an unimplemented approval callback mean the tool did
/// not execute. Ordinary nonzero exits and other execution failures still count.
fn pre_execution_denied(entry: &Value) -> bool {
    let state = &entry["state"];
    [state["error"]["code"].as_str(), state["output"]["error"]["code"].as_str()]
        .into_iter()
        .flatten()
        .any(|code| matches!(code, "tool_denied" | "approval_required"))
        || state["error"]["message"].as_str() == Some("Tool execution denied by approval policy")
        || state["output"]["error"]["message"].as_str() == Some("Tool execution denied by approval policy")
}

fn tool_input_names_folder(raw: &str, input: &Value, names: &Names, cwd: Option<&Path>) -> bool {
    let in_cwd = cwd.is_some_and(|cwd| names.hold(&cwd.to_string_lossy()));
    match raw {
        "file_system.bash" => {
            let Some(command) = input["command"].as_str() else { return false };
            (in_cwd && !command.trim().is_empty()) || command_names_folder(command, names, cwd)
        }
        "file_system.read_file" | "file_system.write_file" | "file_system.edit" => {
            ["file_path", "path"].iter().any(|key| path_names_folder(&input[*key], names, cwd))
        }
        "file_system.grep" | "file_system.glob" => path_names_folder(&input["path"], names, cwd),
        _ => {
            // Shell-like tools may establish work through their command or cwd;
            // file-like tools through actual path fields. Other strings (prompt,
            // message, description, pattern, content) are deliberately ignored.
            ["command", "cwd", "workdir", "path", "file_path", "directory", "folder", "repository", "worktree"]
                .iter()
                .any(|key| {
                    if *key == "command" {
                        input[*key].as_str().is_some_and(|command| {
                            (in_cwd && !command.trim().is_empty()) || command_names_folder(command, names, cwd)
                        })
                    } else {
                        path_names_folder(&input[*key], names, cwd)
                    }
                })
        }
    }
}

#[derive(Default)]
struct CommandSegment {
    words: Vec<String>,
    redirects: Vec<String>,
}

/// Shell evidence of access, rather than a substring anywhere in a command.
/// Printing builtins contribute no ordinary operands; their redirections and
/// other commands' path operands still count. Ambiguous syntax fails closed.
fn command_names_folder(command: &str, names: &Names, cwd: Option<&Path>) -> bool {
    let mut current = cwd.map(PathBuf::from);
    for line in command.lines() {
        let Some(segments) = command_segments(line) else { return false };
        for segment in segments {
            if segment.redirects.iter().any(|path| path_text_names_folder(path, names, current.as_deref())) {
                return true;
            }
            let Some(command) = command_name(&segment.words) else { continue };
            let at = command.at;
            let name = command.name;
            if command.directories.iter().any(|path| path_text_names_folder(path, names, current.as_deref())) {
                return true;
            }
            let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
            if matches!(base.as_str(), "cd" | "pushd" | "set-location") {
                let mut target = segment.words.get(at + 1).map(String::as_str);
                if target.is_some_and(|word| word.eq_ignore_ascii_case("/d")) {
                    target = segment.words.get(at + 2).map(String::as_str);
                }
                let Some(target) = target else { continue };
                let Some(resolved) = resolve_tool_path(target, current.as_deref()) else { continue };
                if names.hold(&resolved.to_string_lossy()) {
                    return true;
                }
                if resolved.is_dir() {
                    current = Some(resolved);
                }
                continue;
            }
            if no_access_command(&base) {
                continue;
            }
            if path_text_names_folder(name, names, current.as_deref()) {
                return true;
            }
            let mut skip = false;
            for word in &segment.words[at + 1..] {
                if skip {
                    skip = false;
                    continue;
                }
                if matches!(word.as_str(), "-e" | "--regexp" | "--label" | "--description" | "--message" | "--format") {
                    skip = true;
                    continue;
                }
                if word.starts_with('-') {
                    if let Some((option, value)) = word.split_once('=')
                        && matches!(
                            option,
                            "--manifest-path"
                                | "--file"
                                | "--path"
                                | "--directory"
                                | "--root"
                                | "--config"
                                | "--git-dir"
                                | "--work-tree"
                        )
                        && path_text_names_folder(value, names, current.as_deref())
                    {
                        return true;
                    }
                    continue;
                }
                if path_text_names_folder(word, names, current.as_deref()) {
                    return true;
                }
            }
        }
    }
    false
}

fn command_segments(line: &str) -> Option<Vec<CommandSegment>> {
    let words = shlex::split(line)?;
    let mut segments = Vec::new();
    let mut current = CommandSegment::default();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        if matches!(word.as_str(), "&&" | "||" | ";" | "|" | "&") {
            segments.push(std::mem::take(&mut current));
            continue;
        }
        if word.contains("<<") {
            // Here-doc bodies are data, not commands or path operands.
            return None;
        }
        if let Some((prefix, attached)) = redirection(&word) {
            let target = if attached.is_empty() { words.next()? } else { attached.to_owned() };
            if !target.starts_with('&') {
                current.redirects.push(target);
            }
            let _ = prefix;
            continue;
        }
        current.words.push(word);
    }
    segments.push(current);
    Some(segments)
}

fn redirection(word: &str) -> Option<(&str, &str)> {
    for prefix in ["2>>", "&>>", ">>", "2>", "&>", ">", "2<", "<"] {
        if word == prefix {
            return Some((prefix, ""));
        }
        if let Some(attached) = word.strip_prefix(prefix).filter(|rest| !rest.is_empty()) {
            return Some((prefix, attached));
        }
    }
    None
}

/// The command a shell segment actually runs, after assignments and the
/// wrappers that run another command. `directories` are wrapper options that
/// change directory before it runs: those are access even when the command
/// itself only prints.
struct CommandName<'a> {
    at: usize,
    name: &'a str,
    directories: Vec<&'a str>,
}

fn command_name(words: &[String]) -> Option<CommandName<'_>> {
    let mut at = skip_assignments(words, 0);
    let mut directories = Vec::new();
    // A bounded chain keeps a pathological command line from looping.
    for _ in 0..8 {
        let word = words.get(at)?;
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
        match base.as_str() {
            "command" | "builtin" | "exec" | "nohup" => at = skip_assignments(words, at + 1),
            "env" => at = skip_env(words, at + 1, &mut directories)?,
            "sudo" => at = skip_sudo(words, at + 1, &mut directories)?,
            "doas" => at = skip_doas(words, at + 1)?,
            _ => return Some(CommandName { at, name: word, directories }),
        }
    }
    None
}

fn skip_assignments(words: &[String], mut at: usize) -> usize {
    while words.get(at).is_some_and(|word| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
    }) {
        at += 1;
    }
    at
}

fn skip_env<'a>(words: &'a [String], mut at: usize, directories: &mut Vec<&'a str>) -> Option<usize> {
    loop {
        let word = words.get(at)?;
        if word == "--" {
            return Some(at + 1);
        }
        if !word.starts_with('-') || word == "-" {
            return Some(at);
        }
        if let Some(value) = word.strip_prefix("--chdir=") {
            directories.push(value);
            at += 1;
            continue;
        }
        match word.as_str() {
            "-C" | "--chdir" => {
                directories.push(words.get(at + 1)?);
                at += 2;
            }
            // These take the next word: an unset variable or a split command
            // string. Signal options take theirs only with `=`.
            "-u" | "--unset" | "-S" | "--split-string" => at += 2,
            _ => at += 1,
        }
    }
}

fn skip_sudo<'a>(words: &'a [String], mut at: usize, directories: &mut Vec<&'a str>) -> Option<usize> {
    loop {
        let word = words.get(at)?;
        if word == "--" {
            return Some(at + 1);
        }
        if !word.starts_with('-') || word == "-" {
            return Some(at);
        }
        if let Some((option, value)) = word.split_once('=') {
            if matches!(option, "--chdir" | "--chroot") {
                directories.push(value);
            }
            at += 1;
            continue;
        }
        if let Some(value) = word.strip_prefix("-D").filter(|rest| !rest.is_empty()) {
            directories.push(value);
            at += 1;
            continue;
        }
        if let Some(value) = word.strip_prefix("-R").filter(|rest| !rest.is_empty()) {
            directories.push(value);
            at += 1;
            continue;
        }
        match word.as_str() {
            "-D" | "-R" | "--chdir" | "--chroot" => {
                directories.push(words.get(at + 1)?);
                at += 2;
            }
            // These take the next word as their value.
            "-a" | "-C" | "-c" | "-g" | "-h" | "-p" | "-r" | "-t" | "-T" | "-u" | "-U" | "--close-from" | "--host"
            | "--login-class" | "--prompt" | "--role" | "--type" | "--command-timeout" | "--other-user" | "--user"
            | "--group" => at += 2,
            _ => at += 1,
        }
    }
}

fn skip_doas(words: &[String], mut at: usize) -> Option<usize> {
    loop {
        let word = words.get(at)?;
        if word == "--" {
            return Some(at + 1);
        }
        if !word.starts_with('-') || word == "-" {
            return Some(at);
        }
        // Its configuration and user options each take the next word.
        if matches!(word.as_str(), "-C" | "-u") {
            at += 2;
        } else {
            at += 1;
        }
    }
}

fn no_access_command(command: &str) -> bool {
    matches!(
        command,
        "echo"
            | "printf"
            | "true"
            | "false"
            | ":"
            | "pwd"
            | "whoami"
            | "date"
            | "printenv"
            | "export"
            | "set"
            | "unset"
            | "alias"
            | "unalias"
            | "type"
            | "hash"
            | "umask"
            | "ulimit"
            | "wait"
            | "jobs"
            | "fg"
            | "bg"
            | "disown"
            | "exit"
            | "return"
            | "break"
            | "continue"
            | "shift"
            | "times"
            | "trap"
            | "readonly"
            | "getopts"
            | "popd"
    )
}

/// Resolves a direct tool path through existing ancestors before checking
/// containment. The OS follows a symlink before applying a subsequent `..`.
fn path_names_folder(value: &Value, names: &Names, cwd: Option<&Path>) -> bool {
    value.as_str().is_some_and(|path| path_text_names_folder(path, names, cwd))
}

fn path_text_names_folder(path: &str, names: &Names, cwd: Option<&Path>) -> bool {
    if path.is_empty() {
        return false;
    }
    resolve_tool_path(path, cwd).is_some_and(|resolved| names.hold(&resolved.to_string_lossy()))
}

fn resolve_tool_path(path: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(path);
    let joined = if path.is_absolute() { path.to_path_buf() } else { cwd?.join(path) };
    Some(resolve_existing(&joined))
}

fn resolve_existing(path: &Path) -> PathBuf {
    let mut ancestor = path;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else { break };
        suffix.push(name.to_owned());
        let Some(parent) = ancestor.parent() else { break };
        ancestor = parent;
    }
    let mut resolved = ancestor.canonicalize().unwrap_or_else(|_| ancestor.to_path_buf());
    for part in suffix.iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn message_text(content: &Value) -> String {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"].as_str().is_none_or(|t| t == "text"))
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    clean(&text).trim().to_owned()
}

/// Vibe's built-in names and input fields to the shared transcript renderer's
/// names. Unknown tools keep their input for the generic description.
fn normalize_tool(raw: &str, input: &Value) -> (String, Value) {
    let mut normalized = input.clone();
    let tool = match raw {
        "file_system.bash" => "Bash",
        "file_system.read_file" => "Read",
        "file_system.edit" => "Edit",
        "file_system.write_file" => "Write",
        "file_system.grep" => "Grep",
        "file_system.glob" => "Glob",
        _ => raw,
    };
    if matches!(tool, "Read" | "Write")
        && let Some(path) = input["path"].as_str()
    {
        normalized["file_path"] = path.into();
    }
    (tool.to_owned(), normalized)
}

fn tool_label(raw: &str, normalized: &str) -> String {
    if raw == normalized && !raw.contains('.') {
        return clean(raw);
    }
    match raw {
        "file_system.bash" => "Bash".to_owned(),
        "file_system.read_file" => "Read".to_owned(),
        "file_system.edit" => "Edit".to_owned(),
        "file_system.write_file" => "Write".to_owned(),
        "file_system.grep" => "Grep".to_owned(),
        "file_system.glob" => "Glob".to_owned(),
        _ => match raw.split_once('.') {
            Some((group, tool)) => clean(&format!("{group}: {}", tool.replace('_', " "))),
            None => clean(raw),
        },
    }
}

fn finished(entry: &Value) -> bool {
    match entry["generationStatus"].as_str() {
        Some("completed") => true,
        Some("in_progress") => false,
        _ => entry["state"]["status"]
            .as_str()
            .is_some_and(|s| matches!(s, "completed" | "failed" | "cancelled" | "canceled" | "stopped")),
    }
}

fn failed(entry: &Value, tool: &str) -> bool {
    let state = &entry["state"];
    if state["display"]["success"] == false
        || state["status"].as_str().is_some_and(|s| matches!(s, "failed" | "cancelled" | "canceled" | "stopped"))
        || state["output"]["type"].as_str().is_some_and(|t| t != "success")
    {
        return true;
    }
    if tool == "Bash" {
        let output = &state["output"]["structured_content"];
        return output["timed_out"] == true || output["returncode"].as_i64().is_some_and(|code| code != 0);
    }
    false
}

fn output_text(entry: &Value, tool: &str) -> String {
    let state = &entry["state"];
    if let Some(text) = state["outputText"].as_str().filter(|s| !s.is_empty()) {
        return clean(text);
    }
    let output = &state["output"];
    if let Some(message) =
        state["error"]["message"].as_str().or_else(|| output["error"]["message"].as_str()).filter(|s| !s.is_empty())
    {
        return clean(message);
    }
    let structured = &output["structured_content"];
    if let Some(message) = structured["message"].as_str().filter(|s| !s.is_empty()) {
        return clean(message);
    }
    if tool == "Bash" {
        let stdout = structured["stdout"].as_str().unwrap_or_default();
        let stderr = structured["stderr"].as_str().unwrap_or_default();
        let text = [stdout, stderr].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
        if !text.is_empty() || output["type"].as_str() == Some("success") {
            return clean(&text);
        }
    }
    let content = output["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !content.is_empty() {
        return clean(&content);
    }
    if output["type"].as_str().is_some_and(|kind| kind != "success")
        && let Some(message) = state["display"]["message"].as_str().filter(|s| !s.is_empty())
    {
        return clean(message);
    }
    structured.as_str().map(clean).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const PARENT: &str = "01a2cf67-d3db-7591-8974-06682c84a56c";
    const CHILD: &str = "child-3be34162b677ce9e02375a1a";

    struct Setup {
        dir: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Setup {
            let setup = Setup { dir: tempfile::tempdir().unwrap() };
            std::fs::create_dir_all(setup.unified()).unwrap();
            std::fs::create_dir(setup.folder()).unwrap();
            setup.projection(PARENT, &[], &[]);
            setup.listing_as(PARENT, "root", PARENT, None, 0, "idle", 0, 0, &setup.project());
            setup
        }

        fn home(&self) -> PathBuf {
            self.dir.path().join("vibe")
        }

        fn unified(&self) -> PathBuf {
            self.home().join("logs/session/unified")
        }

        fn project(&self) -> PathBuf {
            self.dir.path().join("app")
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("app-fix")
        }

        fn session(&self, id: &str) -> PathBuf {
            self.unified().join(id)
        }

        fn runtime(&self, id: &str, state: &Value) {
            let generation = self.session(id).join("generations/0000000000000001");
            std::fs::create_dir_all(&generation).unwrap();
            std::fs::write(generation.join("runtime-state.json"), state.to_string()).unwrap();
        }

        fn projection(&self, id: &str, chunks: &[(&str, Value)], records: &[Value]) {
            let session = self.session(id);
            std::fs::create_dir_all(session.join("chunks")).unwrap();
            std::fs::create_dir_all(session.join("journal")).unwrap();
            std::fs::create_dir_all(session.join("generations/0000000000000001")).unwrap();
            let hashes: Vec<String> = chunks
                .iter()
                .map(|(hash, entries)| {
                    let hash = hash.repeat(64);
                    std::fs::write(session.join("chunks").join(format!("{hash}.json")), entries.to_string()).unwrap();
                    hash
                })
                .collect();
            let manifest = json!({
                "snapshot_sequence": 0,
                "projection_state": {"chunks": hashes},
                "recovery_journal_segment": {"path": "journal/0000000000000001.jsonl"}
            });
            std::fs::write(session.join("generations/0000000000000001/manifest.json"), manifest.to_string()).unwrap();
            let current = json!({"generation": "0000000000000001", "manifest_sha256": "one", "snapshot_sequence": 0});
            std::fs::write(session.join("CURRENT"), current.to_string()).unwrap();
            std::fs::write(session.join("journal/0000000000000001.jsonl"), "").unwrap();
            self.journal(id, records);
        }

        fn listing(&self, id: &str, status: &str, created_at: i64, updated_at: i64) {
            self.listing_cwd(id, status, created_at, updated_at, &self.project());
        }

        fn listing_cwd(&self, id: &str, status: &str, created_at: i64, updated_at: i64, cwd: &Path) {
            self.listing_as(id, "subagent", PARENT, Some(PARENT), 1, status, created_at, updated_at, cwd);
        }

        #[allow(clippy::too_many_arguments)]
        fn listing_as(
            &self,
            id: &str,
            kind: &str,
            root: &str,
            parent: Option<&str>,
            depth: u64,
            status: &str,
            created_at: i64,
            updated_at: i64,
            cwd: &Path,
        ) {
            let dir = self.session(id);
            std::fs::create_dir_all(&dir).unwrap();
            let listing = json!({"entry": {
                "session_id": id,
                "session": {"id": id, "rootSessionId": root, "createdAt": created_at, "updatedAt": updated_at,
                    "parentSessionId": parent, "status": {"type": status}},
                "metadata": {"cwd": cwd, "root_session_id": root, "parent_session_id": parent},
                "identity": {"kind": kind, "session_id": id, "root_session_id": root,
                    "parent_session_id": parent, "depth": depth}
            }});
            std::fs::write(dir.join("listing-summary.json"), listing.to_string()).unwrap();
        }

        fn edit_listing(&self, id: &str, edit: impl FnOnce(&mut Value)) {
            let path = self.session(id).join("listing-summary.json");
            let mut listing: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            edit(&mut listing);
            std::fs::write(path, listing.to_string()).unwrap();
        }

        fn journal(&self, id: &str, records: &[Value]) {
            use std::io::Write;
            let journal = self.session(id).join("journal");
            std::fs::create_dir_all(&journal).unwrap();
            let mut file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(journal.join("0000000000000001.jsonl"))
                .unwrap();
            for record in records {
                writeln!(file, "{record}").unwrap();
            }
        }

        fn snapshot_sequence(&self, id: &str, sequence: i64) {
            let session = self.session(id);
            let manifest_path = session.join("generations/0000000000000001/manifest.json");
            let mut manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            manifest["snapshot_sequence"] = sequence.into();
            std::fs::write(manifest_path, manifest.to_string()).unwrap();
            let current_path = session.join("CURRENT");
            let mut current: Value = serde_json::from_slice(&std::fs::read(&current_path).unwrap()).unwrap();
            current["snapshot_sequence"] = sequence.into();
            current["manifest_sha256"] = format!("sequence-{sequence}").into();
            std::fs::write(current_path, current.to_string()).unwrap();
        }

        fn rechunk(&self, id: &str, hash: &str, entries: Value, sequence: i64) {
            let session = self.session(id);
            let hash = hash.repeat(64);
            std::fs::write(session.join("chunks").join(format!("{hash}.json")), entries.to_string()).unwrap();
            let manifest_path = session.join("generations/0000000000000001/manifest.json");
            let mut manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            manifest["snapshot_sequence"] = sequence.into();
            manifest["projection_state"]["chunks"] = json!([hash]);
            std::fs::write(manifest_path, manifest.to_string()).unwrap();
            let current_path = session.join("CURRENT");
            let mut current: Value = serde_json::from_slice(&std::fs::read(&current_path).unwrap()).unwrap();
            current["snapshot_sequence"] = sequence.into();
            current["manifest_sha256"] = format!("rechunk-{sequence}").into();
            std::fs::write(current_path, current.to_string()).unwrap();
        }

        fn names(&self) -> Names {
            Names::new(&self.folder())
        }
    }

    fn message(id: &str, role: &str, text: &str, at: i64) -> Value {
        json!({"type": "message", "id": id, "sessionId": CHILD, "role": role,
            "content": [{"type": "text", "text": text}], "createdAt": at, "updatedAt": at,
            "generationStatus": "completed"})
    }

    fn effect(id: &str, call: &str, tool: &str, input: Value, at: i64, done: bool) -> Value {
        let output = if tool == "file_system.bash" {
            json!({"type": "success", "structured_content": {"stdout": "all green\n", "stderr": "",
                "returncode": 0, "timed_out": false}})
        } else if tool == "file_system.read_file" {
            json!({"type": "success", "structured_content": {"content": "one\ntwo\n", "lines_read": 2}})
        } else {
            json!({"type": "success", "content": [{"type": "text", "text": "done"}], "structured_content": {}})
        };
        json!({"type": "effect", "id": id, "sessionId": CHILD, "toolCallId": call,
            "title": tool, "detail": {"kind": "tool", "toolName": tool, "input": input},
            "createdAt": at, "updatedAt": at + i64::from(done), "generationStatus": if done { "completed" } else { "in_progress" },
            "state": {"status": if done { "completed" } else { "running" },
                "display": {"success": true}, "output": if done { output } else { Value::Null }}})
    }

    fn delta(sequence: i64, entry: Value) -> Value {
        json!({"type": "projection_delta", "sequence": sequence,
            "payload": {"delta": [{"op": "append_entry", "entry": entry}]}})
    }

    fn replace(sequence: i64, entry: Value) -> Value {
        let id = entry["id"].as_str().unwrap().to_owned();
        json!({"type": "projection_delta", "sequence": sequence,
            "payload": {"delta": [{"op": "replace_entry", "id": id, "entry": entry}]}})
    }

    #[test]
    fn children_are_found_with_their_names_workspaces_and_stages() {
        let setup = Setup::new();
        setup.runtime(
            PARENT,
            &json!({
                "session_metadata": {"cwd": setup.project()},
                "subagents": {"children": {"fix-login": {
                    "agent_name": "fix-login", "child_session_id": CHILD,
                    "state": {"type": "running", "active": {"generation": 1}}
                }}}
            }),
        );
        setup.runtime(CHILD, &json!({"session_metadata": {"cwd": setup.folder()}}));
        setup.listing_cwd(CHILD, "running", 20, millis(SystemTime::now()), &setup.folder());
        let mut children = Children::default();
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, CHILD);
        assert_eq!(listed[0].name, "fix-login");
        assert_eq!(listed[0].stage, Stage::Working);
        assert_eq!(listed[0].workspace.as_deref(), Some(setup.folder().as_path()));

        std::fs::write(setup.session(CHILD).join("listing-summary.json"), "{").unwrap();
        assert!(list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap().is_empty());

        setup.runtime(
            PARENT,
            &json!({"subagents": {"children": {"fix-login": {
                "agent_name": "fix-login", "child_session_id": CHILD,
                "state": {"type": "idle", "last_outcome": {"type": "completed"}}
            }}}}),
        );
        setup.listing(CHILD, "idle", 20, 40);
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed[0].stage, Stage::Finished);
        assert!(list_subagents(&mut children, &setup.home(), PARENT, SystemTime::now()).unwrap().is_empty());
    }

    #[test]
    fn a_live_spawn_entry_discovers_a_child_before_the_registry_catches_up() {
        let setup = Setup::new();
        let spawn = json!({"type": "effect", "id": "effect-spawn", "sessionId": PARENT,
            "detail": {"kind": "subagent", "toolName": "agents.spawn", "agentName": "live-child",
                "childSessionId": CHILD},
            "state": {"status": "running"}, "createdAt": 20, "updatedAt": 20});
        setup.journal(PARENT, &[delta(1, spawn)]);
        setup.listing(CHILD, "running", 20, millis(SystemTime::now()));
        let mut children = Children::default();
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "live-child");
        assert_eq!(listed[0].stage, Stage::Working);
    }

    #[test]
    fn independent_roots_and_only_verified_fork_chains_are_traversed() {
        let setup = Setup::new();
        const ROOT_B: &str = "11111111-1111-4111-8111-111111111111";
        const ROOT_B_CHILD: &str = "child-1111111111111111";
        const FORK: &str = "22222222-2222-4222-8222-222222222222";
        const FORK_CHILD: &str = "child-2222222222222222";
        const FORK_TWO: &str = "33333333-3333-4333-8333-333333333333";
        const FORK_TWO_CHILD: &str = "child-3333333333333333";
        const BAD_FORK: &str = "44444444-4444-4444-8444-444444444444";
        const BAD_CHILD: &str = "child-4444444444444444";
        const OTHER_ROOT: &str = "55555555-5555-4555-8555-555555555555";
        const OTHER_CHILD: &str = "child-5555555555555555";

        for (parent, child, root) in [
            (PARENT, CHILD, PARENT),
            (ROOT_B, ROOT_B_CHILD, ROOT_B),
            (FORK, FORK_CHILD, PARENT),
            (FORK_TWO, FORK_TWO_CHILD, PARENT),
            (BAD_FORK, BAD_CHILD, ROOT_B),
            (OTHER_ROOT, OTHER_CHILD, OTHER_ROOT),
        ] {
            setup.runtime(
                parent,
                &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                    "worker": {"agent_name": "worker", "child_session_id": child, "state": {"type": "running"}}
                }}}),
            );
            setup.listing_as(child, "subagent", root, Some(parent), 1, "idle", 20, 40, &setup.folder());
        }
        setup.listing_as(ROOT_B, "root", ROOT_B, None, 0, "idle", 1, 1, &setup.project());
        setup.listing_as(FORK, "fork", PARENT, Some(PARENT), 0, "idle", 1, 1, &setup.project());
        setup.listing_as(FORK_TWO, "fork", PARENT, Some(FORK), 0, "idle", 1, 1, &setup.project());
        // The immediate parent belongs to another root, so this chain is invalid.
        setup.listing_as(BAD_FORK, "fork", ROOT_B, Some(PARENT), 0, "idle", 1, 1, &setup.project());
        setup.listing_as(OTHER_ROOT, "root", OTHER_ROOT, None, 0, "idle", 1, 1, &setup.folder());

        let mut children = Children::default();
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        let ids: HashSet<&str> = listed.iter().map(|child| child.id.as_str()).collect();
        let expected: HashSet<&str> = [CHILD, ROOT_B_CHILD, FORK_CHILD, FORK_TWO_CHILD].into_iter().collect();
        assert_eq!(ids, expected, "wrong discovery set: {listed:?}");
    }

    #[test]
    fn an_anchor_fork_requires_its_root_and_immediate_parent_chain() {
        let setup = Setup::new();
        const FORK: &str = "66666666-6666-4666-8666-666666666666";
        const MISSING: &str = "77777777-7777-4777-8777-777777777777";
        setup.projection(FORK, &[], &[]);
        setup.listing_as(FORK, "fork", MISSING, Some(MISSING), 0, "idle", 1, 1, &setup.project());
        setup.runtime(
            FORK,
            &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                "worker": {"agent_name": "worker", "child_session_id": CHILD, "state": {"type": "running"}}
            }}}),
        );
        setup.listing_as(CHILD, "subagent", MISSING, Some(FORK), 1, "idle", 20, 40, &setup.folder());
        let mut children = Children::default();
        assert!(
            list_subagents(&mut children, &setup.home(), FORK, SystemTime::UNIX_EPOCH)
                .is_none_or(|listed| listed.is_empty()),
            "an unverified anchor chain must not disclose its registry children"
        );
    }

    #[test]
    fn every_duplicated_listing_identity_copy_is_required() {
        let setup = Setup::new();
        setup.runtime(
            PARENT,
            &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                "worker": {"agent_name": "worker", "child_session_id": CHILD, "state": {"type": "running"}}
            }}}),
        );
        setup.listing(CHILD, "idle", 20, 40);
        for path in ["session_id", "metadata_parent", "identity_parent"] {
            setup.listing(CHILD, "idle", 20, 40);
            setup.edit_listing(CHILD, |listing| match path {
                "session_id" => {
                    listing["entry"].as_object_mut().unwrap().remove("session_id");
                }
                "metadata_parent" => {
                    listing["entry"]["metadata"].as_object_mut().unwrap().remove("parent_session_id");
                }
                _ => {
                    listing["entry"]["identity"].as_object_mut().unwrap().remove("parent_session_id");
                }
            });
            let mut children = Children::default();
            assert!(
                list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap().is_empty(),
                "missing {path} was accepted"
            );
        }
    }

    #[test]
    fn late_listing_and_cwd_correction_emit_the_history_exactly_once() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        setup.runtime(
            PARENT,
            &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                "worker": {"agent_name": "worker", "child_session_id": CHILD, "state": {"type": "running"}}
            }}}),
        );
        setup.projection(
            CHILD,
            &[(
                "a",
                json!([
                    message("user-1", "user", "Fix it", at),
                    effect(
                        "effect-read",
                        "call-read",
                        "file_system.read_file",
                        json!({"path": "src/lib.rs"}),
                        at + 1,
                        true
                    ),
                ]),
            )],
            &[],
        );
        let mut children = Children::default();
        assert!(list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap().is_empty());

        setup.listing_cwd(CHILD, "running", 20, millis(SystemTime::now()), &setup.project());
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed.len(), 1);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) =
            reader.read(&listed[0].transcript, &setup.names(), listed[0].workspace.as_deref(), false);
        assert!(!there && entries.is_empty(), "the old cwd must not reveal a relative path");

        setup.listing_cwd(CHILD, "running", 20, millis(SystemTime::now()), &setup.folder());
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed[0].workspace.as_deref(), Some(setup.folder().as_path()));
        let (entries, there) =
            reader.read(&listed[0].transcript, &setup.names(), listed[0].workspace.as_deref(), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|entry| matches!(&entry.item, Item::Told(_))).count(), 1);
        assert_eq!(entries.iter().filter(|entry| matches!(&entry.item, Item::Called { .. })).count(), 1);
        assert_eq!(entries.iter().filter(|entry| matches!(&entry.item, Item::Answered { .. })).count(), 1);
        let (entries, _) = reader.read(&listed[0].transcript, &setup.names(), listed[0].workspace.as_deref(), true);
        assert!(entries.is_empty(), "a poll redrew corrected history: {entries:?}");
    }

    #[test]
    fn the_view_stays_hidden_until_tool_access_and_preserves_stage_through_a_torn_listing() {
        use super::super::{Follow, LIST_TICKS, View};
        use crate::agent::AgentKind;

        let setup = Setup::new();
        setup.runtime(
            PARENT,
            &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                "worker": {"agent_name": "worker", "child_session_id": CHILD, "state": {"type": "running"}}
            }}}),
        );
        let follow = Follow { agent: AgentKind::Vibe, folder: setup.folder(), session: PARENT.into() };
        let mut view = View::new(&follow, setup.home());
        view.since = SystemTime::UNIX_EPOCH;
        view.look();
        assert!(view.agents.is_empty(), "a registry record without a verified listing created a reader");
        assert!(view.shown().is_empty());

        let at = 1_798_776_418_000;
        setup.projection(CHILD, &[("a", json!([message("user-1", "user", "Fix it", at)]))], &[]);
        setup.listing_cwd(CHILD, "running", 20, millis(SystemTime::now()), &setup.folder());
        for _ in 0..LIST_TICKS {
            view.look();
        }
        assert_eq!(view.agents.len(), 1);
        assert!(view.shown().is_empty(), "launch cwd alone revealed a prompt-only child");
        assert!(!view.page.draw(80).contains("Fix it"));

        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 1,
            true,
        );
        setup.journal(CHILD, &[delta(1, read)]);
        view.look();
        assert_eq!(view.shown().len(), 1);
        assert_eq!(view.shown()[0].stage, Stage::Working);
        let drawn = view.page.draw(80);
        assert_eq!(drawn.matches("Fix it").count(), 1, "{drawn}");
        assert!(drawn.contains("src/lib.rs"), "{drawn}");

        std::fs::write(setup.session(CHILD).join("listing-summary.json"), "{").unwrap();
        for _ in 0..LIST_TICKS {
            view.look();
        }
        assert_eq!(view.shown()[0].stage, Stage::Working, "a torn write invented a new stage");
        setup.listing_cwd(CHILD, "idle", 20, millis(SystemTime::now()), &setup.folder());
        for _ in 0..LIST_TICKS {
            view.look();
        }
        assert_eq!(view.shown()[0].stage, Stage::Finished);
    }

    #[test]
    fn a_working_child_stops_once_it_is_gone_from_verified_listings() {
        use super::super::{Follow, LIST_TICKS, MISSING_TICKS, View};
        use crate::agent::AgentKind;

        let setup = Setup::new();
        setup.runtime(
            PARENT,
            &json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
                "worker": {"agent_name": "worker", "child_session_id": CHILD, "state": {"type": "running"}}
            }}}),
        );
        setup.projection(CHILD, &[], &[]);
        setup.listing_cwd(CHILD, "running", 20, millis(SystemTime::now()), &setup.folder());
        let follow = Follow { agent: AgentKind::Vibe, folder: setup.folder(), session: PARENT.into() };
        let mut view = View::new(&follow, setup.home());
        view.since = SystemTime::UNIX_EPOCH;
        view.look();
        assert_eq!(view.agents.len(), 1);
        assert_eq!(view.agents[0].stage, Stage::Working);

        // One torn listing is not evidence that it stopped.
        std::fs::write(setup.session(CHILD).join("listing-summary.json"), "{").unwrap();
        for _ in 0..LIST_TICKS {
            view.look();
        }
        assert_eq!(view.agents[0].stage, Stage::Working, "a torn write invented a stopped stage");

        // A listing that stays readable while the child is gone is. The grace
        // covers a reader that is briefly unable to verify it.
        std::fs::remove_file(setup.session(CHILD).join("listing-summary.json")).unwrap();
        for _ in 0..(MISSING_TICKS * LIST_TICKS) {
            view.look();
        }
        assert_eq!(view.agents[0].stage, Stage::Stopped);
    }

    #[test]
    fn one_torn_child_listing_does_not_block_another_child() {
        let setup = Setup::new();
        const OTHER: &str = "child-8888888888888888";
        let registry = json!({"session_metadata": {"cwd": setup.project()}, "subagents": {"children": {
            "one": {"agent_name": "one", "child_session_id": CHILD, "state": {"type": "running"}},
            "two": {"agent_name": "two", "child_session_id": OTHER, "state": {"type": "running"}}
        }}});
        setup.runtime(PARENT, &registry);
        setup.listing(CHILD, "idle", 20, 40);
        setup.listing(OTHER, "idle", 20, 40);
        std::fs::write(setup.session(OTHER).join("listing-summary.json"), "{").unwrap();
        let mut children = Children::default();
        let listed = list_subagents(&mut children, &setup.home(), PARENT, SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(listed.iter().map(|child| child.id.as_str()).collect::<Vec<_>>(), [CHILD]);
    }

    #[test]
    fn an_outcome_from_an_older_turn_does_not_finish_the_active_turn() {
        let setup = Setup::new();
        let now = millis(SystemTime::now());
        setup.listing(CHILD, "running", 20, now - 1);
        setup.edit_listing(CHILD, |listing| {
            listing["entry"]["session"]["status"]["activeTurnId"] = json!("new-turn");
        });
        let listing: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        let child = json!({"state": {"type": "idle", "last_outcome": {
            "type": "completed", "turn_id": "old-turn", "completed_at_unix_ms": now
        }}});
        assert_eq!(stage(&child, Some(&listing), &setup.session(CHILD)), Stage::Working);

        setup.edit_listing(CHILD, |listing| {
            listing["entry"]["session"]["status"]["activeTurnId"] = json!("old-turn");
        });
        let listing: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        assert_eq!(stage(&child, Some(&listing), &setup.session(CHILD)), Stage::Finished);
    }

    #[test]
    fn every_terminal_child_outcome_is_stopped_or_finished() {
        let setup = Setup::new();
        let now = millis(SystemTime::now());
        setup.listing(CHILD, "running", 20, now);
        setup.edit_listing(CHILD, |listing| {
            listing["entry"]["session"]["status"]["activeTurnId"] = json!("turn");
        });
        let running: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        for outcome in ["failed", "interrupted", "cancelled", "canceled"] {
            let child = json!({"state": {"type": "idle", "last_outcome": {
                "type": outcome, "turn_id": "turn", "completed_at_unix_ms": now
            }}});
            assert_eq!(stage(&child, Some(&running), &setup.session(CHILD)), Stage::Stopped, "{outcome}");
        }
        let failed = json!({"state": {"type": "turn_failed", "outcome": {
            "type": "failed", "turn_id": "turn", "completed_at_unix_ms": now,
            "failure": {"code": "failed", "message": "failed", "retryable": false}
        }}});
        assert_eq!(stage(&failed, Some(&running), &setup.session(CHILD)), Stage::Stopped);

        setup.listing(CHILD, "idle", 20, now);
        let idle: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        let creation_failed = json!({"state": {"type": "creation_failed", "failure": {
            "code": "spawn_failed", "message": "spawn failed", "retryable": false
        }}});
        assert_eq!(stage(&creation_failed, Some(&idle), &setup.session(CHILD)), Stage::Stopped);
    }

    #[test]
    fn stale_running_is_stopped_even_when_its_process_is_alive() {
        let setup = Setup::new();
        let old = millis(SystemTime::now()) - super::super::FRESH.as_millis() as i64 * 2;
        setup.listing(CHILD, "running", 20, old);
        let listing: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        let child = json!({"pid": std::process::id(), "state": {
            "type": "running", "active": {"generation": 1, "turn_id": "turn"}
        }});
        assert_eq!(stage(&child, Some(&listing), &setup.session(CHILD)), Stage::Stopped);
    }

    #[test]
    fn fresh_child_projection_evidence_keeps_a_running_child_working() {
        let setup = Setup::new();
        setup.projection(CHILD, &[], &[]);
        let old = millis(SystemTime::now()) - super::super::FRESH.as_millis() as i64 * 2;
        setup.listing(CHILD, "running", 20, old);
        setup.edit_listing(CHILD, |listing| {
            listing["entry"]["key"] = json!({
                "journal_path": "journal/0000000000000001.jsonl",
                "journal_mtime_ns": (old * 1_000_000).to_string()
            });
        });
        let listing: Value =
            serde_json::from_slice(&std::fs::read(setup.session(CHILD).join("listing-summary.json")).unwrap()).unwrap();
        let child = json!({"state": {"type": "running", "active": {"generation": 1, "turn_id": "turn"}}});
        assert_eq!(stage(&child, Some(&listing), &setup.session(CHILD)), Stage::Working);
    }

    #[test]
    fn transcript_waits_for_work_in_the_folder_then_shows_from_its_start() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 3,
            true,
        );
        setup.projection(
            CHILD,
            &[(
                "a",
                json!([
                    message("user-1", "user", "Fix the login", at),
                    message("assistant-1", "assistant", "I’ll inspect it", at + 1),
                    effect(
                        "effect-elsewhere",
                        "call-elsewhere",
                        "file_system.bash",
                        json!({"command": "ls"}),
                        at + 2,
                        true
                    ),
                    read.clone(),
                ]),
            )],
            &[],
        );
        // Sequence 1 is already represented by the snapshot and is not new work.
        setup.journal(CHILD, &[delta(1, read)]);
        setup.snapshot_sequence(CHILD, 1);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        let items: Vec<Item> = entries.into_iter().map(|e| e.item).collect();
        assert!(matches!(&items[0], Item::Told(lines) if lines.len() == 1));
        assert!(items.iter().any(|i| matches!(i, Item::Said(text) if text == "I’ll inspect it")));
        assert!(
            items.iter().any(
                |i| matches!(i, Item::Called { tool, about, .. } if tool == "Read" && about.ends_with("src/lib.rs"))
            )
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i, Item::Answered { lines, .. } if lines == &[Line::Plain("2 lines".into())]))
        );
        assert_eq!(items.iter().filter(|i| matches!(i, Item::Called { tool, .. } if tool == "Read")).count(), 1);

        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "chunks and journals are de-duplicated");
    }

    #[test]
    fn journal_updates_show_live_calls_output_and_edits() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let run = effect(
            "effect-run",
            "call-run",
            "file_system.bash",
            json!({"command": format!("cd {} && cargo test", setup.folder().display())}),
            at,
            false,
        );
        setup.projection(CHILD, &[], &[]);
        setup.journal(CHILD, &[delta(1, message("user-1", "user", "Fix it", at)), delta(2, run.clone())]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.len(), 2, "the prompt and running call: {entries:?}");

        let mut done = run;
        done["updatedAt"] = json!(at + 5);
        done["generationStatus"] = json!("completed");
        done["state"]["status"] = json!("completed");
        done["state"]["output"] = json!({"type": "success", "structured_content": {
            "stdout": "all green\n", "stderr": "", "returncode": 0, "timed_out": false
        }});
        done.as_object_mut().unwrap().remove("toolCallId");
        let edit = effect(
            "effect-edit",
            "call-edit",
            "file_system.edit",
            json!({"file_path": setup.folder().join("src/lib.rs"), "old_string": "a", "new_string": "b"}),
            at + 6,
            true,
        );
        setup.journal(CHILD, &[replace(3, done), delta(4, edit)]);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        let items: Vec<Item> = entries.into_iter().map(|e| e.item).collect();
        assert!(items.iter().any(|i| matches!(i, Item::Answered { call, lines, failed, .. } if call == "call-run" && !failed && lines.iter().any(|l| matches!(l, Line::Plain(text) if text == "all green")))));
        assert!(items.iter().any(|i| matches!(i, Item::Called { tool, body, .. } if tool == "Edit" && body.contains(&Line::Removed("a".into())) && body.contains(&Line::Added("b".into())))));
        assert!(
            !items.iter().any(|i| matches!(i, Item::Answered { call, .. } if call == "call-edit")),
            "a successful edit's call shows the change"
        );
    }

    #[test]
    fn mentioning_the_folder_in_a_prompt_does_not_show_the_child() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        setup.projection(
            CHILD,
            &[("a", json!([message("user-1", "user", &format!("Work in {}", setup.folder().display()), at)]))],
            &[],
        );
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(!there && entries.is_empty());
    }

    #[test]
    fn duplicate_ids_and_compaction_keep_occurrences_without_redraw() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 1,
            true,
        );
        setup.projection(
            CHILD,
            &[(
                "a",
                json!([
                    message("user-duplicate", "user", "Same logical text", at),
                    message("user-duplicate", "user", "Same logical text", at),
                    read.clone()
                ]),
            )],
            &[],
        );
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Told(_))).count(), 2);

        setup.rechunk(
            CHILD,
            "b",
            json!([
                message("user-duplicate", "user", "Same logical text", at),
                message("user-duplicate", "user", "Same logical text", at),
                read
            ]),
            1,
        );
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "compaction redrew identical occurrences: {entries:?}");
    }

    #[test]
    fn a_drawn_entry_is_not_emitted_again_when_snapshots_reintroduce_it() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let drawn = message("user-1", "user", "Draw once", at);
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 1,
            true,
        );
        setup.projection(CHILD, &[("a", json!([drawn.clone(), read.clone()]))], &[]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|entry| matches!(&entry.item, Item::Told(_))).count(), 1);

        setup.rechunk(CHILD, "b", json!([read.clone()]), 1);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "removal redrew the remaining history: {entries:?}");
        setup.rechunk(CHILD, "c", json!([drawn.clone(), read.clone()]), 2);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "reintroduction drew the old message again: {entries:?}");

        setup.journal(
            CHILD,
            &[json!({"type": "projection_delta", "sequence": 3, "payload": {"delta": [
                {"op": "remove_entry", "id": "user-1"}
            ]}})],
        );
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty());
        setup.journal(CHILD, &[delta(4, drawn)]);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "remove/reappend drew the old message again: {entries:?}");
    }

    #[test]
    fn same_ms_completion_is_answered_once_without_a_second_call() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let run = effect(
            "effect-run",
            "call-run",
            "file_system.bash",
            json!({"command": format!("cd {} && cargo test", setup.folder().display())}),
            at,
            false,
        );
        setup.projection(CHILD, &[], &[delta(1, run.clone())]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.len(), 1, "only the running call: {entries:?}");

        let mut done = run;
        done["generationStatus"] = "completed".into();
        done["state"]["status"] = "completed".into();
        done["state"]["output"] = json!({"type": "success", "structured_content": {
            "stdout": "all green\n", "stderr": "", "returncode": 0, "timed_out": false
        }});
        assert_eq!(done["updatedAt"], json!(at));
        setup.journal(CHILD, &[replace(2, done.clone())]);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Called { .. })).count(), 0);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Answered { .. })).count(), 1);
        assert!(entries.iter().any(|e| matches!(&e.item, Item::Answered { call, .. } if call == "call-run")));

        setup.rechunk(CHILD, "b", json!([done]), 2);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "replaying the completed snapshot duplicated output: {entries:?}");
    }

    #[test]
    fn removal_before_first_draw_does_not_resurrect_a_message() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 1,
            true,
        );
        setup.projection(CHILD, &[("a", json!([message("user-1", "user", "Hidden", at)]))], &[]);
        setup.journal(
            CHILD,
            &[json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
                {"op": "remove_entry", "id": "user-1"},
                {"op": "append_entry", "entry": read}
            ]}})],
        );
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert!(!entries.iter().any(|e| matches!(&e.item, Item::Told(_))), "{entries:?}");
    }

    #[test]
    fn outcome_replacement_never_duplicates_a_prompt() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let mut original = message("user-1", "user", "Discard this", at);
        original["turnId"] = "turn-1".into();
        original["source"] = "turn_start".into();
        let mut replaced = original.clone();
        replaced["updatedAt"] = json!(at + 1);
        replaced["outcome"] = json!({"type": "discarded", "cause": "skipped"});
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 2,
            true,
        );

        // Before the first draw, only the latest logical occurrence is shown.
        setup.projection(CHILD, &[("a", json!([original.clone()]))], &[]);
        setup.journal(CHILD, &[replace(1, replaced.clone()), delta(2, read.clone())]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Told(_))).count(), 1);

        // After the first draw, an outcome-only revision emits nothing new.
        let setup = Setup::new();
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at + 2,
            true,
        );
        setup.projection(CHILD, &[("a", json!([original, read]))], &[]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Told(_))).count(), 1);
        setup.journal(CHILD, &[replace(1, replaced)]);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), true);
        assert!(entries.is_empty(), "an outcome-only update was drawn again: {entries:?}");
    }

    #[test]
    fn failed_tool_error_is_rendered() {
        let entry = json!({"state": {"output": {
            "type": "failure", "error": {"code": "tool_denied", "message": "Tool execution denied by approval policy"}
        }}});
        assert!(output_text(&entry, "Bash").contains("denied"));
        let display = json!({"state": {"status": "failed", "display": {"message": "Tool failed clearly"},
            "output": {"type": "failure", "content": []}}});
        assert_eq!(output_text(&display, "Bash"), "Tool failed clearly");
    }

    #[test]
    fn descriptions_and_patterns_are_not_worktree_access() {
        let setup = Setup::new();
        let names = setup.names();
        let cwd = Some(setup.project());
        let cwd = cwd.as_deref();
        assert!(!tool_input_names_folder(
            "file_system.bash",
            &json!({"command": "true", "description": setup.folder().to_string_lossy()}),
            &names,
            cwd,
        ));
        assert!(!tool_input_names_folder(
            "file_system.grep",
            &json!({"pattern": setup.folder().to_string_lossy(), "path": setup.project()}),
            &names,
            cwd,
        ));
    }

    #[test]
    fn direct_paths_are_resolved_before_checking_access() {
        let setup = Setup::new();
        let names = setup.names();
        assert!(tool_input_names_folder(
            "file_system.read_file",
            &json!({"path": "src/lib.rs"}),
            &names,
            Some(&setup.folder()),
        ));
        let outside = setup.folder().join("../outside/secret");
        assert!(!tool_input_names_folder(
            "file_system.read_file",
            &json!({"path": outside}),
            &names,
            Some(&setup.project()),
        ));
    }

    #[test]
    fn a_removed_or_replaced_reveal_entry_stays_hidden() {
        let at = 1_798_776_418_000;
        for operation in ["remove", "replace", "set_history"] {
            let setup = Setup::new();
            let read = effect(
                "effect-read",
                "call-read",
                "file_system.read_file",
                json!({"path": setup.folder().join("src/lib.rs")}),
                at,
                true,
            );
            let record = match operation {
                "remove" => json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
                    {"op": "remove_entry", "id": "effect-read"}
                ]}}),
                "replace" => replace(1, message("effect-read", "user", "Replacement", at)),
                _ => json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
                    {"op": "set_history_entries", "entries": [message("user-1", "user", "Only a prompt", at)]}
                ]}}),
            };
            setup.projection(CHILD, &[("a", json!([message("user-1", "user", "Prompt", at), read]))], &[record]);
            let mut reader = VibeReader::new(CHILD.into());
            let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
            assert!(!there && entries.is_empty(), "{operation} left a stale reveal: {entries:?}");
            assert!(reader.projection.is_none());
        }
    }

    #[test]
    fn a_poisoned_initial_read_does_not_reveal_the_snapshot() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at,
            true,
        );
        setup.projection(CHILD, &[("a", json!([read.clone()]))], &[delta(2, read)]);
        let mut reader = VibeReader::new(CHILD.into());
        for _ in 0..2 {
            let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
            assert!(!there && entries.is_empty(), "a sequence gap revealed pending history");
            assert!(reader.projection.is_none());
        }
    }

    #[test]
    fn initial_io_failure_and_its_backoff_poll_do_not_reveal() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at,
            true,
        );
        setup.projection(CHILD, &[("a", json!([read])), ("b", json!([]))], &[]);
        std::fs::remove_file(setup.session(CHILD).join("chunks").join(format!("{}.json", "b".repeat(64)))).unwrap();
        let mut reader = VibeReader::new(CHILD.into());
        for _ in 0..2 {
            let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
            assert!(!there && entries.is_empty(), "a failed initial read revealed pending history");
            assert!(reader.projection.is_none());
        }
    }

    #[test]
    fn denied_pre_execution_calls_do_not_reveal_but_executed_failures_do() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        for code in ["tool_denied", "approval_required"] {
            let setup = Setup::new();
            let mut denied = effect(
                "effect-read",
                "call-read",
                "file_system.read_file",
                json!({"path": setup.folder().join("src/lib.rs")}),
                at,
                true,
            );
            denied["state"]["status"] = json!("failed");
            denied["state"]["error"] = json!({"code": code, "message": "Tool execution denied by approval policy"});
            denied["state"]["output"] = json!({"type": "failure", "error": {"code": code}});
            setup.projection(CHILD, &[("a", json!([message("user-1", "user", "Prompt", at), denied]))], &[]);
            let mut reader = VibeReader::new(CHILD.into());
            let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
            assert!(!there && entries.is_empty(), "{code} revealed a call that never executed");
            assert!(reader.projection.is_none());
        }

        let mut failed = effect(
            "effect-run",
            "call-run",
            "file_system.bash",
            json!({"command": format!("cd {} && false", setup.folder().display())}),
            at,
            true,
        );
        failed["state"]["status"] = json!("failed");
        failed["state"]["output"] = json!({"type": "failure", "error": {"code": "process_failed"}});
        assert!(tool_access(CHILD, &failed, &setup.names(), Some(&setup.project())));
    }

    #[test]
    fn printed_text_is_not_command_access_but_real_operands_are() {
        let setup = Setup::new();
        let names = setup.names();
        let folder = setup.folder().to_string_lossy().into_owned();
        let cwd = Some(setup.project());
        let cwd = cwd.as_deref();
        let access =
            |command: &str| tool_input_names_folder("file_system.bash", &json!({"command": command}), &names, cwd);
        for command in [
            format!("echo {folder}"),
            format!("printf '%s' {folder}"),
            format!("/bin/echo {folder}"),
            format!("echo {folder} && true"),
            format!("echo {folder} > {}/out", setup.project().display()),
            format!("grep --label {folder} pattern"),
            format!("sudo echo {folder}"),
            format!("sudo -u root echo {folder}"),
            format!("doas echo {folder}"),
            format!("env VAR={folder} echo hi"),
        ] {
            assert!(!access(&command), "printed text revealed the child: {command}");
        }
        for command in [
            format!("cd {folder} && cargo test"),
            format!("ls {folder}"),
            format!("echo hi && ls {folder}"),
            format!("git -C {folder} status"),
            format!("echo hi > {}/out", setup.folder().display()),
            format!("sudo cat {folder}/file"),
            format!("sudo -u root cat {folder}/file"),
            format!("doas cat {folder}/file"),
            format!("env VAR=x ls {folder}"),
            format!("sudo env VAR=x cat {folder}/file"),
            format!("env -C {folder} pwd"),
            format!("sudo --chdir={folder} true"),
        ] {
            assert!(access(&command), "real command access stayed hidden: {command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_resolved_before_a_following_parent_component() {
        let setup = Setup::new();
        let root = setup.dir.path();
        let outside = root.join("outside");
        std::fs::create_dir_all(outside.join("dir")).unwrap();
        std::fs::create_dir_all(outside.join("app-fix")).unwrap();
        std::fs::create_dir_all(setup.project()).unwrap();
        std::fs::write(outside.join("app-fix/secret"), "outside").unwrap();
        std::fs::write(setup.folder().join("secret"), "inside").unwrap();
        std::os::unix::fs::symlink(outside.join("dir"), root.join("link")).unwrap();
        let names = setup.names();
        let misleading = root.join("link/../app-fix/secret");
        assert!(
            !path_names_folder(&json!(misleading), &names, Some(root)),
            "lexical .. collapsing hid the symlink crossing"
        );
        assert!(path_names_folder(&json!(setup.folder().join("secret")), &names, Some(root)));
    }

    #[test]
    fn complete_json_without_its_newline_remains_pending_in_the_hidden_reader() {
        use std::io::Write;

        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let mut read = effect(
            "effect-read",
            "call-read",
            "file_system.read_file",
            json!({"path": setup.folder().join("src/lib.rs")}),
            at,
            true,
        );
        read["state"]["output"]["structured_content"]["content"] = json!("x".repeat(2 * 1024 * 1024));
        setup.projection(CHILD, &[], &[]);
        let record = delta(1, read).to_string();
        let journal = setup.session(CHILD).join("journal/0000000000000001.jsonl");
        std::fs::write(&journal, &record).unwrap();
        let mut reader = VibeReader::new(CHILD.into());
        for _ in 0..2 {
            let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
            assert!(!there && entries.is_empty(), "a record was applied before its newline");
            assert!(reader.projection.is_none());
        }
        std::fs::File::options().append(true).open(journal).unwrap().write_all(b"\n").unwrap();
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|entry| matches!(&entry.item, Item::Called { .. })).count(), 1);
    }

    #[test]
    fn hidden_reader_does_not_materialize_or_emit_history() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        setup.projection(
            CHILD,
            &[(
                "a",
                json!((0..100).map(|i| message(&format!("user-{i}"), "user", "Elsewhere", at + i)).collect::<Vec<_>>()),
            )],
            &[],
        );
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(!there && entries.is_empty());
        assert!(reader.projection.is_none());
        assert!(reader.emitted.is_empty());
    }

    #[test]
    fn corrected_cwd_rescans_a_hidden_reader_exactly_once() {
        let setup = Setup::new();
        let at = 1_798_776_418_000;
        let read =
            effect("effect-read", "call-read", "file_system.read_file", json!({"path": "src/lib.rs"}), at + 1, true);
        setup.projection(CHILD, &[("a", json!([message("user-1", "user", "Fix it", at), read]))], &[]);
        let mut reader = VibeReader::new(CHILD.into());
        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.project()), false);
        assert!(!there && entries.is_empty());

        let (entries, there) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.folder()), false);
        assert!(there);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Told(_))).count(), 1);
        assert_eq!(entries.iter().filter(|e| matches!(&e.item, Item::Called { .. })).count(), 1);
        let (entries, _) = reader.read(&setup.session(CHILD), &setup.names(), Some(&setup.folder()), true);
        assert!(entries.is_empty(), "the corrected cwd replayed history twice: {entries:?}");
    }
}
