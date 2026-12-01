//! Подкоманды CLI `vds-sh-mcp`.

pub mod call;
pub mod connect;
pub mod serve;
pub mod ui;

use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run the MCP server over stdio.
    Serve(serve::ServeArgs),
    /// Call a tool once from the command line.
    Call(call::CallArgs),
    /// Register the server in an MCP client (Claude Code or Codex).
    Connect(connect::ConnectArgs),
    /// Manage profiles, credentials and the access level interactively.
    Ui(ui::UiArgs),
}
