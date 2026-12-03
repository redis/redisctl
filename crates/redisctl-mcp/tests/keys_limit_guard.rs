#![cfg(feature = "database")]
//! Synthetic RESP regressions: `limit: 0` on `redis_keys`/`redis_scan` must be
//! refused up front instead of scanning and reporting "No keys found"; same for
//! `sample_size: 0` on `redis_hotkeys`, and `count: 0` on `redis_lpop`/`redis_rpop`
//! (an empty pop must not be reported as an empty list).

mod support;

use std::time::Duration;

use redisctl_mcp::tools::redis;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tower_mcp::Tool;

/// Read the bulk-string command arrays emitted by redis-rs, not arbitrary RESP.
async fn read_command(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Vec<String> {
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.starts_with('*'), "expected command array: {line:?}");
    let count: usize = line[1..].trim_end().parse().unwrap();
    let mut command = Vec::with_capacity(count);
    for _ in 0..count {
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.starts_with('$'), "expected bulk argument: {line:?}");
        let length: usize = line[1..].trim_end().parse().unwrap();
        let mut bytes = vec![0; length + 2];
        reader.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes[length..], b"\r\n");
        bytes.truncate(length);
        command.push(String::from_utf8(bytes).unwrap());
    }
    command
}

/// Assert the client sends nothing further and closes the connection.
async fn assert_no_more_commands(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) {
    let mut byte = [0];
    match reader.read(&mut byte).await {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("unexpected command or close error: {other:?}"),
    }
}

/// Run `make_tool` against a loopback server. `expected` is the one command the
/// server must receive after the handshake (answered with `reply`), or `None`
/// when no command at all may arrive.
async fn run(
    make_tool: impl FnOnce(std::sync::Arc<redisctl_mcp::AppState>) -> Tool,
    input: Value,
    expected: Option<(&[&str], &str)>,
) -> tower_mcp::CallToolResult {
    let script: Vec<_> = expected.into_iter().collect();
    run_script(make_tool, input, &script).await
}

/// Like [`run`], but the server expects each command in `script`, in order.
async fn run_script(
    make_tool: impl FnOnce(std::sync::Arc<redisctl_mcp::AppState>) -> Tool,
    input: Value,
    script: &[(&[&str], &str)],
) -> tower_mcp::CallToolResult {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let script: Vec<(Vec<String>, String)> = script
        .iter()
        .map(|(command, reply)| {
            (
                command.iter().map(|arg| (*arg).to_string()).collect(),
                (*reply).to_string(),
            )
        })
        .collect();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut reader = BufReader::new(read);
        // The default RESP2 connection setup sends two CLIENT SETINFO commands.
        for field in ["LIB-NAME", "LIB-VER"] {
            let handshake = read_command(&mut reader).await;
            assert_eq!(handshake.len(), 4);
            assert_eq!(&handshake[..3], &["CLIENT", "SETINFO", field]);
            write.write_all(b"+OK\r\n").await.unwrap();
        }
        for (command, reply) in script {
            assert_eq!(read_command(&mut reader).await, command);
            write.write_all(reply.as_bytes()).await.unwrap();
        }
        assert_no_more_commands(&mut reader).await;
    });

    let state = support::database_state_write(format!("redis://{addr}"));
    let tool = make_tool(state.clone());
    let result = tokio::time::timeout(Duration::from_secs(5), tool.call(input))
        .await
        .expect("synthetic tool call must complete");
    drop(tool);
    drop(state);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("synthetic server must finish without extra commands")
        .expect("synthetic server assertions must pass");
    result
}

fn text(result: &tower_mcp::CallToolResult) -> &str {
    assert_eq!(result.content.len(), 1);
    result.content[0].as_text().expect("text content")
}

#[tokio::test]
async fn hotkeys_refuse_zero_sample_size_without_scanning() {
    for sample_size in [json!(0), json!("0")] {
        let result = run(
            redis::hotkeys,
            json!({"pattern": "*", "sample_size": sample_size}),
            None,
        )
        .await;
        assert!(
            result.is_error,
            "redis_hotkeys: expected tool error: {result:?}"
        );
        let message = text(&result);
        assert!(
            message.contains("sample_size must be at least 1"),
            "redis_hotkeys: {message}"
        );
    }
}

#[tokio::test]
async fn keys_and_scan_refuse_zero_limit_without_scanning() {
    for (make_tool, name) in [
        (redis::keys as fn(_) -> Tool, "redis_keys"),
        (redis::scan as fn(_) -> Tool, "redis_scan"),
    ] {
        for limit in [json!(0), json!("0")] {
            let result = run(make_tool, json!({"pattern": "*", "limit": limit}), None).await;
            assert!(result.is_error, "{name}: expected tool error: {result:?}");
            let message = text(&result);
            assert!(
                message.contains("limit must be at least 1"),
                "{name}: {message}"
            );
        }
    }
}

#[tokio::test]
async fn keys_positive_limit_still_scans() {
    let result = run(
        redis::keys,
        json!({"pattern": "k*", "limit": 1}),
        Some((
            &["SCAN", "0", "MATCH", "k*", "COUNT", "100"],
            "*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk1\r\n",
        )),
    )
    .await;
    assert!(!result.is_error, "unexpected tool error: {result:?}");
    assert_eq!(text(&result), "Found 1 key(s) matching 'k*'\n\nk1");
}

const SCAN_KEYS: [&str; 6] = ["SCAN", "0", "MATCH", "k*", "COUNT", "100"];

#[tokio::test]
async fn keys_and_scan_flag_truncated_listing() {
    for (make_tool, name) in [
        (redis::keys as fn(_) -> Tool, "redis_keys"),
        (redis::scan as fn(_) -> Tool, "redis_scan"),
    ] {
        // Cursor 5 means the keyspace has not been fully scanned.
        let result = run(
            make_tool,
            json!({"pattern": "k*", "limit": 1}),
            Some((&SCAN_KEYS, "*2\r\n$1\r\n5\r\n*1\r\n$2\r\nk1\r\n")),
        )
        .await;
        assert!(
            !result.is_error,
            "{name}: unexpected tool error: {result:?}"
        );
        let output = text(&result);
        assert!(output.starts_with("Found 1 key(s)"), "{name}: {output}");
        assert!(output.contains("more may exist"), "{name}: {output}");
    }
}

#[tokio::test]
async fn keys_and_scan_omit_note_when_listing_complete() {
    for (make_tool, name) in [
        (redis::keys as fn(_) -> Tool, "redis_keys"),
        (redis::scan as fn(_) -> Tool, "redis_scan"),
    ] {
        let result = run(
            make_tool,
            json!({"pattern": "k*", "limit": 5}),
            Some((&SCAN_KEYS, "*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk1\r\n")),
        )
        .await;
        assert!(
            !result.is_error,
            "{name}: unexpected tool error: {result:?}"
        );
        let output = text(&result);
        assert_eq!(output, "Found 1 key(s) matching 'k*'\n\nk1", "{name}");
    }
}

#[tokio::test]
async fn keys_and_scan_dedupe_repeated_keys() {
    for (make_tool, name) in [
        (redis::keys as fn(_) -> Tool, "redis_keys"),
        (redis::scan as fn(_) -> Tool, "redis_scan"),
    ] {
        let result = run(
            make_tool,
            json!({"pattern": "k*", "limit": 5}),
            Some((
                &SCAN_KEYS,
                "*2\r\n$1\r\n0\r\n*2\r\n$2\r\nk1\r\n$2\r\nk1\r\n",
            )),
        )
        .await;
        assert!(
            !result.is_error,
            "{name}: unexpected tool error: {result:?}"
        );
        assert_eq!(
            text(&result),
            "Found 1 key(s) matching 'k*'\n\nk1",
            "{name}"
        );
    }
}

#[tokio::test]
async fn hotkeys_dedupe_repeated_keys() {
    let result = run_script(
        redis::hotkeys,
        json!({"pattern": "k*"}),
        &[
            (
                &SCAN_KEYS,
                "*2\r\n$1\r\n0\r\n*2\r\n$2\r\nk1\r\n$2\r\nk1\r\n",
            ),
            (&["TYPE", "k1"], "+string\r\n"),
            (&["MEMORY", "USAGE", "k1"], ":100\r\n"),
        ],
    )
    .await;
    assert!(!result.is_error, "unexpected tool error: {result:?}");
    let output = text(&result);
    assert!(output.contains("Keys scanned: 1\n"), "{output}");
    assert!(
        output.contains("Total memory sampled: 100 bytes\n"),
        "{output}"
    );
    assert!(output.contains("  string: 1\n"), "{output}");
    assert!(output.contains("Top 1 Keys by Memory:"), "{output}");
}

#[tokio::test]
async fn xrange_and_slowlog_refuse_zero_count_without_querying() {
    for (make_tool, name, input) in [
        (
            redis::xrange as fn(_) -> Tool,
            "redis_xrange",
            json!({"key": "s", "count": 0}),
        ),
        (
            redis::xrange as fn(_) -> Tool,
            "redis_xrange",
            json!({"key": "s", "count": "0"}),
        ),
        (
            redis::slowlog as fn(_) -> Tool,
            "redis_slowlog",
            json!({"count": 0}),
        ),
    ] {
        let result = run(make_tool, input, None).await;
        assert!(result.is_error, "{name}: expected tool error: {result:?}");
        let message = text(&result);
        assert!(
            message.contains("count must be at least 1"),
            "{name}: {message}"
        );
    }
}

#[tokio::test]
async fn lpop_and_rpop_refuse_zero_count_without_popping() {
    for (make_tool, name, input) in [
        (
            redis::lpop as fn(_) -> Tool,
            "redis_lpop",
            json!({"key": "list", "count": 0}),
        ),
        (
            redis::lpop as fn(_) -> Tool,
            "redis_lpop",
            json!({"key": "list", "count": "0"}),
        ),
        (
            redis::rpop as fn(_) -> Tool,
            "redis_rpop",
            json!({"key": "list", "count": 0}),
        ),
        (
            redis::rpop as fn(_) -> Tool,
            "redis_rpop",
            json!({"key": "list", "count": "0"}),
        ),
    ] {
        let result = run(make_tool, input, None).await;
        assert!(result.is_error, "{name}: expected tool error: {result:?}");
        let message = text(&result);
        assert!(
            message.contains("count must be at least 1"),
            "{name}: {message}"
        );
    }
}

#[tokio::test]
async fn lpop_and_rpop_positive_count_still_pops() {
    for (make_tool, name, count, command, expected) in [
        (
            redis::lpop as fn(_) -> Tool,
            "redis_lpop",
            1,
            &["LPOP", "list", "1"][..],
            "LPOP 'list': [a]",
        ),
        (
            redis::rpop as fn(_) -> Tool,
            "redis_rpop",
            2,
            &["RPOP", "list", "2"][..],
            "RPOP 'list': [a, b]",
        ),
    ] {
        let reply = if count == 1 {
            "*1\r\n$1\r\na\r\n"
        } else {
            "*2\r\n$1\r\na\r\n$1\r\nb\r\n"
        };
        let result = run(
            make_tool,
            json!({"key": "list", "count": count}),
            Some((command, reply)),
        )
        .await;
        assert!(
            !result.is_error,
            "{name}: unexpected tool error: {result:?}"
        );
        assert_eq!(text(&result), expected, "{name}");
    }
}
