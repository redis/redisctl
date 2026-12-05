//! `enterprise crdb-task retry|pause|resume` and `enterprise cluster get-policy`
//! treat a 404 as "not supported by this cluster". Any other failure must reach
//! the user with a non-zero exit instead of being reported as unavailable.
//! `enterprise cluster update-policy` only falls back to `/v1/cluster/policies`
//! when `/v1/cluster/policy` returns 404.

use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write_enterprise_profile(temp_dir: &TempDir, url: &str) {
    let config = format!(
        r#"
[profiles.test]
deployment_type = "enterprise"
url = "{url}"
username = "admin@redis.local"
password = "test-password"

default_enterprise = "test"
"#
    );
    std::fs::write(temp_dir.path().join("config.toml"), config).unwrap();
}

async fn run(status: u16, args: &[&str]) -> std::process::Output {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(status).set_body_json(json!({
            "description": format!("mock {status}")
        })))
        .mount(&server)
        .await;
    write_enterprise_profile(&temp_dir, &server.uri());

    let mut c = Command::cargo_bin("redisctl").unwrap();
    c.env_remove("REDIS_ENTERPRISE_URL");
    c.env_remove("REDIS_ENTERPRISE_USER");
    c.env_remove("REDIS_ENTERPRISE_PASSWORD");
    c.env_remove("REDISCTL_PROFILE");
    c.arg("--config-file")
        .arg(temp_dir.path().join("config.toml"))
        .args(args)
        .output()
        .unwrap()
}

const ACTIONS: [&str; 3] = ["retry", "pause", "resume"];

#[tokio::test]
async fn crdb_task_actions_report_request_errors() {
    for action in ACTIONS {
        for status in [401, 500] {
            let output = run(status, &["enterprise", "crdb-task", action, "t1"]).await;
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                !output.status.success(),
                "{action} {status} exited 0: {stdout}"
            );
            assert!(
                !stdout.contains("not available"),
                "{action} {status}: {stdout}"
            );
        }
    }
}

#[tokio::test]
async fn crdb_task_actions_keep_unavailable_message_on_404() {
    for action in ACTIONS {
        let output = run(404, &["enterprise", "crdb-task", action, "t1"]).await;
        assert!(output.status.success(), "{action}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("not available"),
            "{action}"
        );
    }
}

#[tokio::test]
async fn cluster_get_policy_reports_request_errors() {
    for status in [401, 500] {
        let output = run(status, &["enterprise", "cluster", "get-policy"]).await;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success(), "{status} exited 0: {stdout}");
        assert!(
            !stdout.contains("Policy endpoint not available"),
            "{status}: {stdout}"
        );
    }
}

#[tokio::test]
async fn cluster_get_policy_keeps_unavailable_message_on_404() {
    let output = run(404, &["enterprise", "cluster", "get-policy"]).await;
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Policy endpoint not available"));
}

async fn run_update_policy(policy_status: u16) -> (std::process::Output, MockServer) {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/v1/cluster/policy"))
        .respond_with(ResponseTemplate::new(policy_status).set_body_json(json!({
            "description": format!("mock {policy_status}")
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/v1/cluster/policies"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"rack_aware": true})))
        .mount(&server)
        .await;
    write_enterprise_profile(&temp_dir, &server.uri());

    let output = Command::cargo_bin("redisctl")
        .unwrap()
        .env_remove("REDIS_ENTERPRISE_URL")
        .env_remove("REDIS_ENTERPRISE_USER")
        .env_remove("REDIS_ENTERPRISE_PASSWORD")
        .env_remove("REDISCTL_PROFILE")
        .arg("--config-file")
        .arg(temp_dir.path().join("config.toml"))
        .args([
            "enterprise",
            "cluster",
            "update-policy",
            "--rack-aware",
            "true",
        ])
        .output()
        .unwrap();
    (output, server)
}

async fn fallback_requests(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/v1/cluster/policies")
        .count()
}

#[tokio::test]
async fn cluster_update_policy_reports_request_errors() {
    for status in [400, 401, 500] {
        let (output, server) = run_update_policy(status).await;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success(), "{status} exited 0: {stdout}");
        assert_eq!(fallback_requests(&server).await, 0, "{status}");
    }
}

#[tokio::test]
async fn cluster_update_policy_falls_back_on_404() {
    let (output, server) = run_update_policy(404).await;
    assert!(output.status.success());
    assert_eq!(fallback_requests(&server).await, 1);
}
