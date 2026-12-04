//! `vds-sh-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как в `serve` ([`Setup`]: настройки профиля, одобрение на
//! macOS), и вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка
//! аргументов, уровни доступа и вырезание учётных данных те же, что у агента.

use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};

use crate::cli::serve::Setup;
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects), `name:=JSON` is always JSON, and --args takes all arguments as one JSON object \
(`-` reads it from stdin). Examples:
  vds-sh-mcp call list_servers
  vds-sh-mcp call list_vms elid=12345 jq='[.[] | .uuid]'
  vds-sh-mcp call api_request method=GET path=/billmgr query:='{\"func\": \"vds\"}'

Options (--profile, --args, --schema, --yes, --raw) go before the first tool argument: \
everything after it is passed to the tool.

The settings are those of the profile, as in `serve`; they are changed only in \
`vds-sh-mcp ui`. On macOS the access must be approved there. Destructive tools ask for \
confirmation unless --yes is given.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    /// Profile with the credentials and the settings of the server.
    #[arg(long, env = PROFILE_ENV, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let setup = Setup::start(&args.profile)?;
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}
