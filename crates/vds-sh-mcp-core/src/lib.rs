//! Ядро MCP-инструментов vds.sh: реестр инструментов из снимка спецификации,
//! уровни доступа и инструкции агентам. Транспорт (`crates/vds-sh-mcp`) сюда
//! не входит: ядро не знает, как сервер запущен и кем.

pub mod api_request;
pub mod instructions;
pub mod registry;

pub use api_request::{API_REQUEST_TOOL, api_request_tool};
pub use registry::{PreparedCall, ToolClients, build_call, build_tools, run_operation, tool_name};
