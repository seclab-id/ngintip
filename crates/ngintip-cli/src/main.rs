//! `ngintip`: the proxy, the project format and the MCP tool surface, without a window.
//!
//! Everything this binary does, the desktop app does too, through the same engine. This
//! file is only the terminal's side of it: parse a command line, open a session, and
//! print what happened. Anything with behaviour of its own belongs in `ngintip_core`,
//! where the window gets it as well.

mod cli;
mod events;
mod project;
mod serve;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use ngintip_core::session;

use cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let data_dir = resolve_data_dir(cli.data_dir)?;

    // Before the first TLS config is built, which is inside `Session::open`.
    ngintip_core::install_crypto_provider();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to start the async runtime")?;

    rt.block_on(async {
        match cli.command {
            Command::Proxy(args) => serve::proxy(&data_dir, args).await,
            Command::Mcp(args) => serve::mcp(&data_dir, args).await,
            Command::Project { action } => project::run(&data_dir, action).await,
            Command::Ca { action } => project::ca(&data_dir, action),
        }
    })
}

/// Where the CA, working copies and settings live.
///
/// Defaults to the directory the desktop app uses, and that default is the useful part:
/// a client that already trusts the app's certificate authority needs no second root
/// installed to be proxied from here.
fn resolve_data_dir(flag: Option<PathBuf>) -> Result<PathBuf> {
    let dir = match flag {
        Some(d) => d,
        None => session::default_data_dir()
            .context("could not work out where to keep data; pass --data-dir")?,
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    Ok(dir)
}
