//! Direct Redis database tools

mod aliases;
mod bulk;
pub(crate) mod command_safety;
mod connection;
mod diagnostics;
mod json;
mod keys;
mod raw;
mod search;
mod server;
mod structures;

pub(crate) use connection::RedisConnection;

#[allow(unused_imports)]
pub use aliases::*;
#[allow(unused_imports)]
pub use bulk::*;
#[allow(unused_imports)]
pub use diagnostics::*;
#[allow(unused_imports)]
pub use json::*;
#[allow(unused_imports)]
pub use keys::*;
#[allow(unused_imports)]
pub use raw::*;
#[allow(unused_imports)]
pub use search::*;
#[allow(unused_imports)]
pub use server::*;
#[allow(unused_imports)]
pub use structures::*;

use std::sync::Arc;

use redis::IntoConnectionInfo;
use tower_mcp::{McpRouter, ToolError};

use super::SubModule;
use crate::audit::{DatabaseTarget, is_redis_url_credential_key, record_database_target};
use crate::state::AppState;

/// Sub-modules within the Database (Redis) toolset, each with its own tool names and router.
pub const SUB_MODULES: &[SubModule] = &[
    SubModule {
        name: "server",
        tool_names: server::TOOL_NAMES,
    },
    SubModule {
        name: "keys",
        tool_names: keys::TOOL_NAMES,
    },
    SubModule {
        name: "structures",
        tool_names: structures::TOOL_NAMES,
    },
    SubModule {
        name: "diagnostics",
        tool_names: diagnostics::TOOL_NAMES,
    },
    SubModule {
        name: "json",
        tool_names: json::TOOL_NAMES,
    },
    SubModule {
        name: "search",
        tool_names: search::TOOL_NAMES,
    },
    SubModule {
        name: "bulk",
        tool_names: bulk::TOOL_NAMES,
    },
    SubModule {
        name: "raw",
        tool_names: raw::TOOL_NAMES,
    },
    SubModule {
        name: "aliases",
        tool_names: aliases::TOOL_NAMES,
    },
];

/// Get all Database tool names as owned strings.
pub fn tool_names() -> Vec<String> {
    SUB_MODULES
        .iter()
        .flat_map(|sm| sm.tool_names.iter().map(|s| (*s).to_string()))
        .collect()
}

/// Get tool names for a specific sub-module by name.
pub fn sub_tool_names(name: &str) -> Option<&'static [&'static str]> {
    SUB_MODULES
        .iter()
        .find(|sm| sm.name == name)
        .map(|sm| sm.tool_names)
}

/// Build an MCP sub-router for a specific sub-module by name.
pub fn sub_router(name: &str, state: Arc<AppState>) -> Option<McpRouter> {
    match name {
        "server" => Some(server::router(state)),
        "keys" => Some(keys::router(state)),
        "structures" => Some(structures::router(state)),
        "diagnostics" => Some(diagnostics::router(state)),
        "json" => Some(json::router(state)),
        "search" => Some(search::router(state)),
        "bulk" => Some(bulk::router(state)),
        "raw" => Some(raw::router(state)),
        "aliases" => Some(aliases::router(state)),
        _ => None,
    }
}

fn validate_per_call_redis_url(url: &str) -> Result<(), ToolError> {
    let invalid_url = || {
        record_database_target(DatabaseTarget::ResolutionFailed);
        ToolError::new("Invalid per-call Redis URL")
    };
    let parsed = redis::parse_redis_url(url).ok_or_else(invalid_url)?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed
            .query_pairs()
            .any(|(key, _)| is_redis_url_credential_key(&key))
    {
        return Err(ToolError::new(format!(
            "{} Per-call Redis URL credentials are forbidden; use the configured database URL or a configured profile",
            crate::policy::POLICY_DENIED_PREFIX
        )));
    }
    parsed.into_connection_info().map_err(|_| invalid_url())?;
    Ok(())
}

/// Resolve a Redis URL from the provided inputs.
///
/// Resolution order:
/// 1. If `url` is provided, require operator opt-in and a credential-free URL
/// 2. If `profile` is provided, resolve via profile system
/// 3. Fall back to `state.database_url`
/// 4. Otherwise resolve the selected or default database profile
pub(crate) fn resolve_redis_url(
    url: Option<String>,
    profile: Option<&str>,
    state: &AppState,
) -> Result<String, ToolError> {
    if let Some(url) = url {
        if !state.policy().allows_database_url_override() {
            return Err(ToolError::new(format!(
                "{} Per-call Redis URL overrides are disabled; use the configured database URL or a configured profile",
                crate::policy::POLICY_DENIED_PREFIX
            )));
        }
        validate_per_call_redis_url(&url)?;
        record_database_target(DatabaseTarget::Redacted);
        return Ok(url);
    }
    if profile.is_none()
        && let Some(url) = &state.database_url
    {
        record_database_target(DatabaseTarget::ConfiguredUrl);
        return Ok(url.clone());
    }

    match state.resolve_database_profile_url(profile) {
        Ok((url, configured_name)) => {
            record_database_target(DatabaseTarget::Profile(configured_name));
            Ok(url)
        }
        Err(error) => {
            record_database_target(DatabaseTarget::ResolutionFailed);
            Err(match profile {
                Some(name) => ToolError::new(format!(
                    "Failed to resolve database profile '{}': {}",
                    name, error
                )),
                None => ToolError::new(
                    "No Redis URL provided, no profile configured, and no default database URL set",
                ),
            })
        }
    }
}

/// Resolve a Redis URL and return a cached connection (standalone or cluster).
///
/// This is the main entry point for tool handlers. It resolves the URL from
/// the input parameters, then returns a pooled connection (creating one if needed).
pub(crate) async fn get_connection(
    url: Option<String>,
    profile: Option<&str>,
    state: &AppState,
) -> Result<RedisConnection, ToolError> {
    let url = resolve_redis_url(url, profile, state)?;
    state
        .redis_connection_for_url(&url)
        .await
        .map_err(|e| ToolError::new(format!("Connection failed: {}", e)))
}

const MEMORY_INTERPRETATION_NOTE: &str = "\n\nMemory interpretation: A high fragmentation ratio alone does not establish a memory problem. Consider absolute overhead in bytes, allocator metrics and prior peak usage, especially when current allocation is small.";

/// Helper to format Redis values for display
pub(crate) fn format_value(v: &redis::Value) -> String {
    match v {
        redis::Value::Nil => "(nil)".to_string(),
        redis::Value::Int(i) => i.to_string(),
        redis::Value::BulkString(b) => String::from_utf8_lossy(b).to_string(),
        redis::Value::SimpleString(s) => s.clone(),
        redis::Value::Array(arr) => format!(
            "[{}]",
            arr.iter().map(format_value).collect::<Vec<_>>().join(", ")
        ),
        _ => format!("{:?}", v),
    }
}

/// Reconstruct detailed Redis error replies, preserving other diagnostics.
///
/// `redis-rs` splits every error reply on the first space and treats the first
/// word as an error code. That is right for `ERR ...` and `WRONGTYPE ...`, but
/// module errors are often plain sentences ("No such index", "Syntax error at
/// offset 8"), so its `Display` output becomes "No: such index". Rebuilding
/// `code detail` restores the original text for both cases. A code alone does
/// not prove server origin: redis-rs also assigns codes to client-generated
/// errors whose explanation lives in their description, not `detail()`.
/// Without both code and detail, keep `Display` (including bare server codes)
/// rather than discard a description or guess where the error originated.
pub(crate) fn describe_redis_error(err: &redis::RedisError) -> String {
    match (err.code(), err.detail()) {
        (Some(code), Some(detail)) => format!("{code} {detail}"),
        _ => err.to_string(),
    }
}

/// `tool_context` for Redis results that formats the server error faithfully.
///
/// Shadows `tower_mcp::ResultExt::tool_context` inside the Redis tool modules so
/// every handler gets the readable form without per-call changes.
pub(crate) trait RedisResultExt<T> {
    fn tool_context(self, context: impl Into<String>) -> Result<T, tower_mcp::Error>;
}

impl<T> RedisResultExt<T> for Result<T, redis::RedisError> {
    fn tool_context(self, context: impl Into<String>) -> Result<T, tower_mcp::Error> {
        self.map_err(|err| {
            let mut message = format!(
                "{}: {}",
                context.into(),
                describe_redis_error(&err)
            );
            if err.code() == Some("WRONGTYPE") {
                message.push_str(
                    "\nHint: Check the affected key types with redis_type, if permitted, then use a command compatible with those types.",
                );
            }
            tower_mcp::Error::Tool(ToolError::new(message))
        })
    }
}

/// Refuse a TTL of zero or less before it reaches Redis.
///
/// `EXPIRE` and `HEXPIRE` treat a non-positive TTL as "expire now": the key (or
/// hash fields) is deleted immediately. Reporting that as "TTL set" misleads the
/// caller, so the tools reject it up front. `target` names what would be deleted
/// and `remedy` points at the tool that does what the caller likely meant.
pub(crate) fn require_positive_ttl(seconds: i64, target: &str, remedy: &str) -> Result<(), String> {
    if seconds > 0 {
        return Ok(());
    }
    Err(format!(
        "seconds must be positive (got {seconds}): a TTL of 0 or less deletes {target} \
         immediately. {remedy}"
    ))
}

/// Refuse a sample size of zero before any key is scanned.
///
/// A sample size of 0 truncates the scanned keys to nothing, so `redis_hotkeys`
/// would report "No keys found" for a pattern that does match.
pub(crate) fn require_positive_sample_size(sample_size: usize) -> Result<(), String> {
    if sample_size > 0 {
        return Ok(());
    }
    Err(
        "sample_size must be at least 1: a sample size of 0 samples no keys, which \
         would be reported as no matches. Use a positive sample_size."
            .to_string(),
    )
}

/// Refuse a result limit of zero before any key is scanned.
///
/// A limit of 0 truncates every result to nothing, so `redis_keys` and `redis_scan`
/// would report "No keys found" for a pattern that does match. The caller is told
/// to pass a positive limit instead.
pub(crate) fn require_positive_limit(limit: usize) -> Result<(), String> {
    if limit > 0 {
        return Ok(());
    }
    Err(
        "limit must be at least 1: a limit of 0 returns no keys, which would be \
         reported as no matches. Use a positive limit."
            .to_string(),
    )
}

/// Refuse a zero value for a named count parameter before it is sent to Redis.
///
/// Same idea as [`require_positive_limit`], for tools whose count parameter is not
/// called `limit` (`count`): 0 makes Redis return nothing, which would be reported
/// as "no results".
pub(crate) fn require_positive_param(name: &str, value: usize) -> Result<(), String> {
    if value > 0 {
        return Ok(());
    }
    Err(format!(
        "{name} must be at least 1: a value of 0 returns nothing, which would be \
         reported as no results. Use a positive {name}."
    ))
}

/// Build an MCP sub-router containing all Redis database tools
pub fn router(state: Arc<AppState>) -> McpRouter {
    McpRouter::new()
        .merge(server::router(state.clone()))
        .merge(keys::router(state.clone()))
        .merge(structures::router(state.clone()))
        .merge(diagnostics::router(state.clone()))
        .merge(json::router(state.clone()))
        .merge(search::router(state.clone()))
        .merge(bulk::router(state.clone()))
        .merge(raw::router(state.clone()))
        .merge(aliases::router(state))
}

#[cfg(test)]
mod limit_tests {
    use super::{require_positive_limit, require_positive_param};

    #[test]
    fn zero_named_param_is_rejected() {
        let msg = require_positive_param("count", 0).unwrap_err();
        assert!(msg.contains("count must be at least 1"), "{msg}");
        assert_eq!(require_positive_param("count", 5), Ok(()));
    }

    #[test]
    fn zero_limit_is_rejected() {
        let msg = require_positive_limit(0).unwrap_err();
        assert!(msg.contains("limit must be at least 1"), "{msg}");
    }

    #[test]
    fn positive_limits_are_accepted() {
        for limit in [1, 100, usize::MAX] {
            assert_eq!(require_positive_limit(limit), Ok(()));
        }
    }
}

#[cfg(test)]
mod ttl_tests {
    use super::require_positive_ttl;

    #[test]
    fn non_positive_ttls_are_rejected() {
        for seconds in [0, -1, -5, i64::MIN] {
            let msg = require_positive_ttl(seconds, "the key", "Use redis_del.").unwrap_err();
            assert!(msg.contains("must be positive"), "{msg}");
            assert!(msg.contains(&format!("got {seconds}")), "{msg}");
            assert!(msg.contains("deletes the key immediately"), "{msg}");
            assert!(msg.contains("Use redis_del."), "{msg}");
        }
    }

    #[test]
    fn positive_ttls_are_accepted() {
        for seconds in [1, 60, i64::MAX] {
            assert_eq!(require_positive_ttl(seconds, "the key", "unused"), Ok(()));
        }
    }
}

#[cfg(test)]
mod wrongtype_tests;

#[cfg(test)]
mod error_format_tests {
    use super::{RedisResultExt, describe_redis_error};

    /// Build a `RedisError` exactly as the client would from a raw `-...` reply line.
    fn server_error(line: &str) -> redis::RedisError {
        let raw = format!("-{line}\r\n");
        redis::parse_redis_value(raw.as_bytes())
            .expect("error line parses as a value")
            .extract_error()
            .expect_err("error reply becomes an error")
    }

    #[test]
    fn module_errors_keep_their_first_word() {
        for line in [
            "No such index idx:nope",
            "Syntax error at offset 8 near abc",
            "Not a tag field",
            "Index already exists",
            "idx:nope: no such index",
            "Existing key has wrong Redis type",
        ] {
            let err = server_error(line);
            assert_ne!(
                err.to_string(),
                line,
                "precondition: redis-rs mangles {line:?}"
            );
            assert_eq!(describe_redis_error(&err), line);
        }
    }

    #[test]
    fn core_errors_are_the_original_server_text() {
        let err = server_error("ERR value is not an integer or out of range");
        assert_eq!(
            describe_redis_error(&err),
            "ERR value is not an integer or out of range"
        );

        let err = server_error("WRONGTYPE Operation against a key holding the wrong kind of value");
        assert_eq!(
            describe_redis_error(&err),
            "WRONGTYPE Operation against a key holding the wrong kind of value"
        );

        let err = server_error("NOAUTH Authentication required.");
        assert_eq!(
            describe_redis_error(&err),
            "NOAUTH Authentication required."
        );
    }

    #[test]
    fn client_side_errors_fall_back_to_display() {
        let err = redis::RedisError::from((
            redis::ErrorKind::TypeError,
            "Response was of incompatible type",
            "expected string".to_string(),
        ));
        assert_eq!(describe_redis_error(&err), err.to_string());

        let io = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        let err = redis::RedisError::from(io);
        assert_eq!(describe_redis_error(&err), err.to_string());
    }

    #[test]
    fn client_side_coded_errors_keep_their_description() {
        for (kind, description) in [
            (
                redis::ErrorKind::CrossSlot,
                "Received crossed slots in pipeline",
            ),
            (
                redis::ErrorKind::ResponseError,
                "request wasn't handled due to internal failure",
            ),
        ] {
            let err = redis::RedisError::from((kind, description));
            assert!(err.code().is_some());
            assert_eq!(err.detail(), None);
            assert!(err.to_string().contains(description));
            assert_eq!(describe_redis_error(&err), err.to_string());
        }
    }

    #[test]
    fn result_context_preserves_coded_client_errors_and_success() {
        for (kind, description) in [
            (
                redis::ErrorKind::CrossSlot,
                "Received crossed slots in pipeline",
            ),
            (
                redis::ErrorKind::ResponseError,
                "request wasn't handled due to internal failure",
            ),
        ] {
            let err = redis::RedisError::from((kind, description));
            let expected = format!("Pipeline failed: {err}");
            let result: Result<(), redis::RedisError> = Err(err);
            let tower_mcp::Error::Tool(error) = result.tool_context("Pipeline failed").unwrap_err()
            else {
                panic!("Redis handler errors must stay MCP tool errors");
            };
            assert_eq!(error.message, expected);
        }

        assert_eq!(
            Ok::<_, redis::RedisError>(42)
                .tool_context("unused")
                .unwrap(),
            42
        );
    }

    #[test]
    fn bare_server_codes_keep_display_without_guessing_origin() {
        let err = server_error("ERR");
        assert_eq!(err.code(), Some("ERR"));
        assert_eq!(err.detail(), None);
        assert_eq!(describe_redis_error(&err), err.to_string());
    }
}
