//! The `.env` contract under awkward real-world input: passwords with raw `@`,
//! CRLF files, `export` prefixes, blank lines. Hermetic: temp directories only,
//! dry runs or refused loopback ports, pinned agent, config, HOME and skills repo.

mod init_common;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

struct Sandbox {
    project: TempDir,
    home: TempDir,
    repo: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            project: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            repo: init_common::skills_fixture(),
        }
    }

    fn init(&self, extra: &[&str]) -> Command {
        let mut cmd = Command::cargo_bin("redisctl").unwrap();
        cmd.current_dir(self.project.path())
            .env("HOME", self.home.path())
            .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
            .env("REDISCTL_INIT_SKILLS_REPO", self.repo.path())
            .arg("--config-file")
            .arg(self.home.path().join("config.toml"))
            .args([
                "init",
                "--no-telemetry",
                "--no-install-cli",
                "--agent",
                "claude",
            ])
            .args(extra);
        cmd
    }

    fn write_env(&self, content: &str) {
        std::fs::write(self.project.path().join(".env"), content).unwrap();
    }

    fn read_env(&self) -> String {
        std::fs::read_to_string(self.project.path().join(".env")).unwrap()
    }
}

#[test]
fn a_password_with_a_raw_at_sign_is_fully_masked_in_the_plan() {
    let sandbox = Sandbox::new();
    for output in ["auto", "json"] {
        sandbox
            .init(&[
                "-o",
                output,
                "--dry-run",
                "--url",
                "redis://default:ab@cdS3cretPw@localhost:1",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("redis://default:****@localhost:1"))
            .stdout(predicate::str::contains("S3cretPw").not())
            .stderr(predicate::str::contains("S3cretPw").not());
    }
}

#[test]
fn a_replaced_env_url_with_a_raw_at_sign_is_fully_masked_in_the_note() {
    let sandbox = Sandbox::new();
    sandbox.write_env("REDIS_URL=\"redis://u:x@x0ldS3cret@h:1\"\n");
    sandbox
        .init(&["--dry-run", "--url", "redis://127.0.0.1:9"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "REDIS_URL replaced (was redis://u:****@h:1)",
        ))
        .stdout(predicate::str::contains("0ldS3cret").not());
}

#[test]
fn a_password_with_a_raw_at_sign_connects_to_the_host_after_the_last_at() {
    let sandbox = Sandbox::new();
    let port = init_common::fake_redis();
    let url = format!("redis://default:ab@cdS3cretPw@127.0.0.1:{port}");
    sandbox
        .init(&["--url", &url])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "redis://default:****@127.0.0.1:{port}"
        )))
        .stdout(predicate::str::contains("S3cretPw").not());
}

#[cfg(unix)]
#[test]
fn a_new_env_is_private_to_the_owner_and_an_existing_one_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |sandbox: &Sandbox| {
        std::fs::metadata(sandbox.project.path().join(".env"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };

    let fresh = Sandbox::new();
    fresh
        .init(&["--url", "redis://default:s3cret@127.0.0.1:9"])
        .assert()
        .code(10)
        .stdout(predicate::str::contains("chmod 600 .env").not());
    assert_eq!(mode(&fresh), 0o600, "{:o}", mode(&fresh));

    let existing = Sandbox::new();
    existing.write_env("A=1\n");
    std::fs::set_permissions(
        existing.project.path().join(".env"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    existing
        .init(&["--url", "redis://127.0.0.1:9"])
        .assert()
        .code(10)
        .stdout(predicate::str::contains("chmod 600 .env").not());
    assert!(existing.read_env().contains("REDIS_URL="));
    assert_eq!(mode(&existing), 0o644, "{:o}", mode(&existing));
}

#[cfg(unix)]
#[test]
fn new_credentials_in_readable_env_warn_once_without_changing_the_mode() {
    use std::os::unix::fs::PermissionsExt;

    for mode in [0o640, 0o604] {
        let sandbox = Sandbox::new();
        let original = "REDIS_URL=redis://old:1\nLANGCACHE_API_KEY=<LANGCACHE_API_KEY>\n";
        sandbox.write_env(original);
        let env = sandbox.project.path().join(".env");
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(mode)).unwrap();
        let args = [
            "--url",
            "redis://default:newRedisPw@127.0.0.1:9",
            "--langcache",
            "https://127.0.0.1:9",
            "--cache",
            "c1",
            "--api-key",
            "newProductKey",
        ];
        for (flags, code) in [(&["--dry-run"][..], 0), (&[][..], 10)] {
            sandbox
                .init(&[flags, &args].concat())
                .env_remove("LANGCACHE_API_KEY")
                .assert()
                .code(code)
                .stdout(predicate::str::contains("chmod 600 .env").count(1))
                .stdout(predicate::str::contains(format!("mode {mode:04o}")))
                .stderr(predicate::str::contains("chmod 600 .env").not())
                .stdout(predicate::str::contains("newRedisPw").not())
                .stderr(predicate::str::contains("newRedisPw").not())
                .stdout(predicate::str::contains("newProductKey").not())
                .stderr(predicate::str::contains("newProductKey").not());
            assert_eq!(
                std::fs::metadata(&env).unwrap().permissions().mode() & 0o777,
                mode
            );
            if code == 0 {
                assert_eq!(sandbox.read_env(), original);
            }
        }
        let updated = sandbox.read_env();
        assert!(updated.contains("newRedisPw"));
        assert!(updated.contains("newProductKey"));

        sandbox
            .init(&[&["--dry-run"][..], &args].concat())
            .assert()
            .success()
            .stdout(predicate::str::contains("chmod 600 .env").not());
    }
}

#[cfg(unix)]
#[test]
fn only_a_new_product_key_in_a_readable_env_warns() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    sandbox.write_env("A=1\n");
    let env = sandbox.project.path().join(".env");
    let args = [
        "--dry-run",
        "--langcache",
        "https://127.0.0.1:9",
        "--cache",
        "c1",
    ];
    let with_key = [&args[..], &["--api-key", "newProductKey"]].concat();
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o644)).unwrap();
    sandbox
        .init(&args)
        .env_remove("LANGCACHE_API_KEY")
        .assert()
        .success()
        .stdout(predicate::str::contains("chmod 600 .env").not());
    sandbox
        .init(&with_key)
        .env_remove("LANGCACHE_API_KEY")
        .assert()
        .success()
        .stdout(predicate::str::contains("chmod 600 .env").count(1))
        .stdout(predicate::str::contains("newProductKey").not());

    for mode in [0o600, 0o622] {
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(mode)).unwrap();
        sandbox
            .init(&with_key)
            .env_remove("LANGCACHE_API_KEY")
            .assert()
            .success()
            .stdout(predicate::str::contains("chmod 600 .env").not());
    }
}

#[test]
fn replacing_redis_url_changes_only_its_own_line() {
    let sandbox = Sandbox::new();
    sandbox.write_env("A=1\r\n\r\nexport REDIS_URL=redis://old:1\r\n\r\nB=2\r\n");
    // A refused loopback port: the contract is written, then validation fails.
    sandbox
        .init(&["--url", "redis://127.0.0.1:9"])
        .assert()
        .code(10);
    assert_eq!(
        sandbox.read_env(),
        "A=1\r\n\r\nexport REDIS_URL=\"redis://127.0.0.1:9\"\r\n\r\nB=2\r\n"
    );
}

/// Dotenv loaders take a key's last line and init would edit its first, so a key set
/// twice is refused before anything is written.
#[test]
fn a_key_set_twice_in_env_is_refused_before_anything_is_written() {
    let twice = "REDIS_URL=redis://first:1\nexport REDIS_URL=\"redis://last:2\"\n";
    let key_twice = "LANGCACHE_API_KEY=a\nLANGCACHE_API_KEY=b\n";
    for (env, key, extra) in [
        (twice, "REDIS_URL", &["--url", "redis://127.0.0.1:9"][..]),
        (
            twice,
            "REDIS_URL",
            &["--dry-run", "--url", "redis://127.0.0.1:9"],
        ),
        (twice, "REDIS_URL", &["--complete"]),
        (
            key_twice,
            "LANGCACHE_API_KEY",
            &["--langcache", "https://x.io", "--cache", "c"],
        ),
    ] {
        let sandbox = Sandbox::new();
        sandbox.write_env(env);
        sandbox
            .init(extra)
            .assert()
            .code(6)
            .stderr(predicate::str::contains(format!(
                ".env sets {key} on more than one line"
            )));
        assert_eq!(sandbox.read_env(), env, "{extra:?}");
        assert!(
            !sandbox.project.path().join(".gitignore").exists(),
            "{extra:?}"
        );
    }
}
