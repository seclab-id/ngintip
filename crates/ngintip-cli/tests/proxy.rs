//! `ngintip proxy`: real traffic through it, and what happens to the capture.
//!
//! Unix only, because the thing being tested is what the process does when it is asked to
//! stop the way Ctrl-C asks. `Child::kill` sends SIGKILL, which skips every shutdown path
//! including the save, so a test built on it would pass while the feature was broken.
#![cfg(unix)]

mod harness;
use harness::*;

/// Start a proxy, send one request through it to a throwaway origin server, stop it with
/// SIGINT, and hand back what it said on the way out.
fn capture_one(dir: &Dir, extra: &[&str]) -> (Output, String) {
    let origin = origin_server("hello from the origin");
    let mut args = vec!["proxy", "--port", "0"];
    args.extend_from_slice(extra);
    let running = spawn_until(dir, &args, "proxy on");
    let proxy_port = running.port();

    let answer = through_proxy(proxy_port, &format!("http://127.0.0.1:{origin}/probe"));
    assert!(answer.contains("200 OK"), "the proxy did not forward: {answer}");
    assert!(answer.contains("hello from the origin"), "the body did not come back: {answer}");

    (interrupt(running), answer)
}

#[test]
fn traffic_through_the_proxy_is_recorded_into_the_project_it_was_given() {
    let dir = Dir::new("capture");
    let p = make_project(&dir, "engagement");
    let (out, _) = capture_one(&dir, &["--project", p.to_str().unwrap()]);
    out.ok();
    assert!(out.stderr.contains("saved"), "it did not say it saved: {}", out.stderr);

    // Read it back the way anyone else would, through the binary.
    let info = run(&dir, &["project", "info", p.to_str().unwrap()]);
    info.ok();
    assert!(
        info.stdout.contains("flows            1"),
        "the exchange was not in the project afterwards:\n{}",
        info.stdout,
    );
}

#[test]
fn the_request_line_is_printed_as_it_happens() {
    let dir = Dir::new("lines");
    let (out, _) = capture_one(&dir, &[]);
    out.ok();
    assert!(
        out.stderr.lines().any(|l| l.starts_with("200 GET http://127.0.0.1:")),
        "no flow line on stderr:\n{}",
        out.stderr,
    );
}

#[test]
fn quiet_stops_the_running_commentary_without_stopping_the_capture() {
    let dir = Dir::new("quiet");
    let p = make_project(&dir, "silent");
    let (out, _) = capture_one(&dir, &["--project", p.to_str().unwrap(), "--quiet"]);
    out.ok();
    assert!(
        !out.stderr.lines().any(|l| l.starts_with("200 GET")),
        "--quiet still printed flows:\n{}",
        out.stderr,
    );
    assert!(run(&dir, &["project", "info", p.to_str().unwrap()]).stdout.contains("flows            1"));
}

#[test]
fn no_save_leaves_the_project_file_byte_for_byte_alone() {
    let dir = Dir::new("nosave");
    let p = make_project(&dir, "untouched");
    let before = std::fs::read(&p).unwrap();

    let (out, _) = capture_one(&dir, &["--project", p.to_str().unwrap(), "--no-save"]);
    out.ok();
    assert_eq!(std::fs::read(&p).unwrap(), before, "--no-save wrote to the project anyway");
}

#[test]
fn a_run_with_no_project_says_the_capture_is_being_discarded() {
    // Otherwise the useful-looking flow lines are the only feedback, and they look like
    // a recording being made.
    let dir = Dir::new("noproject");
    let (out, _) = capture_one(&dir, &[]);
    out.ok();
    assert!(out.stderr.contains("discarded"), "it did not warn: {}", out.stderr);
    assert!(out.stderr.contains("not saved"), "it did not say what became of the flows: {}", out.stderr);
}

#[test]
fn a_project_changed_by_another_writer_is_not_overwritten_and_the_capture_is_kept() {
    // The protection the working-copy model exists for, exercised end to end: another
    // instance, a sync client or an editor wrote the file while this run was capturing.
    // Saving anyway would replace their project with ours.
    let dir = Dir::new("stale");
    let p = make_project(&dir, "contested");
    let origin = origin_server("hi");
    let running = spawn_until(&dir, &["proxy", "--port", "0", "--project", p.to_str().unwrap()], "proxy on");
    let proxy_port = running.port();
    through_proxy(proxy_port, &format!("http://127.0.0.1:{origin}/x"));

    // Someone else writes the project while we hold a capture for it.
    let theirs = b"NGNTPC\x02somebody else's project entirely";
    std::fs::write(&p, theirs).unwrap();

    let out = interrupt(running);
    out.failed();
    assert_eq!(std::fs::read(&p).unwrap(), theirs, "the other writer's project was overwritten");
    assert!(out.stderr.contains("NOT saved"), "{}", out.stderr);

    // Refusing is only half of it. The capture is now the only copy, so the run has to
    // keep it and say where, rather than being careful with their file and careless with
    // the operator's traffic.
    let kept = out
        .stderr
        .lines()
        .find(|l| l.contains("still at"))
        .and_then(|l| l.split("still at ").nth(1))
        .map(std::path::PathBuf::from)
        .expect(&format!("it did not say where the capture went:\n{}", out.stderr));
    assert!(kept.is_file(), "the capture it pointed at does not exist: {}", kept.display());
}

#[test]
fn binding_every_interface_is_called_out_as_further_than_this_machine() {
    // The window warns about this; a terminal that did not would make the exposed bind
    // the quiet one. Nothing is sent through it: the warning is the behaviour.
    let dir = Dir::new("exposure");
    let running = spawn_until(&dir, &["proxy", "--host", "0.0.0.0", "--port", "0"], "proxy on");
    let out = interrupt(running);
    assert!(
        out.stderr.contains("warning") && out.stderr.contains("every interface"),
        "binding 0.0.0.0 produced no warning:\n{}",
        out.stderr,
    );
}

#[test]
fn loopback_is_not_warned_about_because_a_warning_on_normal_use_is_noise() {
    let dir = Dir::new("loopback");
    let running = spawn_until(&dir, &["proxy", "--port", "0"], "proxy on");
    let out = interrupt(running);
    assert!(!out.stderr.contains("warning:"), "the default bind warned about itself:\n{}", out.stderr);
}

#[test]
fn the_proxy_names_the_ca_so_a_client_can_be_pointed_at_it() {
    // Without the CA installed the proxy is useless for HTTPS, and the first thing anyone
    // needs is its path.
    let dir = Dir::new("ca-line");
    let running = spawn_until(&dir, &["proxy", "--port", "0"], "proxy on");
    let out = interrupt(running);
    let named = out
        .stderr
        .lines()
        .find(|l| l.starts_with("CA certificate: "))
        .and_then(|l| l.strip_prefix("CA certificate: "))
        .expect(&format!("it never said where the CA is:\n{}", out.stderr));
    assert!(std::path::Path::new(named).is_file(), "the CA it named does not exist: {named}");
}

#[test]
fn a_terminal_run_cleans_up_the_working_copy_it_made() {
    // One file per run left behind would grow the data directory forever. The window's
    // working copy is the one that must survive; a terminal's is scratch.
    let dir = Dir::new("cleanup");
    let p = make_project(&dir, "tidy");
    let (out, _) = capture_one(&dir, &["--project", p.to_str().unwrap()]);
    out.ok();
    let left: Vec<_> = std::fs::read_dir(dir.join("working"))
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "the run left its working copy behind: {left:?}");
}

/// A burst of traffic, interrupted with no pause, is saved in full.
///
/// Be clear about what this does and does not establish. Capture is queued and committed
/// by a background thread, and a save snapshots the database, which can only see
/// committed rows; `save_to` waits for the queue to drain before snapshotting for exactly
/// that reason. This test does NOT prove that wait happens: thirty loopback exchanges
/// commit faster than the signal handler gets to the save, so it passes with the wait
/// removed, which was checked rather than assumed. The wait is pinned deterministically
/// in `ngintip-core` by `a_save_waits_for_capture_that_is_still_being_written`, which
/// holds a flow in flight on purpose.
///
/// What this is for is the whole path through the real binary: thirty requests, a signal,
/// a file, and a count read back out of it. A save that dropped flows for any other
/// reason would land here.
#[test]
fn a_burst_interrupted_without_a_pause_is_saved_in_full() {
    let dir = Dir::new("flushburst");
    let p = make_project(&dir, "burst");
    let origin = origin_server("hello from the origin");

    let running = spawn_until(&dir, &["proxy", "--port", "0", "--quiet", "--project", p.to_str().unwrap()], "proxy on");
    let proxy_port = running.port();
    const N: usize = 30;
    for i in 0..N {
        let answer = through_proxy(proxy_port, &format!("http://127.0.0.1:{origin}/burst/{i}"));
        assert!(answer.contains("200 OK"), "request {i} did not come back: {answer}");
    }
    // No sleep: the signal goes in while the writer is still catching up.
    let out = interrupt(running);
    out.ok();

    let info = run(&dir, &["project", "info", p.to_str().unwrap()]);
    info.ok();
    assert!(
        info.stdout.contains(&format!("flows            {N}")),
        "the save is missing capture that was still being written:\n{}",
        info.stdout,
    );
}
