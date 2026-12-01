//! Бинарник `vds-sh-mcp`: MCP-сервер кабинета vds.sh (BILLmanager) и CLI.
//!
//! Логи и диагностика — только в stderr: stdout занят протоколом MCP.

mod cli;
mod clients;
mod profiles;
mod tui;
mod ui;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "vds-sh-mcp",
    version,
    about = "MCP server and CLI for the vds.sh hosting cabinet (BILLmanager)",
    long_about = "MCP server and CLI for the vds.sh hosting cabinet. The server manages the \
                  cabinet over MCP: server list and card, balance and payments, power \
                  operations, orders and OS reinstall. Credentials live only in the system \
                  keychain; profiles, credentials and the access level are managed with \
                  `vds-sh-mcp ui`."
)]
struct Cli {
    #[command(subcommand)]
    command: cli::Commands,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();

    match Cli::parse().command {
        cli::Commands::Call(args) => cli::call::run(args).await,
        cli::Commands::Serve(args) => cli::serve::run(args).await,
        // connect меняет только конфиг клиента: сеть не нужна, работает синхронно.
        cli::Commands::Connect(args) => cli::connect::run(args),
        cli::Commands::Ui(args) => cli::ui::run(args).await,
    }
}
