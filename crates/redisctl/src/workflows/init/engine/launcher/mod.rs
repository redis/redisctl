//! Hidden MCP stdio entry point. Runs before CLI configuration and tracing.

use std::ffi::OsString;
use std::process::Command;

use anyhow::{Context, Result, anyhow, ensure};
use clap::ValueEnum;

use super::{env::launch_value, pins};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

const COMMAND: &str = "__mcp-launch";
const REDIS_URL: &str = "REDIS_URL";
const REDIS_PWD: &str = "REDIS_PWD";
const CONTEXT_URL: &str = "CONTEXT_RETRIEVER_MCP_URL";
const CONTEXT_KEY: &str = "CONTEXT_RETRIEVER_AGENT_KEY";
const CONTEXT_HEADER: &str = "X-API-Key:${CONTEXT_RETRIEVER_AGENT_KEY}";
const CONTEXT_ENDPOINT_ERROR: &str =
    "use a credential-free HTTP(S) CONTEXT_RETRIEVER_MCP_URL and set CONTEXT_RETRIEVER_AGENT_KEY";
const REDIS_USERINFO_ERROR: &str = "ambiguous REDIS_URL authority. Percent-encode reserved characters in the username and password, and encode literal @ characters in the URL suffix as %40";
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// Resolve a runner from PATH before spawning it. Init's probes use the same
/// lookup as the generated launcher.
pub(super) fn runner(name: &str) -> std::io::Result<Command> {
    platform::runner(name)
}

#[derive(Clone, ValueEnum)]
pub(super) enum LaunchTarget {
    RedisUvx,
    RedisDocker,
    ContextRetriever,
}

impl LaunchTarget {
    pub(super) fn entry(&self) -> serde_json::Value {
        let target = self
            .to_possible_value()
            .expect("MCP target has a CLI value");
        serde_json::json!({"command": "redisctl", "args": [COMMAND, target.get_name()]})
    }

    fn command(&self, dotenv: &str) -> Result<Command> {
        let (program, args): (&str, &[&str]) = match self {
            Self::RedisUvx => (
                "uvx",
                &["--from", pins::REDIS_MCP_SERVER, "redis-mcp-server"],
            ),
            // The image has no ENTRYPOINT. Run the same console script as uvx.
            Self::RedisDocker => (
                "docker",
                &[
                    "run",
                    "--rm",
                    "-i",
                    "-e",
                    REDIS_PWD,
                    "--add-host=host.docker.internal:host-gateway",
                    pins::REDIS_MCP_IMAGE,
                    "uv",
                    "run",
                    "redis-mcp-server",
                ],
            ),
            Self::ContextRetriever => {
                let endpoint = launch_setting(dotenv, CONTEXT_URL)?;
                validate_context_endpoint(&endpoint)?;
                let key = launch_setting(dotenv, CONTEXT_KEY)?;
                let mut command = runner("npx")?;
                command
                    .args([
                        "-y",
                        pins::MCP_REMOTE,
                        &endpoint,
                        "--header",
                        CONTEXT_HEADER,
                    ])
                    .env_remove(REDIS_URL)
                    .env_remove(REDIS_PWD)
                    .env(CONTEXT_KEY, key);
                return Ok(command);
            }
        };
        let (url, password) = redis_url(&launch_setting(dotenv, REDIS_URL)?, program == "docker")?;
        let mut command = runner(program)?;
        command
            .args(args)
            .args(["--url", &url])
            .env_remove(REDIS_URL)
            .env_remove(REDIS_PWD)
            .env_remove(CONTEXT_KEY);
        if let Some(password) = password {
            command.env(REDIS_PWD, password);
        }
        Ok(command)
    }
}

pub(crate) fn dispatch() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != COMMAND {
        return None;
    }
    let result = (|| {
        let target = args
            .next()
            .and_then(|arg| LaunchTarget::from_str(arg.to_str()?, false).ok());
        let target = target
            .filter(|_| args.next().is_none())
            .context("invalid launcher target")?;
        let dotenv = match std::fs::read_to_string(".env") {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return Err(anyhow!("cannot read .env")),
        };
        platform::run(target.command(&dotenv)?).context("could not run the MCP server")
    })();
    Some(result.unwrap_or_else(|error| {
        eprintln!("redisctl MCP launcher: {error:#}");
        1
    }))
}

fn launch_setting(dotenv: &str, name: &str) -> Result<String> {
    let value = launch_value(dotenv, name)
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
        .with_context(|| format!("{name} is required"))?;
    ensure!(!value.contains('\0'), "invalid {name}");
    Ok(value)
}

fn redis_url(raw: &str, docker: bool) -> Result<(String, Option<OsString>)> {
    let (scheme, remainder) = raw.split_once("://").context("invalid REDIS_URL")?;
    ensure!(matches!(scheme, "redis" | "rediss"), "invalid REDIS_URL");
    ensure!(!raw.chars().any(char::is_control), "{REDIS_USERINFO_ERROR}");
    let (authority, tail) = split_authority(remainder);
    let db_path = tail.split(['?', '#']).next().unwrap_or_default();
    ensure!(
        !db_path.contains('@') && !ambiguous_userinfo(authority, tail),
        "{REDIS_USERINFO_ERROR}"
    );
    // The last @ in the authority separates the host even when an existing
    // Redis password contains an unescaped @. Only the password may contain it.
    let (name, password, address) = match authority.rsplit_once('@') {
        Some((user, address)) => {
            let (name, password) = user.split_once(':').unwrap_or((user, ""));
            ensure!(!name.contains(['@', '[', ']']), "{REDIS_USERINFO_ERROR}");
            (name, password, address)
        }
        None => ("", "", authority),
    };
    let host_end = address.find([':', '/', '?', '#']).unwrap_or(address.len());
    let (host, suffix) = address.split_at(host_end);
    let host = if docker && matches!(host, "localhost" | "127.0.0.1") {
        "host.docker.internal"
    } else {
        host
    };
    let login = if name.is_empty() { "" } else { "@" };
    let url = format!("{scheme}://{name}{login}{host}{suffix}{tail}");
    let parsed = url::Url::parse(&url).map_err(|_| anyhow!("invalid REDIS_URL"))?;
    ensure!(
        parsed.host().is_some() && parsed.password().is_none(),
        "invalid REDIS_URL"
    );
    let password = if password.is_empty() {
        None
    } else {
        let bytes = urlencoding::decode_binary(password.as_bytes()).into_owned();
        ensure!(!bytes.contains(&0), "invalid REDIS_URL password");
        Some(platform::password(bytes).context("invalid REDIS_URL password encoding")?)
    };
    Ok((url, password))
}

fn split_authority(remainder: &str) -> (&str, &str) {
    remainder.split_at(remainder.find(['/', '?', '#']).unwrap_or(remainder.len()))
}

fn ambiguous_userinfo(authority: &str, tail: &str) -> bool {
    // A second interpretation is possible when a colon could start a password
    // and a raw @ follows an authority terminator. Bracketed IPv6 is a host.
    let prefix = authority.split('@').next().unwrap_or_default();
    !prefix.starts_with('[') && prefix.contains(':') && tail.contains('@')
}

fn validate_context_endpoint(endpoint: &str) -> Result<()> {
    let parsed = url::Url::parse(endpoint).map_err(|_| anyhow!(CONTEXT_ENDPOINT_ERROR))?;
    let raw_authority = endpoint
        .split_once("://")
        .map(|(_, rest)| split_authority(rest));
    ensure!(
        matches!(parsed.scheme(), "http" | "https")
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && !raw_authority.is_some_and(|(authority, tail)| {
                authority.contains('@') || ambiguous_userinfo(authority, tail)
            })
            && !parsed
                .query_pairs()
                .any(|(name, _)| credential_parameter(&name))
            && !parsed.fragment().is_some_and(|fragment| {
                url::form_urlencoded::parse(fragment.as_bytes())
                    .any(|(name, _)| credential_parameter(&name))
            }),
        "{CONTEXT_ENDPOINT_ERROR}"
    );
    Ok(())
}

fn credential_parameter(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().replace('-', "_").as_str(),
        "agent_key"
            | "api_key"
            | "apikey"
            | "x_api_key"
            | "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "authorization"
            | "password"
            | "client_secret"
            | "signature"
            | "sig"
            | "x_amz_signature"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_url_separates_userinfo_from_the_authority() {
        for (input, expected, pwd) in [
            (
                "redis://[::1]:6380/1?tag=a@b#doc",
                "redis://[::1]:6380/1?tag=a@b#doc",
                None,
            ),
            (
                "redis://cache:6380/1?tag=a%40b#doc",
                "redis://cache:6380/1?tag=a%40b#doc",
                None,
            ),
            (
                "rediss://user%40test:one%3Ftwo%23three%40four@cache:6380/1?tag=value#doc",
                "rediss://user%40test@cache:6380/1?tag=value#doc",
                Some("one?two#three@four"),
            ),
            ("redis://cache?tag=a@b", "redis://cache?tag=a@b", None),
        ] {
            let (url, password) = redis_url(input, false).unwrap();
            assert_eq!(url, expected);
            assert_eq!(password, pwd.map(OsString::from));
        }
        for input in [
            "redis://sample:1234?label=a@b",
            "redis://sample:1234#label=a@b",
            "redis://sample:1234/label=a@b",
            "redis://user@alias@cache",
        ] {
            assert_eq!(
                redis_url(input, false).unwrap_err().to_string(),
                REDIS_USERINFO_ERROR
            );
        }
    }

    #[test]
    fn context_endpoint_preserves_application_parameters() {
        for endpoint in [
            "https://ctx.example/v1/mcp?workspace=demo&version=2#docs",
            "http://127.0.0.1:8080/mcp?view=compact",
        ] {
            validate_context_endpoint(endpoint).unwrap();
        }
        for endpoint in [
            "https://ctx.example/mcp?API%2DKey=sample",
            "https://ctx.example/mcp#access_token=sample",
            "https://user@ctx.example/mcp",
        ] {
            assert_eq!(
                validate_context_endpoint(endpoint).unwrap_err().to_string(),
                CONTEXT_ENDPOINT_ERROR
            );
        }
    }
}
