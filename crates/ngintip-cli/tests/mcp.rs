//! `ngintip mcp`, over both transports.

mod harness;
use harness::*;
use serde_json::json;

#[test]
fn stdio_answers_initialize_and_lists_the_same_tools_the_app_serves() {
    let dir = Dir::new("rpc");
    let answers = stdio_rpc(
        &dir,
        &[],
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ],
    );
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0]["id"], 1);
    assert!(answers[0]["result"]["protocolVersion"].is_string(), "{}", answers[0]);

    let tools = answers[1]["result"]["tools"].as_array().expect("no tool list");
    assert!(tools.len() > 25, "only {} tools; the catalogue did not load", tools.len());
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in ["history_search", "repeater_send", "scope_get", "proxy_status"] {
        assert!(names.contains(&expected), "{expected} missing from {names:?}");
    }
}

#[test]
fn stdout_carries_json_and_nothing_else() {
    // The contract of this transport. One stray line of human-readable text on stdout
    // and the client's parser gives up on the stream, so everything that wants to be
    // read by a person goes to stderr. `stdio_rpc` parses every non-empty stdout line,
    // which is the assertion; this test exists to say so out loud and to check that the
    // chatter a person needs is still produced, on the other stream.
    let dir = Dir::new("streams");
    let p = make_project(&dir, "x");
    let answers = stdio_rpc(
        &dir,
        &["--project", p.to_str().unwrap()],
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#],
    );
    assert_eq!(answers.len(), 1);
}

#[test]
fn a_tool_call_runs_against_the_project_it_was_given() {
    let dir = Dir::new("call");
    let p = make_project(&dir, "empty");
    let answers = stdio_rpc(
        &dir,
        &["--project", p.to_str().unwrap()],
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"history_list","arguments":{}}}"#],
    );
    let text = answers[0]["result"]["content"][0]["text"].as_str().expect("no content: {answers:?}");
    let parsed: serde_json::Value = serde_json::from_str(text).expect("the tool did not answer JSON");
    assert_eq!(parsed["flows"].as_array().map(|a| a.len()), Some(0), "a new project had flows: {parsed}");
}

#[test]
fn a_malformed_line_is_answered_and_the_session_carries_on() {
    // A client that sends one bad frame must not take the server down with it: the next
    // message still gets its answer.
    let dir = Dir::new("bad-json");
    let answers = stdio_rpc(
        &dir,
        &[],
        &["{ this is not json", r#"{"jsonrpc":"2.0","id":7,"method":"initialize"}"#],
    );
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0]["error"]["code"], json!(-32700), "{}", answers[0]);
    assert_eq!(answers[1]["id"], 7, "the server stopped answering after a bad frame");
}

#[test]
fn a_notification_gets_no_answer_because_json_rpc_says_so() {
    // No id means nothing is waiting for a reply. Answering anyway puts a frame on the
    // stream the client never asked for and is not reading a response for.
    let dir = Dir::new("notify");
    let answers = stdio_rpc(
        &dir,
        &[],
        &[
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
        ],
    );
    assert_eq!(answers.len(), 1, "a notification was answered: {answers:?}");
    assert_eq!(answers[0]["id"], 1);
}

#[test]
fn an_unknown_method_is_an_error_not_a_silence() {
    let dir = Dir::new("unknown");
    let answers = stdio_rpc(&dir, &[], &[r#"{"jsonrpc":"2.0","id":1,"method":"nope/nope"}"#]);
    assert_eq!(answers.len(), 1);
    assert!(answers[0]["error"].is_object(), "{}", answers[0]);
}

#[test]
fn the_python_a_project_carries_is_held_unless_the_run_was_told_to_allow_it() {
    // The consent decision, in the one place a terminal can make it. The window stops and
    // asks; a terminal has nobody to ask, so the default has to be the safe one.
    //
    // Run against a project that really does carry an enabled script. An earlier version
    // of this test used an empty project and passed with the policy forced to `Allow`,
    // because a project with nothing to start reports the same thing either way.
    let dir = Dir::new("ext");
    let p = scripted_project(&dir, "scripted");

    let held = run_mcp_status(&dir, &p, &[]);
    assert!(held.said().contains("not started"), "a held project did not say so:\n{}", held.said());
    assert!(
        held.said().contains("--allow-extensions"),
        "it held the script without saying how to allow it:\n{}",
        held.said(),
    );

    let allowed = run_mcp_status(&dir, &p, &["--allow-extensions"]);
    assert!(
        allowed.said().contains("running 1 extension script"),
        "--allow-extensions did not start it:\n{}",
        allowed.said(),
    );
    assert!(!allowed.said().contains("not started"), "it was allowed and held at once:\n{}", allowed.said());
}

#[test]
fn http_refuses_the_request_a_browser_page_would_make() {
    // The guard the app's endpoint got in 0.5.0, reached through the CLI's transport,
    // because it is the same server. The request is the one from the report: another
    // site's Origin and a content type that skips the preflight, so nothing warns the
    // page off and nothing is asked of it.
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let dir = Dir::new("origin");
    let running = spawn_until(&dir, &["mcp", "--port", "0"], "MCP on http");
    let port = running.port();

    let ask = |headers: &str| -> String {
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("could not reach the MCP server");
        s.set_read_timeout(Some(std::time::Duration::from_secs(15))).unwrap();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
        .unwrap();
        s.flush().unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    };

    let hostile = ask("Origin: https://evil.example\r\nContent-Type: text/plain\r\n");
    assert!(hostile.starts_with("HTTP/1.1 403"), "a browser page was served: {}", &hostile[..hostile.len().min(200)]);
    assert!(!hostile.contains("history_search"), "the tool catalogue leaked to a page: {hostile}");
    assert!(
        !hostile.to_ascii_lowercase().contains("access-control-allow-origin"),
        "a refusal still handed out CORS headers: {hostile}",
    );

    // A real MCP client is not a browser and sends no Origin at all, so it is unaffected.
    let genuine = ask("Content-Type: application/json\r\n");
    assert!(genuine.starts_with("HTTP/1.1 200"), "a local client was refused: {}", &genuine[..genuine.len().min(200)]);
    assert!(genuine.contains("history_search"), "the catalogue did not reach a local client");

    running.kill();
}

/// A session that only reads must not report capture. The exit line counted the store's
/// flows rather than this run's, so `ngintip mcp --stdio --project p.ngintip` over a
/// project with 25 flows in it exited with "25 flow(s) captured, not saved": the one
/// sentence most likely to make an operator think the tool had just thrown their
/// engagement away, about flows sitting safely in the file they named.
///
/// Unix only, and the gate is about the HARNESS rather than the behaviour. The fixture
/// has to be a project with flows that were really captured and really saved, which means
/// stopping the proxy the way Ctrl-C does; `interrupt` can only do that on unix (see its
/// comment). The product side is fine on Windows: `tokio::signal::ctrl_c()` handles the
/// console control event, so a person pressing Ctrl-C there gets the same save. What
/// Windows loses is this check, not the fix, and the Origin and stdio tests above still
/// run there. Caught by the `engine + cli (windows-latest)` job on its first ever run.
#[cfg(unix)]
#[test]
fn a_read_only_session_does_not_claim_it_captured_anything() {
    let dir = Dir::new("mcp-readonly");
    let p = make_project(&dir, "already-recorded");

    // Put real flows in the file, through the proxy, the way they get there.
    let origin = origin_server("hello from the origin");
    let running = spawn_until(&dir, &["proxy", "--port", "0", "--quiet", "--project", p.to_str().unwrap()], "proxy on");
    let port = running.port();
    for i in 0..3 {
        through_proxy(port, &format!("http://127.0.0.1:{origin}/recorded/{i}"));
    }
    interrupt(running).ok();
    assert!(
        run(&dir, &["project", "info", p.to_str().unwrap()]).stdout.contains("flows            3"),
        "the project did not end up with flows, so this test proves nothing",
    );

    // Now read it, and only read it.
    let mut child = std::process::Command::new(BIN)
        .arg("--data-dir")
        .arg(&dir.0)
        .args(["mcp", "--stdio", "--project", p.to_str().unwrap()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("could not start the binary");
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().expect("no stdin");
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize"}}"#).unwrap();
    }
    let out = child.wait_with_output().expect("the process never ended");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();

    assert!(!said.contains("captured"), "a read-only session talked about capture:\n{said}");
    assert!(!said.contains("not saved"), "a read-only session said something was not saved:\n{said}");
    // And the project is still intact, since it said nothing about writing either.
    assert!(
        run(&dir, &["project", "info", p.to_str().unwrap()]).stdout.contains("flows            3"),
        "reading the project changed it",
    );
}
