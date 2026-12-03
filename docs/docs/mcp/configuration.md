# Configuration

The redisctl MCP server has three configuration axes:

1. **What to load** -- which toolsets and sub-modules are active (`--tools`)
2. **What to permit** -- which operations are allowed (`--read-only`, policy files)
3. **How to connect** -- transport and credentials (`--transport`, `--profile`, `--database-url`)

This page covers all three, with emphasis on `--tools` for controlling the tool surface.

For a guided change, read `redisctl://skills/redisctl-tool-scoping` or select
the `redisctl-tool-scoping` prompt. It walks through choosing a tool scope,
reviewing policy and client configuration edits, and comparing tool counts
after restart.

## CLI Reference

| Flag | Short | Env Var | Default | Description |
|------|-------|---------|---------|-------------|
| `--transport` | `-t` | -- | `stdio` | Transport mode (`stdio` or `http`) |
| `--profile` | `-p` | `REDISCTL_PROFILE` | -- | Profile name(s) for credential resolution (repeatable) |
| `--read-only` | -- | -- | `true` | Read-only mode; use `--read-only=false` for writes. Ignored when a policy file is active |
| `--policy` | -- | `REDISCTL_MCP_POLICY` | -- | Path to TOML policy file for granular access control. Overrides `--read-only` |
| `--database-url` | -- | `REDIS_URL` | -- | Redis URL for direct database connections |
| `--cluster` | -- | `REDIS_CLUSTER` | `false` | Enable Redis Cluster mode for direct database connections |
| `--client-name` | -- | `REDIS_CLIENT_NAME` | `redisctl-mcp` | Client name shown in Redis `CLIENT LIST` |
| `--tools` | -- | -- | -- | Comma-delimited toolset/sub-module selection (see below) |
| `--skills-dir` | -- | `REDISCTL_MCP_SKILLS_DIR` | -- | Custom skill directory; adds to or overrides embedded resources and prompts |
| `--host` | -- | -- | `127.0.0.1` | HTTP bind host (HTTP transport only) |
| `--port` | -- | -- | `8080` | HTTP bind port (HTTP transport only) |
| `--max-concurrent` | -- | -- | `10` | Maximum concurrent requests |
| `--request-timeout-secs` | -- | -- | `30` | Request timeout in seconds (HTTP transport only) |
| `--log-level` | -- | `RUST_LOG` | `info` | Log level |
| -- | -- | `REDISCTL_MCP_OUTPUT_DIRS` | working directory | Directories `cloud_quick_database` may write credentials into, separated like `PATH` (`:` on Unix, `;` on Windows) |

!!! note "Where credentials may be written"
    `cloud_quick_database` writes a connection string to a file, so its destination is
    constrained: the name has to be an env file (`.env`, `.env.local`, `something.env`) **and**
    the directory has to be the server's working directory or one named in
    `REDISCTL_MCP_OUTPUT_DIRS` (separated like `PATH`, so a Windows drive letter survives). The destination is resolved through symlinks before the check, so
    a link in any part of the path cannot carry the write outside a permitted directory.

    Absolute paths are still accepted — the server's working directory is often not the caller's
    project — which is why the directory list exists. The CLI's
    `cloud workflow quick-database` is unaffected: it takes its path from whoever is at the
    terminal, not from a model.

!!! warning "HTTP transport is preview and does not provide built-in authentication"
    Keep the default loopback bind unless the server is protected by a trusted
    gateway or reverse proxy that provides authentication, authorization, and
    TLS. Do not expose an unprotected `redisctl-mcp` HTTP endpoint to an
    untrusted network.

    Stdio is the stable 1.0 transport. See the
    [MCP Compatibility and Catalog](compatibility.md) for the detailed MCP contract.

## The `--tools` Flag

By default, the MCP server loads all compiled-in toolsets. With `--tools`, you control exactly which toolsets and sub-modules are active. This is useful when you want to:

- Reduce the tool surface to what you actually need
- Keep token usage low by exposing fewer tool descriptions
- Scope an AI assistant to a specific domain (e.g., Cloud only)

### Syntax

```
--tools <spec>[,<spec>...]
```

Each `<spec>` is either:

- **Bare name** -- loads all sub-modules for that toolset: `cloud`, `enterprise`, `database`, `app`
- **Colon syntax** -- loads a single sub-module: `cloud:subscriptions`, `enterprise:observability`

Specs are comma-delimited. You can mix bare and colon forms freely.

### Resolution Priority

The server resolves which toolsets to load in this order:

1. **Explicit `--tools`** -- always wins when provided
2. **Auto-detect from profiles** -- infers toolsets from your configured profile types (e.g., a Cloud profile enables the `cloud` toolset)
3. **All compiled-in features** -- fallback when neither of the above applies

!!! note
    Toolsets marked `enabled = false` in a policy file remain unavailable even
    when selected explicitly with `--tools`.

### Available Toolsets and Sub-Modules

| Toolset | Sub-modules | Total Tools |
|---------|-------------|-------------|
| `cloud` | `subscriptions`, `account`, `networking`, `fixed`, `provisioning`, `raw` | 150 |
| `enterprise` | `cluster`, `databases`, `rbac`, `observability`, `proxy`, `services`, `raw` | 84 |
| `database` | `server`, `keys`, `structures`, `diagnostics`, `json`, `search`, `aliases`, `bulk`, `raw` | 147 |
| `app` | *(none -- flat toolset)* | 8 |
| *(system)* | *(always loaded)* | 2 |

The two system tools (`list_available_tools` and `show_policy`) are always registered regardless of `--tools` selection.

### Examples

**Cloud only** -- all Cloud sub-modules (150 tools + system):

```bash
redisctl-mcp --profile my-cloud --tools cloud
```

**Cloud subscriptions and networking only** (87 tools + system):

```bash
redisctl-mcp --profile my-cloud --tools cloud:subscriptions,cloud:networking
```

**Enterprise monitoring** -- cluster info + observability (35 tools + system):

```bash
redisctl-mcp --profile my-re --tools enterprise:cluster,enterprise:observability
```

**Database only** -- direct Redis operations (147 tools + system):

```bash
redisctl-mcp --database-url redis://localhost:6379 --tools database
```

**Minimal Cloud** -- just account info and subscriptions (69 tools + system):

```bash
redisctl-mcp --profile my-cloud --tools cloud:account,cloud:subscriptions
```

**Everything except database** -- Cloud + Enterprise + profile management:

```bash
redisctl-mcp --profile my-cloud --profile my-re --tools cloud,enterprise,app
```

**Mixed selective and bare** -- all Enterprise + specific Cloud sub-modules:

```bash
redisctl-mcp --tools enterprise,cloud:subscriptions,cloud:account
```

### Bare-Overrides-Selective Rule

If you specify both a bare name and colon-syntax for the same toolset, the bare name wins. For example:

```bash
# "cloud" overrides "cloud:subscriptions" -- all Cloud sub-modules are loaded
--tools cloud:subscriptions,cloud
```

This makes it easy to "upgrade" a selective choice to the full toolset without removing the specific entries.

### Error Behavior

The server exits with an error if:

- An unknown toolset name is used (e.g., `--tools nosuch`)
- An unknown sub-module is used (e.g., `--tools cloud:nosuch`)
- A sub-module is specified for `app`, which has no sub-modules (e.g., `--tools app:anything`)

Error messages include the list of valid toolset or sub-module names.

## Safety Tiers

Every MCP tool carries annotation hints that describe its safety characteristics:

- `readOnlyHint = true` -- reads data, never modifies state
- `destructiveHint = false` -- writes data but is non-destructive (create, update, backup)
- `destructiveHint = true` -- irreversible operation (delete, flush)

The server enforces three safety tiers that control which categories of operations are permitted:

| Tier | Flag / Policy Value | Behavior |
|------|-------------------|----------|
| **Read-only** | `--read-only` (default) / `"read-only"` | Only tools with `readOnlyHint = true` |
| **Read-write** | -- / `"read-write"` | Reads + non-destructive writes (`destructiveHint = false`) |
| **Full** | `--read-only=false` / `"full"` | All operations including destructive ones |

The `--read-only` CLI flag maps to read-only (`true`, default) and full (`false`) tiers. For the intermediate read-write tier, use a policy file.

Tools that fall outside the active tier are hidden from the AI and return an "unauthorized" error if called directly.

### Protected `CONFIG SET` parameters

`redis_config_set` is a write tool (available from the read-write tier up). Regardless of tier, it refuses security-sensitive parameters with a `config parameter '<name>' is blocked for safety` error before sending anything to Redis. The protected groups are:

- authentication (`requirepass`, `masterauth`, `masteruser`, `aclfile`)
- persistence paths and process settings (`dir`, `dbfilename`, `appendfilename`, `pidfile`, `logfile`, `unixsocket`, ...)
- bind, port and TLS settings
- replication topology (`replicaof`, `slaveof`)
- command-surface switches (`rename-command`, `enable-debug-command`, `enable-module-command`, `enable-protected-configs`, `loadmodule`, `include`)

Operational parameters such as `maxmemory`, `maxmemory-policy`, `slowlog-log-slower-than`, `save` and `appendonly` remain settable. `redis_command`, alias and bulk-load paths apply the same refusal to `CONFIG SET`.

## Policy Files

Policy files give you granular control beyond the `--read-only` flag. A policy file is a TOML document that configures the safety tier, per-toolset overrides, explicit allow/deny lists, tool visibility presets, and audit logging.

!!! warning
    When a policy file is active, it overrides `--read-only`. The policy file is the authoritative source for safety configuration.

### Policy File Resolution

The server looks for a policy file in this order:

1. **`--policy` flag** -- explicit path always wins
2. **`REDISCTL_MCP_POLICY` env var** -- path from environment
3. **Default location** -- `~/.config/redisctl/mcp-policy.toml` (Linux/macOS)
4. **Built-in default** -- read-only tier with raw API tools denied

```bash
# Explicit path
redisctl-mcp --profile my-profile --policy /path/to/mcp-policy.toml

# Environment variable
REDISCTL_MCP_POLICY=/path/to/mcp-policy.toml redisctl-mcp --profile my-profile

# Auto-discovered from default location (no flags needed)
# Place your file at ~/.config/redisctl/mcp-policy.toml
redisctl-mcp --profile my-profile
```

Use the `show_policy` system tool at runtime to see which policy is active and where it was loaded from.

### Full TOML Schema

```toml
# Global default safety tier: "read-only" (default), "read-write", or "full"
tier = "read-write"

# Deny entire categories globally (currently supports "destructive")
deny_categories = ["destructive"]

# Global explicit allow list -- these tools are allowed regardless of tier
allow = ["backup_database"]

# Global explicit deny list -- these tools are always blocked (wins over allow)
deny = ["flush_database", "delete_subscription"]

# Per-toolset overrides
[cloud]
enabled = true           # true (default) or false to disable the entire toolset
tier = "read-write"      # overrides the global tier for Cloud tools
allow = []               # per-toolset allow list
deny = []                # per-toolset deny list

[enterprise]
enabled = true
tier = "read-only"

[database]
tier = "read-only"
allow = ["redis_set", "redis_expire"]  # allow specific writes despite read-only tier
allow_url_override = false  # require operator opt-in for per-call Redis URLs

[app]
# app toolset has no sub-modules; omit to use global defaults

# Tool visibility presets
[tools]
preset = "all"           # "all" (default) or "essentials"
include = []             # add specific tools on top of the preset
exclude = []             # remove specific tools from the resolved set

# Audit logging
[audit]
enabled = false          # enable/disable audit logging
level = "all"            # "all", "writes", "destructive", or "denied"
include_args = false     # include tool arguments in log entries
redact_fields = ["password", "secret_key"]  # redact sensitive fields
```

All fields are optional. An empty file is equivalent to the default read-only policy.

### Per-call Redis URLs

The legacy database tools retain their optional `url` input. By default,
executing a tool against an explicit per-call URL is denied before profile
resolution or connection cache access. Supply credentials through the operator-configured startup URL
(`--database-url` or `REDIS_URL`) or a configured database profile. A tool call
can select a configured profile with its `profile` input.

Operators who need the legacy URL precedence can enable it in the policy file:

```toml
[database]
allow_url_override = true
```

With this setting, a valid, credential-free tool `url` takes precedence over
`profile` and the startup target. Credentials in URL userinfo or query
parameters, including `user` and `pass` for Unix sockets, cause a policy denial
before connection or cache access. Redis connection options such as the
database number and protocol remain available. A `redis_command` dry run can
preview a valid, credential-free URL at either policy setting. It only validates
the URL. A malformed URL records `resolution_failed` in the audit event.

The setting is independent of safety tiers and tool allow lists. Operators set
it in `[database]`. The experimental `redis-mcp` backend uses a fixed target.
`show_policy` reports the setting as `database_url_override_allowed`.

The legacy backend retains up to 16 cached database connections per server
state, keyed by resolved URL. Inserting a connection into a full cache evicts
the oldest cached insertion. Calls that already hold a connection can continue
using it. The host checks a cached connection before reuse and reconnects if
the check fails.

### Evaluation Order

When a tool is invoked, the policy evaluates access in this order:

1. **Global deny list** -- if the tool is in `deny`, it is blocked
2. **Per-toolset deny list** -- if the tool is in its toolset's `deny`, it is blocked
3. **Category deny** -- if `deny_categories` includes `"destructive"` and the tool has `destructiveHint = true`, it is blocked
4. **Global allow list** -- if the tool is in `allow`, it is permitted (overrides tier)
5. **Per-toolset allow list** -- if the tool is in its toolset's `allow`, it is permitted (overrides tier)
6. **Per-toolset tier** -- if the toolset has a `tier` override, evaluate the tool's annotations against it
7. **Global tier** -- evaluate the tool's annotations against the global `tier`

Key rules:

- **Deny always wins over allow.** A tool in both `allow` and `deny` is blocked.
- **Per-toolset tier overrides global tier** for tools in that toolset.
- **Allow lists override tier restrictions.** You can allow specific write tools even at read-only tier.

### Per-Toolset Overrides

Each toolset (`cloud`, `enterprise`, `database`, `app`) can have its own policy section that overrides the global settings:

```toml
# Global: read-only
tier = "read-only"

# Cloud: allow non-destructive writes
[cloud]
tier = "read-write"

# Enterprise: stay read-only (inherits global)

# Database: read-only but allow SET and EXPIRE
[database]
allow = ["redis_set", "redis_expire"]
```

You can also disable an entire toolset, preventing its tools from being registered at all:

```toml
[enterprise]
enabled = false

[database]
enabled = false
```

!!! note
    `enabled = false` prevents tools from being registered with the MCP router. This is different from deny lists, which register the tool but block invocation. Disabled toolsets save memory and reduce tool discovery noise.

### Raw API and arbitrary-command tools

Three "raw" passthrough tools provide direct API/command access:

- `cloud_raw_api` -- arbitrary Redis Cloud API calls
- `enterprise_raw_api` -- arbitrary Redis Enterprise API calls
- `redis_command` -- arbitrary Redis commands

These are powerful but potentially dangerous. By default (when no policy file is loaded), all three are denied. When you load a custom policy file, raw tools follow normal tier/allow/deny rules -- they are not auto-denied.

Three additional database tools accept or replay caller-supplied Redis commands:

- `redis_bulk_load` -- executes an arbitrary batch after preflighting the entire batch
- `redis_alias_set` -- validates and stores an arbitrary command sequence
- `redis_alias_run` -- revalidates and executes a stored command sequence

All four Redis command surfaces (`redis_command`, bulk loading, alias creation, and alias execution)
use the same command normalizer and safety classifier. `redis_command`, `redis_bulk_load`, and
`redis_alias_run` are conservatively advertised as destructive and therefore require Full policy
for discovery by default. `redis_alias_set` is advertised as a write because it only stores the
sequence. Commands the classifier does not recognize are treated as destructive.

An explicit allow can expose an arbitrary-command tool below its advertised tier, but it does not
raise the runtime safety ceiling. For example, an allowed raw-command tool under Read-only may run
a classified read, while a write still requires Read-write and a destructive or unknown command
still requires Full. An allow for bulk or alias execution grants its base write behavior, but
dynamically destructive or unknown commands still require the effective Full tier. Deny rules and
the `destructive` category deny retain their documented precedence.

Some commands are blocked at every policy tier because they can change shared connection state,
pin a pooled connection, alter server process or replication state, or bypass the normal safety
model. These include:

- connection and session changes such as `AUTH`, `HELLO`, `SELECT`, transactions, watches,
  subscriptions, and read-mode changes;
- blocking operations such as the blocking list and sorted-set families, `WAIT`, `WAITAOF`, and
  `XREAD` or `XREADGROUP` when used with `BLOCK`;
- process, persistence, replication, failover, and flush commands such as `SHUTDOWN`, `DEBUG`,
  `SAVE`, `BGSAVE`, `BGREWRITEAOF`, `REPLICAOF`, `FAILOVER`, `FLUSHDB`, and `FLUSHALL`; and
- unsafe administrative variants in the `CONFIG`, `ACL`, `CLIENT`, `CLUSTER`, and `MODULE`
  families, plus `SCRIPT DEBUG`.

Read-only administrative variants such as `CONFIG GET`, `ACL WHOAMI`, `CLIENT INFO`, and
`MODULE LIST` remain available. Prefer dedicated MCP tools when one exists: their fixed behavior
and static safety annotations allow narrower policies than an arbitrary-command surface.

To explicitly enable raw tools in a policy file:

```toml
tier = "full"
# raw tools are allowed because tier is full and deny list is empty
```

To enable raw tools selectively:

```toml
tier = "read-only"
allow = ["redis_command"]  # expose it, while runtime classification still limits it to reads
```

To keep raw tools denied in a custom policy:

```toml
tier = "full"
deny = ["cloud_raw_api", "enterprise_raw_api", "redis_command"]
```

!!! tip
    The shared classifier is applied before any raw command, bulk batch, or alias sequence runs.
    Alias commands are checked both when stored and when replayed, so a blocked command cannot be
    smuggled through a previously created alias.

## Presets

Presets control tool **visibility** -- which tools are presented to the AI model. This is independent of `--tools` (which controls what is *loaded*) and safety tiers (which control what is *permitted*).

Two presets are available:

| Preset | Description |
|--------|-------------|
| `"all"` | Every loaded tool is visible (default) |
| `"essentials"` | A curated subset per toolset: ~20 Cloud, ~18 Enterprise, ~15 Database, all 8 App tools |

Configure presets in the policy file:

```toml
[tools]
preset = "essentials"
include = ["enterprise_raw_api"]  # add tools on top of the preset
exclude = ["flush_database"]      # remove tools from the resolved set
```

!!! tip
    Use the `list_available_tools` system tool at runtime to see which tools are active vs. hidden under the current preset. This lets you discover tools you might want to add to the `include` list.

## Practical Examples

### Read-only exploration (default)

No policy file needed. Just run the server:

```bash
redisctl-mcp --profile my-profile
```

### Development environment with writes

Allow creates and updates, but block destructive operations:

```toml
# ~/.config/redisctl/mcp-policy.toml
tier = "read-write"
```

### Production monitoring

Read-only with only Cloud and Enterprise, no database tools:

```toml
tier = "read-only"

[database]
enabled = false
```

### CI/CD automation

Full access with audit logging enabled:

```toml
tier = "full"

[audit]
enabled = true
level = "writes"
include_args = true
redact_fields = ["password", "secret_key", "api_key"]
```

### Locked-down shared environment

Read-only globally, allow specific Cloud writes, deny all destructive operations:

```toml
tier = "read-only"
deny_categories = ["destructive"]

[cloud]
tier = "read-write"
deny = ["delete_subscription", "delete_database"]
```

### Minimal tool surface

Essentials preset with a few additions:

```toml
tier = "read-write"

[tools]
preset = "essentials"
include = ["get_enterprise_crdb", "list_enterprise_crdb"]
exclude = ["flush_database"]
```

## Choosing the Right Approach

| Goal | Approach |
|------|----------|
| Quick read-only exploration | Default settings (no extra flags) |
| Allow writes but not destructive ops | Policy file with `tier = "read-write"` |
| Full access for development | `--read-only=false` or policy with `tier = "full"` |
| Limit to one product (Cloud or Enterprise) | `--tools cloud` or `--tools enterprise` |
| Reduce tool surface within a product | `--tools cloud:subscriptions,cloud:account` |
| Curate which tools the AI sees | Policy file with `preset = "essentials"` |
| Fine-grained per-tool control | Policy file with `allow` / `deny` lists |
| Per-toolset safety levels | Policy file with `[cloud]`, `[enterprise]` sections |
| Block all destructive ops regardless of tier | Policy file with `deny_categories = ["destructive"]` |
| Enable raw API passthrough | Policy file with `tier = "full"` (or `allow` specific raw tools) |

## Next Steps

- [Tools Reference](tools-reference.md) -- see what tools are available per toolset and sub-module
- [Getting Started](getting-started.md) -- installation and IDE setup
- [Advanced Usage](advanced-usage.md) -- JMESPath integration and analytics
