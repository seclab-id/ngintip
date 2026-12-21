//! The two subcommands that open a project and then keep running.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ngintip_core::{
    mcp, net,
    proxy::{self, Events},
    session::{self, ExtensionPolicy, Startup},
    Session,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::{McpArgs, ProxyArgs};
use crate::events::{Console, Quiet};

/// What a session should start from, given an optional `--project`.
fn startup_for(project: Option<&Path>) -> Result<Startup> {
    match project {
        None => Ok(Startup::Blank),
        Some(p) => {
            if !p.is_file() {
                bail!("{} does not exist. `ngintip project new {}` makes one.", p.display(), p.display());
            }
            Ok(Startup::Document(p.to_path_buf()))
        }
    }
}

fn policy(allow: bool) -> ExtensionPolicy {
    if allow {
        ExtensionPolicy::Allow
    } else {
        ExtensionPolicy::Hold
    }
}

/// Say out loud what the extensions in this project are going to do, either way.
///
/// Silence would be worse than either outcome: a project whose scripts are quietly held
/// looks broken, and a project whose scripts quietly ran is the thing the consent prompt
/// in the window exists to prevent.
///
/// Reads the engine's own `held` flag rather than the flag the run was given, and that is
/// not pedantry. An earlier version printed from `--allow-extensions` directly, so the
/// message described the request and the behaviour came from [`policy`]: break the one
/// and the other still said what it always said. A line about whether somebody else's
/// Python is running has to come from whether it is running.
fn report_extensions(session: &Session) {
    let status = session.ctx.extensions.status();
    let armed = status.extensions.iter().filter(|e| e.enabled).count();
    if armed == 0 || !status.enabled {
        return;
    }
    if status.held {
        eprintln!(
            "this project carries {armed} enabled extension script(s); not started. \
             They are Python saved inside the project file, so one that came in a project \
             somebody else made would run here with your permissions. Pass \
             --allow-extensions if it is yours."
        );
    } else {
        eprintln!("running {armed} extension script(s) from this project");
    }
}

/// Warn when the bind address reaches further than this machine.
///
/// The same rule the window uses, for the same reason: a proxy on every interface puts an
/// intercepting CA in front of whatever network the machine joins next, including the
/// client's, and the address alone does not say so.
fn warn_about_exposure(host: &str) {
    match net::exposure_of(host, &net::interface_addrs()) {
        net::Exposure::All => eprintln!(
            "warning: {host} is every interface, including ones that appear later (a VPN \
             coming up, a hotspot turning on). Anything that can route to this machine can \
             proxy through it."
        ),
        net::Exposure::Tunnel => eprintln!(
            "warning: {host} is on a VPN or tunnel interface, so the other side of it is \
             somebody else's network."
        ),
        net::Exposure::Lan | net::Exposure::Local => {}
    }
}

pub async fn proxy(data_dir: &Path, args: ProxyArgs) -> Result<()> {
    let startup = startup_for(args.project.as_deref())?;
    let allowed = args.extensions.allow_extensions;
    let session = Session::open(data_dir, Box::new(Console { flows: !args.quiet }), startup)
        .context("failed to open the data directory")?;
    session.adopt_extensions(policy(allowed));
    report_extensions(&session);
    // Before a byte can be captured, so the exit line can report this run rather than the
    // contents of the project it opened.
    let flows_at_start = session.ctx.store.stats().map(|s| s.flows).unwrap_or(0);

    warn_about_exposure(&args.host);
    let (listener, bound) = net::bind_proxy(&args.host, args.port).await.map_err(|e| anyhow::anyhow!(e))?;
    let addr = listener.local_addr().context("the listener has no address")?;
    session.ctx.add_listener(addr);

    eprintln!("proxy on {}:{bound}", args.host);
    eprintln!("CA certificate: {}", session.ctx.ca.path.display());
    match (&args.project, args.no_save) {
        (Some(p), false) => eprintln!("recording into {} (written back on exit)", p.display()),
        (Some(p), true) => eprintln!("recording, but --no-save means {} is left alone", p.display()),
        (None, _) => eprintln!("no project given, so captured traffic is discarded on exit"),
    }
    eprintln!("Ctrl-C to stop.");

    tokio::select! {
        _ = proxy::serve(listener, session.ctx.clone()) => {}
        _ = tokio::signal::ctrl_c() => eprintln!(),
    }

    finish(&session, args.project.as_deref(), !args.no_save, flows_at_start).await
}

pub async fn mcp(data_dir: &Path, args: McpArgs) -> Result<()> {
    // Neither transport chosen: stdio, because it is the one an agent asks for and the
    // one with nothing listening.
    let stdio = args.stdio || args.port.is_none();
    let startup = startup_for(args.project.as_deref())?;
    let allowed = args.extensions.allow_extensions;

    // On stdio, stdout is the protocol. Nothing else may write a byte to it, so the
    // engine's events are dropped rather than printed.
    let sink: Box<dyn Events> = if stdio { Box::new(Quiet) } else { Box::new(Console { flows: false }) };
    let session = Session::open(data_dir, sink, startup).context("failed to open the data directory")?;
    session.adopt_extensions(policy(allowed));
    report_extensions(&session);
    let flows_at_start = session.ctx.store.stats().map(|s| s.flows).unwrap_or(0);

    if stdio {
        eprintln!("MCP on stdin/stdout. No port is open.");
        serve_stdio(&session).await?;
    } else {
        let port = args.port.unwrap_or(0);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .with_context(|| format!("failed to listen on 127.0.0.1:{port}"))?;
        let bound = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        eprintln!("MCP on http://127.0.0.1:{bound}/mcp (docs /docs)");
        eprintln!(
            "Loopback is not the same as private: a page in a browser on this machine can \
             reach a loopback port. Requests carrying another site's Origin are refused."
        );
        tokio::select! {
            _ = mcp::serve(listener, session.ctx.clone(), String::new()) => {}
            _ = tokio::signal::ctrl_c() => eprintln!(),
        }
    }

    finish(&session, args.project.as_deref(), args.save, flows_at_start).await
}

/// JSON-RPC over stdin/stdout, one message per line.
///
/// There is no socket here, which is the whole reason to prefer it: no port to bind, no
/// `Origin` to check, no token to leak and nothing for a page in a browser to reach. The
/// dispatch is the same [`mcp::handle_rpc`] the HTTP transport calls, so the tools, their
/// arguments and their errors cannot drift apart between the two.
async fn serve_stdio(session: &Session) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await.context("failed to read stdin")? {
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str(&line) {
            Ok(value) => mcp::handle_rpc(&session.ctx, value).await,
            // The same error object the HTTP transport returns, from the same function.
            Err(_) => Some(mcp::rpc_error(serde_json::Value::Null, -32700, "Parse error")),
        };
        if let Some(answer) = answer {
            let mut bytes = serde_json::to_vec(&answer).context("failed to encode the answer")?;
            bytes.push(b'\n');
            out.write_all(&bytes).await.context("failed to write stdout")?;
            // Flushed per message: a client is waiting on this line before it sends the
            // next one, so a buffered answer is a deadlock.
            out.flush().await.context("failed to flush stdout")?;
        }
    }
    Ok(())
}

/// Write the capture back if there is somewhere to write it, then give up the working
/// copy.
///
/// Every failing path returns BEFORE `session.close()`, and that is the point rather than
/// an accident of ordering: the working copy is the only remaining copy of the capture
/// when a save is refused, so a run that could not save keeps it and says where it is.
/// Moving the close into a cleanup that always runs would delete the operator's traffic
/// at exactly the moment they were told it had been kept.
async fn finish(session: &Session, project: Option<&Path>, save: bool, flows_at_start: u64) -> Result<()> {
    // Before the count is read, not just before a save. Capture is committed by a
    // background thread, so a count taken the moment the signal arrives is short by
    // whatever is still in the queue, and this number is how a run with no project tells
    // the operator what it is throwing away. On the save path `save_to` waits again,
    // which costs nothing once the queue is already empty.
    let ctx = session.ctx.clone();
    let _ = tokio::task::spawn_blocking(move || ctx.flush_writes(std::time::Duration::from_secs(10))).await;
    let stats = session.ctx.store.stats().ok();
    if let (Some(path), true) = (project, save) {
        match session.save(false).await {
            Ok(r) => eprintln!("saved {} ({})", path.display(), r.summary),
            Err(e) if e.starts_with(session::STALE_DOC) => {
                // Refused rather than overwritten, and the working copy is kept so the
                // capture is not the thing that gets lost while being careful.
                eprintln!("NOT saved: {} changed on disk since this run opened it.", path.display());
                eprintln!("Your capture is still at {}", session.ctx.store.path().display());
                eprintln!("Copy it somewhere, or re-run and save to a different file.");
                bail!("refused to overwrite a project another writer changed");
            }
            Err(e) => bail!("failed to save {}: {e}", path.display()),
        }
    } else if let Some(n) = stats.as_ref().map(|s| s.flows.saturating_sub(flows_at_start)).filter(|n| *n > 0) {
        // What THIS run added, not what the store holds. Counting the store meant
        // `ngintip mcp --project p.ngintip`, which captures nothing and only reads, exited
        // with "25 flow(s) captured, not saved" about 25 flows that are sitting in the
        // file: the one sentence most likely to make somebody think they just lost their
        // capture. A read-only session says nothing now, and a session that really did
        // capture (repeater_send, intruder_run) still says so.
        eprintln!("{n} flow(s) captured in this run, not saved.");
    }
    session.close();
    Ok(())
}
