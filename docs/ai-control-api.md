# AI Control Surface (Local-Only, Token-Free)

`CapySwitch-Plus` exposes a provider-agnostic, local-only control contract (`src-tauri/src/ai_control.rs`) so external AI agents, MCP bridges, or local scripts can coordinate accounts safely **without ever receiving raw tokens, cookies, passwords, or DPAPI secrets**.

## Supported Operations

| Operation | Mutating | Purpose |
| --- | --- | --- |
| `list_accounts` | No | Lists safe summaries (`id`, `label`, `adapterId`, `tier`, `active`, `healthy`, `quotaRemainingPct`, `resetAt`, `dualRootVerified`). |
| `get_quota` | No | Returns remaining quota percentage and reset timestamp for all or one instance. |
| `get_status` | No | Returns registered adapters, total instance count, and the active safe summary. |
| `switch_account` | Yes | Triggers the unified `ToolAdapter::launch_instance` followed by `verify_instance`. |
| `verify_state` | No | Runs dual-root readback verification (`CODEX_HOME` + Chromium user data, optional `auth.json` SHA-256 check). |

## CLI Invocation Contract

```text
capyswitch-plus --ai-control list_accounts --json
capyswitch-plus --ai-control get_quota --instance <id> --json
capyswitch-plus --ai-control get_status --json
capyswitch-plus --ai-control switch_account --adapter <adapter-id> --instance <id> --json
capyswitch-plus --ai-control verify_state --instance <id> --codex-home <path> --electron-dir <path> [--expected-auth-sha256 <hex>] --json
```

## Security Guardrails

- **No raw secrets:** `SafeAccountSummary` uses an explicit allowlist and drops `accessToken`, `refreshToken`, `cookie`, and `password` fields.
- **Loopback only:** Any future HTTP/MCP bridge must validate its bind address with `ai_control::is_loopback_bind` (`127.0.0.1:<port>` or `[::1]:<port>` only; rejects `0.0.0.0` and LAN IPs).
- **Mutating call protection:** Mutating operations (`switch_account`) require constant-time SHA-256 verification via `ai_control::verify_control_token` when exposed over local IPC/HTTP.
- **Fail-closed isolation:** `isolation::verify_dual_roots` rejects missing, aliased, stale, or hash-mismatched roots so fake-success switches are caught immediately.

## Adding New Tool Adapters

Implement `adapter::ToolAdapter` in Rust and register it with `adapter::AdapterRegistry`. No UI or AI control schema changes are required to add non-Codex adapters (e.g., ZCode or custom local tools).
