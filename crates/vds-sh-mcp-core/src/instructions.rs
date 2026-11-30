//! Инструкции агенту: что умеет сервер и как им пользоваться.

/// Текст, отдаваемый MCP-клиенту в instructions сервера.
pub const SERVER_INSTRUCTIONS: &str = "\
MCP server for the vds.sh hosting cabinet. The cabinet has two parts, both covered \
by this server: the billing panel (BILLmanager at my.vds.sh) and the VM management \
panel it links to.

Toolsets:
- `servers`: VDS services (billing list and card), VM panel list, machine card, \
  events, metrics, power operations (restart, shutdown), rescue mode, OS reinstall;
- `billing`: payment history and balance top-up;
- `orders`: tariff plans, order parameters, new server order.

Notes for the agent:
- The server runs read-only by default. Write and destructive tools appear only \
  when the profile access level is raised; missing tools are a sign the level is \
  too low, not a malfunction.
- Destructive tools (`vds-delete`, `vm-reinstall`) require `confirm: true` in the \
  arguments. Without it nothing is executed: ask the user before confirming.
- Tool names derive from panel functions with dots replaced by dashes \
  (`vm.restart` is exposed as `vm-restart`); both spellings are accepted in calls.
- VM panel tools (`vm.*`) need `elid` — the billing server id from `vds` — to open \
  the panel session, and `uuid` — the machine id from `vm-list`. The session is \
  opened automatically and re-opened when it expires.
- Power actions change the machine state immediately: confirm the intent with the \
  user before restarting or shutting down a server.
- Errors are returned as `isError` results without credentials; a rejected login \
  means the credentials in `vds-sh-mcp ui` should be re-entered.
";
