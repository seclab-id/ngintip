//! Project files and the certificate authority: the subcommands that do one thing and
//! print the result.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ngintip_core::{
    burp, ca, har,
    session::{self, ExtensionPolicy, ReadOnlyProject, Startup},
    Session,
};

use crate::cli::{CaAction, ExportFormat, ProjectAction};
use crate::events::{human_bytes, Quiet};

pub async fn run(data_dir: &Path, action: ProjectAction) -> Result<()> {
    match action {
        ProjectAction::New { path, force } => new(data_dir, &path, force).await,
        ProjectAction::Info { path } => info(&path),
        ProjectAction::Export { path, format, output } => export(&path, format, output).await,
        ProjectAction::Delete { path, yes } => delete(&path, yes),
    }
}

async fn new(data_dir: &Path, path: &Path, force: bool) -> Result<()> {
    if path.exists() && !force {
        bail!("{} already exists. Pass --force to replace it.", path.display());
    }
    // Through `Session::blank`, not by writing an empty database: a project carries its
    // own listener set, and one saved without it is read by the app as a project from
    // before listeners were per-project, which makes it inherit whatever was last
    // running. The engine already knows that; this must not learn it separately.
    let session = Session::open(data_dir, Box::new(Quiet), Startup::Blank)
        .context("failed to open the data directory")?;
    session.blank(ExtensionPolicy::Hold).map_err(|e| anyhow::anyhow!(e))?;
    let result = session.save_as(path).await.map_err(|e| anyhow::anyhow!(e));
    session.close();
    let result = result?;
    println!("{} created ({})", path.display(), human_bytes(result.compressed_size as u64));
    Ok(())
}

/// A stored millisecond timestamp as a date and time somebody can read.
///
/// UTC rather than local, because the thing a reader compares it against is the
/// timestamps in an exported HAR and in the app's own history, which are UTC too.
fn utc(ms: u64) -> String {
    let seconds = i64::try_from(ms / 1000).unwrap_or(0);
    match time::OffsetDateTime::from_unix_timestamp(seconds) {
        Ok(t) => t
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| ms.to_string()),
        Err(_) => ms.to_string(),
    }
}

fn info(path: &Path) -> Result<()> {
    let on_disk = std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?.len();
    // Read-only: no CA is made, no pointer is written and no working copy is swept, so
    // looking at a project cannot disturb a window that happens to be closed.
    let project = ReadOnlyProject::open(path).map_err(|e| anyhow::anyhow!(e))?;
    let stats = project.store.stats().context("failed to read the project")?;
    let expanded = std::fs::metadata(project.store.path()).map(|m| m.len()).unwrap_or(0);

    println!("{}", path.display());
    println!("  flows            {}", stats.flows);
    println!("  ws messages      {}", stats.ws_messages);
    println!("  on disk          {}", human_bytes(on_disk));
    println!("  expanded         {}", human_bytes(expanded));
    if on_disk > 0 && expanded > on_disk {
        println!("  compression      {:.1}x", expanded as f64 / on_disk as f64);
    }
    if stats.newest_ts > 0 {
        // Stored as milliseconds since the epoch, which is the right thing to store and
        // the wrong thing to print: "newest flow 1765432100000" tells a reader nothing
        // about whether this project is from today or from last March.
        println!("  newest flow      {}", utc(stats.newest_ts));
    }
    Ok(())
}

async fn export(path: &Path, format: ExportFormat, output: Option<PathBuf>) -> Result<()> {
    let out = output.unwrap_or_else(|| path.with_extension(format.extension()));
    let project = ReadOnlyProject::open(path).map_err(|e| anyhow::anyhow!(e))?;
    let flows = project.store.all().context("failed to read the project's flows")?;
    let bytes = match format {
        ExportFormat::Har => {
            let ws = project.store.all_ws().context("failed to read the project's WebSocket messages")?;
            serde_json::to_vec_pretty(&har::build(&flows, &ws)).context("failed to encode HAR")?
        }
        ExportFormat::Burp => burp::build(&flows).into_bytes(),
    };
    let len = bytes.len();
    tokio::fs::write(&out, bytes).await.with_context(|| format!("failed to write {}", out.display()))?;
    println!("{} flow(s) to {} ({})", flows.len(), out.display(), human_bytes(len as u64));
    Ok(())
}

fn delete(path: &Path, yes: bool) -> Result<()> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    // Aimed at a project, or not fired. `--yes` is a human saying "I know", not a human
    // saying "I checked the path", and the traffic in a project cannot be captured twice.
    if !session::looks_like_project(path) {
        bail!("{} is not a project file, so it was left alone", path.display());
    }
    if !yes {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        bail!(
            "{} ({}) was NOT deleted. This cannot be undone and the traffic in it cannot be \
             captured again. Re-run with --yes if that is what you want.",
            path.display(),
            human_bytes(size),
        );
    }
    std::fs::remove_file(path).with_context(|| format!("failed to delete {}", path.display()))?;
    println!("{} deleted", path.display());
    Ok(())
}

pub fn ca(data_dir: &Path, action: CaAction) -> Result<()> {
    let authority = ca::CertAuthority::load_or_create(data_dir).context("failed to load the CA")?;
    match action {
        CaAction::Info => {
            println!("certificate  {}", authority.path.display());
            println!("directory    {}", data_dir.display());
            println!();
            println!("Clients have to trust this certificate before HTTPS can be intercepted.");
            println!("`ngintip ca export -o ca.pem` writes a copy to hand to one.");
        }
        CaAction::Export { output } => match output {
            Some(path) => {
                std::fs::write(&path, authority.pem())
                    .with_context(|| format!("failed to write {}", path.display()))?;
                println!("{} written", path.display());
            }
            // Standard output, so it can be piped. The certificate is public by design:
            // it is the thing handed to every client that should trust it. The private
            // key is not, and is never printed by anything here.
            None => print!("{}", authority.pem()),
        },
    }
    Ok(())
}
