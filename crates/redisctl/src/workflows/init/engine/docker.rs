//! The local database: a Docker container this tool owns, reused across runs when it
//! can be. Probing happens at plan time (read-only), starting and creating at apply
//! time. All Docker interaction shells out to the `docker` CLI.

use std::path::Path;
use std::time::Duration;

use crate::workflows::init::engine::change::{Change, Status};
use crate::workflows::init::engine::env::read_env_key;
use crate::workflows::init::engine::util::{sh, slug};
use crate::workflows::init::engine::{Event, InitError};

/// The decided database resolution, fixed at plan time.
#[derive(Debug)]
pub(crate) enum DatabaseAction {
    /// A URL the caller supplied; nothing to provision.
    Provided { url: String },
    /// `.env` already carries `REDIS_URL`; a stopped local container it points at
    /// gets restarted, and a failed restart fails the run.
    ExistingEnv {
        url: String,
        container: Option<String>,
        restart: bool,
    },
    /// A container from an earlier run exists but is stopped.
    StartExisting { name: String, url: String },
    /// A container from an earlier run is already serving.
    AlreadyRunning {
        name: String,
        port: u16,
        url: String,
    },
    /// The user chose to connect later: a placeholder REDIS_URL gets written and
    /// the run ends with instructions instead of validation.
    Placeholder,
    /// No container yet and Docker is not running: the dry run shows what would
    /// run, the real run stops with the remedy.
    DockerDown {
        name: String,
        port: u16,
        url: String,
    },
    /// No container yet: run the image on the chosen free port.
    RunNew {
        name: String,
        image: String,
        image_local: bool,
        port: u16,
        url: String,
    },
}

impl DatabaseAction {
    pub(crate) fn container(&self) -> Option<&str> {
        match self {
            DatabaseAction::Provided { .. } | DatabaseAction::Placeholder => None,
            DatabaseAction::ExistingEnv { container, .. } => container.as_deref(),
            DatabaseAction::StartExisting { name, .. }
            | DatabaseAction::AlreadyRunning { name, .. }
            | DatabaseAction::DockerDown { name, .. }
            | DatabaseAction::RunNew { name, .. } => Some(name),
        }
    }

    pub(crate) fn url(&self) -> &str {
        match self {
            DatabaseAction::Placeholder => PLACEHOLDER_URL,
            DatabaseAction::Provided { url }
            | DatabaseAction::ExistingEnv { url, .. }
            | DatabaseAction::StartExisting { url, .. }
            | DatabaseAction::AlreadyRunning { url, .. }
            | DatabaseAction::DockerDown { url, .. }
            | DatabaseAction::RunNew { url, .. } => url,
        }
    }

    pub(crate) fn source(&self, applied: bool) -> &'static str {
        match self {
            DatabaseAction::Provided { url } if url_is_local(url) => "local Redis",
            DatabaseAction::Provided { .. } => "provided URL",
            DatabaseAction::Placeholder => "placeholder - fill .env",
            DatabaseAction::ExistingEnv { .. } => "existing .env",
            DatabaseAction::StartExisting { .. } | DatabaseAction::AlreadyRunning { .. } => {
                "existing Docker container"
            }
            DatabaseAction::DockerDown { .. } => "Docker - not running",
            DatabaseAction::RunNew { .. } if applied => "new Docker container",
            DatabaseAction::RunNew { .. } => "planned Docker container",
        }
    }

    pub(crate) fn preview(&self) -> Option<Change> {
        match self {
            DatabaseAction::ExistingEnv {
                restart: true,
                container: Some(name),
                ..
            } => Some(Change::new(
                format!("docker:{name}"),
                Status::Planned,
                "would start existing container",
            )),
            DatabaseAction::Placeholder => Some(placeholder_change()),
            DatabaseAction::ExistingEnv {
                restart: false,
                container: Some(name),
                url,
            } => Some(already_running(name, url_port(url))),
            DatabaseAction::Provided { .. } | DatabaseAction::ExistingEnv { .. } => None,
            DatabaseAction::StartExisting { name, .. } => Some(Change::new(
                format!("docker:{name}"),
                Status::Planned,
                "would start existing container",
            )),
            DatabaseAction::AlreadyRunning { name, port, .. } => Some(already_running(name, *port)),
            DatabaseAction::DockerDown { name, port, .. } => Some(Change::new(
                format!("docker:{name}"),
                Status::Planned,
                format!(
                    "would run: {} - Docker is not running; start it first, or pass --url or --cloud",
                    run_command(name, *port, IMAGE_PREFS[0])
                ),
            )),
            DatabaseAction::RunNew {
                name, image, port, ..
            } => Some(Change::new(
                format!("docker:{name}"),
                Status::Planned,
                format!("would run: {}", run_command(name, *port, image)),
            )),
        }
    }
}

fn run_command(name: &str, port: u16, image: &str) -> String {
    format!("docker run -d --name {name} -p 127.0.0.1:{port}:6379 {image}")
}

/// The value the "connect later" path writes to .env; a run that finds it treats
/// the database as still pending instead of validating garbage.
pub const PLACEHOLDER_URL: &str = "<paste-your-redis-url>";

/// The same line in the plan preview and the apply report - dry-run parity.
fn placeholder_change() -> Change {
    Change::new(
        "database",
        Status::Skipped,
        "no connection yet - fill REDIS_URL in .env, then run redisctl init --complete",
    )
}

pub fn docker_ok() -> bool {
    sh("docker", &["info", "--format", "{{.ServerVersion}}"]).status == 0
}

struct ContainerInfo {
    running: bool,
    port: u16,
}

const INSPECT_FORMAT: &str =
    r#"{{.State.Running}} {{(index (index .HostConfig.PortBindings "6379/tcp") 0).HostPort}}"#;

fn container_info(name: &str) -> Option<ContainerInfo> {
    let r = sh("docker", &["inspect", "-f", INSPECT_FORMAT, name]);
    if r.status != 0 {
        return None;
    }
    parse_container_info(&r.stdout)
}

fn parse_container_info(stdout: &str) -> Option<ContainerInfo> {
    let mut parts = stdout.trim().split(' ');
    let running = parts.next()? == "true";
    let port = parts.next()?.parse().ok()?;
    Some(ContainerInfo { running, port })
}

/// Readable and unique per project: two checkouts that share a folder name must
/// never share a database.
fn container_name(cwd: &Path) -> String {
    let path = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let basename = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "redisctl-{}-{:08x}",
        slug(&basename),
        fnv1a(path.to_string_lossy().as_bytes()) as u32
    )
}

/// A hash that stays the same across builds and toolchains, unlike std's
/// `DefaultHasher` - the name must still match after an upgrade.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Prefer an image that is already local - offline-safe and instant. Pull only as a
/// last resort.
const IMAGE_PREFS: [&str; 3] = ["redis:8-alpine", "redis:8", "redis:latest"];

fn resolve_image() -> (String, bool) {
    match IMAGE_PREFS
        .iter()
        .find(|img| sh("docker", &["image", "inspect", img]).status == 0)
    {
        Some(img) => ((*img).to_string(), true),
        None => (IMAGE_PREFS[0].to_string(), false),
    }
}

/// Probed on loopback and both wildcard families: Docker publishes ports via a
/// dual-stack `[::]` listener an IPv4-only probe does not see, while SO_REUSEADDR
/// (which the std listener sets) lets a wildcard probe succeed over a
/// loopback-only listener.
fn port_is_free(port: u16) -> bool {
    let in_use = |result: std::io::Result<std::net::TcpListener>| matches!(result, Err(e) if e.kind() == std::io::ErrorKind::AddrInUse);
    !in_use(std::net::TcpListener::bind(("127.0.0.1", port)))
        && !in_use(std::net::TcpListener::bind(("0.0.0.0", port)))
        && !in_use(std::net::TcpListener::bind(("::", port)))
}

fn free_port(start: u16) -> Option<u16> {
    (start..=start.saturating_add(99)).find(|p| port_is_free(*p))
}

/// Decide the action for a `.env` that already carries a URL. A leftover container
/// only counts when the URL still points at it (a local host on the container's
/// published port) - otherwise it must not poison the skill or get restarted.
/// Split from the probe so that gate is testable without Docker.
fn decide_existing_env(url: String, name: String, info: Option<ContainerInfo>) -> DatabaseAction {
    let ours = info.filter(|info| url_targets_local_port(&url, info.port));
    DatabaseAction::ExistingEnv {
        restart: ours.as_ref().is_some_and(|info| !info.running),
        container: ours.map(|_| name),
        url,
    }
}

fn already_running(name: &str, port: u16) -> Change {
    Change::new(
        format!("docker:{name}"),
        Status::Unchanged,
        format!("already running on port {port}"),
    )
}

fn url_port(url: &str) -> u16 {
    redis::parse_redis_url(url)
        .and_then(|parsed| parsed.port())
        .unwrap_or(6379)
}

fn url_is_local(url: &str) -> bool {
    redis::parse_redis_url(url)
        .is_some_and(|parsed| matches!(parsed.host_str(), Some("localhost" | "127.0.0.1")))
}

fn url_targets_local_port(url: &str, port: u16) -> bool {
    url_is_local(url) && url_port(url) == port
}

/// Probe (read-only) how this project gets its local database.
pub(crate) fn plan_local_database(
    cwd: &Path,
    ignore_env: bool,
) -> Result<DatabaseAction, InitError> {
    let name = container_name(cwd);

    // `ignore_env` is the user's explicit choice of a fresh source superseding
    // whatever .env carries.
    if let Some(url) = read_env_key(cwd, ".env", "REDIS_URL").filter(|_| !ignore_env) {
        if url == PLACEHOLDER_URL {
            return Ok(DatabaseAction::Placeholder);
        }
        // Second run typically lands here: revive our container if it is just stopped.
        let info = container_info(&name);
        return Ok(decide_existing_env(url, name, info));
    }

    if !docker_ok() {
        let port = free_port(6379).ok_or(InitError::NoFreePort)?;
        return Ok(DatabaseAction::DockerDown {
            url: format!("redis://localhost:{port}"),
            name,
            port,
        });
    }

    if let Some(info) = container_info(&name) {
        let url = format!("redis://localhost:{}", info.port);
        return Ok(if info.running {
            DatabaseAction::AlreadyRunning {
                name,
                port: info.port,
                url,
            }
        } else {
            DatabaseAction::StartExisting { name, url }
        });
    }

    let port = free_port(6379).ok_or(InitError::NoFreePort)?;
    let (image, image_local) = resolve_image();
    Ok(DatabaseAction::RunNew {
        url: format!("redis://localhost:{port}"),
        name,
        image,
        image_local,
        port,
    })
}

/// Execute the decided action. Returns the change to report, if the action has one.
pub(crate) async fn apply_database(
    action: &DatabaseAction,
    on_event: &mut dyn FnMut(Event),
) -> Result<Option<Change>, InitError> {
    match action {
        DatabaseAction::Provided { .. } => Ok(None),
        DatabaseAction::DockerDown { .. } => Err(InitError::DockerUnavailable),
        DatabaseAction::Placeholder => Ok(Some(placeholder_change())),
        DatabaseAction::ExistingEnv {
            url,
            container,
            restart,
        } => {
            let (true, Some(name)) = (*restart, container.as_deref()) else {
                return Ok(container
                    .as_deref()
                    .map(|name| already_running(name, url_port(url))));
            };
            let r = sh("docker", &["start", name]);
            if r.status != 0 {
                return Err(InitError::DockerCommand {
                    command: format!("docker start {name}"),
                    stderr: r.stderr.trim().to_string(),
                });
            }
            wait_for_ping(url, Duration::from_secs(30)).await?;
            Ok(Some(Change::new(
                format!("docker:{name}"),
                Status::Updated,
                "restarted stopped container",
            )))
        }
        DatabaseAction::AlreadyRunning { name, port, .. } => Ok(Some(already_running(name, *port))),
        DatabaseAction::StartExisting { name, url } => {
            let r = sh("docker", &["start", name]);
            if r.status != 0 {
                return Err(InitError::DockerCommand {
                    command: format!("docker start {name}"),
                    stderr: r.stderr.trim().to_string(),
                });
            }
            wait_for_ping(url, Duration::from_secs(30)).await?;
            Ok(Some(Change::new(
                format!("docker:{name}"),
                Status::Updated,
                "restarted stopped container",
            )))
        }
        DatabaseAction::RunNew {
            name,
            image,
            image_local,
            port,
            url,
        } => {
            if !image_local {
                on_event(Event::Note(format!(
                    "  pulling {image} (first run - may take a minute)..."
                )));
            }
            on_event(Event::ProgressStart(format!(
                "starting {image} as {name} on port {port}"
            )));
            let r = sh(
                "docker",
                &[
                    "run",
                    "-d",
                    "--name",
                    name,
                    "-p",
                    // Loopback only: the image runs without authentication, and a
                    // wildcard bind would expose a writable Redis to the local network.
                    &format!("127.0.0.1:{port}:6379"),
                    image,
                ],
            );
            if r.status != 0 {
                on_event(Event::ProgressDone(String::new()));
                return Err(InitError::DockerCommand {
                    command: "docker run".to_string(),
                    stderr: r.stderr.trim().to_string(),
                });
            }
            if let Err(e) = wait_for_ping(url, Duration::from_secs(30)).await {
                on_event(Event::ProgressDone(String::new()));
                return Err(e);
            }
            on_event(Event::ProgressDone(" ready".to_string()));
            Ok(Some(Change::new(
                format!("docker:{name}"),
                Status::Created,
                format!("{image} on port {port}"),
            )))
        }
    }
}

/// Connect with a deadline, preserving Redis error codes for validation.
async fn connect(
    url: &str,
    timeout: Duration,
) -> redis::RedisResult<redis::aio::MultiplexedConnection> {
    let client = redis::Client::open(url)?;
    let config = redis::AsyncConnectionConfig::new().set_response_timeout(timeout);
    match tokio::time::timeout(
        timeout,
        client.get_multiplexed_async_connection_with_config(&config),
    )
    .await
    {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timed out connecting to Redis",
        )
        .into()),
    }
}

async fn ping(url: &str, timeout: Duration) -> Result<(), String> {
    let mut conn = connect(url, timeout).await.map_err(|e| e.to_string())?;
    let pong: String = redis::cmd("PING")
        .query_async(&mut conn)
        .await
        .map_err(|e| e.to_string())?;
    if pong == "PONG" {
        Ok(())
    } else {
        Err(format!("PING returned {pong:?}"))
    }
}

async fn wait_for_ping(url: &str, timeout: Duration) -> Result<(), InitError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let error = match ping(url, Duration::from_millis(1500)).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        if tokio::time::Instant::now() > deadline {
            return Err(InitError::NotReady {
                url: url.to_string(),
                error,
            });
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// The default endpoint a native local Redis listens on.
pub const LOCAL_REDIS_URL: &str = "redis://localhost:6379";

/// What answers (or does not) at a local Redis endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalRedis {
    Ready,
    NeedsAuth,
    NotFound,
}

/// A quick look before the wizard offers to reuse a running server: PONG means
/// usable as-is, an auth error still counts as running, anything else (refused,
/// timeout, non-Redis chatter) reads as absent.
pub async fn probe_local_redis(url: &str) -> LocalRedis {
    const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
    let Ok(client) = redis::Client::open(url) else {
        return LocalRedis::NotFound;
    };
    let mut conn = match tokio::time::timeout(
        PROBE_TIMEOUT,
        client.get_multiplexed_async_connection(),
    )
    .await
    {
        Ok(Ok(conn)) => conn,
        Ok(Err(e)) if is_auth_error(&e) => return LocalRedis::NeedsAuth,
        _ => return LocalRedis::NotFound,
    };
    match tokio::time::timeout(
        PROBE_TIMEOUT,
        redis::cmd("PING").query_async::<String>(&mut conn),
    )
    .await
    {
        Ok(Ok(_)) => LocalRedis::Ready,
        Ok(Err(e)) if is_auth_error(&e) => LocalRedis::NeedsAuth,
        _ => LocalRedis::NotFound,
    }
}

fn is_auth_error(e: &redis::RedisError) -> bool {
    e.kind() == redis::ErrorKind::AuthenticationFailed
        || matches!(e.code(), Some("NOAUTH") | Some("WRONGPASS"))
}

/// How rustls words a handshake or trust failure. redis 0.27 keeps the typed
/// error private, so the text is all there is.
const TLS_FAILURES: [&str; 7] = [
    "invalid peer certificate",
    "peer sent no certificates",
    "received corrupt message",
    "received unexpected",
    "received fatal alert",
    "peer is incompatible",
    "peer misbehaved",
];

#[derive(Debug, thiserror::Error)]
pub enum ValidationError {
    /// The message, and a closed label for telemetry (see `connection_kind`).
    #[error("{0}")]
    Connection(String, &'static str),
    #[error("{operation} failed: {source}")]
    Command {
        operation: &'static str,
        source: redis::RedisError,
    },
    #[error("{0}")]
    Unexpected(&'static str),
}

impl ValidationError {
    pub(crate) fn into_cli_error(self, url: &str) -> crate::error::RedisCtlError {
        use crate::error::{RedisCtlError, exit_code};
        let (code, exit) = match &self {
            Self::Connection(..) => ("connection_error", exit_code::NETWORK),
            Self::Command { source, .. } if is_auth_error(source) => {
                ("authentication_failed", exit_code::AUTH)
            }
            Self::Command { .. } | Self::Unexpected(_) => ("api_error", exit_code::UPSTREAM),
        };
        RedisCtlError::init(
            code,
            exit,
            format!(
                "{} {}\n  {}",
                self.summary(),
                super::mask_url(url),
                self.remedy()
            ),
        )
    }

    fn redis(operation: &'static str, source: redis::RedisError) -> Self {
        if source.is_io_error() || source.kind() == redis::ErrorKind::InvalidClientConfig {
            let message = source.to_string();
            let kind = if crate::workflows::init::dns::is_dns_error(&message) {
                "dns"
            } else if source.kind() == redis::ErrorKind::InvalidClientConfig {
                "invalid_config"
            } else if source.is_connection_refusal() {
                "refused"
            } else if source.is_timeout() {
                "timeout"
            } else if TLS_FAILURES.iter().any(|t| message.contains(t)) {
                "tls"
            } else {
                "io"
            };
            Self::Connection(message, kind)
        } else {
            Self::Command { operation, source }
        }
    }

    pub(crate) fn connection_kind(&self) -> Option<&'static str> {
        match self {
            Self::Connection(_, kind) => Some(kind),
            _ => None,
        }
    }

    pub fn summary(&self) -> &'static str {
        match self {
            Self::Connection(..) => "could not talk to Redis at",
            _ => "Redis validation failed at",
        }
    }

    pub fn remedy(&self) -> &'static str {
        match self {
            Self::Connection(message, _) if crate::workflows::init::dns::is_dns_error(message) => {
                if cfg!(windows) {
                    "The endpoint's DNS record may still be propagating (new databases can take a minute) - wait a moment and re-run.\n  Windows caches failed lookups; clear with: ipconfig /flushdns"
                } else {
                    "The endpoint's DNS record may still be propagating (new databases can take a minute) - wait a moment and re-run.\n  macOS caches failed lookups; clear with: sudo dscacheutil -flushcache && sudo killall -HUP mDNSResponder"
                }
            }
            Self::Connection(..) => {
                "If this URL is stale, remove REDIS_URL from .env and re-run, or pass --url."
            }
            Self::Command { source, .. } => match source.code() {
                Some("NOPERM") => {
                    "Redis answered, but the ACL user cannot complete the self-check. Use a user allowed to PING and SET/GET redisctl:selfcheck:*; DEL permits immediate cleanup, otherwise the 60-second TTL applies."
                }
                Some("READONLY") => {
                    "Redis answered from a read-only endpoint. Use the primary endpoint for the SET/GET self-check."
                }
                Some("OOM") => {
                    "Redis answered, but cannot allocate memory for the self-check. Check database memory usage and its eviction policy."
                }
                Some("MOVED") | Some("ASK") => {
                    "Redis answered with a Cluster redirect. The init self-check does not follow redirects; use an endpoint that accepts this SET/GET without redirection."
                }
                _ if is_auth_error(source) => {
                    "Redis rejected authentication. Check the configured user and password."
                }
                _ => {
                    "Redis answered, but the self-check command failed. Check its reported error and the database permissions and configuration."
                }
            },
            Self::Unexpected(_) => {
                "Redis answered, but the self-check did not complete. Re-run init; if it persists, check the database and any proxy between it and redisctl."
            }
        }
    }
}

/// Prove the database works with PING and a SET/GET on a per-run key. NX prevents
/// overwrites; EX bounds its lifetime if best-effort cleanup cannot run.
pub async fn validate(url: &str) -> Result<(), ValidationError> {
    let mut conn = connect(url, Duration::from_secs(3))
        .await
        .map_err(|e| ValidationError::redis("connect", e))?;
    let pong: String = redis::cmd("PING")
        .query_async(&mut conn)
        .await
        .map_err(|e| ValidationError::redis("PING", e))?;
    if pong != "PONG" {
        return Err(ValidationError::Unexpected("PING did not return PONG"));
    }
    let key = format!("redisctl:selfcheck:{}", uuid::Uuid::new_v4());
    let value = format!("ok {}", chrono::Utc::now().to_rfc3339());
    let stored: Option<String> = redis::cmd("SET")
        .arg(&key)
        .arg(&value)
        .arg("EX")
        .arg(60)
        .arg("NX")
        .query_async(&mut conn)
        .await
        .map_err(|e| ValidationError::redis("SET", e))?;
    if stored.as_deref() != Some("OK") {
        return Err(ValidationError::Unexpected(
            "self-check key was not reserved; no existing key was changed",
        ));
    }
    let got: redis::RedisResult<Option<String>> =
        redis::cmd("GET").arg(&key).query_async(&mut conn).await;
    // Clean up only after SET NX success. A GET transport failure leaves EX as
    // the fallback rather than adding another response timeout on a broken
    // connection. Command refusals still permit a best-effort DEL.
    if !matches!(&got, Err(error) if error.is_io_error()) {
        let _ = redis::cmd("DEL")
            .arg(&key)
            .query_async::<u64>(&mut conn)
            .await;
    }
    let got = got.map_err(|e| ValidationError::redis("GET", e))?;
    if got.as_deref() != Some(value.as_str()) {
        return Err(ValidationError::Unexpected("SET/GET round trip failed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_error_codes_select_remedies() {
        for (code, expected) in [
            ("NOPERM", "ACL"),
            ("READONLY", "primary"),
            ("OOM", "memory"),
            ("MOVED", "Cluster"),
            ("ASK", "Cluster"),
            ("NOAUTH", "authentication"),
            ("WRONGPASS", "authentication"),
            ("ERR", "reported error"),
        ] {
            let source =
                redis::parse_redis_value(format!("-{code} fixture refusal\r\n").as_bytes())
                    .unwrap()
                    .extract_error()
                    .unwrap_err();
            let error = ValidationError::redis("SET", source);
            assert!(
                error.remedy().contains(expected),
                "{code}: {}",
                error.remedy()
            );
            assert!(!error.remedy().contains("URL is stale"));
            assert_eq!(error.summary(), "Redis validation failed at");
        }
    }

    #[test]
    fn typed_authentication_failure_keeps_its_machine_classification() {
        let error = ValidationError::redis(
            "connect",
            redis::RedisError::from((redis::ErrorKind::AuthenticationFailed, "fixture refusal")),
        );
        assert!(error.remedy().contains("authentication"));
        let error = error.into_cli_error("redis://default:synthetic-marker@localhost:6379");
        assert_eq!(error.code(), "authentication_failed");
        assert_eq!(error.exit_code(), crate::error::exit_code::AUTH);
        assert!(!error.to_string().contains("synthetic-marker"));
    }

    #[test]
    fn validation_transport_remedies_preserve_dns_and_stale_url_guidance() {
        for (kind, message, expected, label) in [
            (
                std::io::ErrorKind::Other,
                "failed to lookup address",
                "DNS record",
                "dns",
            ),
            (
                std::io::ErrorKind::ConnectionRefused,
                "refused",
                "URL is stale",
                "refused",
            ),
            (
                std::io::ErrorKind::TimedOut,
                "timed out",
                "URL is stale",
                "timeout",
            ),
            (
                std::io::ErrorKind::ConnectionReset,
                "reset",
                "URL is stale",
                "io",
            ),
        ] {
            let error =
                ValidationError::redis("connect", std::io::Error::new(kind, message).into());
            assert!(error.remedy().contains(expected));
            assert_eq!(error.summary(), "could not talk to Redis at");
            assert_eq!(error.connection_kind(), Some(label), "{message}");
        }
        for (message, label) in [
            ("No address found for host", "dns"),
            ("Redis URL did not parse", "invalid_config"),
        ] {
            let error = ValidationError::redis(
                "connect",
                redis::RedisError::from((redis::ErrorKind::InvalidClientConfig, message)),
            );
            assert_eq!(error.connection_kind(), Some(label), "{message}");
        }
        // tokio-rustls hands the TLS layer's own error on inside an io::Error.
        for tls in [
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
            rustls::Error::NoCertificatesPresented,
            rustls::Error::InvalidMessage(rustls::InvalidMessage::InvalidContentType),
            rustls::Error::InappropriateMessage {
                expect_types: vec![rustls::ContentType::Handshake],
                got_type: rustls::ContentType::Alert,
            },
            rustls::Error::AlertReceived(rustls::AlertDescription::HandshakeFailure),
            rustls::Error::PeerIncompatible(rustls::PeerIncompatible::Tls12NotOffered),
            rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::IllegalMiddleboxChangeCipherSpec),
        ] {
            let message = tls.to_string();
            let io = std::io::Error::new(std::io::ErrorKind::InvalidData, tls);
            let error = ValidationError::redis("connect", io.into());
            assert!(error.remedy().contains("URL is stale"), "{message}");
            assert_eq!(error.connection_kind(), Some("tls"), "{message}");
        }
    }

    /// A fake Redis that answers every incoming command with `reply` - the client
    /// pipelines CLIENT SETINFO during setup before the PING the probe cares about,
    /// so one reply per `*`-led command keeps the protocol in sync.
    fn fake_redis(reply: &'static [u8]) -> String {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!(
            "redis://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                use std::io::{Read, Write};
                let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                while let Ok(n) = sock.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let commands = buf[..n].iter().filter(|b| **b == b'*').count().max(1);
                    for _ in 0..commands {
                        let _ = sock.write_all(reply);
                    }
                    let _ = sock.flush();
                }
            }
        });
        url
    }

    #[tokio::test]
    async fn probe_finds_a_ready_local_redis() {
        let url = fake_redis(b"+PONG\r\n");
        assert_eq!(probe_local_redis(&url).await, LocalRedis::Ready);
    }

    #[tokio::test]
    async fn probe_reads_an_auth_error_as_a_running_server() {
        let url = fake_redis(b"-NOAUTH Authentication required.\r\n");
        assert_eq!(probe_local_redis(&url).await, LocalRedis::NeedsAuth);
    }

    #[tokio::test]
    async fn probe_reports_nothing_listening() {
        // A bound-then-dropped listener guarantees a refused port.
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("redis://127.0.0.1:{port}");
        assert_eq!(probe_local_redis(&url).await, LocalRedis::NotFound);
    }

    #[test]
    fn a_placeholder_env_value_plans_a_pending_database() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".env"),
            format!("REDIS_URL=\"{PLACEHOLDER_URL}\"\n"),
        )
        .unwrap();
        // Returns before any docker probe, so this stays hermetic.
        let action = plan_local_database(dir.path(), false).unwrap();
        assert!(matches!(action, DatabaseAction::Placeholder));
        assert_eq!(action.source(true), "placeholder - fill .env");
    }

    #[test]
    fn no_source_label_nests_brackets_in_the_summary() {
        let (name, url) = (|| "c".to_string(), || "redis://localhost:1".to_string());
        let actions = [
            DatabaseAction::Provided { url: url() },
            DatabaseAction::Provided {
                url: "redis://h.example:1".into(),
            },
            DatabaseAction::ExistingEnv {
                url: url(),
                container: None,
                restart: false,
            },
            DatabaseAction::StartExisting {
                name: name(),
                url: url(),
            },
            DatabaseAction::AlreadyRunning {
                name: name(),
                port: 1,
                url: url(),
            },
            DatabaseAction::Placeholder,
            DatabaseAction::DockerDown {
                name: name(),
                port: 1,
                url: url(),
            },
            DatabaseAction::RunNew {
                name: name(),
                image: "redis".into(),
                image_local: true,
                port: 1,
                url: url(),
            },
        ];
        for action in &actions {
            for applied in [true, false] {
                let label = action.source(applied);
                assert!(!label.contains(['(', ')']), "{label}");
            }
        }
    }

    #[test]
    fn parse_container_info_reads_running_and_port() {
        let info = parse_container_info("true 6380\n").unwrap();
        assert!(info.running);
        assert_eq!(info.port, 6380);
    }

    #[test]
    fn parse_container_info_rejects_garbage() {
        assert!(parse_container_info("").is_none());
        assert!(parse_container_info("true").is_none());
        assert!(parse_container_info("true notaport").is_none());
    }

    #[test]
    fn container_name_slugs_the_directory_and_hashes_the_path() {
        let name = container_name(Path::new("/nonexistent/My Demo App"));
        assert_eq!(name, "redisctl-my-demo-app-0cab8864");
        assert_ne!(name, container_name(Path::new("/elsewhere/My Demo App")));
    }

    #[test]
    fn existing_env_container_is_previewed() {
        let action = DatabaseAction::ExistingEnv {
            url: "redis://localhost:6379".into(),
            container: Some("redisctl-x".into()),
            restart: true,
        };
        let change = action.preview().unwrap();
        assert_eq!(change.status, Status::Planned);
        assert!(change.note.contains("would start"), "{}", change.note);

        let running = DatabaseAction::ExistingEnv {
            url: "redis://localhost:6380".into(),
            container: Some("redisctl-x".into()),
            restart: false,
        };
        let change = running.preview().unwrap();
        assert_eq!(change.status, Status::Unchanged);
        assert_eq!(change.note, "already running on port 6380");

        let no_container = DatabaseAction::ExistingEnv {
            url: "redis://h:1".into(),
            container: None,
            restart: false,
        };
        assert!(no_container.preview().is_none());
    }

    #[test]
    fn leftover_container_only_counts_for_a_local_url() {
        let stopped = || {
            Some(ContainerInfo {
                running: false,
                port: 6379,
            })
        };

        let remote = decide_existing_env(
            "rediss://default:s3cret@cloud.example:12000".into(),
            "redisctl-x".into(),
            stopped(),
        );
        assert_eq!(remote.container(), None);
        assert!(matches!(
            remote,
            DatabaseAction::ExistingEnv { restart: false, .. }
        ));

        let local = decide_existing_env(
            "redis://localhost:6379".into(),
            "redisctl-x".into(),
            stopped(),
        );
        assert_eq!(local.container(), Some("redisctl-x"));
        assert!(matches!(
            local,
            DatabaseAction::ExistingEnv { restart: true, .. }
        ));

        let default_port =
            decide_existing_env("redis://127.0.0.1".into(), "redisctl-x".into(), stopped());
        assert_eq!(default_port.container(), Some("redisctl-x"));
    }

    #[test]
    fn leftover_container_on_another_port_is_not_the_database() {
        let action = decide_existing_env(
            "redis://localhost:6380".into(),
            "redisctl-x".into(),
            Some(ContainerInfo {
                running: false,
                port: 6379,
            }),
        );
        assert_eq!(action.container(), None);
        assert!(matches!(
            action,
            DatabaseAction::ExistingEnv { restart: false, .. }
        ));
        assert!(action.preview().is_none());
    }

    #[test]
    fn docker_down_previews_the_container_and_fails_at_apply() {
        let action = DatabaseAction::DockerDown {
            name: "redisctl-x".into(),
            port: 6379,
            url: "redis://localhost:6379".into(),
        };
        let change = action.preview().unwrap();
        assert_eq!(change.subject, "docker:redisctl-x");
        assert!(
            change.note.contains("Docker is not running"),
            "{}",
            change.note
        );
        let applied = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(apply_database(&action, &mut |_| {}));
        assert!(matches!(applied, Err(InitError::DockerUnavailable)));
    }

    #[test]
    fn leftover_container_is_ignored_when_env_points_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".env"),
            "REDIS_URL=\"rediss://default:x@cloud.example:12000\"\n",
        )
        .unwrap();
        // Whatever containers exist on this machine, a remote URL means none of
        // them belong to this database.
        let action = plan_local_database(dir.path(), false).unwrap();
        assert_eq!(action.container(), None);
        assert!(matches!(
            action,
            DatabaseAction::ExistingEnv { restart: false, .. }
        ));
    }

    #[test]
    fn new_container_preview_binds_loopback() {
        let action = DatabaseAction::RunNew {
            name: "redisctl-x".into(),
            image: "redis:8-alpine".into(),
            image_local: true,
            port: 6379,
            url: "redis://localhost:6379".into(),
        };
        let change = action.preview().unwrap();
        assert!(
            change.note.contains("-p 127.0.0.1:6379:6379"),
            "{}",
            change.note
        );
    }

    #[test]
    fn free_port_sees_a_dual_stack_ipv6_holder() {
        // Docker Desktop publishes ports on a dual-stack [::] listener; an
        // IPv4-only probe reads such a port as free and docker run then fails
        // with "port is already allocated".
        let listener = std::net::TcpListener::bind(("::", 0)).unwrap();
        let taken = listener.local_addr().unwrap().port();
        // The scan covers 100 ports above `taken`; skip draws too close to u16::MAX.
        if taken > u16::MAX - 100 {
            return;
        }
        let free = free_port(taken).unwrap();
        assert!(free > taken, "picked the ipv6-held port {taken}");
    }

    #[test]
    fn free_port_does_not_overflow_at_the_top_of_the_port_range() {
        // Only the top port is probed; it must neither panic nor return a port
        // below `start`.
        assert!(matches!(free_port(u16::MAX), None | Some(u16::MAX)));
    }

    #[test]
    fn free_port_finds_an_unused_port() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let taken = listener.local_addr().unwrap().port();
        // The scan covers 100 ports above `taken`; skip draws too close to u16::MAX.
        if taken > u16::MAX - 100 {
            return;
        }
        let free = free_port(taken).unwrap();
        assert!(free > taken);
    }

    #[test]
    fn existing_env_url_wins_without_docker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "REDIS_URL=\"redis://h:1\"\n").unwrap();
        let action = plan_local_database(dir.path(), false).unwrap();
        assert_eq!(action.url(), "redis://h:1");
        assert_eq!(action.source(true), "existing .env");
        // No local container matches, so nothing restarts.
        assert!(matches!(
            action,
            DatabaseAction::ExistingEnv { restart: false, .. }
        ));
    }
}
