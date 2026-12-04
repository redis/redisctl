//! Hermetic tests for `redisctl init --cloud`: a wiremock CAPI plays Redis Cloud,
//! and a minimal in-test RESP responder plays the provisioned database so the
//! validation step exercises a real socket. No Docker, no network.

mod init_common;

use assert_cmd::Command;
use init_common::{fake_redis, skills_fixture, telemetry_notice_seen};
use predicates::prelude::*;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MOCK_PASSWORD: &str = "s3cr3t-mock-pw";

fn write_cloud_profile(dir: &TempDir, api_url: &str) {
    let config = format!(
        r#"
[profiles.test]
deployment_type = "cloud"
api_key = "test-api-key"
api_secret = "test-api-secret"
api_url = "{api_url}"

default_cloud = "test"
"#
    );
    std::fs::write(dir.path().join("config.toml"), config).unwrap();
}

/// Mount the account inventory: one free Essentials sub (1) holding
/// `essentials-db` (9), one Flexible sub (2) holding `flexible-db` (42).
async fn mount_both_tiers(server: &MockServer, endpoint: &str) {
    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subscriptions": [
                { "id": 1, "name": "free", "price": 0, "maximumDatabases": 1 }
            ]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions/1/databases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subscription": {
                "subscriptionId": 1,
                "databases": [
                    { "databaseId": 9, "name": "essentials-db", "publicEndpoint": endpoint }
                ]
            }
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions/1/databases/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "databaseId": 9, "name": "essentials-db", "publicEndpoint": endpoint,
            "security": { "enableTls": false, "password": MOCK_PASSWORD }
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subscriptions": [ { "id": 2, "name": "paid" } ]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subscriptions/2/databases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subscription": [ {
                "subscriptionId": 2,
                "databases": [
                    { "databaseId": 42, "name": "flexible-db", "publicEndpoint": endpoint }
                ]
            } ]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subscriptions/2/databases/42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "databaseId": 42, "name": "flexible-db", "publicEndpoint": endpoint,
            "security": { "enableTls": false, "password": MOCK_PASSWORD }
        })))
        .mount(server)
        .await;
}

/// `redisctl --config-file <cfg> init --cloud <extra..>` in `dir`, offline-safe,
/// with `cfg` as the home directory.
fn run_init_cloud(cfg: &TempDir, dir: &std::path::Path, repo: &TempDir, extra: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("redisctl").unwrap();
    for var in [
        "REDIS_CLOUD_API_KEY",
        "REDIS_CLOUD_SECRET_KEY",
        "REDIS_CLOUD_API_URL",
        "REDISCTL_PROFILE",
        "DO_NOT_TRACK",
        "REDISCTL_INIT_TELEMETRY",
    ] {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir)
        .env("HOME", cfg.path())
        .env("USERPROFILE", cfg.path())
        // Explicitly off: an ambient key must not make test runs send telemetry.
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
        .env("REDISCTL_INIT_SKILLS_REPO", repo.path())
        .arg("--config-file")
        .arg(cfg.path().join("config.toml"))
        .args(["init", "--cloud", "--no-install-cli"])
        .args(extra);
    cmd
}

#[test]
fn cloud_and_url_are_mutually_exclusive() {
    Command::cargo_bin("redisctl")
        .unwrap()
        .args(["init", "--cloud", "--url", "redis://h:1"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicates::str::contains("--url"));
}

#[tokio::test(flavor = "multi_thread")]
async fn creates_in_the_available_free_subscription() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());
    for (route, body) in [
        (
            "/fixed/subscriptions",
            json!({"subscriptions": [{"id": 7, "name": "my-free-subscription", "price": 0, "maximumDatabases": 1}]}),
        ),
        (
            "/fixed/subscriptions/7/databases",
            json!({"subscription": {"subscriptionId": 7, "databases": []}}),
        ),
        ("/subscriptions", json!({"subscriptions": []})),
        (
            "/tasks/create-db",
            json!({"taskId": "create-db", "status": "processing-completed", "response": {"resourceId": 9}}),
        ),
        (
            "/fixed/subscriptions/7/databases/9",
            json!({"databaseId": 9, "name": "my-project", "publicEndpoint": endpoint, "security": {"enableTls": false, "password": MOCK_PASSWORD}}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions/7/databases"))
        .and(body_partial_json(json!({"name": "my-project"})))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({"taskId": "create-db"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions"))
        .respond_with(ResponseTemplate::new(400))
        .expect(0)
        .mount(&server)
        .await;
    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "my-project", "--defaults"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "database 9 in Essentials subscription 7",
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn paid_databases_do_not_exhaust_the_free_plan() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    for (route, body) in [
        ("/fixed/subscriptions", json!({"subscriptions": []})),
        (
            "/subscriptions",
            json!({"subscriptions": [{"id": 2, "name": "paid"}]}),
        ),
        (
            "/subscriptions/2/databases",
            json!({"subscription": [{"subscriptionId": 2, "databases": [{"databaseId": 42, "name": "paid-db"}]}]}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    run_init_cloud(&cfg, project.path(), &repo, &[])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Create another:"))
        .stderr(predicate::str::contains("the free plan is already used up").not());
}

#[test]
fn cloud_subscription_requires_cloud() {
    Command::cargo_bin("redisctl")
        .unwrap()
        .args(["init", "--cloud-subscription", "7"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicates::str::contains("--cloud"));
}

#[tokio::test(flavor = "multi_thread")]
async fn reuse_by_name_connects_validates_and_creates_nothing() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());
    mount_both_tiers(&server, &endpoint).await;

    // A PATH shim provides redisctl-mcp, so the control-plane entry is written.
    let shim = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = shim.path().join("redisctl-mcp");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        shim.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "essentials-db", "--defaults", "--agent", "claude"],
    )
    .env("PATH", &path_env)
    .assert()
    .success()
    .stdout(predicates::str::contains(
        "database 9 in Essentials subscription 1",
    ))
    .stdout(predicates::str::contains("✓ PING"))
    .stdout(predicates::str::contains(
        "Start your coding agent here (Claude Code)",
    ))
    .stdout(predicates::str::contains(MOCK_PASSWORD).not())
    .get_output()
    .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let changes = stdout
        .lines()
        .find(|l| l.starts_with("Changes"))
        .unwrap_or_else(|| panic!("no Changes line: {stdout}"));
    assert!(
        changes.ends_with(" via existing Redis Cloud database)"),
        "{changes}"
    );
    assert!(!changes.contains("))"), "{changes}");

    let env = std::fs::read_to_string(project.path().join(".env")).unwrap();
    assert!(
        env.contains(&format!("redis://default:{MOCK_PASSWORD}@{endpoint}")),
        "{env}"
    );

    let skill = std::fs::read_to_string(
        project
            .path()
            .join(".claude/skills/redis-project-setup/SKILL.md"),
    )
    .or_else(|_| {
        std::fs::read_to_string(
            project
                .path()
                .join(".agents/skills/redis-project-setup/SKILL.md"),
        )
    })
    .unwrap();
    assert!(skill.contains("Essentials subscription `1`"), "{skill}");
    assert!(skill.contains("database `9`"), "{skill}");
    assert!(
        skill.contains("redisctl api cloud get /fixed/subscriptions/1/databases/9"),
        "{skill}"
    );
    assert!(!skill.contains(MOCK_PASSWORD), "{skill}");

    // The shim (and so the control-plane entry) exists on unix only.
    #[cfg(unix)]
    {
        let mcp: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(project.path().join(".mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(mcp["mcpServers"]["redisctl"]["command"], "redisctl-mcp");
        assert!(mcp["mcpServers"]["redis"].is_object());
        let raw = std::fs::read_to_string(project.path().join(".mcp.json")).unwrap();
        assert!(
            !raw.contains("api-key") && !raw.contains("api_secret"),
            "{raw}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn flexible_reuse_reads_the_pro_path_into_the_skill() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());
    mount_both_tiers(&server, &endpoint).await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "flexible-db", "--defaults", "--agent", "claude"],
    )
    .assert()
    .success()
    .stdout(predicates::str::contains(
        "database 42 in Flexible subscription 2",
    ));

    let skill = std::fs::read_to_string(
        project
            .path()
            .join(".claude/skills/redis-project-setup/SKILL.md"),
    )
    .unwrap();
    assert!(
        skill.contains("redisctl api cloud get /subscriptions/2/databases/42"),
        "{skill}"
    );
}

/// The free subscription (3) is full with `someone-elses`; there is no paid one.
/// Any create request fails the test.
async fn mount_full_free_tier(server: &MockServer) {
    mount_gets(
        server,
        vec![
            (
                "/fixed/subscriptions",
                json!({ "subscriptions": [ { "id": 3, "name": "free", "price": 0, "maximumDatabases": 1 } ] }),
            ),
            (
                "/fixed/subscriptions/3/databases",
                json!({ "subscription": { "subscriptionId": 3, "databases": [
                    { "databaseId": 5, "name": "someone-elses", "publicEndpoint": "h:1" }
                ] } }),
            ),
            ("/subscriptions", json!({ "subscriptions": [] })),
        ],
    )
    .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(server)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn exhausted_free_tier_fails_with_the_ways_out_writing_nothing() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_full_free_tier(&server).await;

    for extra in [
        &["--name", "second-project"][..],
        &["--name", "second-project", "--dry-run"],
    ] {
        run_init_cloud(&cfg, project.path(), &repo, extra)
            .assert()
            .code(7)
            .stderr(predicates::str::contains("--cloud --name someone-elses"))
            .stderr(predicates::str::contains("--cloud-subscription"));
    }
    assert!(!project.path().join(".env").exists());
}

/// Nothing can prompt, so a dry run refuses where the real run does, listing the
/// way out the full free plan leaves.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_without_a_name_lists_the_full_free_tier_and_refuses() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_full_free_tier(&server).await;

    for extra in [&["--dry-run"][..], &["--dry-run", "--defaults"]] {
        run_init_cloud(&cfg, project.path(), &repo, extra)
            .assert()
            .code(1)
            .stderr(predicates::str::contains("someone-elses"))
            .stderr(predicates::str::contains(
                "Create another:  --cloud --name <a new name>   (the free plan is already used up)",
            ))
            .stdout(predicates::str::contains("would offer").not());
    }
    assert!(!project.path().join(".env").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn piped_stdin_without_a_name_lists_both_tiers_and_refuses() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_both_tiers(&server, "h:1").await;
    let amplitude = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/httpapi"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&amplitude)
        .await;
    telemetry_notice_seen(cfg.path());

    run_init_cloud(&cfg, project.path(), &repo, &[])
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "test-key")
        .env(
            "REDISCTL_INIT_AMPLITUDE_URL",
            format!("{}/2/httpapi", amplitude.uri()),
        )
        .assert()
        .failure()
        .stderr(predicates::str::contains("essentials-db"))
        .stderr(predicates::str::contains("Flexible subscription 2"))
        .stderr(predicates::str::contains("--cloud --name <its name>"));
    assert!(!project.path().join(".env").exists());
    // The refusal shares the generic "error" code, so only failure_kind names it.
    let requests = amplitude.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let props =
        requests[0].body_json::<serde_json::Value>().unwrap()["events"][0]["event_properties"]
            .clone();
    assert_eq!(props["failed_step"], "database");
    assert_eq!(props["error_code"], "error");
    assert_eq!(props["failure_kind"], "name_required");
}

/// Signing in needs a person at a terminal; a piped run names the command instead
/// of starting a browser flow nobody can finish.
#[test]
fn piped_stdin_without_a_profile_says_how_to_sign_in_and_writes_nothing() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    std::fs::write(cfg.path().join("config.toml"), "").unwrap();

    run_init_cloud(&cfg, project.path(), &repo, &["--defaults"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "Sign in first: redisctl cloud auth login",
        ))
        .stdout(predicates::str::contains("sign in to Redis Cloud in your browser").not());
    assert!(!project.path().join(".env").exists());
    assert_eq!(
        std::fs::read_to_string(cfg.path().join("config.toml")).unwrap(),
        ""
    );
}

/// Without a name and with nothing to prompt, a dry run fails exactly as the real
/// run does: same exit code, same listing, nothing planned.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_without_a_name_refuses_with_the_real_runs_listing() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_both_tiers(&server, "h:1").await;

    let stderr = |extra: &[&str]| {
        let output = run_init_cloud(&cfg, project.path(), &repo, extra)
            .assert()
            .code(1)
            .stdout(predicates::str::contains("would offer").not())
            .get_output()
            .clone();
        String::from_utf8(output.stderr).unwrap()
    };
    let real = stderr(&[]);
    for needle in [
        "essentials-db",
        "Flexible subscription 2",
        "--cloud --name <its name>",
    ] {
        assert!(real.contains(needle), "{needle}: {real}");
    }
    for extra in [
        &["--dry-run"][..],
        &["--dry-run", "--defaults"],
        &["--defaults"],
    ] {
        assert_eq!(stderr(extra), real, "{extra:?}");
    }
    assert!(!project.path().join(".env").exists());
}

/// A dry run that plans a new database reports the planned database_source
/// vocabulary to telemetry, not the applied one.
#[tokio::test(flavor = "multi_thread")]
async fn a_dry_run_reports_the_planned_database_to_telemetry() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![
            ("/fixed/subscriptions", json!({ "subscriptions": [] })),
            ("/subscriptions", json!({ "subscriptions": [] })),
        ],
    )
    .await;

    let amplitude = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/httpapi"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&amplitude)
        .await;
    telemetry_notice_seen(cfg.path());
    run_init_cloud(&cfg, project.path(), &repo, &["--dry-run"])
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "test-key")
        .env(
            "REDISCTL_INIT_AMPLITUDE_URL",
            format!("{}/2/httpapi", amplitude.uri()),
        )
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "would create a free Essentials subscription + database",
        ));
    assert!(!project.path().join(".env").exists());
    let requests = amplitude.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let props =
        requests[0].body_json::<serde_json::Value>().unwrap()["events"][0]["event_properties"]
            .clone();
    assert_eq!(props["database_source"], "planned Redis Cloud database");
    assert_eq!(props["dry_run"], true);
}

/// The folder name seeds the database name, and folders need not follow Redis
/// Cloud's naming rule: the planned name must be one Cloud accepts.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_name_cloud_rejects_still_plans_a_valid_database_name() {
    let cfg = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    for p in ["/fixed/subscriptions", "/subscriptions"] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "subscriptions": [] })))
            .mount(&server)
            .await;
    }

    for (folder, planned) in [
        ("1-cloud", "db-1-cloud"),
        ("x", "x-db"),
        (
            "a-very-long-project-folder-name-well-past-forty-characters",
            "a-very-long-project-folder-name-well-pas",
        ),
    ] {
        let project = root.path().join(folder);
        std::fs::create_dir(&project).unwrap();
        run_init_cloud(&cfg, &project, &repo, &["--dry-run", "--agent", "claude"])
            .assert()
            .success()
            .stdout(predicates::str::contains(format!(
                "would create a free Essentials subscription + database \"{planned}\""
            )));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_account_creates_a_free_subscription_and_database() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());

    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "subscriptions": [] })))
        .up_to_n_times(3)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "subscriptions": [] })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fixed/plans"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "plans": [ { "id": 12, "name": "Free", "price": 0 } ]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions"))
        .and(body_partial_json(json!({ "name": "redisctl-brand-new" })))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({ "taskId": "t-sub" })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tasks/t-sub"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "t-sub", "status": "processing-completed",
            "response": { "resourceId": 501 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions/501/databases"))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({ "taskId": "t-db" })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tasks/t-db"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "t-db", "status": "processing-completed",
            "response": { "resourceId": 9001 }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions/501/databases/9001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "databaseId": 9001, "name": "brand-new", "publicEndpoint": endpoint,
            "security": { "enableTls": false, "password": MOCK_PASSWORD }
        })))
        .mount(&server)
        .await;
    // After provisioning, the marker subscription is listed.
    Mock::given(method("GET"))
        .and(path("/fixed/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "subscriptions": [ { "id": 501, "name": "redisctl-brand-new", "price": 0, "maximumDatabases": 1 } ]
        })))
        .mount(&server)
        .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "brand-new", "--defaults", "--agent", "claude"],
    )
    .assert()
    .success()
    .stdout(predicates::str::contains("cloud:subscription/501"))
    .stdout(predicates::str::contains(
        "database 9001 in Essentials subscription 501",
    ))
    .stdout(predicates::str::contains("via new Redis Cloud database)"))
    .stdout(predicates::str::contains(MOCK_PASSWORD).not());
    let env = std::fs::read_to_string(project.path().join(".env")).unwrap();
    assert!(env.contains("REDIS_URL=\""), "{env}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_cloud_flag_replaces_an_existing_env_url() {
    // Explicit beats implicit: --cloud is consent to supersede what .env carries.
    // The old value is named masked and the file ends up on the cloud database.
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());
    mount_both_tiers(&server, &endpoint).await;
    std::fs::write(
        project.path().join(".env"),
        "REDIS_URL=\"redis://default:0ldpw@stale-host:1\"\n",
    )
    .unwrap();

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "essentials-db", "--defaults", "--agent", "claude"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "REDIS_URL replaced (was redis://default:****@stale-host:1)",
    ))
    .stdout(predicate::str::contains("0ldpw").not())
    .stdout(predicate::str::contains("✓ PING"));
    let env = std::fs::read_to_string(project.path().join(".env")).unwrap();
    assert!(env.contains(&endpoint), "{env}");
    assert!(!env.contains("stale-host"), "{env}");
}

/// Mount 200 GETs, one route per entry.
async fn mount_gets(server: &MockServer, routes: Vec<(&str, serde_json::Value)>) {
    for (route, body) in routes {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }
}

/// A `redisctl-<name>` subscription on a paid plan is refused by the create engine as a
/// name conflict; init reports it on the conflict row of its exit-code table.
#[tokio::test(flavor = "multi_thread")]
async fn a_paid_marker_subscription_exits_with_the_conflict_code() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![
            (
                "/fixed/subscriptions",
                json!({"subscriptions": [{"id": 7, "name": "redisctl-my-project", "price": 100, "maximumDatabases": 1}]}),
            ),
            (
                "/fixed/subscriptions/7/databases",
                json!({"subscription": {"subscriptionId": 7, "databases": []}}),
            ),
            ("/subscriptions", json!({"subscriptions": []})),
        ],
    )
    .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "my-project", "--defaults"],
    )
    .assert()
    .code(7)
    .stderr(predicate::str::contains("not free"));
    assert!(!project.path().join(".env").exists());
}

/// A 429 from the create call itself, which only the create engine sees.
#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limited_create_exits_with_the_rate_limit_code() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![
            ("/fixed/subscriptions", json!({"subscriptions": []})),
            ("/subscriptions", json!({"subscriptions": []})),
            (
                "/fixed/plans",
                json!({"plans": [{"id": 12, "name": "Free", "price": 0}]}),
            ),
        ],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions"))
        .respond_with(
            ResponseTemplate::new(429).set_body_json(json!({"message": "Too many requests"})),
        )
        .mount(&server)
        .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--name", "brand-new", "--defaults"],
    )
    .assert()
    .code(9);
    assert!(!project.path().join(".env").exists());
}

/// Keys the API rejects or does not authorise are an auth failure, not a server error.
#[tokio::test(flavor = "multi_thread")]
async fn rejected_credentials_exit_with_the_auth_code() {
    for status in [401, 403] {
        let cfg = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let repo = skills_fixture();
        let server = MockServer::start().await;
        write_cloud_profile(&cfg, &server.uri());
        Mock::given(method("GET"))
            .and(path("/fixed/subscriptions"))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"message": "Unauthorized"})),
            )
            .mount(&server)
            .await;

        run_init_cloud(
            &cfg,
            project.path(),
            &repo,
            &["--name", "my-project", "--defaults"],
        )
        .assert()
        .code(4)
        .stderr(predicate::str::contains("redisctl cloud auth login"));
        assert!(!project.path().join(".env").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_name_fails_a_dry_run_as_invalid_input() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![
            ("/fixed/subscriptions", json!({"subscriptions": []})),
            ("/subscriptions", json!({"subscriptions": []})),
        ],
    )
    .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &["--dry-run", "--name", "Bad_Name"],
    )
    .assert()
    .code(6)
    .stdout(predicate::str::contains("would create").not())
    .stderr(predicate::str::contains("Bad_Name"))
    .stderr(predicate::str::contains("starts with a letter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_name_never_reaches_a_pinned_subscription() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![(
            "/fixed/subscriptions/7/databases",
            json!({"subscription": {"subscriptionId": 7, "databases": []}}),
        )],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/fixed/subscriptions/7/databases"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"message": "invalid name"})))
        .expect(0)
        .mount(&server)
        .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &[
            "--cloud-subscription",
            "7",
            "--name",
            "Bad_Name",
            "--defaults",
        ],
    )
    .assert()
    .code(6)
    .stderr(predicate::str::contains("starts with a letter"));
}

/// The naming rule applies to what init creates; a database that already carries the
/// name (made in the console, say) is connected whatever its name looks like.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_cloud_would_not_create_still_reuses_its_database() {
    let cfg = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    let endpoint = format!("127.0.0.1:{}", fake_redis());
    mount_gets(
        &server,
        vec![
            (
                "/fixed/subscriptions/7/databases",
                json!({"subscription": {"subscriptionId": 7, "databases": [
                    {"databaseId": 3, "name": "Legacy_DB", "publicEndpoint": endpoint}
                ]}}),
            ),
            (
                "/fixed/subscriptions/7/databases/3",
                json!({"databaseId": 3, "name": "Legacy_DB", "publicEndpoint": endpoint,
                       "security": {"enableTls": false, "password": MOCK_PASSWORD}}),
            ),
        ],
    )
    .await;

    run_init_cloud(
        &cfg,
        project.path(),
        &repo,
        &[
            "--cloud-subscription",
            "7",
            "--name",
            "Legacy_DB",
            "--dry-run",
            "--agent",
            "claude",
        ],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(
        "database 3 in Essentials subscription 7",
    ));
}

/// Under --cloud-subscription a create lands in that subscription, which need not be
/// free; without a name and nothing to prompt, a dry run lists it and refuses.
#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_dry_run_without_a_name_lists_and_refuses() {
    let cfg = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("my-app");
    std::fs::create_dir(&project).unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    mount_gets(
        &server,
        vec![(
            "/fixed/subscriptions/7/databases",
            json!({"subscription": {"subscriptionId": 7, "databases": [
                {"databaseId": 3, "name": "existing-db", "publicEndpoint": "h:1"}
            ]}}),
        )],
    )
    .await;

    run_init_cloud(
        &cfg,
        &project,
        &repo,
        &[
            "--cloud-subscription",
            "7",
            "--dry-run",
            "--agent",
            "claude",
        ],
    )
    .assert()
    .code(1)
    .stderr(predicate::str::contains("existing-db"))
    .stderr(predicate::str::contains(
        "Create another:  --cloud --name <a new name>\n",
    ))
    .stderr(predicate::str::contains("free plan").not())
    .stdout(predicate::str::contains("would offer").not());
}

/// A run the local checks refuse anyway never reaches Redis Cloud: no database gets
/// created for a project init then refuses to write.
#[tokio::test(flavor = "multi_thread")]
async fn a_local_refusal_stops_cloud_before_any_request() {
    let git = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .map(|status| assert!(status.success(), "git {args:?}"))
    };
    let tracked = |dir: &std::path::Path| {
        std::fs::write(dir.join(".env"), "APP=1\n").unwrap();
        git(dir, &["init", "-q"]).and_then(|()| git(dir, &["add", ".env"]))
    };
    let twice = |dir: &std::path::Path| {
        std::fs::write(
            dir.join(".env"),
            "REDIS_URL=redis://a:1\nREDIS_URL=redis://b:2\n",
        )
    };
    let skill_md = ".agents/skills/redis-project-setup/SKILL.md";
    let skill_dir = |dir: &std::path::Path| {
        std::fs::write(dir.join(".env"), "APP=1\n")?;
        std::fs::create_dir_all(dir.join(skill_md))
    };
    let skill_bytes = |dir: &std::path::Path| {
        std::fs::write(dir.join(".env"), "APP=1\n")?;
        std::fs::create_dir_all(dir.join(".agents/skills/redis-project-setup"))?;
        std::fs::write(dir.join(skill_md), b"# notes \xff\n")
    };
    let unreadable = "'.agents/skills/redis-project-setup/SKILL.md' exists but cannot be read";
    let cfg = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    // A free subscription with room: without the local checks first, init creates.
    mount_gets(
        &server,
        vec![
            (
                "/fixed/subscriptions",
                json!({ "subscriptions": [ { "id": 1, "name": "free", "price": 0, "maximumDatabases": 2 } ] }),
            ),
            (
                "/fixed/subscriptions/1/databases",
                json!({ "subscription": { "subscriptionId": 1, "databases": [] } }),
            ),
            ("/subscriptions", json!({ "subscriptions": [] })),
        ],
    )
    .await;

    for (setup, code, refusal) in [
        (
            &tracked as &dyn Fn(&std::path::Path) -> std::io::Result<()>,
            1,
            "tracked by git",
        ),
        (&twice, 6, ".env sets REDIS_URL on more than one line"),
        (&skill_dir, 1, unreadable),
        (&skill_bytes, 1, unreadable),
    ] {
        for extra in [
            &["--name", "new-db"][..],
            &["--name", "new-db", "--dry-run"],
        ] {
            let project = tempfile::tempdir().unwrap();
            if setup(project.path()).is_err() {
                eprintln!("skipping the tracked case: git is not installed");
                continue;
            }
            let before = std::fs::read_to_string(project.path().join(".env")).unwrap();
            let skill_before = std::fs::read(project.path().join(skill_md)).ok();
            run_init_cloud(&cfg, project.path(), &repo, extra)
                .assert()
                .code(code)
                .stderr(predicates::str::contains(refusal));
            assert_eq!(
                std::fs::read_to_string(project.path().join(".env")).unwrap(),
                before
            );
            assert_eq!(
                std::fs::read(project.path().join(skill_md)).ok(),
                skill_before
            );
            assert!(!project.path().join(".gitignore").exists(), "{extra:?}");
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests.is_empty(),
        "{:?}",
        requests.iter().map(|r| r.url.path()).collect::<Vec<_>>()
    );
}

/// A `.env` or `.gitignore` symlink that would put the new database's password in a
/// committed file, or leave `.env` unignored, is refused before Redis Cloud is asked
/// for anything.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_secret_path_symlink_stops_cloud_before_any_request() {
    use std::os::unix::fs::symlink;
    let git = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .map(|status| assert!(status.success(), "git {args:?}"))
    };
    let example = |dir: &std::path::Path| {
        std::fs::write(
            dir.join(".env.example"),
            "REDIS_URL=redis://localhost:6379\n",
        )?;
        symlink(".env.example", dir.join(".env"))
    };
    let tracked = |dir: &std::path::Path| {
        std::fs::write(dir.join(".env.development"), "APP=1\n")?;
        symlink(".env.development", dir.join(".env"))?;
        git(dir, &["init", "-q"]).and_then(|()| git(dir, &["add", ".env.development"]))
    };
    let dangling = |dir: &std::path::Path| {
        symlink("gitignore.shared", dir.join(".gitignore"))?;
        git(dir, &["init", "-q"]).and_then(|()| git(dir, &["add", ".gitignore"]))
    };
    let cfg = tempfile::tempdir().unwrap();
    let repo = skills_fixture();
    let server = MockServer::start().await;
    write_cloud_profile(&cfg, &server.uri());
    // A free subscription with room: without the link checks first, init creates.
    mount_gets(
        &server,
        vec![
            (
                "/fixed/subscriptions",
                json!({ "subscriptions": [ { "id": 1, "name": "free", "price": 0, "maximumDatabases": 2 } ] }),
            ),
            (
                "/fixed/subscriptions/1/databases",
                json!({ "subscription": { "subscriptionId": 1, "databases": [] } }),
            ),
            ("/subscriptions", json!({ "subscriptions": [] })),
        ],
    )
    .await;

    for (setup, refusal) in [
        (
            &example as &dyn Fn(&std::path::Path) -> std::io::Result<()>,
            ".env is a symlink to .env.example",
        ),
        (&tracked, ".env is a symlink to .env.development"),
        (&dangling, ".gitignore is a symlink to gitignore.shared"),
    ] {
        for extra in [
            &["--name", "new-db"][..],
            &["--name", "new-db", "--dry-run"],
        ] {
            let project = tempfile::tempdir().unwrap();
            if setup(project.path()).is_err() {
                eprintln!("skipping a tracked case: git is not installed");
                continue;
            }
            let snapshot = || {
                [".env.example", ".env.development", "gitignore.shared"]
                    .map(|rel| std::fs::read_to_string(project.path().join(rel)).ok())
            };
            let before = snapshot();
            run_init_cloud(&cfg, project.path(), &repo, extra)
                .assert()
                .code(1)
                .stderr(predicates::str::contains(refusal));
            assert_eq!(snapshot(), before, "{refusal}: {extra:?}");
            assert!(
                !project.path().join(".mcp.json").exists(),
                "{refusal}: {extra:?}"
            );
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests.is_empty(),
        "{:?}",
        requests.iter().map(|r| r.url.path()).collect::<Vec<_>>()
    );
}
