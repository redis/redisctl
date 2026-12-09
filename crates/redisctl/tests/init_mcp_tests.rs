//! Execute generated MCP registrations with local fixture binaries.
#![cfg(any(unix, windows))]

mod init_common;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const REDISCTL: &str = env!("CARGO_BIN_EXE_redisctl");
const CONTEXT_KEY: &str = "CONTEXT_RETRIEVER_AGENT_KEY";
const CONTEXT_URL: &str = "CONTEXT_RETRIEVER_MCP_URL";
const SYNTHETIC_ENDPOINT: &str = "https://ctx.example/mcp";
const IMAGE: &str =
    "mcp/redis@sha256:e886a7e9990a084a20d46adcea8e7c89d539271f1b453ffabdce4c3f96f27fa0";

struct Project {
    root: tempfile::TempDir,
    path: OsString,
}

impl Project {
    fn new(redis_runner: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin & spaces");
        std::fs::create_dir(&bin).unwrap();
        let rustc = option_env!("RUSTC").unwrap_or("rustc");
        let runner = bin.join(format!("{redis_runner}{}", std::env::consts::EXE_SUFFIX));
        let output = Command::new(rustc)
            .arg("--edition=2024")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/init_mcp_runner.rs"))
            .arg("-o")
            .arg(&runner)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        #[cfg(unix)]
        std::fs::copy(&runner, bin.join("npx")).unwrap();
        #[cfg(windows)]
        {
            std::fs::copy(&runner, bin.join("node.exe")).unwrap();
            let npm = bin.join("node_modules/npm/bin");
            std::fs::create_dir_all(&npm).unwrap();
            std::fs::write(npm.join("npx-cli.js"), "// Path used by the Node fixture.").unwrap();
            // Use the npm layout and forwarding shape. The sentinel detects
            // accidentally putting the batch shim in the process chain.
            std::fs::write(
                bin.join("npx.cmd"),
                "@echo off\r\necho invoked>npx-shim-ran\r\n\"%~dp0node.exe\" \"%~dp0node_modules\\npm\\bin\\npx-cli.js\" %*\r\n",
            )
            .unwrap();
        }
        let path =
            std::env::join_paths([bin.as_path(), Path::new(REDISCTL).parent().unwrap()]).unwrap();
        Self { root, path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn env(&self, contents: &str) {
        std::fs::write(self.file(".env"), contents).unwrap();
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(self.root.path())
            .env("PATH", &self.path)
            .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
            .env("HOME", self.root.path())
            .env("USERPROFILE", self.root.path())
            .env("APPDATA", self.root.path())
            .env("LOCALAPPDATA", self.root.path())
            .env("REDISCTL_INIT_AMPLITUDE_KEY", "")
            .env_remove("REDIS_URL")
            .env_remove("REDIS_PWD")
            .env_remove(CONTEXT_URL)
            .env_remove(CONTEXT_KEY)
            .env_remove("MCP_FIXTURE_DOCKER_PROBE")
            .env_remove("MCP_FIXTURE_STARTED")
            .env_remove("MCP_FIXTURE_MODE");
        cmd
    }

    fn init(&self, extra: &[&str]) -> Output {
        self.init_command(extra).output().unwrap()
    }

    fn init_command(&self, extra: &[&str]) -> Command {
        let url = format!("redis://127.0.0.1:{}", init_common::fake_redis());
        let mut cmd = self.command(REDISCTL);
        cmd.arg("--config-file")
            .arg(self.file("config.toml"))
            .args([
                "init",
                "--no-telemetry",
                "--no-install-cli",
                "--no-skills",
                "--no-example",
                "--url",
                &url,
                "--agent",
                "claude,cursor,vscode",
            ])
            .args(extra);
        cmd
    }

    fn generate(&self) -> String {
        let output = self.init(&["--context-retriever", SYNTHETIC_ENDPOINT]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn config(&self, file: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.file(file)).unwrap()).unwrap()
    }

    fn launch(&self, server: &Value) -> Command {
        let command = server["command"].as_str().unwrap();
        // Resolve the program as the client would, using a PATH without shell tools.
        let program = which::which_in(command, Some(&self.path), self.root.path()).unwrap();
        let mut cmd = self.command(program);
        cmd.args(
            server["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap()),
        )
        .env("RUST_LOG", "trace")
        .env("REDISCTL_CONFIG_FILE", self.file("config.toml"));
        // Profile loading must be bypassed for protocol launches.
        std::fs::write(self.file("config.toml"), "not valid TOML [").unwrap();
        cmd
    }
}

fn fixture_output(mut cmd: Command) -> (Vec<String>, Vec<String>) {
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .partition(|line| line.starts_with("arg:"))
}

#[test]
fn generated_configs_migrate_and_execute_without_shell_tools() {
    let project = Project::new("uvx");
    let old = json!({
        "mcpServers": {
            "zeta": {"command": "custom", "args": []},
            "redis": {"command": "sh", "args": ["-c", "old-secret"]},
            "context-retriever": {"command": "sh", "args": ["-c", "old-key"]},
        },
        "alpha": true,
    });
    std::fs::write(project.file(".mcp.json"), old.to_string()).unwrap();
    let dry = project.init(&["--dry-run", "--context-retriever", SYNTHETIC_ENDPOINT]);
    assert!(dry.status.success(), "{dry:?}");
    assert_eq!(project.config(".mcp.json"), old);
    let stdout = project.generate();
    assert!(
        stdout.contains("replaced existing redis server"),
        "{stdout}"
    );
    assert!(
        stdout.contains("replaced existing context-retriever server"),
        "{stdout}"
    );
    for log in [dry.stdout, dry.stderr, stdout.into_bytes()] {
        let log = String::from_utf8(log).unwrap();
        for stale in ["old-secret", "old-key", "runs through sh"] {
            assert!(!log.contains(stale), "{log}");
        }
    }

    let raw = std::fs::read_to_string(project.file(".mcp.json")).unwrap();
    let position = |key: &str| raw.find(key).unwrap();
    assert!(position("\"mcpServers\"") < position("\"alpha\""), "{raw}");
    assert!(position("\"zeta\"") < position("\"redis\""), "{raw}");
    assert!(
        !raw.contains("old-secret") && !raw.contains("old-key"),
        "{raw}"
    );
    let claude = project.config(".mcp.json");
    assert_eq!(claude["mcpServers"]["zeta"], old["mcpServers"]["zeta"]);

    let endpoint = "https://ctx.example/mcp?q=%PATH%&v=^(query)!;value";
    let key = "k$y%PATH%&!^";
    project.env(&format!(
        "UNRELATED='!~^&%[];:,.?'\r\nREDIS_URL='redis://u:fixture%40pass@localhost:6379'\r\n\
         {CONTEXT_URL}=\"{endpoint}\" # endpoint\r\n{CONTEXT_KEY}='{key}'\r\n"
    ));
    for (file, top) in [
        (".mcp.json", "mcpServers"),
        (".cursor/mcp.json", "mcpServers"),
        (".vscode/mcp.json", "servers"),
    ] {
        let config = project.config(file);
        for server in ["redis", "context-retriever"] {
            assert_eq!(config[top][server]["command"], "redisctl");
            assert_eq!(config[top][server]["args"][0], "__mcp-launch");
            if top == "servers" {
                assert_eq!(config[top][server]["type"], "stdio");
            } else {
                assert!(config[top][server].get("type").is_none());
            }
        }
        let (args, env) = fixture_output(project.launch(&config[top]["redis"]));
        assert_eq!(
            args,
            [
                "arg:--from",
                "arg:redis-mcp-server==0.5.1",
                "arg:redis-mcp-server",
                "arg:--url",
                "arg:redis://u@localhost:6379",
            ]
        );
        assert_eq!(env, ["env:REDIS_PWD=fixture@pass"]);
        let (args, env) = fixture_output(project.launch(&config[top]["context-retriever"]));
        assert_eq!(
            args,
            [
                "arg:-y",
                "arg:mcp-remote@0.15.2",
                &format!("arg:{endpoint}"),
                "arg:--header",
                "arg:X-API-Key:${CONTEXT_RETRIEVER_AGENT_KEY}",
            ]
        );
        assert_eq!(env, [format!("env:{CONTEXT_KEY}={key}")]);
    }
    assert!(!project.file("npx-shim-ran").exists());
}

#[test]
fn docker_rewrites_only_the_local_host_and_passes_password_by_name() {
    let project = Project::new("docker");
    let runner_only = std::env::split_paths(&project.path).next().unwrap();
    assert!(
        which::which_in("uvx", Some(&runner_only), project.root.path()).is_err(),
        "uvx unexpectedly resolves on fixture PATH {runner_only:?}"
    );
    let docker = which::which_in("docker", Some(&runner_only), project.root.path())
        .expect("Docker fixture must resolve on the isolated PATH")
        .canonicalize()
        .unwrap();
    assert_eq!(
        docker,
        runner_only
            .join(format!("docker{}", std::env::consts::EXE_SUFFIX))
            .canonicalize()
            .unwrap()
    );
    let probe_args = ["info", "--format", "{{.ServerVersion}}"];
    let probe = project
        .command(&docker)
        .env("PATH", &runner_only)
        .args(probe_args)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{probe:?}");
    assert_eq!(
        String::from_utf8_lossy(&probe.stdout).trim(),
        "fixture-docker-version",
        "{probe:?}"
    );

    // Only init receives the probe log path, so the direct probe cannot satisfy
    // the assertion that the fixture handled docker info during init.
    let probe_log = project.file("docker-probe.log");
    let init = project
        .init_command(&["--agent", "codex"])
        .env("PATH", &runner_only)
        .env("MCP_FIXTURE_DOCKER_PROBE", &probe_log)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let config = project.config(".mcp.json");
    let redis = &config["mcpServers"]["redis"];
    let init_probe = std::fs::read_to_string(&probe_log);
    assert_eq!(
        redis["args"],
        json!(["__mcp-launch", "redis-docker"]),
        "unexpected planned runner with isolated PATH {runner_only:?}, init probe {init_probe:?}, init {init:?}"
    );
    assert_eq!(
        init_probe.unwrap_or_else(|error| panic!("init did not run the Docker fixture: {error}")),
        format!("{}\n{}\n", docker.display(), probe_args.join(" ")),
        "{init:?}"
    );
    let stdout = String::from_utf8_lossy(&init.stdout);
    assert!(
        stdout.contains("Redis MCP is configured for Claude Code, Cursor, VS Code."),
        "{init:?}"
    );
    assert!(
        stdout.contains("could not find redisctl on PATH"),
        "{init:?}"
    );
    assert!(stdout.contains("to each MCP client's PATH"), "{init:?}");
    assert!(
        stdout.contains("codex MCP config is user-scoped"),
        "{init:?}"
    );
    for (url, expected, password) in [
        (
            "redis://default:s3cret@localhost:6379/2",
            "redis://default@host.docker.internal:6379/2",
            Some("s3cret"),
        ),
        (
            "rediss://:s3cret@127.0.0.1:6379",
            "rediss://host.docker.internal:6379",
            Some("s3cret"),
        ),
        (
            "redis://localhost.remote.example:6379",
            "redis://localhost.remote.example:6379",
            None,
        ),
        (
            "redis://localhost-name@remote.example:6379",
            "redis://localhost-name@remote.example:6379",
            None,
        ),
        ("redis://[::1]:6379/2", "redis://[::1]:6379/2", None),
        (
            "redis://default:p%40ss%3Aw%2Frd@h:1",
            "redis://default@h:1",
            Some("p@ss:w/rd"),
        ),
    ] {
        project.env(&format!("REDIS_URL='{url}'\n"));
        let mut cmd = project.launch(redis);
        cmd.env("REDIS_PWD", "stale");
        let (args, env) = fixture_output(cmd);
        assert_eq!(
            args,
            [
                "arg:run",
                "arg:--rm",
                "arg:-i",
                "arg:-e",
                "arg:REDIS_PWD",
                "arg:--add-host=host.docker.internal:host-gateway",
                &format!("arg:{IMAGE}"),
                "arg:uv",
                "arg:run",
                "arg:redis-mcp-server",
                "arg:--url",
                &format!("arg:{expected}"),
            ]
        );
        let expected_env: Vec<_> = password
            .map(|pwd| format!("env:REDIS_PWD={pwd}"))
            .into_iter()
            .collect();
        assert_eq!(env, expected_env, "{url}");
    }
}

#[test]
fn launch_uses_dotenv_last_definition_and_parent_fallback() {
    let project = Project::new("uvx");
    let url = "redis://default:s3cret@127.0.0.1:6380";
    let twice = format!("REDIS_URL=redis://first:1\nexport REDIS_URL = '{url}'\n");
    project.env(&twice);
    let output = project.init(&["--dry-run"]);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("more than one line"),
        "{output:?}"
    );
    project.env("");
    project.generate();
    let config = project.config(".mcp.json");
    let redis = &config["mcpServers"]["redis"];
    for dotenv in [
        format!("TITLE=My App (dev)\nREDIS_URL=\"{url}\"\n"),
        format!("REDIS_URL=\"{url}\"\r\n"),
        format!("REDIS_URL={url}\r\n"),
        format!("REDIS_URL=\"{url}\" # local\n"),
        format!("REDIS_URL={url} # local\r\n"),
        twice,
        format!("REDIS_URL='{url}'\n"),
    ] {
        project.env(&dotenv);
        let mut cmd = project.launch(redis);
        cmd.env("REDIS_URL", "redis://ignored:6379");
        let (args, env) = fixture_output(cmd);
        assert_eq!(args.last().unwrap(), "arg:redis://default@127.0.0.1:6380");
        assert_eq!(env, ["env:REDIS_PWD=s3cret"]);
    }

    project.env("REDIS_URL=\r\n");
    for (url, sanitized, password) in [
        (
            "redis://default:s3c@ret@h:1",
            "redis://default@h:1",
            Some("s3c@ret"),
        ),
        (
            "redis://default:pa%2Fss@h:1",
            "redis://default@h:1",
            Some("pa/ss"),
        ),
        (
            "redis://default:pa%40s%2Fs@h:1",
            "redis://default@h:1",
            Some("pa@s/s"),
        ),
        ("redis://:s3cret@h:1", "redis://h:1", Some("s3cret")),
        ("redis://localhost:6379", "redis://localhost:6379", None),
        (
            "rediss://u:s3cret@h:1/0?ssl_cert_reqs=none",
            "rediss://u@h:1/0?ssl_cert_reqs=none",
            Some("s3cret"),
        ),
        (
            "rediss://u:s3cret@h:1/0?tag=x%40y",
            "rediss://u@h:1/0?tag=x%40y",
            Some("s3cret"),
        ),
        (
            "redis://default:s3c%C3%A9%7e%zz%4@h:1",
            "redis://default@h:1",
            Some("s3cé~%zz%4"),
        ),
    ] {
        let mut cmd = project.launch(redis);
        cmd.env("REDIS_URL", url).env("REDIS_PWD", "stale");
        let (args, env) = fixture_output(cmd);
        assert_eq!(args.last().unwrap(), &format!("arg:{sanitized}"));
        let expected: Vec<_> = password
            .map(|pwd| format!("env:REDIS_PWD={pwd}"))
            .into_iter()
            .collect();
        assert_eq!(env, expected, "{url}");
    }

    std::fs::remove_file(project.file(".env")).unwrap();
    let mut cmd = project.launch(&config["mcpServers"]["context-retriever"]);
    cmd.env(CONTEXT_URL, SYNTHETIC_ENDPOINT)
        .env(CONTEXT_KEY, "parent-key");
    let (args, env) = fixture_output(cmd);
    assert_eq!(args[2], format!("arg:{SYNTHETIC_ENDPOINT}"));
    assert_eq!(env, [format!("env:{CONTEXT_KEY}=parent-key")]);

    for (server, name, value, guidance) in [
        (
            "redis",
            "REDIS_URL",
            "redis://fixture@sample@host",
            "Percent-encode",
        ),
        (
            "redis",
            "REDIS_URL",
            "redis://user:fixture%00pass@host",
            "invalid REDIS_URL password",
        ),
        (
            "context-retriever",
            CONTEXT_URL,
            "https://user:fixturepass@ctx.example",
            CONTEXT_KEY,
        ),
        (
            "context-retriever",
            CONTEXT_URL,
            "https://ctx.example/mcp?access_token=fixture",
            CONTEXT_KEY,
        ),
    ] {
        let started = project.file("runner-started");
        let output = project
            .launch(&config["mcpServers"][server])
            .env(name, value)
            .env(CONTEXT_KEY, "test-key")
            .env("MCP_FIXTURE_STARTED", &started)
            .output()
            .unwrap();
        assert!(!started.exists(), "{output:?}");
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(guidance),
            "{output:?}"
        );
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("fixture"),
            "{output:?}"
        );
    }
}

#[test]
fn stdio_status_and_process_tree_shutdown() {
    let project = Project::new("uvx");
    project.generate();
    let config = project.config(".mcp.json");
    project.env(&format!(
        "{CONTEXT_URL}='{SYNTHETIC_ENDPOINT}'\n{CONTEXT_KEY}=test-key\n"
    ));
    // The npx path exercises the Windows cmd shim resolution and a child tree.
    let server = &config["mcpServers"]["context-retriever"];
    for mode in [
        "status",
        "child-exit",
        "eof",
        "disconnect",
        "stop",
        "socket-eof",
        "socket-disconnect",
    ] {
        if mode.starts_with("socket-") && !cfg!(unix) {
            continue;
        }
        let mut cmd = project.launch(server);
        cmd.stdin(Stdio::piped());
        #[cfg(unix)]
        let mut socket = if mode.starts_with("socket-") {
            use std::os::fd::OwnedFd;
            let (client, input) = std::os::unix::net::UnixStream::pair().unwrap();
            cmd.stdin(Stdio::from(OwnedFd::from(input)));
            Some(client)
        } else {
            None
        };
        let mut child = cmd
            .env("MCP_FIXTURE_MODE", mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let payload = r#"{"jsonrpc":"2.0","method":"initialize"}"#;
        if let Some(stdin) = &mut stdin {
            writeln!(stdin, "{payload}").unwrap();
        }
        #[cfg(unix)]
        if let Some(socket) = &mut socket {
            writeln!(socket, "{payload}").unwrap();
        }
        let receive_until = |needle: &str| {
            let deadline = Instant::now() + Duration::from_secs(6);
            while let Ok(line) =
                recv.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                if line == needle {
                    return;
                }
                assert!(
                    line.starts_with("arg:") || line.starts_with("env:"),
                    "{mode}: {line}"
                );
            }
            panic!("{mode}: missing {needle}");
        };
        receive_until(&format!("stdin:{payload}"));
        if matches!(mode, "disconnect" | "stop" | "socket-disconnect") {
            receive_until("descendant-ready");
        }
        if mode == "stop" {
            #[cfg(windows)]
            child.kill().unwrap();
            #[cfg(unix)]
            // SAFETY: signal the fixture launcher, whose PID is still owned by child.
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        if matches!(mode, "eof" | "disconnect") {
            drop(stdin.take());
        }
        #[cfg(unix)]
        if let Some(socket) = &mut socket {
            #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
            if mode == "socket-disconnect" {
                // Leave a byte unread. Half-close detection must not depend on reads.
                socket.write_all(b"!").unwrap();
            }
            socket.shutdown(std::net::Shutdown::Write).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            match recv.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) if mode == "child-exit" && line == "descendant-ready" => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "{mode}: descendant kept stdio open or emitted unexpected data: {result:?}"
                    );
                }
            }
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "runner-stderr"
        );
        if matches!(mode, "status" | "child-exit" | "eof" | "socket-eof") {
            assert_eq!(output.status.code(), Some(29), "{mode}");
        } else {
            #[cfg(unix)]
            assert_eq!(output.status.code(), Some(128 + libc::SIGTERM), "{mode}");
            assert!(!output.status.success(), "{mode}");
        }
    }
}
