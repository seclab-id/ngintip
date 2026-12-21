//! The command line itself: what the flags are and what they mean.
//!
//! Kept apart from the code that acts on them so the parse is testable without a data
//! directory, a socket or a project on disk.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// Intercepting HTTP(S) proxy, MCP server and project tool.
#[derive(Parser, Debug)]
#[command(name = "ngintip", version, about, long_about = None)]
pub struct Cli {
    /// Directory holding the CA, working copies and settings.
    ///
    /// Defaults to the same directory the desktop app uses, which is the point: both
    /// share one certificate authority, so a client that trusts the app trusts this too.
    #[arg(long, global = true, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the intercepting proxy.
    Proxy(ProxyArgs),
    /// Serve the MCP tool surface to an agent.
    Mcp(McpArgs),
    /// Create, inspect, export and delete project files.
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// The certificate authority clients have to trust.
    Ca {
        #[command(subcommand)]
        action: CaAction,
    },
}

#[derive(Args, Debug)]
pub struct ProxyArgs {
    /// Address to bind. The default reaches this machine only.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Port to bind. If it is busy, the next free one up to +19 is used.
    #[arg(long, short, default_value_t = 8080)]
    pub port: u16,

    /// Project file to record into. Without one, captures go to a working copy that is
    /// deleted on exit.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,

    /// Capture, but do not write anything back to the project file on exit.
    #[arg(long)]
    pub no_save: bool,

    /// Do not print a line per request.
    #[arg(long, short)]
    pub quiet: bool,

    #[command(flatten)]
    pub extensions: ExtensionArgs,
}

#[derive(Args, Debug)]
pub struct McpArgs {
    /// Speak JSON-RPC on stdin/stdout. No socket, so nothing else on this machine can
    /// reach it.
    #[arg(long, conflicts_with = "port")]
    pub stdio: bool,

    /// Serve HTTP on 127.0.0.1 at this port instead of stdio.
    #[arg(long, short, value_name = "PORT")]
    pub port: Option<u16>,

    /// Project the tools operate on.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,

    /// Write changes back to the project file when the server stops.
    #[arg(long)]
    pub save: bool,

    #[command(flatten)]
    pub extensions: ExtensionArgs,
}

/// Shared by the two subcommands that open a project and then keep running, which are
/// the two that could start somebody else's Python.
#[derive(Args, Debug)]
pub struct ExtensionArgs {
    /// Run the Python extensions saved inside the project.
    ///
    /// Off unless asked for. An extension is Python the project file carries, so a
    /// project somebody else made would otherwise run code here with your permissions,
    /// and a terminal has no way to stop and ask.
    #[arg(long)]
    pub allow_extensions: bool,
}

#[derive(Subcommand, Debug)]
pub enum ProjectAction {
    /// Create an empty project file.
    New {
        #[arg(value_name = "FILE")]
        path: PathBuf,
        /// Overwrite the file if it already exists.
        #[arg(long)]
        force: bool,
    },
    /// What is in a project: flows, WebSocket messages, size.
    Info {
        #[arg(value_name = "FILE")]
        path: PathBuf,
    },
    /// Write a project's traffic out as HAR or Burp XML.
    Export {
        #[arg(value_name = "FILE")]
        path: PathBuf,
        /// Output format.
        #[arg(long, value_enum, default_value_t = ExportFormat::Har)]
        format: ExportFormat,
        /// Where to write it. Defaults to the project's name with the format's
        /// extension, next to the project.
        #[arg(long, short, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Delete a project file.
    Delete {
        #[arg(value_name = "FILE")]
        path: PathBuf,
        /// Required. Deleting a project is not undoable and the captured traffic in it
        /// cannot be collected again.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Har,
    Burp,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Har => "har",
            ExportFormat::Burp => "xml",
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum CaAction {
    /// Where the CA lives and what it is.
    Info,
    /// Write the CA certificate out so a client can be told to trust it.
    Export {
        /// Where to write it. Standard output when omitted.
        #[arg(long, short, value_name = "FILE")]
        output: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap()
    }

    #[test]
    fn the_definition_itself_is_well_formed() {
        // Catches duplicate flags, a `conflicts_with` naming a flag that does not exist,
        // and the other mistakes clap only reports when it builds the command.
        Cli::command().debug_assert();
    }

    #[test]
    fn extensions_are_off_unless_the_flag_is_given() {
        // The whole point of the policy. If this ever flips, a project somebody else made
        // runs its Python the moment it is opened in a terminal, with nothing to ask.
        let Command::Proxy(p) = parse(&["ngintip", "proxy"]).command else { panic!() };
        assert!(!p.extensions.allow_extensions);
        let Command::Mcp(m) = parse(&["ngintip", "mcp", "--stdio"]).command else { panic!() };
        assert!(!m.extensions.allow_extensions);

        let Command::Proxy(p) = parse(&["ngintip", "proxy", "--allow-extensions"]).command else { panic!() };
        assert!(p.extensions.allow_extensions);
    }

    #[test]
    fn the_proxy_binds_loopback_unless_told_otherwise() {
        // A proxy that defaulted to 0.0.0.0 would put an operator's intercepting CA on
        // every network it joins, including the client's.
        let Command::Proxy(p) = parse(&["ngintip", "proxy"]).command else { panic!() };
        assert_eq!(p.host, "127.0.0.1");
        assert_eq!(p.port, 8080);
    }

    #[test]
    fn stdio_and_a_port_are_not_both_transports() {
        // They are two answers to "where does JSON-RPC go". Accepting both would mean
        // silently picking one, and the one not picked is the one with a socket.
        assert!(Cli::try_parse_from(["ngintip", "mcp", "--stdio", "--port", "3000"]).is_err());
    }

    #[test]
    fn deleting_a_project_needs_the_explicit_yes() {
        assert!(Cli::try_parse_from(["ngintip", "project", "delete", "x.ngintip"]).is_ok());
        let Command::Project { action: ProjectAction::Delete { yes, .. } } =
            parse(&["ngintip", "project", "delete", "x.ngintip"]).command
        else {
            panic!()
        };
        assert!(!yes, "the flag must default to off so the run refuses");
    }

    #[test]
    fn a_project_file_is_optional_everywhere_it_is_accepted() {
        // Both long-running subcommands can run without one: the proxy throws the capture
        // away, and MCP operates on an empty project. Requiring a file would mean there
        // is no way to try either without first making one.
        let Command::Proxy(p) = parse(&["ngintip", "proxy"]).command else { panic!() };
        assert!(p.project.is_none());
        let Command::Mcp(m) = parse(&["ngintip", "mcp", "--stdio"]).command else { panic!() };
        assert!(m.project.is_none());
    }

    #[test]
    fn export_defaults_to_har_and_knows_each_formats_extension() {
        let Command::Project { action: ProjectAction::Export { format, output, .. } } =
            parse(&["ngintip", "project", "export", "x.ngintip"]).command
        else {
            panic!()
        };
        assert_eq!(format, ExportFormat::Har);
        assert!(output.is_none());
        assert_eq!(ExportFormat::Har.extension(), "har");
        assert_eq!(ExportFormat::Burp.extension(), "xml");
    }

    #[test]
    fn the_data_directory_can_be_set_after_the_subcommand() {
        // It is global so that `ngintip project info x --data-dir /tmp/d` works, which is
        // the order people actually type when they add the flag as an afterthought.
        let c = parse(&["ngintip", "project", "info", "x.ngintip", "--data-dir", "/tmp/d"]);
        assert_eq!(c.data_dir.unwrap().display().to_string(), "/tmp/d");
    }
}
