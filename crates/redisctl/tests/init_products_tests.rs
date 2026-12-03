//! Hermetic tests for the Iris product flows: a wiremock server plays all three
//! product APIs on one base URL (health unauthenticated, Bearer for Agent Memory
//! and LangCache, X-API-Key for the Context Retriever MCP), and a PATH-shimmed
//! `npm` keeps SDK installs offline. Unix-only for the shim.
#![cfg(unix)]

mod init_common;

use assert_cmd::Command;
use init_common::{fake_redis, skills_fixture};
use predicates::prelude::*;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "s3cret-product-key";

/// The happy-path product API.
async fn product_api() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"ok"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/v1/stores/[^/]+/session-memory/events$"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({"event":{"eventId":"fake-event"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/v1/stores/[^/]+/session-memory/[^/]+$"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"sessionId":"redisctl-check","events":[{"eventId":"fake-event"}]}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/v1/caches/[^/]+/entries/search$"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/"))
        .and(header("x-api-key", KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc":"2.0","id":1,
            "result":{"tools":[{"name":"get_customer_by_id","description":"Get one customer"}]}
        })))
        .mount(&server)
        .await;
    // Anything else (wrong key included) is rejected like the real services do.
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error":"forbidden"})))
        .mount(&server)
        .await;
    server
}

/// A fake `npm` on PATH: SDK installs succeed without touching the network.
fn npm_shim() -> (TempDir, String) {
    let shim = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    let bin = shim.path().join("npm");
    std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!(
        "{}:{}",
        shim.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (shim, path_env)
}

fn run_init(project: &std::path::Path, repo: &TempDir, path_env: &str, extra: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("redisctl").unwrap();
    for var in [
        "AGENT_MEMORY_API_KEY",
        "LANGCACHE_API_KEY",
        "CONTEXT_RETRIEVER_AGENT_KEY",
        "DO_NOT_TRACK",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(project)
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
        .env("REDISCTL_INIT_SKILLS_REPO", repo.path())
        .env("PATH", path_env)
        .args(["init", "--no-install-cli", "--agent", "claude"])
        .args(extra);
    cmd
}

fn read(project: &std::path::Path, rel: &str) -> String {
    std::fs::read_to_string(project.join(rel)).unwrap_or_default()
}

#[test]
fn unquotable_keys_fail_before_writing_files() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--context-retriever",
            "https://mcp.example",
            "--api-key",
            "s3cret'$value",
        ],
    )
    .assert()
    .code(6)
    .stderr(predicate::str::contains("CONTEXT_RETRIEVER_AGENT_KEY"))
    .stderr(predicate::str::contains("s3cret").not());
    assert!(!project.path().join(".env").exists());
}

#[test]
fn python_product_dependencies_accumulate() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("requirements.txt"), "requests\n").unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let args = [
        "--langcache",
        "https://cache.example",
        "--cache",
        "cache-123",
        "--context-retriever",
        "https://mcp.example",
    ];
    for _ in 0..2 {
        run_init(project.path(), &repo, &path_env, &args)
            .assert()
            .success();
        assert_eq!(
            read(project.path(), "requirements.txt"),
            "requests\nlangcache\nredis-context-retriever\n"
        );
    }
}

#[test]
fn no_install_client_skips_node_packages_and_keeps_project_setup() {
    use std::os::unix::fs::PermissionsExt;

    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (shim, path_env) = npm_shim();
    let npm = shim.path().join("npm");
    let log = project.path().join("npm.log");
    std::fs::write(&npm, "#!/bin/sh\nprintf '%s\\n' \"$*\" >> npm.log\n").unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = r#"{"name":"init-test","version":"1.0.0"}"#;
    let lockfile = r#"{"name":"init-test","version":"1.0.0","lockfileVersion":3}"#;
    for (file, content) in [("package.json", manifest), ("package-lock.json", lockfile)] {
        std::fs::write(project.path().join(file), content).unwrap();
    }
    let url = format!("redis://127.0.0.1:{}", fake_redis());
    let args = [
        "--url",
        &url,
        "--agent-memory",
        "https://memory.example",
        "--store",
        "store-123",
        "--langcache",
        "https://cache.example",
        "--cache",
        "cache-123",
    ];

    for dry in [true, false] {
        let mut cmd = run_init(project.path(), &repo, &path_env, &args);
        cmd.arg("--no-install-client");
        if dry {
            cmd.arg("--dry-run");
        }
        let mut result = cmd.assert().success();
        for (label, package) in [
            ("client package", "redis"),
            ("Agent Memory SDK", "@redis-iris/agent-memory"),
            ("LangCache SDK", "@redis-ai/langcache"),
        ] {
            result = result.stdout(predicate::str::contains(format!(
                "skipped   {label}  --no-install-client is set. To install manually, run `npm install {package}`"
            )));
        }
        assert!(!log.exists());
        assert_eq!(read(project.path(), "package.json"), manifest);
        assert_eq!(read(project.path(), "package-lock.json"), lockfile);
        assert_eq!(project.path().join(".env").exists(), !dry);
        if !dry {
            result.stdout(predicate::str::contains(
                "redisctl init --complete --no-install-client",
            ));
        }
    }
    assert!(read(project.path(), ".env").contains(&url));
    assert_eq!(
        read(project.path(), ".claude/skills/redis-basics/SKILL.md"),
        "# basics\n"
    );
    for file in [
        ".mcp.json",
        ".claude/skills/redis-project-setup/SKILL.md",
        "redis-agent-memory.js",
        "redis-langcache.js",
    ] {
        assert!(project.path().join(file).is_file(), "{file}");
    }

    run_init(project.path(), &repo, &path_env, &args)
        .assert()
        .success();
    let commands = std::fs::read_to_string(log).unwrap();
    for command in [
        "install redis",
        "install @redis-iris/agent-memory",
        "install @redis-ai/langcache",
    ] {
        assert!(commands.lines().any(|line| line == command), "{commands}");
    }
}

#[test]
fn no_install_client_skips_requirements_appends() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let requirements = "requests\n";
    std::fs::write(project.path().join("requirements.txt"), requirements).unwrap();
    let url = format!("redis://127.0.0.1:{}", fake_redis());
    let args = [
        "--no-install-client",
        "--url",
        &url,
        "--langcache",
        "https://cache.example",
        "--cache",
        "cache-123",
        "--context-retriever",
        "https://mcp.example",
    ];

    for dry in [true, false] {
        let mut cmd = run_init(project.path(), &repo, &path_env, &args);
        if dry {
            cmd.arg("--dry-run");
        }
        let mut result = cmd.assert().success();
        for package in ["redis", "langcache", "redis-context-retriever"] {
            result = result.stdout(predicate::str::contains(format!(
                "skipped   requirements.txt  --no-install-client is set. Add `{package}` manually, then run `pip install -r requirements.txt`"
            )));
        }
        assert_eq!(read(project.path(), "requirements.txt"), requirements);
    }
}

#[test]
fn commonjs_examples_can_be_loaded() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("package.json"),
        r#"{"type":"commonjs"}"#,
    )
    .unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            "https://memory.example",
            "--store",
            "store-123",
            "--langcache",
            "https://cache.example",
            "--cache",
            "cache-123",
        ],
    )
    .assert()
    .success();
    for (pkg, class) in [
        ("@redis-iris/agent-memory", "AgentMemory"),
        ("@redis-ai/langcache", "LangCache"),
    ] {
        let module = project.path().join("node_modules").join(pkg);
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(
            module.join("index.js"),
            format!("exports.{class} = class {{}};"),
        )
        .unwrap();
    }
    Command::new("node")
        .current_dir(project.path())
        .args([
            "-e",
            "require('./redis-agent-memory.js'); require('./redis-langcache.js');",
        ])
        .assert()
        .success();
}

#[test]
fn recall_reads_the_session_id_remember_wrote() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("package.json"),
        r#"{"type":"commonjs"}"#,
    )
    .unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            "https://memory.example",
            "--store",
            "store-123",
        ],
    )
    .assert()
    .success();
    let module = project.path().join("node_modules/@redis-iris/agent-memory");
    std::fs::create_dir_all(&module).unwrap();
    std::fs::write(
        module.join("index.js"),
        "exports.AgentMemory = class {
          async addSessionEvent(event) { globalThis.written = event.sessionId; }
          async getSessionMemory(id) { globalThis.read = id; return { events: [] }; }
        };",
    )
    .unwrap();
    Command::new("node")
        .current_dir(project.path())
        .args([
            "-e",
            "const m = require('./redis-agent-memory.js');
            (async () => {
              await m.rememberTurn({ sessionId: 'chat.1', actorId: 'u', text: 'hi' });
              await m.recallSession('chat.1');
              console.log(globalThis.written, globalThis.read);
            })();",
        ])
        .assert()
        .success()
        .stdout("chat-1 chat-1\n");
}

#[test]
fn typescript_examples_are_typed() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("package.json"),
        r#"{"name":"k","type":"module"}"#,
    )
    .unwrap();
    std::fs::write(project.path().join("tsconfig.json"), "{}\n").unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            "https://memory.example",
            "--store",
            "store-123",
            "--langcache",
            "https://cache.example",
            "--cache",
            "cache-123",
        ],
    )
    .assert()
    .success();
    // Each of these fails `tsc --strict`: an implicit any, an unknown catch value, or
    // an optional env value where the SDK requires a string.
    for name in ["redis-agent-memory.ts", "redis-langcache.ts"] {
        let source = read(project.path(), name);
        assert!(!source.is_empty(), "{name} was not generated");
        for untyped in [
            "(value) =>",
            "'USER' })",
            "recallSession(sessionId)",
            "(prompt) =>",
            "(prompt, response) =>",
            "(prompt, generate,",
            "err?.",
            "process.env.AGENT_MEMORY_URL,",
            "process.env.LANGCACHE_URL,",
        ] {
            assert!(!source.contains(untyped), "{name}: {untyped:?}\n{source}");
        }
    }
    let memory = read(project.path(), "redis-agent-memory.ts");
    assert!(
        memory.contains("getSessionMemory(safeId(sessionId))"),
        "{memory}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn product_validation_uses_the_retained_env_values() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let stored = product_api().await;
    let supplied = product_api().await;
    let env = format!(
        "LANGCACHE_URL=\"{}\"\nLANGCACHE_CACHE_ID=\"stored-cache\"\nLANGCACHE_API_KEY=\"{KEY}\"\n",
        stored.uri()
    );
    std::fs::write(project.path().join(".env"), &env).unwrap();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--langcache", &supplied.uri(), "--cache", "supplied-cache"],
    )
    .env("LANGCACHE_API_KEY", "different-exported-key")
    .assert()
    .success();
    assert_eq!(read(project.path(), ".env"), env);
    assert!(supplied.received_requests().await.unwrap().is_empty());
    assert!(
        stored
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.url.path() == "/v1/caches/stored-cache/entries/search")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exported_key_does_not_hide_a_retained_placeholder() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;
    let env = format!(
        "LANGCACHE_URL=\"{}\"\nLANGCACHE_CACHE_ID=\"cache-123\"\nLANGCACHE_API_KEY=\"<paste-from-redis-cloud>\"\n",
        api.uri()
    );
    std::fs::write(project.path().join(".env"), &env).unwrap();
    run_init(project.path(), &repo, &path_env, &["--complete"])
        .env("LANGCACHE_API_KEY", KEY)
        .assert()
        .success()
        .stdout(predicate::str::contains("waiting for LANGCACHE_API_KEY"));
    assert_eq!(read(project.path(), ".env"), env);
    assert!(api.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn both_products_wire_validate_and_never_leak_the_key() {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("package.json"),
        r#"{"name":"k","type":"module"}"#,
    )
    .unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;

    let output = run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            &api.uri(),
            "--store",
            "store-123",
            "--langcache",
            &api.uri(),
            "--cache",
            "cache-456",
        ],
    )
    .env("AGENT_MEMORY_API_KEY", KEY)
    .env("LANGCACHE_API_KEY", KEY)
    .assert()
    .success()
    .stdout(predicate::str::contains("✓ Agent Memory"))
    .stdout(predicate::str::contains("✓ LangCache"))
    .get_output()
    .clone();

    // Credentials land in .env under the SDKs' own env names, one provenance
    // block per product; the key never travels anywhere else.
    let env = read(project.path(), ".env");
    assert!(env.contains("AGENT_MEMORY_STORE_ID=\"store-123\""), "{env}");
    assert!(
        env.contains(&format!("AGENT_MEMORY_API_KEY=\"{KEY}\"")),
        "{env}"
    );
    assert!(env.contains("LANGCACHE_CACHE_ID=\"cache-456\""), "{env}");
    assert_eq!(env.matches("# Added by redisctl init").count(), 2, "{env}");
    assert!(!env.contains("REDIS_URL"), "{env}");
    let skill = read(
        project.path(),
        ".claude/skills/redis-project-setup/SKILL.md",
    );
    for (text, name) in [
        (&read(project.path(), ".env.example"), ".env.example"),
        (&skill, "SKILL.md"),
        (
            &String::from_utf8_lossy(&output.stdout).to_string(),
            "stdout",
        ),
        (
            &String::from_utf8_lossy(&output.stderr).to_string(),
            "stderr",
        ),
    ] {
        assert!(!text.contains(KEY), "key leaked into {name}");
    }

    // The skill carries both products, their ids, and the env contract.
    assert!(skill.contains("Agent Memory (Redis Iris)"), "{skill}");
    assert!(skill.contains("store-123"), "{skill}");
    assert!(skill.contains("AGENT_MEMORY_API_KEY"), "{skill}");
    assert!(skill.contains("Semantic cache (LangCache)"), "{skill}");
    assert!(skill.contains("cache-456"), "{skill}");
    assert!(skill.contains("search-before-generate"), "{skill}");

    // A product-only run provisions no database and registers no MCP server.
    assert!(!project.path().join(".mcp.json").exists());

    // The example lands next to the source, references env names, and holds no
    // secret; an edited example is never overwritten.
    let example = read(project.path(), "redis-agent-memory.js");
    assert!(
        example.contains("process.env.AGENT_MEMORY_STORE_ID"),
        "{example}"
    );
    assert!(example.contains("yours: edit it, move it, or delete it"));
    assert!(!example.contains(KEY));
    std::fs::write(project.path().join("redis-langcache.js"), "// mine now\n").unwrap();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--langcache", &api.uri(), "--cache", "cache-456"],
    )
    .env("LANGCACHE_API_KEY", KEY)
    .assert()
    .success()
    .stdout(predicate::str::contains("existing file left untouched"));
    assert_eq!(read(project.path(), "redis-langcache.js"), "// mine now\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_key_fails_and_names_the_value_to_fix() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;

    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--agent-memory", &api.uri(), "--store", "store-123"],
    )
    .env("AGENT_MEMORY_API_KEY", "wrong-key")
    .assert()
    .failure()
    .stdout(predicate::str::contains("✗ Agent Memory"))
    .stdout(predicate::str::contains("returned 403"))
    .stderr(predicate::str::contains("AGENT_MEMORY_API_KEY"))
    .stderr(predicate::str::contains(".env already holds"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_key_scaffolds_pending_and_complete_validates_after_the_fill() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;

    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--langcache", &api.uri(), "--cache", "cache-456"],
    )
    .env("LANGCACHE_API_KEY", "")
    .assert()
    .success()
    .stdout(predicate::str::contains("waiting for LANGCACHE_API_KEY"))
    .stdout(predicate::str::contains(
        "Do not paste service keys into chat",
    ))
    .stdout(predicate::str::contains("redisctl init --complete"));
    let env = read(project.path(), ".env");
    assert!(
        env.contains("LANGCACHE_API_KEY=\"<paste-from-redis-cloud>\""),
        "{env}"
    );

    // The human fills the key; --complete rediscovers from .env and validates.
    std::fs::write(
        project.path().join(".env"),
        env.replace("<paste-from-redis-cloud>", KEY),
    )
    .unwrap();
    run_init(project.path(), &repo, &path_env, &["--complete"])
        .assert()
        .success()
        .stdout(predicate::str::contains("✓ LangCache"));
    let env = read(project.path(), ".env");
    assert!(!env.contains("<paste-from-redis-cloud>"), "{env}");
    assert!(!env.contains("REDIS_URL"), "{env}");
}

#[tokio::test(flavor = "multi_thread")]
async fn iris_installs_guidance_without_product_runtime() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();

    run_init(project.path(), &repo, &path_env, &["--iris"])
        .assert()
        .success()
        .stdout(predicate::str::contains("product runtime"))
        .stdout(predicate::str::contains(
            "no .env, SDK, example, or MCP server until you approve a product",
        ))
        .stdout(predicate::str::contains(
            "recommend the smallest Redis Iris setup",
        ));
    for absent in [".env", ".env.example", ".mcp.json", "redis-agent-memory.js"] {
        assert!(
            !project.path().join(absent).exists(),
            "{absent} should not exist"
        );
    }
    let skill = read(
        project.path(),
        ".claude/skills/redis-project-setup/SKILL.md",
    );
    assert!(
        skill.contains("Agent Memory when an agent must retain"),
        "{skill}"
    );
    assert!(
        skill.contains("LangCache when semantically repeated"),
        "{skill}"
    );
    assert!(
        skill.contains("Context Retriever when an agent needs governed"),
        "{skill}"
    );
    assert!(skill.contains("Redis Data Integration when the source of truth is relational"));
    assert!(skill.contains("Do not add a product"), "{skill}");
    assert!(skill.contains("redisctl init --agent-memory <endpoint> --store <store-id>"));
}

#[tokio::test(flavor = "multi_thread")]
async fn all_three_products_compose_and_complete_validates_every_one() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;

    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            &api.uri(),
            "--store",
            "store-123",
            "--langcache",
            &api.uri(),
            "--cache",
            "cache-456",
            "--context-retriever",
            &api.uri(),
        ],
    )
    .env("AGENT_MEMORY_API_KEY", "")
    .env("LANGCACHE_API_KEY", "")
    .env("CONTEXT_RETRIEVER_AGENT_KEY", "")
    .assert()
    .success();
    let env = read(project.path(), ".env");
    assert_eq!(env.matches("<paste-from-redis-cloud>").count(), 3, "{env}");
    // The bridge entry reads the key from .env at launch; the config never holds it.
    let mcp = read(project.path(), ".mcp.json");
    assert!(mcp.contains("context-retriever"), "{mcp}");
    assert!(mcp.contains("${CONTEXT_RETRIEVER_AGENT_KEY}"), "{mcp}");
    assert!(!mcp.contains(KEY), "{mcp}");

    std::fs::write(
        project.path().join(".env"),
        read(project.path(), ".env").replace("<paste-from-redis-cloud>", KEY),
    )
    .unwrap();
    run_init(project.path(), &repo, &path_env, &["--complete"])
        .assert()
        .success()
        .stdout(predicate::str::contains("✓ Agent Memory"))
        .stdout(predicate::str::contains("✓ LangCache"))
        .stdout(predicate::str::contains("✓ Context Retriever"))
        .stdout(predicate::str::contains("1 governed MCP tool listed"));
}

#[test]
fn flag_rules_teach_where_values_come_from() {
    let cases: [(&[&str], &str); 6] = [
        (
            &["--iris", "--complete"],
            "--iris discovers what the project needs",
        ),
        (
            &["--agent-memory", "not-a-url", "--store", "s1"],
            "copy it from the console (https://...)",
        ),
        (
            &["--agent-memory", "https://x.io"],
            "--agent-memory also needs --store <store id>",
        ),
        (
            &["--store", "s1"],
            "--store only applies with --agent-memory",
        ),
        (
            &["--iris", "--langcache", "https://x.io", "--cache", "c1"],
            "--iris is discovery-only",
        ),
        (
            &["--api-key", "k"],
            "--api-key applies to an Iris product flag",
        ),
    ];
    for (extra, expected) in cases {
        Command::cargo_bin("redisctl")
            .unwrap()
            .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
            .arg("init")
            .args(extra)
            .assert()
            .failure()
            .stderr(predicate::str::contains(expected));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_example_writes_no_example_file() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;

    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--langcache", &api.uri(), "--cache", "c1", "--no-example"],
    )
    .env("LANGCACHE_API_KEY", KEY)
    .assert()
    .success()
    .stdout(predicate::str::contains("--no-example"));
    assert!(!project.path().join("redis-langcache.js").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn api_key_scopes_to_the_flagged_product_and_stored_keys_win() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;
    // LangCache accepts its own key, distinct from the Agent Memory one.
    Mock::given(method("POST"))
        .and(path_regex(r"^/v1/caches/[^/]+/entries/search$"))
        .and(header("authorization", "Bearer langcache-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        // Outranks the helper's catch-all 403, which mounted first.
        .with_priority(1)
        .mount(&api)
        .await;
    // .env already holds a complete, correct Agent Memory setup.
    std::fs::write(
        project.path().join(".env"),
        format!(
            "AGENT_MEMORY_URL=\"{0}\"\nAGENT_MEMORY_STORE_ID=\"store-123\"\nAGENT_MEMORY_API_KEY=\"{KEY}\"\n",
            api.uri()
        ),
    )
    .unwrap();

    // The flag key belongs to the LangCache being wired; the rediscovered Agent
    // Memory must keep authenticating with its own stored key.
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--complete",
            "--langcache",
            &api.uri(),
            "--cache",
            "cache-456",
            "--api-key",
            "langcache-key",
        ],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("✓ Agent Memory"))
    .stdout(predicate::str::contains("✓ LangCache"));
    let env = read(project.path(), ".env");
    assert!(env.contains("LANGCACHE_API_KEY=\"langcache-key\""), "{env}");
    assert!(
        env.contains(&format!("AGENT_MEMORY_API_KEY=\"{KEY}\"")),
        "{env}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_flag_key_never_fills_another_products_placeholder() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/v1/caches/[^/]+/entries/search$"))
        .and(header("authorization", "Bearer langcache-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .with_priority(1)
        .mount(&api)
        .await;
    // Agent Memory is rediscovered still pending; the LangCache flag key must not
    // fill its placeholder (and then fail validating with the wrong key).
    std::fs::write(
        project.path().join(".env"),
        format!(
            "AGENT_MEMORY_URL=\"{0}\"\nAGENT_MEMORY_STORE_ID=\"store-123\"\nAGENT_MEMORY_API_KEY=\"<paste-from-redis-cloud>\"\n",
            api.uri()
        ),
    )
    .unwrap();

    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--complete",
            "--langcache",
            &api.uri(),
            "--cache",
            "cache-456",
            "--api-key",
            "langcache-key",
        ],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains("✓ LangCache"))
    .stdout(predicate::str::contains("waiting for AGENT_MEMORY_API_KEY"));
    let env = read(project.path(), ".env");
    assert!(
        env.contains("AGENT_MEMORY_API_KEY=\"<paste-from-redis-cloud>\""),
        "{env}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn api_key_fills_the_placeholder_a_first_run_left_for_every_product() {
    let api = product_api().await;
    let uri = api.uri();
    let products: [(&[&str], &str, &str); 3] = [
        (
            &["--agent-memory", &uri, "--store", "store-123"],
            "Agent Memory",
            "AGENT_MEMORY_API_KEY",
        ),
        (
            &["--langcache", &uri, "--cache", "cache-456"],
            "LangCache",
            "LANGCACHE_API_KEY",
        ),
        (
            &["--context-retriever", &uri],
            "Context Retriever",
            "CONTEXT_RETRIEVER_AGENT_KEY",
        ),
    ];
    for (flags, label, env_key) in products {
        let project = tempfile::tempdir().unwrap();
        let repo = skills_fixture();
        let (_shim, path_env) = npm_shim();
        run_init(project.path(), &repo, &path_env, flags)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("waiting for {env_key}")));
        let first = read(project.path(), ".env");
        let placeholder = format!("{env_key}=\"<paste-from-redis-cloud>\"");
        assert!(first.contains(&placeholder), "{first}");

        let output = run_init(
            project.path(),
            &repo,
            &path_env,
            &[flags, &["--api-key", KEY]].concat(),
        )
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("✓ {label}")))
        .stdout(predicate::str::contains("Action required").not())
        .get_output()
        .clone();
        assert!(!String::from_utf8_lossy(&output.stdout).contains(KEY));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(KEY));
        assert_eq!(
            read(project.path(), ".env"),
            first.replace(&placeholder, &format!("{env_key}=\"{KEY}\"")),
            "{label}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_placeholder_url_copied_from_the_example_yields_to_the_flag() {
    let api = product_api().await;
    let uri = api.uri();
    let products: [(&[&str], &str, &str, &str); 2] = [
        (
            &["--agent-memory", &uri, "--store", "store-123"],
            "Agent Memory",
            "AGENT_MEMORY_URL",
            "/v1/stores/store-123/session-memory/events",
        ),
        (
            &["--langcache", &uri, "--cache", "cache-456"],
            "LangCache",
            "LANGCACHE_URL",
            "/v1/caches/cache-456/entries/search",
        ),
    ];
    for (flags, label, env_url, called) in products {
        let project = tempfile::tempdir().unwrap();
        let repo = skills_fixture();
        let (_shim, path_env) = npm_shim();
        // A teammate's committed .env.example, copied to .env before the first run.
        run_init(project.path(), &repo, &path_env, flags)
            .assert()
            .success();
        let example = read(project.path(), ".env.example");
        assert!(example.contains("<region>"), "{example}");
        std::fs::write(project.path().join(".env"), &example).unwrap();

        run_init(
            project.path(),
            &repo,
            &path_env,
            &[flags, &["--api-key", KEY]].concat(),
        )
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("✓ {label}")));
        let env = read(project.path(), ".env");
        assert!(env.contains(&format!("{env_url}=\"{uri}\"")), "{env}");
        assert!(!env.contains('<'), "{env}");
        assert!(
            api.received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.url.path() == called),
            "{label}"
        );
    }
}

/// Each focused run adds to the project skill: the database and the products earlier
/// runs set up stay in it, and a dry run predicts the same file.
#[tokio::test(flavor = "multi_thread")]
async fn focused_runs_keep_what_the_skill_already_describes() {
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let (_shim, path_env) = npm_shim();
    let api = product_api().await;
    let port = init_common::fake_redis();
    let skill = || {
        read(
            project.path(),
            ".agents/skills/redis-project-setup/SKILL.md",
        )
    };

    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--url", &format!("redis://127.0.0.1:{port}")],
    )
    .assert()
    .success();
    let first = skill();
    let database = &first[first.find("\n## Connection\n").unwrap()
        ..first
            .find("\n## Redis Iris product recommendations")
            .unwrap()];

    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--langcache", &api.uri(), "--cache", "cache-456"],
    )
    .env("LANGCACHE_API_KEY", KEY)
    .assert()
    .success();
    run_init(
        project.path(),
        &repo,
        &path_env,
        &["--agent-memory", &api.uri(), "--store", "store-123"],
    )
    .env("AGENT_MEMORY_API_KEY", KEY)
    .assert()
    .success();

    let last = skill();
    assert!(last.contains(database), "{last}");
    assert!(last.contains("## Semantic cache (LangCache)"), "{last}");
    assert!(last.contains("## Agent Memory (Redis Iris)"), "{last}");
    assert!(
        last.contains("(the database, agent memory, langcache)"),
        "{last}"
    );
    run_init(
        project.path(),
        &repo,
        &path_env,
        &[
            "--agent-memory",
            &api.uri(),
            "--store",
            "store-123",
            "--dry-run",
        ],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "unchanged .agents/skills/redis-project-setup/SKILL.md",
    ));
}
