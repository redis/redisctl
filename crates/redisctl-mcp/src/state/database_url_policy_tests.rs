//! URL policy contracts through actual legacy tool handlers, without user config or Redis.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, tcp::OwnedReadHalf};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tower_mcp::{CallToolResult, Tool};

use super::{AppState, DATABASE_CACHE_CAPACITY};
use crate::policy::{Policy, PolicyConfig, is_policy_denied_message};
use crate::tools::redis;

fn state(source: &str) -> AppState {
    AppState::without_config_for_tests(Arc::new(Policy::new(
        toml::from_str::<PolicyConfig>(source).unwrap(),
        AppState::test_tool_mapping(),
        "url-policy-test".to_string(),
    )))
}

async fn call(tool: &Tool, input: Value) -> CallToolResult {
    tokio::time::timeout(Duration::from_secs(2), tool.call(input))
        .await
        .expect("loopback tool call must finish")
}

fn assert_policy_denial(result: &CallToolResult) -> &str {
    assert!(result.is_error);
    // tower-mcp adds this display prefix when converting a handler ToolError.
    let text = result.first_text().unwrap();
    let message = text.strip_prefix("Tool error: ").unwrap_or(text);
    assert!(is_policy_denied_message(message), "{message}");
    message
}

async fn read_command(reader: &mut BufReader<OwnedReadHalf>) -> Option<Vec<String>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await.unwrap() == 0 {
        return None;
    }
    assert!(line.starts_with('*'));
    let count: usize = line[1..].trim_end().parse().unwrap();
    let mut command = Vec::with_capacity(count);
    for _ in 0..count {
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.starts_with('$'));
        let length: usize = line[1..].trim_end().parse().unwrap();
        let mut bytes = vec![0; length + 2];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes[length..], b"\r\n");
        bytes.truncate(length);
        command.push(String::from_utf8(bytes).unwrap());
    }
    Some(command)
}

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

async fn serve_connection(
    listener: &TcpListener,
    expect_auth: bool,
    mut disconnect_on_ping: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
) -> usize {
    let (socket, _) = listener.accept().await.unwrap();
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let mut pings = 0;
    let mut authenticated = false;
    while let Some(command) = read_command(&mut reader).await {
        let reply = match command[0].as_str() {
            "AUTH" => {
                assert!(expect_auth);
                assert_eq!(&command[1..], ["fixture-user", "fixture-pass"]);
                authenticated = true;
                b"+OK\r\n".as_slice()
            }
            "CLIENT" => {
                assert_eq!(command[1], "SETINFO");
                b"+OK\r\n".as_slice()
            }
            "PING" => {
                assert_eq!(authenticated, expect_auth);
                pings += 1;
                if let Some((seen, release)) = disconnect_on_ping.take() {
                    seen.send(()).unwrap();
                    release.await.unwrap();
                    return pings;
                }
                b"+PONG\r\n".as_slice()
            }
            other => panic!("unexpected synthetic command: {other}"),
        };
        write.write_all(reply).await.unwrap();
    }
    pings
}

/// One connection only: supports redis-rs handshakes and records each PING.
async fn loopback(expect_auth: bool) -> (String, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        tokio::time::timeout(
            FIXTURE_TIMEOUT,
            serve_connection(&listener, expect_auth, None),
        )
        .await
        .expect("synthetic connection must close")
    });
    (url, handle)
}

async fn finish_server<T>(server: JoinHandle<T>) -> T {
    tokio::time::timeout(FIXTURE_TIMEOUT, server)
        .await
        .expect("synthetic server must finish")
        .unwrap()
}

#[tokio::test]
async fn explicit_urls_are_denied_before_cache_access_or_network() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "redis://url-user:url-password@{}/0",
        listener.local_addr().unwrap()
    );
    for source in [
        "",
        "tier = 'full'\nallow = ['redis_ping', 'redis_alias_list', 'redis_command']",
        "[database]\ntier = 'full'\nallow = ['redis_ping', 'redis_alias_list']",
    ] {
        let mut state = state(source);
        state.database_url = Some("invalid startup target".to_string());
        let state = Arc::new(state);
        // Any cache read (including a health check) would block this call.
        let cache = state.database_connections.cached.write().await;
        for tool in [redis::ping(state.clone()), redis::alias_list(state.clone())] {
            for explicit_url in [&url, "", "malformed-url-password"] {
                let result = call(
                    &tool,
                    json!({"url": explicit_url, "profile": "missing-profile"}),
                )
                .await;
                let message = assert_policy_denial(&result);
                assert!(message.contains("Per-call Redis URL overrides are disabled"));
                let serialized = serde_json::to_string(&result).unwrap();
                for secret in ["url-user", "url-password", "missing-profile", &url] {
                    assert!(!serialized.contains(secret), "{serialized}");
                }
            }
        }
        assert!(cache.is_empty());
    }
    let state = Arc::new(state("tier = 'full'"));
    let cache = state.database_connections.cached.write().await;
    let result = call(
        &redis::redis_command(state.clone()),
        json!({"command": "PING", "url": url}),
    )
    .await;
    assert!(assert_policy_denial(&result).contains("URL overrides are disabled"));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("url-password")
    );
    let preview = call(
        &redis::redis_command(state.clone()),
        json!({"command": "PING", "url": format!("redis://{}", listener.local_addr().unwrap()), "dry_run": true}),
    )
    .await;
    assert!(!preview.is_error, "{preview:?}");
    assert!(cache.is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err(),
        "denied overrides must not open a socket"
    );
}

#[tokio::test]
async fn opted_in_overrides_reject_credentials_and_malformed_urls_before_cache_or_network() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(state(
        "tier = 'full'\n[database]\nallow_url_override = true",
    ));
    let cache = state.database_connections.cached.write().await;
    let denied_urls = [
        format!("redis://fixture-user:fixture-pass@{addr}/0"),
        format!("rediss://fixture-user@{addr}/0#insecure"),
        format!("redis://:fixture-pass@{addr}/0"),
        format!("redis://{addr}/0?token=fixture-pass"),
        "unix:///tmp/fixture-socket?%75ser=fixture-user".to_string(),
        "redis+unix:///tmp/fixture-socket?db=1&%70ass=fixture-pass".to_string(),
        "unix:///tmp/fixture-socket?pass=".to_string(),
    ];
    for (tool, args) in [
        (redis::ping(state.clone()), json!({})),
        (redis::alias_list(state.clone()), json!({})),
        (
            redis::redis_command(state.clone()),
            json!({"command": "PING"}),
        ),
        (
            redis::redis_command(state.clone()),
            json!({"command": "PING", "dry_run": true}),
        ),
    ] {
        for url in &denied_urls {
            let mut input = args.clone();
            input["url"] = json!(url);
            input["profile"] = json!("fixture-profile");
            let result = call(&tool, input).await;
            assert!(
                assert_policy_denial(&result)
                    .contains("Per-call Redis URL credentials are forbidden")
            );
            let serialized = serde_json::to_string(&result).unwrap();
            for marker in [
                url.as_str(),
                "fixture-user",
                "fixture-pass",
                "fixture-socket",
                "fixture-profile",
            ] {
                assert!(!serialized.contains(marker), "{serialized}");
            }
        }
    }
    for url in [
        "fixture-invalid".to_string(),
        format!("redis://{addr}/fixture-invalid-db"),
        format!("redis://{addr}/0?protocol=fixture-invalid-protocol"),
        format!("rediss://{addr}/0#fixture-invalid-fragment"),
    ] {
        let result = call(&redis::ping(state.clone()), json!({"url": url})).await;
        assert!(result.is_error);
        let message = result.first_text().unwrap();
        assert_eq!(
            message.strip_prefix("Tool error: ").unwrap_or(message),
            "Invalid per-call Redis URL"
        );
    }
    assert!(cache.is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), listener.accept())
            .await
            .is_err(),
        "rejected selectors must not open a socket"
    );
}

#[test]
fn accepts_driver_urls_with_connection_options() {
    let state = state("[database]\nallow_url_override = true");
    let urls = [
        "redis://127.0.0.1:1/2?protocol=resp3",
        "rediss://[::1]:1/3?protocol=resp2#insecure",
        #[cfg(unix)]
        "unix:///tmp/fixture-socket?db=2&protocol=resp3",
        #[cfg(unix)]
        "redis+unix:///tmp/fixture-socket?db=3&protocol=resp2",
    ];
    for url in urls {
        assert_eq!(
            redis::resolve_redis_url(Some(url.to_string()), Some("ignored-profile"), &state)
                .unwrap(),
            url
        );
    }
}

#[tokio::test]
async fn operator_opt_in_restores_url_precedence_for_both_macro_variants() {
    let (url, server) = loopback(false).await;
    let mut state = state("[database]\nallow_url_override = true");
    state.database_url = Some("invalid startup target".to_string());
    let state = Arc::new(state);
    for tool in [redis::ping(state.clone()), redis::alias_list(state.clone())] {
        let result = call(&tool, json!({"url": url, "profile": "missing-profile"})).await;
        assert!(!result.is_error, "{result:?}");
    }
    {
        let cache = state.database_connections.cached.read().await;
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].0, url);
    }
    drop(state);
    // The second tool reuses the first connection, including its health check.
    assert_eq!(finish_server(server).await, 2);
}

#[tokio::test]
async fn legacy_cache_evicts_oldest_insertion_under_concurrent_load() {
    let (oldest_url, oldest_server) = loopback(false).await;
    let state = Arc::new(state(""));
    let mut active_connection =
        tokio::time::timeout(FIXTURE_TIMEOUT, state.redis_connection_for_url(&oldest_url))
            .await
            .unwrap()
            .unwrap();
    let mut servers = Vec::new();
    let mut connectors = JoinSet::new();
    for _ in 0..DATABASE_CACHE_CAPACITY {
        let (url, server) = loopback(false).await;
        servers.push(server);
        let state = state.clone();
        connectors.spawn(async move {
            state.redis_connection_for_url(&url).await.unwrap();
            assert!(
                state.database_connections.cached.read().await.len() <= DATABASE_CACHE_CAPACITY
            );
            url
        });
    }
    tokio::time::timeout(FIXTURE_TIMEOUT, async {
        let mut inserted = Vec::new();
        while let Some(result) = connectors.join_next().await {
            inserted.push(result.unwrap());
        }
        {
            let cache = state.database_connections.cached.read().await;
            assert_eq!(cache.len(), 16);
            assert!(!cache.iter().any(|(key, _)| key == &oldest_url));
            assert!(
                inserted
                    .iter()
                    .all(|url| cache.iter().any(|(key, _)| key == url))
            );
        }
        assert_eq!(
            ::redis::cmd("PING")
                .query_async::<String>(&mut active_connection)
                .await
                .unwrap(),
            "PONG"
        );
    })
    .await
    .expect("concurrent cache inserts and the evicted caller must finish");
    assert!(state.database_connections.active.lock().unwrap().is_empty());
    drop(active_connection);
    drop(state);
    assert_eq!(finish_server(oldest_server).await, 1);
    for server in servers {
        assert_eq!(finish_server(server).await, 0);
    }
}

#[tokio::test]
async fn healthy_connections_accept_concurrent_health_checks() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    let state = state("");
    tokio::time::timeout(FIXTURE_TIMEOUT, async {
        let serve = async {
            let (socket, _) = listener.accept().await.unwrap();
            let (read, mut write) = socket.into_split();
            let mut reader = BufReader::new(read);
            while let Some(command) = read_command(&mut reader).await {
                match command[0].as_str() {
                    "CLIENT" => write.write_all(b"+OK\r\n").await.unwrap(),
                    "PING" => {
                        // Wait for both requests before replying to either.
                        assert_eq!(read_command(&mut reader).await.unwrap(), ["PING"]);
                        write.write_all(b"+PONG\r\n+PONG\r\n").await.unwrap();
                        return;
                    }
                    other => panic!("unexpected command: {other}"),
                }
            }
            panic!("connection closed before the health checks");
        };
        let check = async {
            state.redis_connection_for_url(&url).await.unwrap();
            let (first, second) = tokio::join!(
                state.redis_connection_for_url(&url),
                state.redis_connection_for_url(&url),
            );
            first.unwrap();
            second.unwrap();
        };
        tokio::join!(serve, check);
    })
    .await
    .expect("healthy same-target calls must proceed concurrently");
}

#[tokio::test]
async fn same_target_retries_and_shares_replacement_while_other_targets_proceed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("redis://{}", listener.local_addr().unwrap());
    let (ping_seen, wait_for_ping) = oneshot::channel();
    let (release_ping, hold_ping) = oneshot::channel();
    let server = tokio::spawn(async move {
        tokio::time::timeout(FIXTURE_TIMEOUT, async {
            // The first connection closes before the setup exchange can finish.
            drop(listener.accept().await.unwrap());
            let stale_pings =
                serve_connection(&listener, false, Some((ping_seen, hold_ping))).await;
            let replacement_pings = serve_connection(&listener, false, None).await;
            (stale_pings, replacement_pings)
        })
        .await
        .expect("stale and replacement connections must finish")
    });
    let (other_url, other_server) = loopback(false).await;
    let state = state("");
    tokio::time::timeout(FIXTURE_TIMEOUT, async {
        assert!(state.redis_connection_for_url(&url).await.is_err());
        assert!(state.database_connections.cached.read().await.is_empty());
        assert!(state.database_connections.active.lock().unwrap().is_empty());
        state.redis_connection_for_url(&url).await.unwrap();
        let check_other_target = async {
            wait_for_ping.await.unwrap();
            state.redis_connection_for_url(&other_url).await.unwrap();
            release_ping.send(()).unwrap();
        };
        let (first, second, ()) = tokio::join!(
            state.redis_connection_for_url(&url),
            state.redis_connection_for_url(&url),
            check_other_target,
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(state.database_connections.cached.read().await.len(), 2);
        assert!(state.database_connections.active.lock().unwrap().is_empty());
    })
    .await
    .expect("other targets must proceed during the stale health check");
    drop(state);
    assert_eq!(finish_server(server).await, (1, 1));
    assert_eq!(finish_server(other_server).await, 0);
}

#[tokio::test]
async fn configured_targets_and_profiles_work_without_url_opt_in() {
    if AppState::rerun_with_fixture_credentials(
        "state::database_url_policy_tests::configured_targets_and_profiles_work_without_url_opt_in",
    )
    .await
    {
        return;
    }
    for route in [
        "startup",
        "explicit-profile",
        "default-profile",
        "selected-profile",
    ] {
        let (url, server) = loopback(true).await;
        let mut state = state("");
        let port = url.rsplit(':').next().unwrap();
        state.config = Some(
            toml::from_str(&format!(
                "default_database = 'db'\n[profiles.db]\ndeployment_type = 'database'\nhost = '127.0.0.1'\nport = {port}\ntls = false\nusername = 'fixture-user'\npassword = 'fixture-pass'"
            ))
            .unwrap(),
        );
        let input = match route {
            "startup" => {
                state.database_url = Some(format!(
                    "redis://fixture-user:fixture-pass@127.0.0.1:{port}"
                ));
                json!({})
            }
            "explicit-profile" => {
                state.database_url = Some("invalid startup target".to_string());
                json!({"profile": "db"})
            }
            "selected-profile" => {
                state.config.as_mut().unwrap().default_database = None;
                state.profiles = vec!["db".to_string()];
                json!({})
            }
            _ => json!({}),
        };
        let state = Arc::new(state);
        assert!(!state.policy().allows_database_url_override());
        let result = call(&redis::ping(state.clone()), input).await;
        assert!(!result.is_error, "{route}: {result:?}");
        drop(state);
        assert_eq!(finish_server(server).await, 1);
    }
}

#[tokio::test]
async fn url_opt_in_does_not_grant_tool_or_agent_policy_changes() {
    let state = Arc::new(state("[database]\nallow_url_override = true"));
    let cache = state.database_connections.cached.write().await;
    let denied = call(
        &redis::set(state.clone()),
        json!({"url": "redis://url-user:url-password@127.0.0.1:1", "key": "k", "value": "v"}),
    )
    .await;
    assert_eq!(
        assert_policy_denial(&denied),
        "Redisctl policy denied: Tool 'redis_set' is not allowed by the active policy"
    );
    assert!(cache.is_empty());
    drop(cache);

    let state = Arc::new(super::AppState::without_config_for_tests(
        AppState::test_policy(),
    ));
    for tool in [redis::ping(state.clone()), redis::alias_list(state.clone())] {
        let denied = call(&tool, json!({"allow_url_override": true})).await;
        assert!(denied.is_error);
        assert!(denied.first_text().unwrap().contains("unknown field"));
    }
    assert!(!state.policy().allows_database_url_override());
}

#[test]
fn both_macro_variants_retain_optional_url_and_profile_inputs() {
    for schema in [
        schemars::schema_for!(redis::PingInput),
        schemars::schema_for!(redis::AliasListInput),
    ] {
        let schema = serde_json::to_value(schema).unwrap();
        for field in ["url", "profile"] {
            assert_eq!(
                schema["properties"][field]["type"],
                json!(["string", "null"])
            );
            assert!(
                schema["required"]
                    .as_array()
                    .is_none_or(|required| !required.contains(&json!(field)))
            );
        }
    }
}
