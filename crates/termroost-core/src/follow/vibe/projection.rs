//! The current snapshot and live tail of one Vibe unified session.
//!
//! Only chunks referenced by the CURRENT generation's manifest are history.
//! Other chunk files are stale leftovers. The manifest's recovery journal is
//! then applied in sequence order; older, pruned segments are not read.
//!
//! Minor-10 operations are applied in stored order. Ids are not unique and
//! `updatedAt` is not a revision number. Persistent slot ids track occurrences
//! across compaction; ambiguous snapshot rewrites fail closed rather than
//! associating output with the wrong logical entry.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

/// A bound for one metadata or history file. Current journal segments are
/// normally much smaller; the bound also keeps special or corrupt files from
/// turning a follow view into an unbounded allocation.
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    generation: String,
    manifest_sha256: String,
    snapshot_sequence: i64,
    tail: PathBuf,
}

/// One history operation from a projection delta.
#[derive(Clone, Debug)]
pub(super) enum Op {
    Append(Value),
    Replace { id: String, entry: Value },
    Remove(String),
    SetHistory(Vec<Value>),
    Envelope,
}

impl Op {
    fn history(&self) -> bool {
        !matches!(self, Op::Envelope)
    }
}

/// An ordered input to a projection or access scanner. Journal records deliver
/// all their operations together so a record is atomic for materialized readers.
pub(super) enum Event {
    Reset,
    Entry(Value),
    Ops(Vec<Op>),
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ReadOutcome {
    pub loaded: bool,
    pub history: bool,
    pub valid: bool,
    pub poisoned: bool,
    /// A current manifest and tail were actually checked, rather than an early
    /// backoff return or a missing snapshot.
    pub checked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Poison,
    Io,
}

/// The position in a session's current manifest and recovery journal.
/// Hidden children use this as a streaming scanner without retaining history.
#[derive(Default)]
pub(super) struct Cursor {
    key: Option<Key>,
    poisoned: Option<Key>,
    tail: PathBuf,
    offset: u64,
    /// Bytes after the last complete line. Retaining them avoids rereading and
    /// reallocating a large partial journal record on every poll.
    partial: Vec<u8>,
    last_sequence: i64,
    failures: u32,
    retry_at: Option<Instant>,
}

impl Cursor {
    pub fn read(&mut self, session: &Path, mut event: impl FnMut(Event) -> bool) -> ReadOutcome {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return ReadOutcome { valid: true, ..ReadOutcome::default() };
        }
        let Some((key, chunks, sequence)) = snapshot(session) else {
            return ReadOutcome { valid: true, ..ReadOutcome::default() };
        };
        if self.poisoned.as_ref() == Some(&key) {
            return ReadOutcome { valid: false, poisoned: true, ..ReadOutcome::default() };
        }
        if self.poisoned.is_some() {
            self.poisoned = None;
        }
        let loaded = self.key.as_ref() != Some(&key);
        let mut outcome = ReadOutcome { loaded, history: false, valid: true, poisoned: false, checked: true };
        if loaded {
            outcome.valid = event(Event::Reset);
            self.tail = session.join(&key.tail);
            self.offset = 0;
            self.partial = Vec::new();
            self.last_sequence = sequence;
            self.key = Some(key.clone());
            for path in chunks {
                if !outcome.valid {
                    break;
                }
                let entries = match read_json(&path) {
                    Some(Value::Array(entries)) => entries,
                    _ => {
                        outcome.valid = false;
                        break;
                    }
                };
                for entry in entries {
                    if !event(Event::Entry(entry)) {
                        outcome.valid = false;
                        break;
                    }
                }
            }
        }
        if outcome.valid {
            match self.read_tail(&mut event) {
                Ok(history) => outcome.history = history,
                Err(Failure::Poison) => {
                    outcome.valid = false;
                    outcome.poisoned = true;
                }
                Err(Failure::Io) => outcome.valid = false,
            }
        }
        if outcome.valid {
            self.failures = 0;
            self.retry_at = None;
            self.poisoned = None;
        } else if outcome.poisoned {
            self.poisoned = Some(key);
            self.partial = Vec::new();
        } else {
            // Chunk and I/O failures can be torn writes. Retry with capped
            // backoff instead of repeatedly reading a poisoned journal line.
            self.key = None;
            self.partial = Vec::new();
            self.failures = self.failures.saturating_add(1);
            let shift = self.failures.saturating_sub(1).min(4);
            self.retry_at = Some(Instant::now() + Duration::from_millis(250u64 << shift));
        }
        outcome
    }

    fn read_tail(&mut self, event: &mut impl FnMut(Event) -> bool) -> Result<bool, Failure> {
        let path = self.tail.clone();
        let (mut file, metadata) = match open_regular(&path) {
            Ok(Some(opened)) => opened,
            Ok(None) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(Failure::Poison),
            Err(e) => {
                tracing::debug!(error = %e, path = %path.display(), "could not open a Vibe journal");
                return Err(Failure::Io);
            }
        };
        let mut offset = self.offset;
        let mut sequence = self.last_sequence;
        let mut partial = std::mem::take(&mut self.partial);
        let mut position = offset.saturating_add(partial.len() as u64);
        let mut history = false;
        let result = (|| {
            if metadata.len() < position {
                return Err(Failure::Io);
            }
            if metadata.len() > position {
                file.seek(SeekFrom::Start(position)).map_err(|_| Failure::Io)?;
            }
            loop {
                while let Some(end) = partial.iter().position(|byte| *byte == b'\n') {
                    let record = serde_json::from_str::<Value>(
                        std::str::from_utf8(&partial[..=end]).map_err(|_| Failure::Poison)?,
                    )
                    .map_err(|_| Failure::Poison)?;
                    history |= apply_record(record, &mut sequence, event)?;
                    let written = end as u64 + 1;
                    offset += written;
                    partial.drain(..=end);
                }
                if position == metadata.len() {
                    break;
                }
                let mut chunk = [0; 8192];
                let wanted = (metadata.len() - position).min(chunk.len() as u64) as usize;
                let read = file.read(&mut chunk[..wanted]).map_err(|_| Failure::Io)?;
                if read == 0 {
                    // The file may have been truncated after its first metadata
                    // check. Retry from a validated manifest in that case.
                    if file.metadata().map_err(|_| Failure::Io)?.len() < position {
                        return Err(Failure::Io);
                    }
                    break;
                }
                partial.try_reserve(read).map_err(|_| Failure::Io)?;
                partial.extend_from_slice(&chunk[..read]);
                position += read as u64;
            }
            Ok(history)
        })();
        self.offset = offset;
        self.last_sequence = sequence;
        self.partial = partial;
        result
    }
}

/// A hidden reader's cursor. Compact deserialization ignores output and edit
/// payloads, and incomplete raw records are never retained between polls.
#[derive(Default)]
pub(super) struct AccessCursor {
    key: Option<Key>,
    poisoned: Option<Key>,
    tail: PathBuf,
    offset: u64,
    last_sequence: i64,
    failures: u32,
    retry_at: Option<Instant>,
}

impl AccessCursor {
    pub fn reset(&mut self) {
        self.key = None;
        self.tail = PathBuf::new();
        self.offset = 0;
        self.last_sequence = 0;
        self.failures = 0;
        self.retry_at = None;
    }

    pub fn read(&mut self, session: &Path, mut event: impl FnMut(Event) -> bool) -> ReadOutcome {
        if self.retry_at.is_some_and(|at| Instant::now() < at) {
            return ReadOutcome { valid: true, ..ReadOutcome::default() };
        }
        let Some((key, chunks, sequence)) = snapshot(session) else {
            return ReadOutcome { valid: true, ..ReadOutcome::default() };
        };
        if self.poisoned.as_ref() == Some(&key) {
            return ReadOutcome { valid: false, poisoned: true, ..ReadOutcome::default() };
        }
        if self.poisoned.is_some() {
            self.poisoned = None;
        }
        let loaded = self.key.as_ref() != Some(&key);
        let mut outcome = ReadOutcome { loaded, history: false, valid: true, poisoned: false, checked: true };
        if loaded {
            outcome.valid = event(Event::Reset);
            self.tail = session.join(&key.tail);
            self.offset = 0;
            self.last_sequence = sequence;
            self.key = Some(key.clone());
            for path in chunks {
                if !outcome.valid {
                    break;
                }
                let Some(entries) = read_compact_entries(&path) else {
                    outcome.valid = false;
                    break;
                };
                for entry in entries {
                    if !event(Event::Entry(entry.into_value())) {
                        outcome.valid = false;
                        break;
                    }
                }
            }
        }
        if outcome.valid {
            match self.read_tail(&mut event) {
                Ok(history) => outcome.history = history,
                Err(Failure::Poison) => {
                    outcome.valid = false;
                    outcome.poisoned = true;
                }
                Err(Failure::Io) => outcome.valid = false,
            }
        }
        if outcome.valid {
            self.failures = 0;
            self.retry_at = None;
            self.poisoned = None;
        } else if outcome.poisoned {
            self.poisoned = Some(key);
        } else {
            self.key = None;
            self.failures = self.failures.saturating_add(1);
            let shift = self.failures.saturating_sub(1).min(4);
            self.retry_at = Some(Instant::now() + Duration::from_millis(250u64 << shift));
        }
        outcome
    }

    fn read_tail(&mut self, event: &mut impl FnMut(Event) -> bool) -> Result<bool, Failure> {
        let path = self.tail.clone();
        let (file, metadata) = match open_regular(&path) {
            Ok(Some(opened)) => opened,
            Ok(None) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(Failure::Poison),
            Err(_) => return Err(Failure::Io),
        };
        let (mut marker, _) = match open_regular(&path) {
            Ok(Some(opened)) => opened,
            Ok(None) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(Failure::Poison),
            Err(_) => return Err(Failure::Io),
        };
        let base = self.offset;
        if metadata.len() < base {
            return Err(Failure::Io);
        }
        if metadata.len() == base {
            return Ok(false);
        }
        let mut file = file;
        file.seek(SeekFrom::Start(base)).map_err(|_| Failure::Io)?;
        let mut stream = serde_json::Deserializer::from_reader(BufReader::new(file)).into_iter::<CompactRecord>();
        let mut offset = base;
        let mut sequence = self.last_sequence;
        let mut history = false;
        let result = (|| {
            loop {
                match stream.next() {
                    Some(Ok(record)) => {
                        let end = base.saturating_add(stream.byte_offset() as u64);
                        // A complete JSON value is still a partial journal
                        // record until its newline and trailing whitespace arrive.
                        let Some(line_end) = journal_line_end(&mut marker, end)? else { break };
                        history |= apply_compact_record(record, &mut sequence, event)?;
                        offset = line_end;
                    }
                    Some(Err(error)) if error.is_eof() => break,
                    Some(Err(error)) if error.is_io() => return Err(Failure::Io),
                    Some(Err(_)) => return Err(Failure::Poison),
                    None => break,
                }
            }
            Ok(history)
        })();
        self.offset = offset;
        self.last_sequence = sequence;
        result
    }
}

fn read_compact_entries(path: &Path) -> Option<Vec<CompactEntry>> {
    let (file, _) = open_regular(path).ok()??;
    serde_json::from_reader(BufReader::new(file)).ok()
}

/// Finds the newline after a compact record, allowing only JSON whitespace
/// between its closing token and that newline. `None` means a partial line.
fn journal_line_end(file: &mut std::fs::File, at: u64) -> Result<Option<u64>, Failure> {
    file.seek(SeekFrom::Start(at)).map_err(|_| Failure::Io)?;
    let len = file.metadata().map_err(|_| Failure::Io)?.len();
    let mut position = at;
    let mut buffer = [0; 8192];
    while position < len {
        let wanted = (len - position).min(buffer.len() as u64) as usize;
        let read = file.read(&mut buffer[..wanted]).map_err(|_| Failure::Io)?;
        if read == 0 {
            return Ok(None);
        }
        for (at, byte) in buffer[..read].iter().enumerate() {
            match byte {
                b'\n' => return Ok(Some(position + at as u64 + 1)),
                b' ' | b'\t' | b'\r' => {}
                _ => return Err(Failure::Poison),
            }
        }
        position += read as u64;
    }
    Ok(None)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompactRecord {
    sequence: i64,
    #[serde(rename = "type")]
    kind: String,
    payload: Option<CompactPayload>,
}

#[derive(Debug, Default)]
struct CompactPayload {
    delta: Option<Vec<CompactOp>>,
}

impl<'de> Deserialize<'de> for CompactPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PayloadVisitor;
        impl<'de> Visitor<'de> for PayloadVisitor {
            type Value = CompactPayload;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a journal payload")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut delta = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "delta" {
                        delta = Some(map.next_value::<Vec<CompactOp>>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(CompactPayload { delta })
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(CompactPayload::default())
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }

            fn visit_string<E>(self, _: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(CompactPayload::default())
            }
        }
        deserializer.deserialize_any(PayloadVisitor)
    }
}

#[derive(Debug)]
struct CompactOp {
    kind: String,
    id: Option<String>,
    entry: Option<CompactEntry>,
    entries: Option<Vec<CompactEntry>>,
}

impl CompactOp {
    fn into_op(self) -> Option<Op> {
        let CompactOp { kind, id, entry, entries } = self;
        match kind.as_str() {
            "append_entry" => Some(Op::Append(entry?.into_value())),
            "replace_entry" => Some(Op::Replace { id: id?, entry: entry?.into_value() }),
            "remove_entry" => Some(Op::Remove(id?)),
            "set_history_entries" => Some(Op::SetHistory(entries?.into_iter().map(CompactEntry::into_value).collect())),
            "set_envelope" => Some(Op::Envelope),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for CompactOp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OpVisitor;
        impl<'de> Visitor<'de> for OpVisitor {
            type Value = CompactOp;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a compact projection operation")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut kind = None;
                let mut id = None;
                let mut entry = None;
                let mut entries = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "op" => kind = Some(map.next_value::<String>()?),
                        "id" => id = Some(map.next_value::<String>()?),
                        "entry" => entry = Some(map.next_value::<CompactEntry>()?),
                        "entries" => entries = Some(map.next_value::<Vec<CompactEntry>>()?),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(CompactOp { kind: kind.ok_or_else(|| serde::de::Error::missing_field("op"))?, id, entry, entries })
            }
        }
        deserializer.deserialize_map(OpVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactEntry {
    id: Option<String>,
    session_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    title: Option<String>,
    created_at: Option<i64>,
    agent_name: Option<String>,
    child_session_id: Option<String>,
    generation_status: Option<String>,
    detail: Option<CompactDetail>,
    state: Option<CompactState>,
}

impl CompactEntry {
    fn into_value(self) -> Value {
        let CompactEntry {
            id,
            session_id,
            kind,
            title,
            created_at,
            agent_name,
            child_session_id,
            generation_status,
            detail,
            state,
        } = self;
        json!({
            "id": id,
            "sessionId": session_id,
            "type": kind,
            "title": title,
            "createdAt": created_at,
            "agentName": agent_name,
            "childSessionId": child_session_id,
            "generationStatus": generation_status,
            "detail": detail.map(CompactDetail::into_value),
            "state": state.map(CompactState::into_value),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactDetail {
    kind: Option<String>,
    tool_name: Option<String>,
    #[serde(rename = "agentName", alias = "agent_name")]
    agent_name: Option<String>,
    #[serde(rename = "childSessionId", alias = "child_session_id")]
    child_session_id: Option<String>,
    input: Option<CompactInput>,
}

impl CompactDetail {
    fn into_value(self) -> Value {
        let CompactDetail { kind, tool_name, agent_name, child_session_id, input } = self;
        json!({
            "kind": kind,
            "toolName": tool_name,
            "agentName": agent_name,
            "childSessionId": child_session_id,
            "input": input.unwrap_or_default().into_value(),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CompactInput {
    command: Option<String>,
    cwd: Option<String>,
    workdir: Option<String>,
    path: Option<String>,
    #[serde(rename = "file_path", alias = "filePath")]
    file_path: Option<String>,
    directory: Option<String>,
    folder: Option<String>,
    repository: Option<String>,
    worktree: Option<String>,
}

impl CompactInput {
    fn into_value(self) -> Value {
        json!({
            "command": self.command,
            "cwd": self.cwd,
            "workdir": self.workdir,
            "path": self.path,
            "file_path": self.file_path,
            "directory": self.directory,
            "folder": self.folder,
            "repository": self.repository,
            "worktree": self.worktree,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactState {
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<String>,
    #[serde(rename = "last_outcome", alias = "lastOutcome")]
    last_outcome: Option<CompactOutcome>,
    outcome: Option<CompactOutcome>,
    error: Option<CompactError>,
    output: Option<CompactOutput>,
}

impl CompactState {
    fn into_value(self) -> Value {
        json!({
            "type": self.kind,
            "status": self.status,
            "last_outcome": self.last_outcome.map(CompactOutcome::into_value),
            "outcome": self.outcome.map(CompactOutcome::into_value),
            "error": self.error.map(CompactError::into_value),
            "output": self.output.map(CompactOutput::into_value),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactOutcome {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "turn_id", alias = "turnId")]
    turn_id: Option<String>,
    #[serde(rename = "completed_at_unix_ms", alias = "completedAtUnixMs")]
    completed_at: Option<i64>,
}

impl CompactOutcome {
    fn into_value(self) -> Value {
        json!({"type": self.kind, "turn_id": self.turn_id, "completed_at_unix_ms": self.completed_at})
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CompactError {
    code: Option<String>,
    message: Option<String>,
}

impl CompactError {
    fn into_value(self) -> Value {
        json!({"code": self.code, "message": self.message})
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactOutput {
    #[serde(rename = "type")]
    kind: Option<String>,
    error: Option<CompactError>,
    #[serde(rename = "_meta")]
    meta: Option<CompactMeta>,
}

impl CompactOutput {
    fn into_value(self) -> Value {
        json!({"type": self.kind, "error": self.error.map(CompactError::into_value), "_meta": self.meta.map(CompactMeta::into_value)})
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CompactMeta {
    #[serde(rename = "mistral.vibe.subagent")]
    subagent: Option<CompactSubagentMeta>,
}

impl CompactMeta {
    fn into_value(self) -> Value {
        json!({"mistral.vibe.subagent": self.subagent.map(CompactSubagentMeta::into_value)})
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CompactSubagentMeta {
    #[serde(rename = "child_session_id", alias = "childSessionId")]
    child_session_id: Option<String>,
}

impl CompactSubagentMeta {
    fn into_value(self) -> Value {
        json!({"childSessionId": self.child_session_id})
    }
}

fn apply_compact_record(
    record: CompactRecord,
    sequence: &mut i64,
    event: &mut impl FnMut(Event) -> bool,
) -> Result<bool, Failure> {
    let CompactRecord { sequence: at, kind, payload } = record;
    if at <= *sequence {
        return Ok(false);
    }
    if at != *sequence + 1 {
        return Err(Failure::Poison);
    }
    if kind == "projection_advanced" {
        return Err(Failure::Poison);
    }
    if kind != "projection_delta" && kind != "session_relocated" {
        if !NON_PROJECTION_RECORDS.contains(&kind.as_str()) {
            return Err(Failure::Poison);
        }
        *sequence = at;
        return Ok(false);
    }
    let deltas = payload.and_then(|payload| payload.delta).ok_or(Failure::Poison)?;
    let mut ops = Vec::new();
    ops.try_reserve(deltas.len()).map_err(|_| Failure::Io)?;
    for delta in deltas {
        ops.push(delta.into_op().ok_or(Failure::Poison)?);
    }
    let history = ops.iter().any(Op::history);
    if !event(Event::Ops(ops)) {
        return Err(Failure::Poison);
    }
    *sequence = at;
    Ok(history)
}

/// Applies one complete journal record, moving its JSON values into operations
/// rather than cloning a potentially whole-history `set_history_entries` array.
fn apply_record(mut record: Value, sequence: &mut i64, event: &mut impl FnMut(Event) -> bool) -> Result<bool, Failure> {
    let at = record["sequence"].as_i64().ok_or(Failure::Poison)?;
    if at <= *sequence {
        return Ok(false);
    }
    if at != *sequence + 1 {
        return Err(Failure::Poison);
    }
    let kind = record["type"].as_str().ok_or(Failure::Poison)?.to_owned();
    if kind == "projection_advanced" {
        // A complete out-of-band snapshot needs a new manifest.
        return Err(Failure::Poison);
    }
    if kind != "projection_delta" && kind != "session_relocated" {
        if !NON_PROJECTION_RECORDS.contains(&kind.as_str()) {
            return Err(Failure::Poison);
        }
        *sequence = at;
        return Ok(false);
    }
    let deltas = match std::mem::take(&mut record["payload"]["delta"]) {
        Value::Array(deltas) => deltas,
        _ => return Err(Failure::Poison),
    };
    let mut ops = Vec::new();
    ops.try_reserve(deltas.len()).map_err(|_| Failure::Io)?;
    for delta in deltas {
        ops.push(parse_op(delta).ok_or(Failure::Poison)?);
    }
    let history = ops.iter().any(Op::history);
    if !event(Event::Ops(ops)) {
        return Err(Failure::Poison);
    }
    *sequence = at;
    Ok(history)
}

const NON_PROJECTION_RECORDS: &[&str] = &[
    "command_reserved",
    "core_input",
    "action_intent",
    "action_result",
    "process_operation_dispatched",
    "process_state_changed",
    "process_notification_submitted",
    "callback_registered",
    "callback_resolved",
    "receipt_succeeded",
    "receipt_failed",
];

/// One occurrence in the materialized history. Slot ids are never reused.
#[derive(Clone, Debug)]
pub(super) struct Slot {
    pub id: u64,
    pub value: Value,
}

/// A materialized projection for a child that is being shown.
#[derive(Default)]
pub(super) struct Projection {
    cursor: Cursor,
    state: Vec<Slot>,
    next_slot: u64,
    revision: u64,
    stale: bool,
}

impl Projection {
    pub fn read(&mut self, session: &Path, emitted: &HashSet<u64>) -> bool {
        if self.stale {
            return false;
        }
        let Projection { cursor, state, next_slot, revision, stale } = self;
        let old = std::mem::take(state);
        // No event means no new journal data. Keep the old allocation and,
        // importantly, do not deep-clone a whole shown history every poll.
        let mut next: Option<Vec<Slot>> = None;
        let mut loading = false;
        let mut applicable = true;
        let mut ambiguous = false;
        let outcome = cursor.read(session, |event| {
            match event {
                Event::Reset => {
                    loading = true;
                    next = Some(Vec::new());
                }
                Event::Entry(value) => {
                    next.get_or_insert_with(|| old.clone()).push(fresh_slot(next_slot, value));
                }
                Event::Ops(ops) => {
                    let next = next.get_or_insert_with(|| old.clone());
                    for op in ops {
                        if !apply(next, op, next_slot, emitted, &mut ambiguous) {
                            applicable = false;
                            break;
                        }
                    }
                }
            }
            applicable
        });
        let Some(mut next) = next else {
            *state = old;
            return outcome.valid;
        };
        if loading && outcome.valid && applicable {
            match reconcile(&old, &next, emitted) {
                Some(matched) => next = matched,
                None => {
                    applicable = false;
                    ambiguous = true;
                }
            }
        }
        if outcome.valid && applicable && !ambiguous {
            *state = next;
            if outcome.loaded || outcome.history {
                *revision = revision.wrapping_add(1);
            }
        } else {
            *state = old;
        }
        if ambiguous {
            *stale = true;
            tracing::warn!(path = %session.display(), "ambiguous Vibe snapshot; follow reader is stale");
        }
        outcome.valid && applicable && !ambiguous
    }

    pub fn state(&self) -> &[Slot] {
        &self.state
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn stale(&self) -> bool {
        self.stale
    }
}

fn fresh_slot(next: &mut u64, value: Value) -> Slot {
    let id = *next;
    *next = next.wrapping_add(1);
    Slot { id, value }
}

/// Applies one operation with Vibe's minor-10 identity semantics.
fn apply(state: &mut Vec<Slot>, op: Op, next_slot: &mut u64, emitted: &HashSet<u64>, ambiguous: &mut bool) -> bool {
    match op {
        Op::Append(value) => {
            state.push(fresh_slot(next_slot, value));
            true
        }
        Op::Replace { id, entry } => {
            let Some(at) = state.iter().position(|old| old.value["id"].as_str() == Some(id.as_str())) else {
                return false;
            };
            state[at].value = entry;
            true
        }
        Op::Remove(id) => {
            let before = state.len();
            state.retain(|entry| entry.value["id"].as_str() != Some(id.as_str()));
            before != state.len()
        }
        Op::SetHistory(entries) => {
            let mut replacement: Vec<Slot> = entries.into_iter().map(|value| fresh_slot(next_slot, value)).collect();
            match reconcile(state, &replacement, emitted) {
                Some(matched) => {
                    *state = matched;
                    true
                }
                None => {
                    *ambiguous = true;
                    replacement.clear();
                    false
                }
            }
        }
        Op::Envelope => true,
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct RevisionKey {
    id: String,
    created: i64,
    kind: String,
    turn: String,
    session: String,
}

pub(super) fn revision_key(value: &Value) -> RevisionKey {
    RevisionKey {
        id: value["id"].as_str().unwrap_or_default().to_owned(),
        created: value["createdAt"].as_i64().unwrap_or_default(),
        kind: value["type"].as_str().unwrap_or_default().to_owned(),
        turn: value["turnId"].as_str().unwrap_or_default().to_owned(),
        session: value["sessionId"].as_str().unwrap_or_default().to_owned(),
    }
}

/// Reuses occurrence slots for exact matches and unambiguous revisions. Already
/// emitted occurrences win identical matches. Ambiguous many-to-many revision
/// groups return None rather than guessing from ordinals.
fn reconcile(old: &[Slot], new: &[Slot], emitted: &HashSet<u64>) -> Option<Vec<Slot>> {
    if old.len() == new.len() && old.iter().zip(new).all(|(a, b)| a.value == b.value) {
        return Some(new.iter().zip(old).map(|(new, old)| Slot { id: old.id, value: new.value.clone() }).collect());
    }
    let mut used_old = vec![false; old.len()];
    let mut matched: Vec<Option<Slot>> = vec![None; new.len()];

    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix].value == new[prefix].value {
        matched[prefix] = Some(Slot { id: old[prefix].id, value: new[prefix].value.clone() });
        used_old[prefix] = true;
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix].value == new[new.len() - 1 - suffix].value
    {
        let old_at = old.len() - 1 - suffix;
        let new_at = new.len() - 1 - suffix;
        matched[new_at] = Some(Slot { id: old[old_at].id, value: new[new_at].value.clone() });
        used_old[old_at] = true;
        suffix += 1;
    }

    // Exact matches in the changed gap, preferring emitted occurrences and
    // then stored order. Hash buckets avoid comparing every old value with
    // every new one during a whole-history revision; duplicate counts remain.
    let mut exact: HashMap<&Value, Vec<usize>> = HashMap::new();
    for (old_at, slot) in old.iter().enumerate() {
        if !used_old[old_at] {
            exact.entry(&slot.value).or_default().push(old_at);
        }
    }
    for new_at in 0..new.len() {
        if matched[new_at].is_some() {
            continue;
        }
        let Some(candidates) = exact.get_mut(&new[new_at].value) else { continue };
        let mut best: Option<usize> = None;
        for position in 0..candidates.len() {
            let better = best.is_none_or(|current| {
                let candidate = candidates[position];
                let current = candidates[current];
                (emitted.contains(&old[candidate].id), std::cmp::Reverse(candidate))
                    > (emitted.contains(&old[current].id), std::cmp::Reverse(current))
            });
            if better {
                best = Some(position);
            }
        }
        if let Some(best) = best {
            let old_at = candidates.remove(best);
            used_old[old_at] = true;
            matched[new_at] = Some(Slot { id: old[old_at].id, value: new[new_at].value.clone() });
        }
    }

    let mut revisions: HashMap<RevisionKey, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (at, slot) in old.iter().enumerate() {
        if !used_old[at] {
            revisions.entry(revision_key(&slot.value)).or_default().0.push(at);
        }
    }
    for (at, slot) in new.iter().enumerate() {
        if matched[at].is_none() {
            revisions.entry(revision_key(&slot.value)).or_default().1.push(at);
        }
    }
    for (_, (old_matches, new_matches)) in revisions {
        if old_matches.is_empty() || new_matches.is_empty() {
            continue;
        }
        if old_matches.len() != 1 || new_matches.len() != 1 {
            return None;
        }
        let old_at = old_matches[0];
        let new_at = new_matches[0];
        used_old[old_at] = true;
        matched[new_at] = Some(Slot { id: old[old_at].id, value: new[new_at].value.clone() });
    }

    Some(new.iter().zip(matched).map(|(new, matched)| matched.unwrap_or_else(|| new.clone())).collect())
}

fn parse_op(mut delta: Value) -> Option<Op> {
    let kind = delta["op"].as_str()?.to_owned();
    match kind.as_str() {
        "append_entry" => match std::mem::take(&mut delta["entry"]) {
            Value::Object(entry) => Some(Op::Append(Value::Object(entry))),
            _ => None,
        },
        "replace_entry" => {
            let id = match std::mem::take(&mut delta["id"]) {
                Value::String(id) => id,
                _ => return None,
            };
            let entry = match std::mem::take(&mut delta["entry"]) {
                Value::Object(entry) => Value::Object(entry),
                _ => return None,
            };
            Some(Op::Replace { id, entry })
        }
        "remove_entry" => match std::mem::take(&mut delta["id"]) {
            Value::String(id) => Some(Op::Remove(id)),
            _ => None,
        },
        "set_history_entries" => match std::mem::take(&mut delta["entries"]) {
            Value::Array(entries) => Some(Op::SetHistory(entries)),
            _ => None,
        },
        "set_envelope" => Some(Op::Envelope),
        _ => None,
    }
}

/// The current manifest's identity, chunk paths, and snapshot sequence.
fn snapshot(session: &Path) -> Option<(Key, Vec<PathBuf>, i64)> {
    let current = read_json(&session.join("CURRENT"))?;
    if current["store_format"].as_str().is_some_and(|format| format != "mistral.vibe.unified-session-store/v1")
        || current["store_format_minor"].as_u64().is_some_and(|minor| minor > 10)
        || current["layout"].as_str() == Some("log")
    {
        return None;
    }
    let generation = current["generation"].as_str()?;
    if generation.is_empty() || !generation.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let manifest = read_json(&session.join("generations").join(generation).join("manifest.json"))?;
    let sequence = manifest["snapshot_sequence"].as_i64()?;
    if current["snapshot_sequence"].as_i64().is_some_and(|current| current != sequence) {
        return None;
    }
    let segment = &manifest["recovery_journal_segment"];
    if segment["first_sequence"].as_i64().is_some_and(|first| first != sequence + 1) {
        return None;
    }
    let tail = safe_relative(segment["path"].as_str()?)?;
    let mut chunks = Vec::new();
    for hash in manifest["projection_state"]["chunks"].as_array()?.iter().filter_map(Value::as_str) {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        chunks.push(session.join("chunks").join(format!("{hash}.json")));
    }
    let key = Key {
        generation: generation.to_owned(),
        manifest_sha256: current["manifest_sha256"].as_str().unwrap_or_default().to_owned(),
        snapshot_sequence: sequence,
        tail,
    };
    Some((key, chunks, sequence))
}

fn safe_relative(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Reads a bounded regular file, rejecting a final symlink or special file.
pub(super) fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&read_bytes(path)?).ok()
}

fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    let (file, metadata) = open_regular(path).ok()??;
    let mut bytes = Vec::new();
    bytes.try_reserve(usize::try_from(metadata.len()).ok()?).ok()?;
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes)
}

/// Checks both the path and the opened handle. The second check keeps a file
/// swapped between those operations from turning a bounded read into a read of
/// a special file or an unbounded stream.
fn open_regular(path: &Path) -> std::io::Result<Option<(std::fs::File, std::fs::Metadata)>> {
    if regular_file(path)?.is_none() {
        return Ok(None);
    }
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a bounded regular file"));
    }
    Ok(Some((file, metadata)))
}

/// `Ok(None)` means the file does not exist; other non-regular files are errors.
fn regular_file(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a bounded regular file"));
    }
    Ok(Some(metadata))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Setup {
        dir: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Setup {
            let setup = Setup { dir: tempfile::tempdir().unwrap() };
            std::fs::create_dir_all(setup.session().join("chunks")).unwrap();
            std::fs::create_dir_all(setup.session().join("journal")).unwrap();
            std::fs::create_dir_all(setup.session().join("generations/0000000000000001")).unwrap();
            setup.write_manifest(&[], 0);
            setup
        }

        fn session(&self) -> PathBuf {
            self.dir.path().join("session")
        }

        fn hash(c: char) -> String {
            c.to_string().repeat(64)
        }

        fn chunk(&self, hash: &str, entries: Value) {
            std::fs::write(self.session().join("chunks").join(format!("{hash}.json")), entries.to_string()).unwrap();
        }

        fn write_manifest(&self, chunks: &[String], sequence: i64) {
            let generation = self.session().join("generations/0000000000000001");
            let manifest = json!({
                "snapshot_sequence": sequence,
                "projection_state": {"chunks": chunks},
                "recovery_journal_segment": {"path": "journal/0000000000000001.jsonl"}
            });
            std::fs::write(generation.join("manifest.json"), manifest.to_string()).unwrap();
            let current =
                json!({"generation": "0000000000000001", "manifest_sha256": "one", "snapshot_sequence": sequence});
            std::fs::write(self.session().join("CURRENT"), current.to_string()).unwrap();
        }

        fn append(&self, records: &[Value]) {
            use std::io::Write;
            let mut file = std::fs::File::options()
                .create(true)
                .append(true)
                .open(self.session().join("journal/0000000000000001.jsonl"))
                .unwrap();
            for record in records {
                writeln!(file, "{record}").unwrap();
            }
        }
    }

    fn entry(id: &str) -> Value {
        json!({"type": "message", "id": id})
    }

    fn record(sequence: i64, entry: Value) -> Value {
        json!({"type": "projection_delta", "sequence": sequence,
            "payload": {"delta": [{"op": "append_entry", "entry": entry}]}})
    }

    fn ids(projection: &Projection) -> Vec<String> {
        projection.state().iter().map(|slot| slot.value["id"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn reads_only_manifest_chunks_in_order_then_the_live_tail() {
        let setup = Setup::new();
        let (a, b, stale) = (Setup::hash('a'), Setup::hash('b'), Setup::hash('c'));
        setup.chunk(&a, json!([entry("a1"), entry("a2")]));
        setup.chunk(&b, json!([entry("b1")]));
        setup.chunk(&stale, json!([entry("stale")]));
        setup.write_manifest(&[b.clone(), a.clone()], 0);
        setup.append(&[record(1, entry("live"))]);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["b1", "a1", "a2", "live"]);
        let revision = projection.revision();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.revision(), revision, "an unchanged projection has no new revision");
        setup.append(&[record(2, entry("next"))]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["b1", "a1", "a2", "live", "next"]);
    }

    #[test]
    fn a_sequence_gap_is_latched_until_a_new_manifest() {
        let setup = Setup::new();
        let hash = Setup::hash('a');
        setup.chunk(&hash, json!([entry("snapshot")]));
        setup.write_manifest(&[hash], 0);
        setup.append(&[record(2, entry("gap"))]);
        let mut projection = Projection::default();
        assert!(!projection.read(&setup.session(), &HashSet::new()));
        assert!(projection.state().is_empty(), "an invalid initial load has no partial state");
        let revision = projection.revision();
        assert!(!projection.read(&setup.session(), &HashSet::new()), "the same poisoned key is not retried");
        assert_eq!(projection.revision(), revision);

        std::fs::write(
            setup.session().join("journal/0000000000000001.jsonl"),
            record(1, entry("recovered")).to_string() + "\n",
        )
        .unwrap();
        let current_path = setup.session().join("CURRENT");
        let mut current: Value = serde_json::from_slice(&std::fs::read(&current_path).unwrap()).unwrap();
        current["manifest_sha256"] = "two".into();
        std::fs::write(current_path, current.to_string()).unwrap();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["snapshot", "recovered"]);
    }

    #[test]
    fn whole_history_replacement_preserves_the_following_tail() {
        let setup = Setup::new();
        let hash = Setup::hash('a');
        setup.chunk(&hash, json!([entry("old")]));
        setup.write_manifest(&[hash], 0);
        setup.append(&[
            json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
                {"op": "set_history_entries", "entries": [entry("new")]}
            ]}}),
            record(2, entry("later")),
        ]);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["new", "later"]);
        let revision = projection.revision();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.revision(), revision, "a valid tail is not reloaded forever");
    }

    #[test]
    fn operations_keep_duplicate_occurrences_and_apply_identity_rules() {
        let setup = Setup::new();
        setup.append(&[
            record(1, entry("duplicate")),
            record(2, entry("duplicate")),
            json!({"type": "projection_delta", "sequence": 3, "payload": {"delta": [
                {"op": "replace_entry", "id": "duplicate", "entry": entry("first-replaced")}
            ]}}),
        ]);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["first-replaced", "duplicate"]);
        setup.append(&[json!({"type": "projection_delta", "sequence": 4, "payload": {"delta": [
            {"op": "remove_entry", "id": "duplicate"}
        ]}})]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["first-replaced"]);
    }

    #[test]
    fn replacement_preserves_slots_and_append_never_reuses_them() {
        let setup = Setup::new();
        setup.append(&[record(1, entry("original"))]);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        let original = projection.state()[0].id;
        setup.append(&[json!({"type": "projection_delta", "sequence": 2, "payload": {"delta": [
            {"op": "replace_entry", "id": "original", "entry": entry("changed")}
        ]}})]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.state()[0].id, original);
        assert_eq!(ids(&projection), ["changed"]);
        setup.append(&[json!({"type": "projection_delta", "sequence": 3, "payload": {"delta": [
            {"op": "remove_entry", "id": "changed"}
        ]}})]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert!(projection.state().is_empty());
        setup.append(&[record(4, entry("changed"))]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_ne!(projection.state()[0].id, original, "a removed occurrence's slot was reused");
    }

    #[test]
    fn a_poisoned_record_has_no_partial_effect() {
        let setup = Setup::new();
        setup.append(&[json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
            {"op": "append_entry", "entry": entry("partial")},
            {"op": "replace_entry", "id": "absent", "entry": entry("invalid")}
        ]}})]);
        let mut projection = Projection::default();
        assert!(!projection.read(&setup.session(), &HashSet::new()));
        assert!(projection.state().is_empty(), "part of an atomic record was committed");
        let revision = projection.revision();
        assert!(!projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.revision(), revision);
    }

    #[test]
    fn an_ambiguous_duplicate_rewrite_fails_closed() {
        let setup = Setup::new();
        let (a, b) = (Setup::hash('a'), Setup::hash('b'));
        setup.chunk(&a, json!([entry("same"), entry("same")]));
        setup.write_manifest(&[a], 0);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        let before = ids(&projection);

        // Different values with the same revision identity and multiple possible
        // alignments must not be assigned by ordinal.
        let mut first = entry("same");
        first["content"] = "new-a".into();
        let mut second = entry("same");
        second["content"] = "new-b".into();
        setup.chunk(&b, json!([first, second]));
        setup.write_manifest(&[b], 0);
        let current_path = setup.session().join("CURRENT");
        let mut current: Value = serde_json::from_slice(&std::fs::read(&current_path).unwrap()).unwrap();
        current["manifest_sha256"] = "two".into();
        std::fs::write(current_path, current.to_string()).unwrap();
        assert!(!projection.read(&setup.session(), &HashSet::new()));
        assert!(projection.stale());
        assert_eq!(ids(&projection), before, "the last good state was not retained");
    }

    #[test]
    fn a_whole_history_revision_preserves_every_distinct_occurrence() {
        let setup = Setup::new();
        let hash = Setup::hash('a');
        let entries: Vec<Value> = (0..2_000)
            .map(|at| {
                json!({"type": "message", "id": format!("entry-{at}"), "sessionId": "child",
                    "createdAt": at, "updatedAt": 0})
            })
            .collect();
        setup.chunk(&hash, json!(entries));
        setup.write_manifest(&[hash], 0);
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        let slots: Vec<u64> = projection.state().iter().map(|slot| slot.id).collect();

        let revised: Vec<Value> = (0..2_000)
            .map(|at| {
                json!({"type": "message", "id": format!("entry-{at}"), "sessionId": "child",
                    "createdAt": at, "updatedAt": 1})
            })
            .collect();
        setup.append(&[json!({"type": "projection_delta", "sequence": 1, "payload": {"delta": [
            {"op": "set_history_entries", "entries": revised}
        ]}})]);
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.state().iter().map(|slot| slot.id).collect::<Vec<_>>(), slots);
        assert_eq!(projection.state().len(), 2_000);
        assert!(projection.state().iter().all(|slot| slot.value["updatedAt"] == 1));
    }

    #[test]
    fn a_large_partial_journal_record_is_retained_then_applied_once() {
        use std::io::Write;

        let setup = Setup::new();
        setup.append(&[record(1, entry("one"))]);
        let mut large = entry("two");
        large["content"] = json!("x".repeat(20_000));
        let complete = record(2, large).to_string() + "\n";
        let split = 10_000;
        let journal = setup.session().join("journal/0000000000000001.jsonl");
        std::fs::File::options().append(true).open(&journal).unwrap().write_all(&complete.as_bytes()[..split]).unwrap();
        let mut projection = Projection::default();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["one"]);
        assert_eq!(projection.cursor.partial.len(), split);
        let offset = projection.cursor.offset;
        let revision = projection.revision();

        assert!(projection.read(&setup.session(), &HashSet::new()), "an incomplete tail is not poison");
        assert_eq!(projection.revision(), revision);
        assert_eq!(projection.cursor.offset, offset);
        assert_eq!(projection.cursor.partial.len(), split, "partial bytes were not retained");

        std::fs::File::options().append(true).open(&journal).unwrap().write_all(&complete.as_bytes()[split..]).unwrap();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(ids(&projection), ["one", "two"]);
        assert!(projection.cursor.partial.is_empty());
        assert_eq!(projection.cursor.offset, std::fs::metadata(journal).unwrap().len());
        let revision = projection.revision();
        assert!(projection.read(&setup.session(), &HashSet::new()));
        assert_eq!(projection.revision(), revision, "a completed record was replayed");
        assert_eq!(ids(&projection), ["one", "two"]);
    }

    #[cfg(unix)]
    #[test]
    fn special_files_are_rejected_instead_of_read_without_bound() {
        let setup = Setup::new();
        std::fs::remove_file(setup.session().join("CURRENT")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", setup.session().join("CURRENT")).unwrap();
        assert!(read_json(&setup.session().join("CURRENT")).is_none());
    }
}
