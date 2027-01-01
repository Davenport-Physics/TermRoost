//! What a sub-agent's transcript says it did, one JSON entry per line.
//!
//! The entries are Claude Code's own and change between its versions (these
//! are 2.1.354's). An entry that isn't understood is left out.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::names::Names;
use crate::subagents::parse_time_ms;

/// The most lines shown of a command, or of each side of an edit.
pub(super) const MAX_BODY: usize = 8;
/// The most lines shown of what a tool answered: its first ones and its
/// last ones (a build says how it went at the end).
const ANSWER_HEAD: usize = 3;
const ANSWER_TAIL: usize = 5;
/// The most lines shown of what a sub-agent was told: the prompt can be long.
const MAX_TOLD: usize = 12;
/// Longer lines are cut.
const MAX_LINE: usize = 400;

/// One thing a sub-agent did, or was told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    /// When, in milliseconds since the epoch.
    pub at: i64,
    pub item: Item,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Item {
    /// Its task, or a later message from the agent that started it.
    Told(Vec<Line>),
    Said(String),
    /// What it hands back at the end.
    Report(String),
    Called {
        call: String,
        tool: String,
        /// What the call is about, on one line: a description, a file.
        about: String,
        body: Vec<Line>,
    },
    Answered {
        call: String,
        /// The tool and what the call was about, for an answer that comes
        /// after other things.
        to: String,
        lines: Vec<Line>,
        failed: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    Plain(String),
    Added(String),
    Removed(String),
    /// This many lines are left out here.
    LeftOut(usize),
}

/// Reads the entries of one transcript, in order.
#[derive(Default)]
pub(super) struct Reader {
    /// The calls made so far: their tool, and what they were about.
    calls: HashMap<String, (String, String)>,
}

impl Reader {
    /// Adds what `line` of the transcript says to `out`.
    pub fn read(&mut self, line: &str, names: &Names, out: &mut Vec<Entry>) {
        let Some(entry) = parse(line) else { return };
        let at = entry["timestamp"].as_str().and_then(parse_time_ms).unwrap_or_default();
        let content = &entry["message"]["content"];
        let mut add = |item| out.push(Entry { at, item });
        if entry["type"] == "assistant" {
            for part in content.as_array().into_iter().flatten() {
                if let Some(item) = self.done(part, names) {
                    add(item);
                }
            }
            return;
        }
        if let Some(text) = message(&entry) {
            return add(Item::Told(told(text)));
        }
        // What Claude Code tells the model by itself (reminders, a skill's text).
        let by_itself = entry["isMeta"] == true;
        match content {
            Value::String(text) if !by_itself => add(Item::Told(told(text))),
            Value::Array(parts) => {
                for part in parts {
                    match part["type"].as_str() {
                        Some("tool_result") => {
                            if let Some(item) = self.answered(part) {
                                add(item);
                            }
                        }
                        Some("text") if !by_itself => {
                            add(Item::Told(told(part["text"].as_str().unwrap_or_default())));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// A part of what the sub-agent wrote: text, or a tool call.
    fn done(&mut self, part: &Value, names: &Names) -> Option<Item> {
        match part["type"].as_str()? {
            "text" => {
                let text = clean(part["text"].as_str()?);
                let text = text.trim();
                (!text.is_empty()).then(|| Item::Said(text.to_owned()))
            }
            "tool_use" => {
                let name = part["name"].as_str()?;
                let input = &part["input"];
                let call = part["id"].as_str().unwrap_or_default().to_owned();
                if name == HANDBACK {
                    self.calls.insert(call, (name.to_owned(), String::new()));
                    return Some(Item::Report(clean(input["message"].as_str()?).trim().to_owned()));
                }
                let (about, body) = about(name, input, names);
                let tool = tool_label(name);
                self.calls.insert(call.clone(), (name.to_owned(), about.clone()));
                Some(Item::Called { call, tool, about, body })
            }
            _ => None,
        }
    }

    fn answered(&self, part: &Value) -> Option<Item> {
        let call = part["tool_use_id"].as_str()?.to_owned();
        let (tool, about) = self.calls.get(&call)?;
        let failed = part["is_error"] == true;
        let text = clean(&text_of(&part["content"]));
        let lines = match tool.as_str() {
            HANDBACK => return None,
            // The call shows the change.
            "Edit" | "Write" | "NotebookEdit" if !failed => return None,
            // What it looked at is in the files.
            "Read" | "Grep" | "Glob" if !failed => {
                let n = text.lines().filter(|l| !l.trim().is_empty()).count();
                vec![Line::Plain(counted(n, "line"))]
            }
            _ => excerpt(&text),
        };
        let to = [tool_label(tool).as_str(), about.as_str()].join(" ").trim().to_owned();
        Some(Item::Answered { call, to, lines, failed })
    }
}

/// The tool a sub-agent hands its report over with.
const HANDBACK: &str = "SubagentHandback";

/// The entry on `line`, if it is something said or done.
fn parse(line: &str) -> Option<Value> {
    // Most of a transcript: copies of what was sent to the model.
    if line.starts_with(r#"{"type":"api-request"#) {
        return None;
    }
    if ![r#""type":"assistant""#, r#""type":"user""#, QUEUED].iter().any(|kind| line.contains(kind)) {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    matches!(entry["type"].as_str(), Some("assistant" | "user" | "attachment")).then_some(entry)
}

/// In an entry for a message that came while the sub-agent worked.
const QUEUED: &str = r#""queued_command""#;

/// What the agent that started the sub-agent tells it later: while it
/// works, or to start it again. Claude Code puts words of its own around
/// the latter.
fn message(entry: &Value) -> Option<&str> {
    let queued = &entry["attachment"];
    if queued["origin"]["kind"] == "coordinator" {
        return queued["prompt"].as_str();
    }
    if entry["origin"]["kind"] != "coordinator" {
        return None;
    }
    let text = entry["message"]["content"].as_str()?;
    let text = text.strip_prefix("The coordinator sent a message while you were working:\n").unwrap_or(text);
    Some(text.strip_suffix("\n\nAddress this before completing your current task.").unwrap_or(text))
}

/// Whether what `line` of a transcript says was done in the folder of
/// `names`: from there, or by a tool call that names it. Being told of the
/// folder doesn't count: a prompt also names those to keep out of.
pub(super) fn was_there(line: &str, names: &Names) -> bool {
    let Some(entry) = parse(line) else { return false };
    let cwd = entry["cwd"].as_str();
    if cwd.is_some_and(|cwd| names.hold(cwd)) {
        return true;
    }
    entry["type"] == "assistant"
        && entry["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "tool_use")
            .any(|part| names_folder(&part["input"], names, cwd.map(Path::new)))
}

/// Whether a tool call's input names the folder, apart from text it writes
/// or passes on.
pub(super) fn names_folder(input: &Value, names: &Names, cwd: Option<&Path>) -> bool {
    match input {
        Value::String(text) => names.are_in(text, cwd),
        Value::Array(items) => items.iter().any(|v| names_folder(v, names, cwd)),
        Value::Object(fields) => fields
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "content" | "old_string" | "new_string" | "prompt" | "message"))
            .any(|(_, v)| names_folder(v, names, cwd)),
        _ => false,
    }
}

/// What a call of `tool` is about, on one line, and what to show below it.
pub(super) fn about(tool: &str, input: &Value, names: &Names) -> (String, Vec<Line>) {
    let text = |key: &str| input[key].as_str().map(clean).unwrap_or_default();
    let path = |key: &str| one_line(names.within(&text(key)));
    match tool {
        "Bash" | "PowerShell" => {
            let command = text("command");
            (one_line(&text("description")), start(names.run_there(&command), MAX_BODY, Line::Plain))
        }
        "Read" => {
            let from = input["offset"].as_u64().map(|n| format!(":{n}")).unwrap_or_default();
            (path("file_path") + &from, Vec::new())
        }
        "Edit" => {
            let mut change = start(&text("old_string"), MAX_BODY, Line::Removed);
            change.extend(start(&text("new_string"), MAX_BODY, Line::Added));
            (path("file_path"), change)
        }
        "Write" => {
            let lines = counted(text("content").lines().count(), "line");
            (format!("{} ({lines})", path("file_path")), Vec::new())
        }
        "Grep" | "Glob" => {
            let place = path("path");
            let within = if place.is_empty() { place } else { format!(" in {place}") };
            (one_line(&text("pattern")) + &within, Vec::new())
        }
        _ => {
            let said = ["description", "url", "query", "file_path", "path", "skill", "title"];
            let said = said.iter().find(|key| input[**key].is_string());
            let about = match said {
                Some(key) => one_line(names.within(&text(key))),
                None => match input {
                    Value::Object(fields) if fields.is_empty() => String::new(),
                    input => one_line(&clean(&input.to_string())),
                },
            };
            (about, Vec::new())
        }
    }
}

/// `mcp__server__tool` reads "server: tool"; other tools go by their name.
pub(super) fn tool_label(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        Some((server, tool)) => clean(&format!("{server}: {tool}")),
        None => clean(name),
    }
}

/// What a tool answered: text, or parts of which some are.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let texts: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            texts.join("\n")
        }
        _ => String::new(),
    }
}

pub(super) fn told(text: &str) -> Vec<Line> {
    start(clean(text).trim(), MAX_TOLD, Line::Plain)
}

/// The first `max` lines of `text`, and how many more there are.
pub(super) fn start(text: &str, max: usize, line: impl Fn(String) -> Line) -> Vec<Line> {
    let all: Vec<&str> = text.lines().collect();
    // One left out would take the line that says so.
    let shown = if all.len() <= max + 1 { all.len() } else { max };
    let mut out: Vec<Line> = all[..shown].iter().map(|l| line(cut(l))).collect();
    if shown < all.len() {
        out.push(Line::LeftOut(all.len() - shown));
    }
    out
}

/// The first and last lines of `text`, and how many are left out between.
pub(super) fn excerpt(text: &str) -> Vec<Line> {
    let all: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    if all.is_empty() {
        return vec![Line::Plain("no output".to_owned())];
    }
    let plain = |lines: &[&str]| lines.iter().map(|l| Line::Plain(cut(l))).collect::<Vec<_>>();
    if all.len() <= ANSWER_HEAD + ANSWER_TAIL + 1 {
        return plain(&all);
    }
    let mut out = plain(&all[..ANSWER_HEAD]);
    out.push(Line::LeftOut(all.len() - ANSWER_HEAD - ANSWER_TAIL));
    out.extend(plain(&all[all.len() - ANSWER_TAIL..]));
    out
}

pub(super) fn counted(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn cut(line: &str) -> String {
    match line.char_indices().nth(MAX_LINE) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_owned(),
    }
}

pub(super) fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    cut(&words.join(" "))
}

/// `text` without what a terminal would act on: a program's output, and
/// anything a sub-agent read, may hold escape sequences.
pub(super) fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // Where the line being written starts, for what a lone CR writes over.
    let mut line = 0;
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                out.push('\n');
                line = out.len();
            }
            '\t' => out.push_str("    "),
            '\r' => {
                // A progress line drawn over itself shows as it ended.
                if chars.peek().is_some_and(|next| *next != '\n' && *next != '\r') {
                    out.truncate(line);
                }
            }
            '\x1b' => match chars.next() {
                Some('[') => {
                    chars.by_ref().find(|c| ('\x40'..='\x7e').contains(c));
                }
                // A string (a title, a link's address), up to BEL or ESC \.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn names() -> Names {
        Names::new(Path::new(if cfg!(windows) { r"D:\work\app-fix" } else { "/work/app-fix" }))
    }

    /// A path in the worktree, as the platform writes it.
    fn there(rest: &str) -> String {
        if cfg!(windows) {
            format!(r"D:\work\app-fix\{}", rest.replace('/', r"\"))
        } else {
            format!("/work/app-fix/{rest}")
        }
    }

    fn line(kind: &str, content: Value) -> String {
        let cwd = if cfg!(windows) { r"D:\work\app" } else { "/work/app" };
        json!({
            "parentUuid": null, "isSidechain": true, "type": kind, "cwd": cwd,
            "timestamp": "2026-12-21T20:03:08.000Z", "message": {"role": kind, "content": content},
        })
        .to_string()
    }

    fn call(id: &str, tool: &str, input: Value) -> String {
        line("assistant", json!([{"type": "tool_use", "id": id, "name": tool, "input": input}]))
    }

    fn answer(id: &str, content: Value, failed: bool) -> String {
        line("user", json!([{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": failed}]))
    }

    fn read(lines: &[String]) -> Vec<Item> {
        let (mut reader, mut out) = (Reader::default(), Vec::new());
        for l in lines {
            reader.read(l, &names(), &mut out);
        }
        assert!(out.iter().all(|e| e.at == 1_797_883_388_000), "{out:?}");
        out.into_iter().map(|e| e.item).collect()
    }

    fn plain(lines: &[&str]) -> Vec<Line> {
        lines.iter().map(|l| Line::Plain((*l).to_owned())).collect()
    }

    #[test]
    fn a_transcript_reads_as_what_was_done() {
        let meta = json!({"type": "user", "isMeta": true, "message": {"content": "<system-reminder>x"}}).to_string();
        let items = read(&[
            line("user", json!("Fix the login\nand its tests")),
            meta,
            r#"{"type":"api-request","params":{"type":"assistant"}}"#.to_owned(),
            line("assistant", json!([{"type": "thinking", "thinking": ""}])),
            line("assistant", json!([{"type": "text", "text": "Looking at it."}])),
            call("1", "Read", json!({"file_path": there("src/login.rs"), "offset": 20})),
            answer("1", json!("20\tfn a() {}\n21\tfn b() {}\n"), false),
            call("2", "Edit", json!({"file_path": there("src/login.rs"), "old_string": "a", "new_string": "b\nc"})),
            answer("2", json!("The file has been updated."), false),
            call("3", "Bash", json!({"command": "cargo test", "description": "Run the tests"})),
            answer("3", json!([{"type": "text", "text": "\u{1b}[31mfailed\u{1b}[0m"}]), true),
            call("4", "mcp__docs__search", json!({"query": "login"})),
            answer("4", json!(""), false),
            call("5", "SubagentHandback", json!({"message": "Done."})),
            answer("5", json!("delivered"), false),
            "not json, though it says \"type\":\"user\"".to_owned(),
        ]);
        let file = if cfg!(windows) { r"src\login.rs" } else { "src/login.rs" };
        let called = |call: &str, tool: &str, about: &str, body| Item::Called {
            call: call.into(),
            tool: tool.into(),
            about: about.into(),
            body,
        };
        let answered = |call: &str, to: &str, lines: &[&str], failed| Item::Answered {
            call: call.into(),
            to: to.into(),
            lines: plain(lines),
            failed,
        };
        assert_eq!(
            items,
            [
                Item::Told(plain(&["Fix the login", "and its tests"])),
                Item::Said("Looking at it.".into()),
                called("1", "Read", &format!("{file}:20"), vec![]),
                answered("1", &format!("Read {file}:20"), &["2 lines"], false),
                called(
                    "2",
                    "Edit",
                    file,
                    vec![Line::Removed("a".into()), Line::Added("b".into()), Line::Added("c".into())]
                ),
                called("3", "Bash", "Run the tests", plain(&["cargo test"])),
                answered("3", "Bash Run the tests", &["failed"], true),
                called("4", "docs: search", "login", vec![]),
                answered("4", "docs: search login", &["no output"], false),
                Item::Report("Done.".into()),
            ]
        );
    }

    #[test]
    fn later_messages_of_its_agent_show() {
        let time = "2026-12-21T20:03:08Z";
        let queued = |kind: &str| {
            let queued = json!({"type": "queued_command", "prompt": "Mind the tests", "origin": {"kind": kind}});
            json!({"type": "attachment", "timestamp": time, "isMeta": true, "attachment": queued}).to_string()
        };
        let again = "The coordinator sent a message while you were working:\nNow the docs\n\n\
                     Address this before completing your current task.";
        let again = json!({"type": "user", "timestamp": time, "isMeta": true, "origin": {"kind": "coordinator"},
            "message": {"content": again}});
        assert_eq!(
            read(&[queued("coordinator"), queued("task-notification"), again.to_string()]),
            [Item::Told(plain(&["Mind the tests"])), Item::Told(plain(&["Now the docs"]))]
        );
    }

    #[test]
    fn long_answers_keep_their_ends() {
        let text: Vec<String> = (1..=20).map(|n| n.to_string()).collect();
        let short = excerpt(&text[..9].join("\n"));
        assert_eq!(short.len(), 9, "leaving out one line would save none");
        let long = excerpt(&text.join("\n"));
        let mut want = plain(&["1", "2", "3"]);
        want.push(Line::LeftOut(12));
        want.extend(plain(&["16", "17", "18", "19", "20"]));
        assert_eq!(long, want);
        assert_eq!(start(&text.join("\n"), 2, Line::Plain), [&plain(&["1", "2"])[..], &[Line::LeftOut(18)]].concat());
        assert_eq!(cut(&"é".repeat(MAX_LINE + 1)), "é".repeat(MAX_LINE) + "…");
    }

    #[test]
    fn nothing_a_terminal_acts_on_is_left() {
        assert_eq!(clean("\x1b[1;32mok\x1b[0m\tdone\x07"), "ok    done");
        // The clipboard, a title, a link.
        assert_eq!(clean("a\x1b]52;c;aGk=\x07b\x1b]0;t\x1b\\c\x1b]8;;http://x\x1b\\d"), "abcd");
        assert_eq!(clean("10%\r50%\r100%\r\nnext\r\n"), "100%\nnext\n");
        assert_eq!(clean("\u{9b}31mred\x1b"), "31mred");
    }

    #[test]
    fn being_there_takes_more_than_being_told_of_it() {
        let names = names();
        let there_is = |l: String| was_there(&l, &names);
        assert!(!there_is(line("user", json!(format!("Keep out of {}", there(""))))));
        assert!(!there_is(call("1", "Bash", json!({"command": "ls"}))));
        assert!(!there_is(call("1", "Write", json!({"file_path": "x.md", "content": there("src")}))));
        assert!(!there_is(call("1", "Agent", json!({"prompt": there("src")}))));
        assert!(there_is(call("1", "Read", json!({"file_path": there("src/a.rs")}))));
        assert!(there_is(call("1", "Bash", json!({"command": "cd ../app-fix && cargo build"}))));
        // Started there.
        let started = json!({"type": "user", "cwd": there("src"), "message": {"content": "Go"}});
        assert!(there_is(started.to_string()));
    }
}
