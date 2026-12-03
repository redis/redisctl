//! Hermetic tests for init telemetry: a wiremock endpoint plays Amplitude, HOME is
//! redirected so the device id never touches the real cache, and the RESP
//! responder lets runs succeed offline. Unix-only: the id-file isolation relies on
//! $HOME.
#![cfg(unix)]

mod init_common;

use assert_cmd::Command;
use init_common::{fake_redis, skills_fixture, telemetry_notice_seen};
use predicates::prelude::*;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// `redisctl init --url <local fake> ...` with telemetry pointed at `server`.
fn run_init(
    project: &TempDir,
    home: &TempDir,
    repo: &TempDir,
    endpoint: &str,
    server: Option<&MockServer>,
    extra: &[&str],
) -> Command {
    let mut cmd = Command::cargo_bin("redisctl").unwrap();
    cmd.current_dir(project.path())
        .env("HOME", home.path())
        .env("REDISCTL_INIT_SKILLS_REPO", repo.path())
        .env_remove("DO_NOT_TRACK")
        .env_remove("REDISCTL_INIT_TELEMETRY")
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "test-key")
        .args([
            "init",
            "--url",
            &format!("redis://default:s3cret@{endpoint}"),
            "--name",
            "s3cret-name",
            "--defaults",
            "--no-install-cli",
            "--agent",
            "claude",
        ])
        .args(extra);
    if let Some(server) = server {
        cmd.env(
            "REDISCTL_INIT_AMPLITUDE_URL",
            format!("{}/2/httpapi", server.uri()),
        );
    }
    cmd
}

async fn amplitude() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/2/httpapi"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

const NOTICE: &str = "sends anonymous usage data to Amplitude, starting with the next run";

#[tokio::test(flavor = "multi_thread")]
async fn the_first_run_only_prints_the_notice_and_later_runs_send_one_event() {
    let (project, home, repo) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        skills_fixture(),
    );
    let server = amplitude().await;
    let endpoint = format!("127.0.0.1:{}", fake_redis());

    run_init(&project, &home, &repo, &endpoint, Some(&server), &[])
        .env("REDISCTL_INIT_TELEMETRY_DEBUG", "1")
        .assert()
        .success()
        .stderr(predicate::str::contains(NOTICE))
        .stderr(predicate::str::contains(
            "nothing shared, the first run only prints the notice",
        ));
    assert!(server.received_requests().await.unwrap().is_empty());
    let device_id = std::fs::read_to_string(home.path().join(".cache/redisctl/id")).unwrap();

    run_init(
        &project,
        &home,
        &repo,
        &endpoint,
        Some(&server),
        &["--no-install-client"],
    )
    .assert()
    .success()
    .stderr(predicate::str::contains(NOTICE).not());

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(body["api_key"], "test-key");
    let event = &body["events"][0];
    assert_eq!(event["device_id"], device_id.trim());
    assert_eq!(event["event_type"], "cli_run");
    assert_eq!(event["ip"], "0.0.0.0");
    let props = &event["event_properties"];
    assert_eq!(props["outcome"], "success");
    assert_eq!(props["exit_code"], 0);
    assert_eq!(props["url_provided"], true);
    assert_eq!(props["name_provided"], true);
    assert_eq!(props["interactive"], false);
    assert_eq!(props["no_install_client"], true);
    // Values never travel: not the URL, the password, the name, or any path.
    let raw = String::from_utf8_lossy(&requests[0].body);
    assert!(!raw.contains("s3cret"), "{raw}");
    assert!(!raw.contains(project.path().to_str().unwrap()), "{raw}");
}

/// Without a saved device id nothing records that the notice was shown, so no run
/// prints it or sends.
#[tokio::test(flavor = "multi_thread")]
async fn a_home_that_cannot_keep_the_device_id_prints_and_sends_nothing() {
    let (project, home, repo) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        skills_fixture(),
    );
    std::fs::write(home.path().join(".cache"), "").unwrap();
    let server = amplitude().await;
    let endpoint = format!("127.0.0.1:{}", fake_redis());

    for _ in 0..2 {
        run_init(&project, &home, &repo, &endpoint, Some(&server), &[])
            .env("REDISCTL_INIT_TELEMETRY_DEBUG", "1")
            .assert()
            .success()
            .stderr(predicate::str::contains(NOTICE).not())
            .stderr(predicate::str::contains(
                "nothing shared, the device id cannot be saved",
            ));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_opt_out_sends_nothing() {
    let (project, home, repo) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        skills_fixture(),
    );
    let server = amplitude().await;
    let endpoint = format!("127.0.0.1:{}", fake_redis());

    run_init(
        &project,
        &home,
        &repo,
        &endpoint,
        Some(&server),
        &["--no-telemetry"],
    )
    .assert()
    .success();
    run_init(&project, &home, &repo, &endpoint, Some(&server), &[])
        .env("REDISCTL_INIT_TELEMETRY", "0")
        .assert()
        .success();
    run_init(&project, &home, &repo, &endpoint, Some(&server), &[])
        .env("DO_NOT_TRACK", "1")
        .assert()
        .success();
    // An exported-but-empty key is the off switch; a compiled-in key must not
    // resurface, and the debug echo says why nothing was shared.
    run_init(&project, &home, &repo, &endpoint, Some(&server), &[])
        .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
        .env("REDISCTL_INIT_TELEMETRY_DEBUG", "1")
        .assert()
        .success()
        .stderr(predicate::str::contains("nothing shared"));

    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_reports_step_and_exit_code() {
    let (project, home, repo) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        skills_fixture(),
    );
    let server = amplitude().await;
    // A port with nothing listening: validation fails after apply.
    let dead = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    telemetry_notice_seen(home.path());

    run_init(
        &project,
        &home,
        &repo,
        &format!("127.0.0.1:{dead}"),
        Some(&server),
        &[],
    )
    .assert()
    .failure();

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let props =
        requests[0].body_json::<serde_json::Value>().unwrap()["events"][0]["event_properties"]
            .clone();
    assert_eq!(props["outcome"], "failed");
    assert_eq!(props["failed_step"], "validate");
    assert_eq!(props["exit_code"], 10);
}
