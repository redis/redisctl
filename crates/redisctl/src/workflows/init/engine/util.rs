//! Small shared helpers: credential masking, binary lookup, project file reads.

use std::path::Path;
use std::sync::OnceLock;

/// Shown in place of an endpoint that does not parse as a URL with a host.
pub const REDACTED_ENDPOINT: &str = "<redacted endpoint>";

/// An endpoint as it may be displayed: parsed, with all userinfo removed. Input
/// that does not parse as a URL with a host is replaced by [`REDACTED_ENDPOINT`],
/// since nothing reliable can be said about which part of it is a credential.
pub fn display_url(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return REDACTED_ENDPOINT.to_string();
    };
    if parsed.cannot_be_a_base()
        || parsed.host_str().is_none_or(str::is_empty)
        || parsed.set_username("").is_err()
        || parsed.set_password(None).is_err()
    {
        return REDACTED_ENDPOINT.to_string();
    }
    let shown = parsed.to_string();
    // The parser adds a root path; keep the endpoint as the user wrote it.
    match shown.strip_suffix('/') {
        Some(trimmed) if parsed.path() == "/" && !url.ends_with('/') => trimmed.to_string(),
        _ => shown,
    }
}

/// Mask the password in URL-shaped text - deliberately broader than valid redis://
/// URLs, because rejected input gets echoed in error messages. The mask runs to the
/// last `@`, the one URL parsers split userinfo on.
pub fn mask_url(url: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r#"([A-Za-z][A-Za-z0-9+.-]*://[^:@/\s"']*|[^:@\s/"']+):[^\s"']+@"#)
            .expect("static regex")
    });
    re.replace_all(url, "$1:****@").into_owned()
}

/// Whether a binary is on PATH.
pub fn has_bin(bin: &str) -> bool {
    which::which(bin).is_ok()
}

pub(crate) struct ShOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run a command and capture its output; a spawn failure reads as status -1.
pub(crate) fn sh(cmd: &str, args: &[&str]) -> ShOutput {
    run(std::process::Command::new(cmd).args(args))
}

/// Like [`sh`], with `set` added to and `remove` taken out of the inherited environment.
pub(crate) fn sh_env(cmd: &str, args: &[&str], set: &[(&str, &str)], remove: &[&str]) -> ShOutput {
    let mut command = std::process::Command::new(cmd);
    command.args(args).envs(set.iter().copied());
    for key in remove {
        command.env_remove(key);
    }
    run(&mut command)
}

/// Like [`sh`], but in `dir` - commands that act on the project must not depend on
/// the caller's process cwd.
pub(crate) fn sh_in(dir: &Path, cmd: &str, args: &[&str]) -> ShOutput {
    run(std::process::Command::new(cmd).args(args).current_dir(dir))
}

fn run(command: &mut std::process::Command) -> ShOutput {
    match command.output() {
        Ok(out) => ShOutput {
            status: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(e) => ShOutput {
            status: -1,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

/// A failed command's first output line, stderr first. Notes render on one line, so
/// the line is capped.
pub(crate) fn first_error_line(stderr: &str, stdout: &str, status: i32) -> String {
    let error = [stderr, stdout]
        .iter()
        .flat_map(|out| out.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("exit status {status}"));
    if error.chars().count() > 160 {
        format!("{}...", error.chars().take(160).collect::<String>())
    } else {
        error
    }
}

/// Lowercase, runs of anything non-alphanumeric collapsed to one dash, edges trimmed.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "project".to_string()
    } else {
        out.to_string()
    }
}

/// Appending to a file whose last line has no newline would splice onto it.
pub(crate) fn ending_with_newline(content: &str) -> String {
    if content.is_empty() || content.ends_with('\n') {
        content.to_string()
    } else {
        format!("{content}\n")
    }
}

/// Whether `rel` exists under `dir`.
pub fn exists(dir: &Path, rel: &str) -> bool {
    dir.join(rel).exists()
}

/// The content of `rel` under `dir`, or `None` when it does not exist or cannot be read.
pub fn read_if(dir: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(rel)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_url_removes_all_userinfo() {
        for (input, shown) in [
            ("https://user:s3cret@l.example", "https://l.example"),
            ("https://user:s3cret@l.example/v1/", "https://l.example/v1/"),
            (
                "https://:s3cret@l.example:8443/x",
                "https://l.example:8443/x",
            ),
            ("https://tok3n@l.example", "https://l.example"),
            ("https://u:a@b@s3cret@l.example", "https://l.example"),
            ("https://u:s3cret%40x@l.example", "https://l.example"),
            ("https://l.example", "https://l.example"),
        ] {
            assert_eq!(display_url(input), shown, "{input}");
        }
    }

    #[test]
    fn display_url_redacts_what_does_not_parse() {
        for input in [
            "https://default:s3cret@host:abc/health",
            "default:s3cret@host:6379/health",
            "s3cret",
            "",
        ] {
            assert_eq!(display_url(input), REDACTED_ENDPOINT, "{input}");
        }
    }

    #[test]
    fn mask_url_hides_the_password() {
        assert_eq!(
            mask_url("redis://default:s3cret@host.example:12000"),
            "redis://default:****@host.example:12000"
        );
    }

    #[test]
    fn mask_url_handles_empty_username() {
        assert_eq!(mask_url("rediss://:pw@h:1"), "rediss://:****@h:1");
    }

    #[test]
    fn mask_url_leaves_passwordless_urls_alone() {
        assert_eq!(mask_url("redis://localhost:6379"), "redis://localhost:6379");
    }

    #[test]
    fn mask_url_masks_inside_larger_text() {
        assert_eq!(
            mask_url("connect via redis://u:pw@h:1 please"),
            "connect via redis://u:****@h:1 please"
        );
    }

    #[test]
    fn mask_url_masks_unknown_schemes() {
        assert_eq!(
            mask_url("redisx://default:secret@host:6379"),
            "redisx://default:****@host:6379"
        );
        assert_eq!(
            mask_url("https://user:token@example.com/path"),
            "https://user:****@example.com/path"
        );
    }

    #[test]
    fn mask_url_masks_bare_userinfo_without_a_scheme() {
        assert_eq!(
            mask_url("default:secret@host:6379"),
            "default:****@host:6379"
        );
    }

    #[test]
    fn mask_url_masks_through_the_last_at_sign_like_url_parsers() {
        for (input, masked) in [
            (
                "redis://default:ab@cdS3cretPw@localhost:1",
                "redis://default:****@localhost:1",
            ),
            ("rediss://:p@ss@w0rd@h:1/0", "rediss://:****@h:1/0"),
            ("redisx://u:a@b@c@host:6379", "redisx://u:****@host:6379"),
            ("default:ab@cdS3cretPw@host:6379", "default:****@host:6379"),
            (
                "run redis://u:a@b@h:1 and redis://v:c@d@k:2 now",
                "run redis://u:****@h:1 and redis://v:****@k:2 now",
            ),
        ] {
            assert_eq!(mask_url(input), masked, "{input}");
        }
    }

    #[test]
    fn slug_collapses_and_trims() {
        assert_eq!(slug("My App (v2)"), "my-app-v2");
        assert_eq!(slug("--hello--"), "hello");
        assert_eq!(slug("!!!"), "project");
    }

    #[test]
    fn ending_with_newline_appends_only_when_missing() {
        assert_eq!(ending_with_newline("a\n"), "a\n");
        assert_eq!(ending_with_newline("a"), "a\n");
        assert_eq!(ending_with_newline(""), "");
    }
}
