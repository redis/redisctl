//! Regression tests verifying that `redisctl cloud` database, subscription, and
//! ACL commands call the exact Redis Cloud OpenAPI routes (and request payload
//! fields) rather than hand-written non-existent paths.

use assert_cmd::Command;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn write_cloud_profile(temp_dir: &TempDir, api_url: &str) {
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
    std::fs::write(temp_dir.path().join("config.toml"), config).unwrap();
}

fn cmd(temp_dir: &TempDir) -> Command {
    let mut c = Command::cargo_bin("redisctl").unwrap();
    c.env_remove("REDIS_CLOUD_API_KEY");
    c.env_remove("REDIS_CLOUD_SECRET_KEY");
    c.env_remove("REDISCTL_PROFILE");
    c.arg("--config-file")
        .arg(temp_dir.path().join("config.toml"));
    c
}

#[tokio::test]
async fn database_backup_status_calls_backup_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/10/databases/20/backup"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed"
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args(["cloud", "database", "backup-status", "10:20", "-o", "json"])
        .assert()
        .success();
}

#[tokio::test]
async fn database_import_status_calls_import_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/10/databases/20/import"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "completed"
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args(["cloud", "database", "import-status", "10:20", "-o", "json"])
        .assert()
        .success();
}

#[tokio::test]
async fn database_slow_log_calls_slow_log_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/10/databases/20/slow-log"))
        .and(query_param("limit", "5"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": []
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args([
            "cloud", "database", "slow-log", "10:20", "--limit", "5", "--offset", "2", "-o", "json",
        ])
        .assert()
        .success();
}

#[tokio::test]
async fn database_upgrade_status_calls_upgrade_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/10/databases/20/upgrade"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "in-progress"
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args(["cloud", "database", "upgrade-status", "10:20", "-o", "json"])
        .assert()
        .success();
}

#[tokio::test]
async fn database_upgrade_redis_calls_upgrade_route_with_target_redis_version() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("POST"))
        .and(path("/subscriptions/10/databases/20/upgrade"))
        .and(body_json(json!({
            "targetRedisVersion": "7.4"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "task-123"
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args([
            "cloud",
            "database",
            "upgrade-redis",
            "10:20",
            "--version",
            "7.4",
            "-o",
            "json",
        ])
        .assert()
        .success();
}

#[tokio::test]
async fn subscription_redis_versions_calls_subscriptions_redis_versions_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/redis-versions"))
        .and(query_param("subscriptionId", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "versions": []
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args([
            "cloud",
            "subscription",
            "redis-versions",
            "--subscription",
            "10",
            "-o",
            "json",
        ])
        .assert()
        .success();
}

#[tokio::test]
async fn subscription_redis_versions_without_filter_calls_subscriptions_redis_versions_route() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("GET"))
        .and(path("/subscriptions/redis-versions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "versions": []
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args(["cloud", "subscription", "redis-versions", "-o", "json"])
        .assert()
        .success();
}

#[tokio::test]
async fn acl_redis_rule_crud_calls_redis_rules_camel_case_routes() {
    let temp_dir = TempDir::new().unwrap();
    let server = MockServer::start().await;
    write_cloud_profile(&temp_dir, &server.uri());

    Mock::given(method("POST"))
        .and(path("/acl/redisRules"))
        .and(body_json(json!({
            "name": "readonly",
            "rule": "+@read ~*"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "task-create"
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/acl/redisRules/42"))
        .and(body_json(json!({
            "name": "readonly-v2",
            "rule": "+@read -@write ~*"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "task-update"
        })))
        .expect(1)
        .mount(&server)
        .await;

    Mock::given(method("DELETE"))
        .and(path("/acl/redisRules/42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "taskId": "task-delete"
        })))
        .expect(1)
        .mount(&server)
        .await;

    cmd(&temp_dir)
        .args([
            "cloud",
            "acl",
            "create-redis-rule",
            "--name",
            "readonly",
            "--rule",
            "+@read ~*",
            "-o",
            "json",
        ])
        .assert()
        .success();

    cmd(&temp_dir)
        .args([
            "cloud",
            "acl",
            "update-redis-rule",
            "42",
            "--name",
            "readonly-v2",
            "--rule",
            "+@read -@write ~*",
            "-o",
            "json",
        ])
        .assert()
        .success();

    cmd(&temp_dir)
        .args([
            "cloud",
            "acl",
            "delete-redis-rule",
            "42",
            "--force",
            "-o",
            "json",
        ])
        .assert()
        .success();
}
