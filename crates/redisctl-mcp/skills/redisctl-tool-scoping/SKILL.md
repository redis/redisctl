---
name: redisctl-tool-scoping
description: Scope redisctl MCP tools for a specific workflow and verify the policy and tool counts after restart.
---

# Scope redisctl MCP tools

## Inspect the current session

1. Ask what the user needs to do, on which existing Redis target, and whether
   the workflow requires writes. Identify the specific write operations. Use
   read-only access for inspection. Never ask for raw secrets, connection
   URLs containing credentials, or a dump of the client environment.
2. Identify the client, server entry and configuration scope in use. Read
   `redisctl://skills` if available. `enabled_toolsets` lists loaded toolset
   names. Inspect the existing launch arguments to learn the sub-module selection.
   If the selection is automatic, preserve it by leaving `--tools` unset.
3. Call `show_policy` if available. Check `source`, `global_tier`, the toolset
   overrides, `global_allow`, `global_deny` and `deny_categories`. Call
   `list_available_tools` if available to inspect `preset`, `active_count`,
   `total_count` and the `toolsets` groups (`active` and `hidden`). These groups
   describe preset visibility among loaded tools. An active tool can still be
   denied by policy. The visibility inventory excludes the system tools.
4. Record a baseline using the server's `tools/list` across all pages or the
   `available_tools` array in `redisctl://skills`. Both reflect server policy
   and visibility and include system tools when permitted. If only the host's
   tool picker is available, count this server's tools there and label the
   result host-filtered. If no list is accessible, report the baseline as
   unavailable. Discovery does not verify successful execution on Redis.

## Choose the scope

| Use case | Candidate `--tools` specs |
|---|---|
| Inspect database keys and values | `database:keys` |
| Inspect database health and server statistics | `database:server,database:diagnostics` |
| Inspect or tune Search indexes and queries | `database:search` |
| Inspect Cloud subscriptions and account details | `cloud:subscriptions,cloud:account` |
| Provision Cloud databases | `cloud:subscriptions,cloud:provisioning` |
| Inspect Enterprise cluster health and metrics | `enterprise:cluster,enterprise:observability` |
| Inspect local profiles | `app` |

- **Loaded selection** comes from `--tools` or startup defaults. A bare toolset
  loads all its modules and takes precedence over specific modules for that
  toolset. `app` has no sub-modules. Use specs supported by the installed build
  and backend. The experimental `redis-mcp` database backend requires bare
  `database`. A policy override with `enabled = false` removes that toolset.
- **Visibility** comes from `[tools]` in policy TOML. `preset = "all"` starts
  with the loaded tools. `preset = "essentials"` starts with a curated subset.
  `include` adds loaded tools and `exclude` removes names after inclusion.
- **Permission** comes from the effective tier and policy rules. `read-only`
  admits reads, `read-write` adds non-destructive writes, and `full` admits
  destructive operations, subject to policy. Per-toolset tiers override the
  global tier. Explicit allows can bypass a tier. Explicit denies and category
  denies take precedence. For a required write, propose a named allow for the
  specific tool or a scoped tier change if the workflow requires that breadth.
  Describe any added write permissions before asking for approval.

Keep the existing `--tools` selection unless the user explicitly chooses a
change to the loaded scope. When changing both layers, choose the modules
first and refine individual tool names with visibility rules. Preserve every
toolset and module the user still needs. Check that the proposed visibility
retains the required tools under the effective policy.

## Prepare a reversible change

Ask the user to choose the exact absolute policy path and client configuration
path. Prefer a dedicated policy copy if the active policy is shared. When
copying the built-in default, preserve its raw-tool denies. An active policy
file overrides `--read-only`. Use `--policy` with the chosen absolute path for
this launch. It takes precedence over `REDISCTL_MCP_POLICY` and the default
policy path. Replace an existing policy argument only as part of the approved
change.

| Stdio client | Configuration path |
|---|---|
| Claude Code | Project `.mcp.json` for project scope. For an existing entry at another scope, confirm where it is managed. |
| Claude Desktop | macOS `~/Library/Application Support/Claude/claude_desktop_config.json`. Windows `%APPDATA%\Claude\claude_desktop_config.json`. |
| Cursor | Project `.cursor/mcp.json` or user `~/.cursor/mcp.json` (`%USERPROFILE%\.cursor\mcp.json` on Windows). |

Show the proposed changes and rollback steps before editing either file. Merge
only the approved keys into the existing policy and the chosen server entry
under `mcpServers`. Preserve the target, profile and credential references,
and all unrelated settings. Keep existing denies, overrides and audit settings
unless the user approves a specific change. For a managed or remote server,
prepare the equivalent changes for its operator at the launch location.

Obtain explicit approval for every policy or launch configuration change,
including creation of either file. After approval, use authorized local file
access to retain a local rollback copy of each file being edited and apply the
reviewed changes. Keep copies containing credential references or values local.
If the client lacks access or the user prefers manual setup, print the policy
and the client-specific merge snippet with their destination paths. Use
placeholders for values the user should retain locally. Leave files untouched
until the user approves an edit.

### Example for a read-only key inspection session

This complete example assumes the existing profile is `local-redis` and the
selected module is `database:keys`. The example policy goes at
`/absolute/path/redisctl-key-inspection.toml`. It retains the built-in raw-tool
denies and hides `redis_keys` while keeping `redis_scan` visible.

```toml
tier = "read-only"
deny = ["cloud_raw_api", "enterprise_raw_api", "redis_command"]

[tools]
preset = "all"
exclude = ["redis_keys"]
```

Use this JSON shape in the chosen client file. Keep the existing server key
and working launch command when merging. For a new entry, use the absolute
path to the installed `redisctl-mcp` executable.

```json
{
  "mcpServers": {
    "redisctl": {
      "command": "/absolute/path/to/redisctl-mcp",
      "args": [
        "--profile", "local-redis",
        "--tools", "database:keys",
        "--policy", "/absolute/path/redisctl-key-inspection.toml"
      ]
    }
  }
}
```

## Restart and measure

Have the user reload the MCP server or restart the client so it starts a new
server process with the chosen configuration. Recheck the policy source and
tool names after reconnecting. Count unique tool names on the same surface as
the baseline, for the same client entry and target. Report the before and after
counts, the delta, and which required tools remain present. If comparing both
server and host lists, record each pair independently. Keep host filters
constant and use the same convention for system tools in both measurements.
Report a missing measurement as unavailable. Label any estimate as projected
and keep visibility counts separate from callable counts.

If a required tool disappears or permissions expand beyond the approved scope,
report it and confirm approval for the rollback. Restore the original launch
entry and prior policy if edited, then restart and repeat the same discovery
check.
