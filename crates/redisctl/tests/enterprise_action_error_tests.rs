//! `enterprise crdb-task retry|pause|resume`, `enterprise cluster get-policy`,
//! `enterprise license validate`, and `enterprise acl test` treat a 404 as
//! "not supported by this cluster". Any other failure must reach the user with
//! a non-zero exit instead of being reported as unavailable or valid.

use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::any;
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

#[tokio::test]
async fn license_validate_reports_request_errors() {
    for status in [400, 401, 422, 500] {
        let output = run(
            status,
            &[
                "enterprise",
                "license",
                "validate",
                "--data",
                r#"{"license":"invalid-key"}"#,
            ],
        )
        .await;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success(), "{status} exited 0: {stdout}");
        assert!(
            !stdout.contains("server validation not available"),
            "{status}: {stdout}"
        );
    }
}

#[tokio::test]
async fn license_validate_keeps_fallback_on_404() {
    let output = run(
        404,
        &[
            "enterprise",
            "license",
            "validate",
            "--data",
            r#"{"license":"test-key"}"#,
        ],
    )
    .await;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("server validation not available"),
        "{stdout}"
    );
}

#[tokio::test]
async fn acl_test_reports_request_errors() {
    for status in [400, 401, 500] {
        let output = run(
            status,
            &[
                "enterprise",
                "acl",
                "test",
                "--user",
                "1",
                "--command",
                "GET foo",
            ],
        )
        .await;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success(), "{status} exited 0: {stdout}");
        assert!(
            !stdout.contains("Test endpoint not available"),
            "{status}: {stdout}"
        );
    }
}

#[tokio::test]
async fn acl_test_keeps_unavailable_message_on_404() {
    let output = run(
        404,
        &[
            "enterprise",
            "acl",
            "test",
            "--user",
            "1",
            "--command",
            "GET foo",
        ],
    )
    .await;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Test endpoint not available"), "{stdout}");
}
