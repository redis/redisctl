# redisctl-mcp plugin compatibility spike

Experimental work for [#1202](https://github.com/redis/redisctl/issues/1202).
This package wraps the existing Rust stdio server; it does not install binaries,
store credentials, provision Redis, or change the database backend/default.
It has not been published to a public plugin directory.

## What is packaged

- Portable `redisctl-mcp/plugin.json` and `mcp.json` for local Codex.
- Claude Code adapter: `.claude-plugin/plugin.json` and `.mcp.json`.
- An explicit read-only policy, with raw passthrough, `profile_show`,
  `redis_config_get` and `get_enterprise_database` denied. The server handles
  response redaction separately from the tool policy.
- Three native skills generated from `crates/redisctl-mcp/skills/`: setup,
  Enterprise health check, and data exploration. Their source bodies stay shared;
  a generated preamble adds plugin discovery, scope, and safety guidance.
- Separate experimental Claude and Codex marketplace catalogs under this directory.

There are no hooks, installers, agents, or background processes. The MCP process
is launched only by an enabled client connection. Native skills help clients
discover workflows; the server's effective policy, not skill text, enforces tool
access. A health-check GO result is not approval to change infrastructure.

## Prerequisites

Before enabling the plugin, install a trusted local `redisctl-mcp` release
containing the server-side redaction fix for the Enterprise database list.
The official [redisctl-mcp-v0.14.0 release](https://github.com/redis/redisctl/releases/tag/redisctl-mcp-v0.14.0)
is the first tagged MCP release verified to contain [#1309](https://github.com/redis/redisctl/pull/1309)
and includes embedded skills.

Check the executable on the client's PATH before enabling either registration.
Run this in your own terminal using the same PATH the client uses, or invoke
the exact executable by absolute path. The command needs no credentials or
Redis connection.

```sh
redisctl-mcp --version
```

The verified release prints `redisctl-mcp 0.14.0`. Confirm the binary came from
a trusted installation and that the client resolves it. If you use another
release, verify that it includes #1309. If you cannot establish the version,
provenance, or the client's executable, leave the plugin disabled (or disable
it if already enabled) and stop before running the Enterprise health check.
The generated registrations resolve `redisctl-mcp` on PATH. Binary discovery,
automatic version enforcement, and distribution are separate installation work.

For new profiles, the companion `redisctl` CLI must also be installed. The user
enters credentials via `redisctl profile init` in their own terminal, never in
chat, a model-visible terminal, plugin files, or tool arguments. Use existing
profiles where possible, and restart the MCP connection after profile changes.
Secure-storage/helper improvements remain tracked separately in #1173.

The spike uses the existing default target selection. Profile selection through
the non-secret `REDISCTL_PROFILE` requires the client to forward it to the MCP
server; exporting a variable to the client alone is not proof of forwarding.
Use documented client controls where available, restart, and confirm the target
through non-secret metadata before operations. If it cannot be confirmed, stop.
Do not enable the plugin alongside a manual
registration for the same target without reviewing possible duplicate servers.
Automatic migration/deduplication and per-client target selection UI are later
epic work, not part of this package.

## Claude Code: session-only trial

From the repository root, after reviewing the package:

```sh
claude plugin validate ./plugins/redisctl-mcp --strict
claude --plugin-dir ./plugins/redisctl-mcp plugin details redisctl-mcp
claude --plugin-dir ./plugins/redisctl-mcp
```

In that session, inspect `/mcp` and invoke `/redisctl-mcp:redisctl-setup`.
The other native skills are `/redisctl-mcp:enterprise-health-check` and
`/redisctl-mcp:data-explorer`. Do not invoke an operational skill until the user
has approved its target and read scope. Ending the session removes the inline
plugin; it does not delete profiles or credentials.

The optional Claude marketplace root is `./plugins`, with its catalog at
`plugins/.claude-plugin/marketplace.json`. Adding/installing from that marketplace
is a deliberate user action. An isolated macOS fixture has exercised local install,
native MCP health checking, skill inventory, and uninstall; it did not alter the
operator's personal Claude state or connect to Redis. Claude Code 2.1.295 reports
local marketplace packages as reading from the source folder in place, so that
result is not proof of installed-cache relocation or upgrade behavior.

## Local Codex: repository marketplace

The Codex marketplace root is also `./plugins`, not the repository root. Its
catalog is `plugins/.agents/plugins/marketplace.json`, and `source.path` resolves
relative to `plugins`. From the repository root, a user can deliberately add it:

```sh
codex plugin marketplace add ./plugins
codex plugin list --marketplace redisctl-experimental --available --json
codex plugin add redisctl-mcp@redisctl-experimental
```

These commands change the user's plugin configuration. The metadata inspector
does not run them; the installation fixture runs them only inside a disposable,
network-disabled container with no personal configuration mounted.
Inspect `/mcp` in a new local session and
run the namespaced setup skill. Disable/uninstall using the client's plugin
controls; preserve existing Redis profiles and credentials. See the dated
compatibility checkpoints for installed-cache launch and uninstall evidence.
Upgrade, rollback, model-driven skill use, and Desktop/IDE UI remain untested.

This local stdio package is not a hosted ChatGPT plugin. Current OpenAI public
submission requires a remote HTTPS MCP endpoint or separately arranged local
support. Do not expose redisctl-mcp's unauthenticated HTTP listener to satisfy
that requirement. Hosted authentication and public distribution need separate
decisions.

## Regenerate and test

Python 3.11+ is used only for developer generation/tests, not to launch the
plugin's Rust server. Generated files are committed so consumers need no Python.
Package versions come from `[workspace.package].version` in the root Cargo.toml.
Regenerate the committed metadata whenever that version or a packaged skill/policy
changes, including in a release preparation branch. Generation refuses unexpected
skill files/directories rather than deleting them or silently packaging stale skills.
The setup body has one tested plugin-specific adaptation: select a profile through
the user's non-secret `REDISCTL_PROFILE` and restart, never edit cached MCP launch
configuration or create a duplicate registration to bypass the packaged policy.

```sh
python3 plugins/build_plugin.py
python3 plugins/build_plugin.py --check
python3 -m unittest discover -s plugins/tests -p 'test_*.py' -v
cargo test -p redisctl-mcp --test plugin_package
```

Native metadata inspection does not install the plugin or run a model:

```sh
claude plugin validate ./plugins/redisctl-mcp --strict --json
claude plugin validate ./plugins/.claude-plugin/marketplace.json --strict --json
claude --plugin-dir ./plugins/redisctl-mcp plugin details redisctl-mcp
python3 plugins/tests/inspect_codex.py
```

Native Claude installation trial (macOS only, no model request):

```sh
python3 plugins/tests/inspect_claude.py --binary target/debug/redisctl-mcp
python3 plugins/tests/inspect_claude.py --missing-binary
```

To exercise the Rust protocol from both generated configurations:

```sh
cargo build -p redisctl-mcp
python3 plugins/tests/smoke_stdio.py --binary target/debug/redisctl-mcp --client claude
python3 plugins/tests/smoke_stdio.py --binary target/debug/redisctl-mcp --client codex
```

The harness relocates the package to a temporary path containing spaces, clears
credential/target environment values, isolates config, and calls only protocol
discovery, policy inspection, and an unavailable profile-creation tool with a
schema-valid but deliberately invalid deployment type. Even if the policy is
accidentally removed, that probe cannot create a profile; only an explicit
`Unauthorized: profile_create` error counts as policy-denial evidence. On macOS,
sandbox-exec blocks both operator config locations and
all network access; it must not fall back to unsandboxed execution. Linux uses
a disposable XDG config root. Windows and other unverified platforms are rejected
before starting the server; environment rewriting is not native isolation proof.
Only macOS has local execution evidence so far. Neither harness connects to Redis
or exercises user credential storage. Inspect-Codex reads only package metadata
through the experimental app-server API; it does not start a conversation or MCP
connection. It sets disposable HOME/CODEX_HOME/XDG_CONFIG_HOME directories and a
disposable working directory, not the operator's client home or project cwd.
This developer inspector is not the production installer interface.

RPC cleanup waits for exit, terminates, then kills/reaps an unresponsive child.
Both streams close even on cleanup failures, and an existing protocol failure is
not replaced by a raw cleanup exception. A synthetic POSIX child that ignores
SIGTERM is exercised by the hermetic suite; no installed client is started.

Inspect-Claude installs into a disposable `CLAUDE_CONFIG_DIR` on macOS, checks
the installed registration with native `mcp list` (without `--plugin-dir`), and
uninstalls it. Its sandbox denies network, personal client/Redis configuration
and keychain reads, `/usr/bin/security` execution, and writes outside the fixture.
It uses bare mode and starts no model request. Canonical fixture paths are required
for macOS sandbox subpath rules. This script fails rather than running unsandboxed
or claiming support on another platform.
The missing-binary trial launches Claude by absolute path with an empty executable
search path. It requires a failed connection and an executable lookup error on the
installed redisctl server's health row. Claude Code 2.1.327 labels the executable
in that diagnostic as `stdio`. The fixture verifies the configured `redisctl-mcp`
command separately. It also checks uninstall and verifies that the executable
search directory and marketplace files are preserved.

Native Codex installation trial (requires Docker):

```sh
docker build --platform linux/amd64 -t redisctl-plugin-codex-test:0.160.1-mcp0.14.0 plugins/tests/codex-container
python3 plugins/tests/inspect_codex_install.py
```

The test-only image pins Codex 0.160.1 and verifies the published Linux musl
redisctl-mcp 0.14.0 archive against the release SHA-256. The inspector requires
the connected server to report `serverInfo.version` as `0.14.0` before recording
a pass. The digest check applies to the fixture build, and the version check
applies to the fixture connection. Consumer installs follow the prerequisite
above. The inspector checks installed native plugin skills. Exercising the
server's embedded skill resources and prompts requires separate validation.

The runner mounts only this plugin directory read-only, disables network, drops
capabilities, and uses disposable tmpfs state with a read-only container root.
It does not forward host credentials, mount a Docker socket/home/client config,
or override the operator's HOME/CODEX_HOME. Missing Docker/image or invalid
fixture isolation fails; there is no host-install fallback. It installs from a
marketplace path containing spaces, checks enabled cached skills, starts an
ephemeral thread without `turn/start`, inspects native MCP inventory, calls
`show_policy`, and confirms that profile creation is unavailable. After uninstall,
both the cache and plugin runtime/skills in a fresh app-server connection must
be absent; source package hashes must remain unchanged. No model request or
Redis connection is made. The app-server plugin API is experimental, not a
production integration contract.

The hermetic suite also exercises malformed skill sources, drift/missing generated
files without repair, and a missing executable. Synthetic platform-branch tests
check that credential/target environment values are stripped, unverified platforms
are rejected before process creation, and macOS never retries without its sandbox.
These mocked branches
are harness regressions, not native Windows/Linux install or isolation evidence.

## Evidence and limitations

On December 1, the isolated Linux x86_64 fixture installed the plugin in Codex
CLI 0.160.1 and verified that the running server reported version 0.14.0. Three
cached skills and 67 read-only tools were available. The policy probe passed,
and uninstall removed the cached plugin and its runtime. The trial made no
model requests or Redis connections. On macOS, Claude Code 2.1.327 reported the
expected server health both with the executable installed and with it missing.

The October 9 checks below ran on macOS Apple Silicon and, where noted, in
Linux x86_64 Docker under emulation.

| Check | Result |
| --- | --- |
| Claude Code 2.1.294 strict manifest + marketplace validation | Pass |
| Claude inline component inventory | Three native skills, one MCP server, no hooks/agents |
| Claude disposable local marketplace install → native MCP health → uninstall | Pass on 2.1.295; namespaced installed registration connects, source package preserved |
| Codex CLI 0.160.1 local `plugin/read` | Three `redisctl-mcp:`-namespaced skills and `redisctl` server discovered |
| Codex CLI 0.160.1 disposable Linux x86_64 install → cached MCP launch → uninstall with redisctl-mcp 0.12.1 | Pass: three enabled cached skills, 69 read-only tools, cached policy used, profile creation rejected, fresh runtime/cache removed |
| Rust main-based stdio smoke, both generated configs | 69 read-only tools, 11 embedded skills, profile creation rejected |
| Package moved to a directory containing spaces | Pass in both protocol smokes |
| Hermetic generation/adapter regression suite | Pass |
| Pure Rust package policy regression | Pass |

The historical client fixtures showed native server startup through installed
registrations. The Codex trial also exercised a policy tool call through its
plugin-owned runtime. The checks used no model-driven skill execution or live
Redis onboarding.
Secure setup, real approved connectivity, model-selected namespaced tools,
missing-binary client UX, cache upgrade/rollback, Windows and native Desktop/IDE
journeys, independent review and final-head CI reconciliation remain incomplete.
Keep the PR draft.

## Sources

- [OpenAI plugin packaging](https://developers.openai.com/plugins/build/plugins)
- [Codex MCP configuration](https://developers.openai.com/codex/mcp)
- [Codex app-server protocol and experimental plugin API](https://learn.chatgpt.com/docs/app-server)
- [Claude plugin components](https://code.claude.com/docs/en/plugins/components)
- [Claude configuration-directory isolation](https://code.claude.com/docs/en/env-vars)
- [Agent Plugins schemas](https://agent-plugins.org/schemas/1.0.0/plugin.schema.json)
