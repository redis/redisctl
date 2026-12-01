# Testing redisctl

This document describes how redisctl is tested: the local test tiers, what each one needs,
which suites are gated behind Docker, and what CI enforces on a pull request.

## Quick reference

Run these checks locally.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Routine tests can use local mock servers and need neither Docker nor live account
credentials. Cargo may need network access to fetch dependencies. By default, Cargo
skips tests marked `#[ignore]`; use `-- --ignored` to select them.

## Prerequisites

- Rust stable. The workspace minimum is 1.90 (`rust-version` in [Cargo.toml](Cargo.toml)).
- Docker for the live suites in [Tier 4](#tier-4-live-docker-suites). The Enterprise
  demo tests also use `curl` to probe the cluster.

## Test tiers

### Tier 1: unit tests

In-crate `#[cfg(test)]` modules next to the code they cover, across all three crates
(`redisctl`, `redisctl-core`, `redisctl-mcp`). These cover config parsing, credential
resolution, error classification, output formatting, progress reporting, and MCP tool
registration.

```bash
cargo test --package redisctl-core --lib --all-features
cargo test --package redisctl --bins --all-features
cargo test --package redisctl-mcp --lib --bins --all-features
```

The target flags differ per package on purpose. `redisctl` is bin-only and has no lib
target, so `--lib` errors there; `redisctl-core` has no bin. `--bins` matters for
`redisctl-mcp` because the MCP safety-tier registration tests live in `main.rs`.

### Tier 2: integration tests

Representative integration tests from the [CLI](crates/redisctl/tests),
[core](crates/redisctl-core/tests), and [MCP](crates/redisctl-mcp/tests) test directories,
compiled as separate test binaries.

| File | Covers |
| --- | --- |
| `crates/redisctl/tests/cli_basic_tests.rs` | argument parsing, help text, command surface |
| `crates/redisctl/tests/cli_integration_mocked_tests.rs` | full command runs against mock HTTP servers |
| `crates/redisctl/tests/cli_profile_tests.rs` | profile resolution, env overrides, config files |
| `crates/redisctl/tests/cloud_output_test.rs` | output-format rendering |
| `crates/redisctl-core/tests/config_edge_cases.rs` | configuration edge cases |
| `crates/redisctl-core/tests/workflow_tests.rs` | async workflow behavior |

```bash
cargo test --workspace --test '*' --all-features
```

### Tier 3: MCP request-shape tests

[`cloud_tools.rs`](crates/redisctl-mcp/tests/cloud_tools.rs) and
[`enterprise_tools.rs`](crates/redisctl-mcp/tests/enterprise_tools.rs) drive the MCP tools
against [wiremock](https://docs.rs/wiremock) servers. They assert on the exact request a
tool produces (path, query string, JSON body) and on how it parses the response, so a
breaking change in an upstream API client surfaces as a failing assertion rather than a
runtime surprise. They need no Docker and run as part of Tier 2's command.

```bash
cargo test --package redisctl-mcp --test cloud_tools --all-features
cargo test --package redisctl-mcp --test enterprise_tools --all-features
```

### Tier 4: live Docker suites

These live tests are marked `#[ignore]`. The Linux integration job runs selected Redis
and Redis Stack cases in pull-request CI. The broader runs below need a Docker daemon
and, for the Enterprise suites, a running demo cluster.

#### Redis and Redis Stack

Container lifecycle is managed by `docker-wrapper`, which starts and removes containers
itself. A running Docker daemon is the only prerequisite.

```bash
cargo test -p redisctl-mcp --test redis_tools --all-features -- --ignored --nocapture
cargo test -p redisctl-mcp --test redis_stack_tools --all-features -- --ignored --nocapture
cargo test -p redisctl --test docker_wrapper_tests --all-features -- --ignored --nocapture
```

Set `REUSE_CONTAINERS=1` to keep a container alive between runs, which is much faster when
iterating:

```bash
REUSE_CONTAINERS=1 cargo test -p redisctl-mcp --test redis_tools --all-features -- --ignored --nocapture
```

#### Redis Enterprise

Start the [demo cluster](docker/docker-compose.enterprise-demo.yml) first and wait for
the init container to finish provisioning.

```bash
docker compose -f docker/docker-compose.enterprise-demo.yml up -d
docker compose -f docker/docker-compose.enterprise-demo.yml logs -f redis-enterprise-init
```

The Compose file provisions the cluster. The CLI fixture supplies these variables
to its subprocesses. The MCP fixture uses the local demo endpoint and credentials directly.

| Variable | Value |
| --- | --- |
| `REDIS_ENTERPRISE_URL` | `https://localhost:9443` |
| `REDIS_ENTERPRISE_USER` | `admin@redis.local` |
| `REDIS_ENTERPRISE_PASSWORD` | `Redis123!` |
| `REDIS_ENTERPRISE_INSECURE` | `true` |

Then run the suites:

```bash
# MCP tools against the live cluster
cargo test -p redisctl-mcp --features enterprise,test-support \
  --test enterprise_mcp_docker_integration_tests \
  -- --ignored --test-threads=1

# CLI commands against the live cluster
cargo test -p redisctl --test enterprise_docker_integration_tests \
  --all-features -- --ignored
```

`--test-threads=1` matters for the MCP suite: several tests mutate shared cluster state and
are serialized deliberately.

Tear down when you are done:

```bash
docker compose -f docker/docker-compose.enterprise-demo.yml down -v
```

Both Enterprise suites probe the cluster and return early with a
`Skipping: Docker Redis Enterprise not available` message on stderr if it does not respond.
Use `--nocapture` to check for these skips even when Cargo reports a pass.

## Feature flags

`redisctl-mcp` gates code behind `cloud`, `enterprise`, `database`, `http`, and
`secure-storage`, all on by default. The [MCP manifest](crates/redisctl-mcp/Cargo.toml)
also declares `required-features` for integration targets. Both `test-support` and
`database-mcp-pilot` are opt-in. The pilot integration target uses a source-level
feature gate and runs zero tests without `database-mcp-pilot`.

Among the manifest-gated targets,
`redis_tools` and `redis_stack_tools` require `database` and `test-support`, while
`enterprise_mcp_docker_integration_tests` requires `enterprise` and `test-support`.
Use `--all-features` or enable the features required by the target and its source-level
`#![cfg(...)]` attributes. A source-level gate can leave a test binary with zero tests.

## What CI enforces

[CI](.github/workflows/ci.yml) runs on every pull request, including documentation-only and
stacked ones, on merge groups requesting checks, and on pushes to `main` that pass its path filter.

| Job | Command | Required by `CI Status` |
| --- | --- | --- |
| Quick Checks | `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo check -p redisctl-core` | yes |
| Unit Tests (per package) | `cargo test --package <pkg> <targets> --all-features` | yes |
| Integration Tests | `cargo test --workspace --test '*' --all-features` plus selected ignored tests | yes |
| Build (ubuntu) | `cargo build --release --bin redisctl` and `cargo test --workspace --all-features` (including doctests) | yes |
| npm Wrapper Tests | `npm test` in [npm/redisctl](npm/redisctl) | yes |
| Security Audit | `cargo audit --deny warnings` | yes |
| Cargo Deny | `cargo deny --all-features check` for advisories, bans, licenses, and sources | yes |
| Build (macOS, Windows) | `cargo build --release --bin redisctl` | no, `continue-on-error` |
| Code Coverage | `cargo tarpaulin --workspace --all-features --out xml --timeout 300` and Codecov on `refs/heads/main` after unit and integration tests | no |

`CI Status` requires all jobs marked yes to succeed.

The Linux integration job explicitly selects ignored Redis JSON and Search regressions,
selected cases from the [Redis](crates/redisctl-mcp/tests/redis_tools.rs) and
[Redis Stack](crates/redisctl-mcp/tests/redis_stack_tools.rs) suites, fixed-target
[MCP pilot tests](crates/redisctl-mcp/tests/database_pilot.rs), and
[extended-attribute tests](crates/redisctl/tests/unix_xattr_roundtrip.rs) on `/dev/shm`.
See `test-integration` in [CI](.github/workflows/ci.yml) for the exact targets, filters,
and fixtures. The pilot uses local `redis-server` and `redis-cli`. Its TLS fixture also
requires OpenSSL and a TLS-enabled server. The extended-attribute suite needs a
filesystem with large xattr support. Set `REDISCTL_XATTR_TEST_DIR` to override the
default temporary directory.

- [Documentation](.github/workflows/docs.yml) filters by path on pull requests and
  pushes to `main`. Markdown lint and link check steps allow failure. Rust documentation
  runs `cargo doc -p redisctl-mcp --no-deps` and `cargo doc --workspace --no-deps --all-features`,
  both with `RUSTDOCFLAGS="-D warnings"`. Rustdoc errors fail that job.
  `Documentation Status` reports all four job results and requires only the strict MkDocs
  build to succeed.
- [Cargo Deny](.github/workflows/cargo-deny.yml) and [Security Audit](.github/workflows/security.yml)
  are called by CI and also run on weekly and daily schedules, respectively.

For a manual smoke check, use an authorized Enterprise test cluster or Cloud test account
to verify authentication and a read-only operation, such as listing databases or subscriptions.
See the [CLI quickstart](docs/docs/getting-started/quickstart.md) and the
[Enterprise](docs/docs/mcp/enterprise-quickstart.md) or [Cloud MCP quickstart](docs/docs/mcp/cloud-quickstart.md).
For a packaged release candidate, check the installed artifact's version and help on the
target platform and repeat the read-only check with that artifact.

## Adding tests

- Put a unit test next to the code it covers; put a test that runs a whole command or tool in
  `crates/<crate>/tests/`.
- Prefer a wiremock-backed test over a live one. Reach for a live Docker test only when the
  behavior cannot be represented faithfully by a mock, such as server-side state transitions
  or genuine async task polling.
- Mark anything that needs Docker `#[ignore = "Requires Docker"]` (or a more specific reason)
  so routine Cargo test runs skip it.
- When you fix a polling, workflow, or output-format bug, add the regression test in the same
  pull request.

See [CONTRIBUTING.md](CONTRIBUTING.md) for branch, commit, and pull-request conventions.
