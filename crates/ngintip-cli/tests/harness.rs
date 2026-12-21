//! Shared scaffolding for the integration tests: run the real binary, in a data
//! directory of its own.
//!
//! Every test passes `--data-dir`. Without it the binary would use the directory the
//! desktop app uses, so a test run would create working copies next to, and sweep,
//! whatever the person running the tests has open. A test suite must not be able to
//! delete the unsaved work of whoever runs it.

#![allow(dead_code)] // each integration test binary uses a different part of this

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_ngintip");

/// A temporary data directory, removed when the test ends.
pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ngintip-cli-it-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0),
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("could not create the test directory");
        Dir(p)
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Output {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> &Self {
        assert_eq!(self.status, Some(0), "expected success\nstdout: {}\nstderr: {}", self.stdout, self.stderr);
        self
    }

    pub fn failed(&self) -> &Self {
        assert_ne!(self.status, Some(0), "expected failure\nstdout: {}\nstderr: {}", self.stdout, self.stderr);
        self
    }

    /// Everything the command said, whichever stream it said it on. Which stream a
    /// message lands on is asserted separately, where that is the point.
    pub fn said(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Run the binary to completion.
pub fn run(dir: &Dir, args: &[&str]) -> Output {
    let out = Command::new(BIN)
        .arg("--data-dir")
        .arg(&dir.0)
        .args(args)
        .output()
        .expect("could not run the binary");
    Output {
        status: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// A started process a test is still talking to.
pub struct Running {
    child: Child,
    err: BufReader<std::process::ChildStderr>,
    /// The line [`spawn_until`] was waiting for.
    pub matched: String,
    /// Everything printed up to and including `matched`.
    ///
    /// Kept rather than discarded because some of it is the behaviour under test: the
    /// exposure warning is printed before the proxy is listening, so a harness that read
    /// up to the ready line and threw the rest away would make that test pass by
    /// never seeing the warning it was looking for.
    prelude: String,
}

/// Start the binary and wait until it prints `ready` on stderr, so a test never races
/// a port that is not bound yet.
pub fn spawn_until(dir: &Dir, args: &[&str], ready: &str) -> Running {
    let mut child = Command::new(BIN)
        .arg("--data-dir")
        .arg(&dir.0)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("could not start the binary");
    let mut err = BufReader::new(child.stderr.take().expect("no stderr"));
    let mut seen = String::new();
    loop {
        let mut line = String::new();
        if err.read_line(&mut line).unwrap_or(0) == 0 {
            let _ = child.kill();
            panic!("the process ended before printing {ready:?}. It said:\n{seen}");
        }
        seen.push_str(&line);
        if line.contains(ready) {
            return Running { child, err, matched: line, prelude: seen };
        }
    }
}

impl Running {
    /// The port a `--port 0` run actually bound, from the line it printed about itself.
    pub fn port(&self) -> u16 {
        port_from(&self.matched)
    }

    pub fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Ask the process to stop the way Ctrl-C does, then collect what it said.
///
/// Unix only: `Child::kill` sends SIGKILL, which skips every shutdown path, and the
/// save-on-exit behaviour is exactly what needs testing. On Windows the equivalent is a
/// console control event, which cannot be sent to another process group from here.
#[cfg(unix)]
pub fn interrupt(running: Running) -> Output {
    let Running { mut child, mut err, prelude, .. } = running;
    let pid = child.id() as i32;

    // Signalled more than once, with a deadline, and the reason is worth writing down
    // because it cost 49 minutes of a background run to find.
    //
    // `spawn_until` returns on the FIRST startup line, which the proxy prints before it
    // reaches the `select!` that waits on `ctrl_c()`. Tokio installs the handler with the
    // runtime, so an early SIGINT does not kill the process, but it does not replay
    // signals to a receiver created afterwards either: a signal landing in that window is
    // swallowed outright. The proxy then waits for a Ctrl-C that already happened, this
    // function blocks in `wait()`, and `cargo test` hangs forever instead of failing.
    // Confirmed on the stuck process: one more SIGINT and it exited immediately, so the
    // shutdown path itself is fine.
    //
    // A second signal is enough because by then the runtime has long been listening. The
    // deadline is the part that matters most: whatever goes wrong here from now on, the
    // suite reports it rather than stopping.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut signals = 0u32;
    let status = 'stopped: loop {
        // SAFETY: a plain signal to a pid this process owns and has not yet reaped.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
        signals += 1;

        let give_it = Instant::now() + Duration::from_secs(2);
        while Instant::now() < give_it {
            if let Some(status) = child.try_wait().expect("could not check on the process") {
                break 'stopped status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process ignored {signals} SIGINT(s) over 30s and had to be killed");
        }
    };
    let mut stderr = prelude;
    let _ = err.read_to_string(&mut stderr);
    let mut stdout = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut stdout);
    }
    Output { status: status.code(), stdout, stderr }
}

/// A throwaway HTTP origin server, so the proxy has somewhere real to forward to.
///
/// Answers anything with the same short response and then closes. Enough to make a
/// complete exchange, which is what the proxy records.
pub fn origin_server(body: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("could not bind an origin server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.flush();
        }
    });
    port
}

/// One absolute-form request through the proxy, the way a client speaks to one.
pub fn through_proxy(proxy_port: u16, url: &str) -> String {
    use std::net::TcpStream;
    let mut s = TcpStream::connect(("127.0.0.1", proxy_port)).expect("could not reach the proxy");
    s.set_read_timeout(Some(std::time::Duration::from_secs(15))).unwrap();
    let host = url.split('/').nth(2).unwrap_or("");
    write!(s, "GET {url} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    s.flush().unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

/// Send JSON-RPC lines to `ngintip mcp --stdio` and read the answers back.
pub fn stdio_rpc(dir: &Dir, extra: &[&str], requests: &[&str]) -> Vec<serde_json::Value> {
    let mut child = Command::new(BIN)
        .arg("--data-dir")
        .arg(&dir.0)
        .args(["mcp", "--stdio"])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("could not start the binary");
    {
        let mut stdin = child.stdin.take().expect("no stdin");
        for r in requests {
            writeln!(stdin, "{r}").expect("could not write a request");
        }
        // Closing stdin is how a client says it is done; the loop ends and the process
        // shuts down on its own.
    }
    let out = child.wait_with_output().expect("the process never ended");
    assert!(out.status.success(), "mcp --stdio failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON on stdout: {l:?} ({e})")))
        .collect()
}

/// The first `127.0.0.1:<port>` in a line the process printed about itself.
pub fn port_from(line: &str) -> u16 {
    line.split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_else(|| panic!("no port in {line:?}"))
}

pub fn project_path(dir: &Dir, name: &str) -> PathBuf {
    dir.join(&format!("{name}.ngintip"))
}

pub fn make_project(dir: &Dir, name: &str) -> PathBuf {
    let p = project_path(dir, name);
    run(dir, &["project", "new", p.to_str().unwrap()]).ok();
    p
}

pub fn exists(p: &Path) -> bool {
    p.exists()
}

/// A project file that really does carry an enabled Python extension.
///
/// Built with the engine rather than the binary because nothing on the command line and
/// no MCP tool can add a script to a project: the app imports one from a file picker.
/// Without this, every consent test would run against a project with nothing to consent
/// to, and would pass no matter what the policy did.
pub fn scripted_project(dir: &Dir, name: &str) -> PathBuf {
    use ngintip_core::{extensions::ExtensionSpec, proxy, session, ExtensionPolicy, Session};

    struct Nowhere;
    impl proxy::Events for Nowhere {
        fn emit_json(&self, _event: &str, _payload: serde_json::Value) {}
    }

    let out = project_path(dir, name);
    let script = dir.join(&format!("{name}.py"));
    std::fs::write(&script, "def on_request(ctx, msg):\n    return None\n").unwrap();

    let build_dir = dir.join(&format!("{name}-build"));
    ngintip_core::install_crypto_provider();
    let session = Session::open(&build_dir, Box::new(Nowhere), session::Startup::Blank).unwrap();
    session.blank(ExtensionPolicy::Hold).unwrap();
    let spec = ExtensionSpec {
        id: "fixture".into(),
        name: format!("{name} fixture"),
        path: script.display().to_string(),
        enabled: true,
        scope: "all".into(),
        requirements: vec![],
        body: std::fs::read_to_string(&script).unwrap(),
    };
    session
        .ctx
        .store
        .put_setting(session::EXTENSIONS_KEY, &serde_json::to_value(vec![spec]).unwrap())
        .unwrap();
    session
        .ctx
        .store
        .put_setting(session::EXTENSIONS_ENABLED_KEY, &serde_json::json!(true))
        .unwrap();

    // Saved through the engine, so the file is exactly what the app would have written.
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(session.save_as(&out)).unwrap();
    session.close();
    let _ = std::fs::remove_dir_all(&build_dir);
    out
}

/// Ask an `mcp --stdio` run for its extension status and hand back everything it said.
pub fn run_mcp_status(dir: &Dir, project: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["mcp", "--stdio", "--project", project.to_str().unwrap()];
    args.extend_from_slice(extra);
    let mut child = Command::new(BIN)
        .arg("--data-dir")
        .arg(&dir.0)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("could not start the binary");
    {
        let mut stdin = child.stdin.take().expect("no stdin");
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"extensions_status","arguments":{{}}}}}}"#
        )
        .unwrap();
    }
    let out = child.wait_with_output().expect("the process never ended");
    Output {
        status: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}
