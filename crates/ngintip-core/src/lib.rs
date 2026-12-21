//! The engine: proxy, project store, CA, extensions, and the MCP tool surface.
//!
//! Everything here is front-end agnostic by construction. This crate does not depend on
//! Tauri, on a webview, or on a desktop environment being present, and it must not start
//! to: that is what lets the same engine answer a window and a terminal, and what stops a
//! fix landing in one of them and not the other.
//!
//! Events leave through [`proxy::Events`], which a front end implements. The window sends
//! them to its webview; a terminal can drop them or print them.

// The MCP tool catalogue is one `json!` literal per tool inside one array, and that
// macro expands recursively; the default limit of 128 is reached once the catalogue
// passes about thirty tools. Compile-time only, no runtime effect.
#![recursion_limit = "256"]

pub mod body;
pub mod brand;
pub mod browser;
pub mod burp;
pub mod ca;
pub mod config;
pub mod crash;
pub mod extensions;
pub mod har;
pub mod intercept;
pub mod logs;
pub mod mcp;
pub mod net;
pub mod opener;
pub mod organizer;
pub mod private_file;
pub mod proxy;
pub mod raw;
pub mod render;
pub mod repeater;
pub mod rules;
pub mod scope;
pub mod session;
pub mod store;
pub mod upstream;
pub mod usage;
pub mod vault;
pub mod ws;
pub mod wsrepeater;

#[cfg(test)]
mod e2e;
// Echo server used only by tests (the user-facing Test server feature was removed).
#[cfg(test)]
mod testserver;

/// The engine's version, which is what HAR exports, Burp XML, the browser user agent and
/// crash reports are stamped with.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use session::{CmdResult, ExtensionPolicy, Session};

/// Install the one process-wide rustls crypto provider every TLS config here is built
/// from.
///
/// Has to happen before the first config exists, so it cannot live inside [`Session`].
/// It is here rather than written out in each front end because forgetting it fails at
/// run time, on the first HTTPS request, and not at compile time: a third front end
/// would find that out from a bug report.
pub fn install_crypto_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}
