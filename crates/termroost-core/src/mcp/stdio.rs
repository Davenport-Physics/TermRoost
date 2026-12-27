//! The MCP server agents start: JSON-RPC 2.0, one message per line on
//! standard input and output, as the 2025-11-25 revision of MCP has it
//! (newer clients fall back to it when it doesn't answer their
//! `server/discover`). It offers tools only, and passes each call on to
//! the app.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};

use super::guidance::{self, Guidance};
use super::tools::{self, ParseError};
use super::{Tool, ToolResult, call_app};

/// The protocol revisions it speaks, newest first. The tools look the same
/// in all of them.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Serves MCP on standard input and output until input ends (the agent
/// is done, or gone), passing tool calls to the app of `data_dir`. Returns
/// the exit code.
pub fn serve_stdio(data_dir: Option<PathBuf>) -> i32 {
    // On a remote host, in one of Terminal Rooster's terminals: the helper
    // that serves the connection takes the calls, for the app.
    let data_dir = std::env::var_os(super::DIR_ENV).filter(|dir| !dir.is_empty()).map(PathBuf::from).or(data_dir);
    // Out of the folder it was started in, which may be a worktree it is
    // asked to remove: Windows cannot delete a folder a process works in.
    if let Err(e) = std::env::set_current_dir(std::env::temp_dir()) {
        tracing::warn!(error = %e, "could not leave the folder it was started in");
    }
    tracing::info!(data_dir = ?data_dir, "MCP server started");
    let out = Arc::new(Mutex::new(io::stdout()));
    let data_dir = Arc::new(data_dir);
    let ancestors: Arc<OnceLock<Vec<u32>>> = Arc::new(OnceLock::new());
    // Asked of the app once, when the agent first needs it.
    let mut told = None;
    let mut guidance = || {
        *told.get_or_insert_with(|| {
            let said = call_app((*data_dir).as_deref(), Tool::Guidance, Vec::new(), Some(guidance::WAIT));
            let guidance = Guidance::of_answer(&said);
            tracing::info!(?guidance, "agent told");
            guidance
        })
    };
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match answer(&line, &mut guidance) {
            Answer::Now(Some(reply)) => send(&out, &reply),
            Answer::Now(None) => {}
            // Calls run beside each other, and may take a while; meanwhile
            // the agent may ask other things.
            Answer::Call(id, tool) => {
                let (out, data_dir, ancestors) = (out.clone(), data_dir.clone(), ancestors.clone());
                std::thread::spawn(move || {
                    let ancestors = ancestors.get_or_init(|| crate::detect::ancestors(std::process::id())).clone();
                    let result = call_app((*data_dir).as_deref(), tool, ancestors, None);
                    send(&out, &tool_result(id, &result));
                });
            }
        }
    }
    // Calls still waiting for the app end with the process: nobody is
    // left to read their answers.
    tracing::info!("MCP server done");
    0
}

/// Writes one message, on a line of its own.
fn send(out: &Mutex<io::Stdout>, msg: &Value) {
    let mut line = msg.to_string();
    line.push('\n');
    let mut out = out.lock().unwrap();
    if let Err(e) = out.write_all(line.as_bytes()).and_then(|()| out.flush()) {
        tracing::warn!(error = %e, "could not answer the agent");
    }
}

#[derive(Debug, PartialEq)]
enum Answer {
    /// Say this now, or nothing (to a notification).
    Now(Option<Value>),
    /// Make this call in the app, then answer request `id` with the result.
    Call(Value, Tool),
}

/// What to do about one line from the agent. `guidance`: what to tell it
/// about Terminal Rooster.
fn answer(line: &str, guidance: &mut impl FnMut() -> Guidance) -> Answer {
    // Some writers (.NET's) start the stream with a byte order mark.
    let msg: Value = match serde_json::from_str(line.trim_start_matches('\u{feff}')) {
        Ok(msg) => msg,
        Err(e) => return Answer::Now(Some(error(Value::Null, PARSE_ERROR, format!("Parse error: {e}")))),
    };
    // Batches (arrays) are not taken.
    let Some(msg) = msg.as_object() else {
        return Answer::Now(Some(error(Value::Null, INVALID_REQUEST, "Invalid request".to_owned())));
    };
    // A response (it asks nothing back), or a notification such as
    // `notifications/initialized` or `notifications/cancelled`.
    let (Some(method), Some(id)) = (msg.get("method").and_then(Value::as_str), msg.get("id")) else {
        return Answer::Now(None);
    };
    let id = id.clone();
    let params = msg.get("params").and_then(Value::as_object);
    Answer::Now(Some(match method {
        "initialize" => result(id, initialize(params, guidance())),
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({ "tools": guidance().tools() })),
        "tools/call" => {
            let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
                return Answer::Now(Some(error(id, INVALID_PARAMS, "Invalid params: no tool name".to_owned())));
            };
            let no_args = Map::new();
            let args = match params.and_then(|p| p.get("arguments")) {
                None | Some(Value::Null) => &no_args,
                Some(Value::Object(args)) => args,
                Some(_) => {
                    return Answer::Now(Some(tool_result(id, &ToolResult::error("arguments must be an object."))));
                }
            };
            match tools::parse(name, args) {
                Ok(tool) => return Answer::Call(id, tool),
                Err(ParseError::Unknown) => error(id, INVALID_PARAMS, format!("Unknown tool: {name}")),
                // Said to the model, which can call again.
                Err(ParseError::Arguments(why)) => tool_result(id, &ToolResult::error(why)),
            }
        }
        // `server/discover` among them: a newer client takes the error for
        // "use initialize".
        _ => error(id, METHOD_NOT_FOUND, format!("Method not found: {method}")),
    }))
}

fn initialize(params: Option<&Map<String, Value>>, guidance: Guidance) -> Value {
    let asked = params.and_then(|p| p.get("protocolVersion")).and_then(Value::as_str);
    // The one asked for if it is spoken here, else the newest.
    let version = asked.and_then(|v| VERSIONS.into_iter().find(|s| *s == v)).unwrap_or(VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": {
            "name": "terminalrooster",
            "title": "Terminal Rooster",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": guidance.instructions(),
    })
}

fn result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool_result(id: Value, r: &ToolResult) -> Value {
    result(id, json!({ "content": [{ "type": "text", "text": r.text }], "isError": r.is_error }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TabId;

    fn plain(line: &str) -> Answer {
        answer(line, &mut || Guidance::Plain)
    }

    fn now(line: &str) -> Value {
        match plain(line) {
            Answer::Now(Some(v)) => v,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn handshake() {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18",
            "capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#
            .replace('\n', "");
        let reply = now(&init);
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(reply["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(reply["result"]["serverInfo"]["name"], "terminalrooster");

        // A version it doesn't speak gets the newest it does.
        let reply =
            now(r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2031-01-01"}}"#);
        assert_eq!((&reply["id"], &reply["result"]["protocolVersion"]), (&json!("a"), &json!(VERSIONS[0])));

        assert_eq!(plain(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), Answer::Now(None));
        assert_eq!(now(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)["result"], json!({}));
        assert_eq!(now("\u{feff}{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}")["id"], 3);
    }

    #[test]
    fn agents_are_told_as_the_user_chose() {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let mut instructive = || Guidance::Instructive;
        let told = |a: Answer| match a {
            Answer::Now(Some(v)) => v,
            other => panic!("{other:?}"),
        };
        let reply = told(answer(init, &mut instructive));
        assert_eq!(reply["result"]["instructions"], Guidance::Instructive.instructions());
        let reply = told(answer(list, &mut instructive));
        assert_eq!(reply["result"]["tools"], Guidance::Instructive.tools());
        assert_eq!(now(init)["result"]["instructions"], Guidance::Plain.instructions());
        // No one but the server asks the app which.
        let reply = now(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"guidance"}}"#);
        assert_eq!(reply["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn newer_clients_are_told_to_use_initialize() {
        let reply = now(r#"{"jsonrpc":"2.0","id":0,"method":"server/discover","params":{}}"#);
        assert_eq!(reply["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn tools_are_listed_and_called() {
        let reply = now(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#);
        assert_eq!(reply["result"]["tools"].as_array().map(Vec::len), Some(13));
        assert_eq!(
            plain(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"close_session","arguments":{"session":9}}}"#
            ),
            Answer::Call(json!(4), Tool::CloseSession { session: TabId(9) })
        );
        assert_eq!(
            plain(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_sessions"}}"#),
            Answer::Call(json!(5), Tool::ListSessions)
        );
        assert_eq!(
            plain(
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"add_task","arguments":{"title":"Fix the build"}}}"#
            ),
            Answer::Call(json!(6), Tool::AddTask { title: "Fix the build".into(), project: None })
        );
    }

    #[test]
    fn wrong_calls() {
        // Wrong arguments: told to the model.
        let reply =
            now(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"close_session","arguments":{}}}"#);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["content"][0]["text"], "session must be given.");
        // No such tool, or no such method: protocol errors.
        let reply = now(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"format_disk"}}"#);
        assert_eq!(
            (&reply["error"]["code"], &reply["error"]["message"]),
            (&json!(INVALID_PARAMS), &json!("Unknown tool: format_disk"))
        );
        assert_eq!(now(r#"{"jsonrpc":"2.0","id":8,"method":"resources/list"}"#)["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(now("{not json")["error"]["code"], PARSE_ERROR);
        assert_eq!(now(r#"[{"jsonrpc":"2.0","id":9,"method":"ping"}]"#)["error"]["code"], INVALID_REQUEST);
        // A response to nothing it asked.
        assert_eq!(plain(r#"{"jsonrpc":"2.0","id":10,"result":{}}"#), Answer::Now(None));
    }

    #[test]
    fn results_are_text() {
        let reply = tool_result(json!(1), &ToolResult::error("no"));
        assert_eq!(
            reply,
            json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"no"}],"isError":true}})
        );
        assert!(!reply.to_string().contains('\n'), "one line per message");
    }
}
