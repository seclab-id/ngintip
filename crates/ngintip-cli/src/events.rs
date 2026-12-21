//! Where the engine's events go when there is no window.
//!
//! The window forwards every event to its webview and lets the UI decide what to show.
//! A terminal has no such luxury: the useful ones are flows (what went through) and log
//! lines (what the proxy thought about it), and the rest describe UI state that nothing
//! here can paint.

use std::io::Write;

use ngintip_core::proxy::{self, FLOW_EVENT};
use serde_json::Value;

/// Drops everything. For subcommands that print their own answer and would only be
/// talked over by a running commentary.
pub struct Quiet;

impl proxy::Events for Quiet {
    fn emit_json(&self, _event: &str, _payload: Value) {}
}

/// One line per flow on stderr, so `ngintip proxy` shows traffic as it happens.
///
/// stderr, never stdout, and that is not a style choice: `ngintip mcp --stdio` puts
/// JSON-RPC on stdout, and a single stray line there corrupts the protocol for the
/// client reading it. Writing progress to stderr everywhere means no subcommand can
/// acquire that bug by being wired up differently from the others.
///
/// Log lines are deliberately NOT handled here. `Ctx::log` already echoes every one of
/// them to stderr itself, so printing them again from the event would show each twice.
pub struct Console {
    /// Print a line per flow. Off for `--quiet` and for the MCP server, where the traffic
    /// is the agent's and a running commentary is noise.
    pub flows: bool,
}

impl proxy::Events for Console {
    fn emit_json(&self, event: &str, payload: Value) {
        if event != FLOW_EVENT || !self.flows {
            return;
        }
        if let Some(line) = flow_line(&payload) {
            // A closed or full stderr is not worth failing a capture over.
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    }
}

/// `200 GET https://example.com/path  1.2 KB  38ms`
///
/// Returns `None` for the events that are not a finished exchange. A streaming response
/// is emitted as a preview and emitted again when it ends, and an in-flight request is
/// emitted before it has an answer: printing those would show the same request two or
/// three times, each line looking like a separate hit.
fn flow_line(v: &Value) -> Option<String> {
    let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    if flag("streaming") || flag("pending") {
        return None;
    }
    let method = v.get("method").and_then(Value::as_str)?;
    let scheme = v.get("scheme").and_then(Value::as_str)?;
    let host = v.get("host").and_then(Value::as_str)?;
    let path = v.get("path").and_then(Value::as_str).unwrap_or("/");
    // 0 is how the engine says the upstream request failed, so it is not a status and
    // must not be printed as one. The reason is in `error` when there is one.
    let status = v.get("status").and_then(Value::as_u64).unwrap_or(0);
    let mut out = if status == 0 {
        format!("  - {method} {scheme}://{host}{path}")
    } else {
        format!("{status:>3} {method} {scheme}://{host}{path}")
    };
    if let Some(n) = v.get("length").and_then(Value::as_u64).filter(|n| *n > 0) {
        out.push_str(&format!("  {}", human_bytes(n)));
    }
    if let Some(ms) = v.get("durationMs").and_then(Value::as_u64) {
        out.push_str(&format!("  {ms}ms"));
    }
    if let Some(err) = v.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        out.push_str(&format!("  ({err})"));
    }
    Some(out)
}

/// Sizes come from the engine's formatter, not a second one here.
///
/// The save summary this binary prints (`124.0 KB -> 12.5 KB`) is built there, so a
/// local copy meant one tool printing two different units for the same thing in the same
/// run, and drifting further every time either was touched.
pub fn human_bytes(n: u64) -> String {
    ngintip_core::session::human_size(n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn flow(extra: Value) -> Value {
        let mut base = json!({
            "method": "GET", "scheme": "https", "host": "example.com", "path": "/a",
            "status": 200, "length": 2048, "durationMs": 38
        });
        for (k, val) in extra.as_object().unwrap() {
            base[k] = val.clone();
        }
        base
    }

    #[test]
    fn a_failed_exchange_is_shown_as_incomplete_rather_than_a_zero_status() {
        // The engine writes status 0 when the upstream request never completed. `  0 GET`
        // would read as a real response whose code happened to be zero.
        let line = flow_line(&flow(json!({ "status": 0, "error": "connection refused" }))).unwrap();
        assert!(line.starts_with("  - GET"), "{line}");
        assert!(line.ends_with("(connection refused)"), "{line}");
        assert!(!line.contains("  0 "), "a failure must not become a status: {line}");
    }

    #[test]
    fn a_flow_line_carries_status_method_url_size_and_time() {
        let line = flow_line(&flow(json!({ "method": "POST" }))).unwrap();
        assert_eq!(line, "200 POST https://example.com/a  2.0 KB  38ms");
    }

    #[test]
    fn a_preview_is_not_printed_so_one_request_is_not_three_lines() {
        // A streaming response is emitted once as a preview and again when it finishes;
        // an in-flight request is emitted before it has an answer at all.
        assert!(flow_line(&flow(json!({ "streaming": true }))).is_none());
        assert!(flow_line(&flow(json!({ "pending": true }))).is_none());
        // ...and the final emission of the same request still prints.
        assert!(flow_line(&flow(json!({ "streaming": false, "pending": false }))).is_some());
    }

    #[test]
    fn a_flow_missing_the_fields_that_name_it_is_not_a_line() {
        // The summary is the engine's shape, not ours. Inventing a placeholder host would
        // put a line on screen that matches nothing the operator can look up.
        let mut no_host = flow(json!({}));
        no_host.as_object_mut().unwrap().remove("host");
        assert!(flow_line(&no_host).is_none());
    }

    // `Quiet` has no unit test on purpose. One would call `emit_json` and assert nothing,
    // because a unit test cannot see the process's stdout, so it would pass just as
    // happily if `Quiet` printed there. The property that matters -- stdout carries
    // JSON-RPC and nothing else -- is pinned in tests/mcp.rs, which parses every line the
    // process writes to stdout and fails on anything that is not a message.

    #[test]
    fn sizes_are_shown_in_the_same_unit_the_rest_of_the_tool_uses() {
        // Pins the delegation rather than the arithmetic: if this ever grows its own
        // implementation again, these stop matching what the save summary prints.
        for n in [512u64, 1024, 1536, 5 * 1024 * 1024, 3 * 1024 * 1024 * 1024] {
            assert_eq!(human_bytes(n), ngintip_core::session::human_size(n as usize));
        }
        assert_eq!(human_bytes(1536), "1.5 KB");
    }
}
