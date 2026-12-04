//! The `.env` / `.gitignore` contract: mutations are decided read-only at plan time
//! and performed at apply time, so a dry run renders exactly what a real run does.

use std::path::Path;

use crate::workflows::init::engine::InitError;
use crate::workflows::init::engine::change::{Change, Status};
use crate::workflows::init::engine::products::is_configured;
use crate::workflows::init::engine::util::{mask_url, read_if, sh_in};

const PROVENANCE: &str = "# Added by redisctl init";

/// One decided file mutation. The decision (and its change report) is fixed at plan
/// time; only the write happens at apply time.
#[derive(Debug)]
pub(crate) enum FileAction {
    Write {
        rel: String,
        content: String,
        status: Status,
        note: String,
    },
    Unchanged {
        rel: String,
    },
    Kept {
        rel: String,
        note: String,
    },
}

impl FileAction {
    pub(crate) fn preview(&self) -> Change {
        match self {
            FileAction::Write {
                rel, status, note, ..
            } => Change::new(rel.clone(), *status, note.clone()),
            FileAction::Unchanged { rel } => Change::new(rel.clone(), Status::Unchanged, ""),
            FileAction::Kept { rel, note } => Change::new(rel.clone(), Status::Kept, note.clone()),
        }
    }

    pub(crate) fn perform(&self, dir: &Path) -> Result<Change, InitError> {
        if let FileAction::Write { rel, content, .. } = self {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| InitError::WriteFailed {
                    rel: rel.clone(),
                    message: e.to_string(),
                })?;
            }
            redisctl_core::atomic_file::write_atomic(&path, content.as_bytes(), rel == ".env")
                .map_err(|e| InitError::WriteFailed {
                    rel: rel.clone(),
                    message: e.to_string(),
                })?;
        }
        Ok(self.preview())
    }
}

/// Read the file for mutation planning. A file that exists but cannot be read
/// (permissions, non-UTF-8) must not be mistaken for a missing one: overwriting it
/// would destroy user content.
pub(crate) fn read_for_planning(dir: &Path, rel: &str) -> Result<Option<String>, InitError> {
    refuse_non_directory_parents(dir, rel)?;
    match read_if(dir, rel) {
        Some(content) => Ok(Some(content)),
        None if dir.join(rel).exists() => Err(InitError::UnreadableFile {
            rel: rel.to_string(),
        }),
        None => Ok(None),
    }
}

/// Check root-first: ENOTDIR below an existing file must not look like a missing
/// output. Follow directory symlinks as before; this is not an ownership check.
pub(crate) fn refuse_non_directory_parents(dir: &Path, rel: &str) -> Result<(), InitError> {
    let parents: Vec<_> = Path::new(rel)
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    for parent in parents.into_iter().rev() {
        let message = match std::fs::metadata(dir.join(parent)) {
            Ok(metadata) if metadata.is_dir() => continue,
            Ok(_) => "exists but is not a directory".to_string(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => format!("cannot inspect parent directory: {error}"),
        };
        return Err(InitError::WriteFailed {
            rel: parent.to_string_lossy().into_owned(),
            message,
        });
    }
    Ok(())
}

/// The first `KEY=value` line for `key`: group 1 is the indent and optional
/// `export`, group 2 the raw value up to the line ending.
fn key_line(key: &str) -> regex::Regex {
    regex::Regex::new(&format!(
        r"(?m)^([ \t]*(?:export[ \t]+)?){}[ \t]*=([^\r\n]*)",
        regex::escape(key)
    ))
    .expect("escaped key regex")
}

/// Refuse a `.env` that sets one of `keys` on more than one line: init edits the first
/// line, dotenv loaders read the last.
pub(crate) fn refuse_duplicate_keys<'a>(
    dir: &Path,
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), InitError> {
    let Some(content) = read_for_planning(dir, ".env")? else {
        return Ok(());
    };
    match keys
        .into_iter()
        .find(|key| key_line(key).find_iter(&content).count() > 1)
    {
        Some(key) => Err(InitError::DuplicateEnvKey {
            key: key.to_string(),
        }),
        None => Ok(()),
    }
}

/// Read one key out of a dotenv-style file: `KEY=value`, optional `export`, optional
/// quotes, optional trailing ` # comment`.
pub fn read_env_key(dir: &Path, rel: &str, key: &str) -> Option<String> {
    value_in(&read_if(dir, rel)?, key)
}

fn value_in(content: &str, key: &str) -> Option<String> {
    let captures = key_line(key).captures(content)?;
    Some(parse_value(&captures[2]).to_string())
}

fn parse_value(raw: &str) -> &str {
    let raw = raw.trim();
    for quote in ['"', '\''] {
        if let Some(quoted) = raw
            .strip_prefix(quote)
            .and_then(|rest| rest.find(quote).map(|end| &rest[..end]))
        {
            return quoted;
        }
    }
    let comment = raw
        .char_indices()
        .find(|&(i, c)| c == '#' && raw[..i].ends_with([' ', '\t']))
        .map_or(raw.len(), |(i, _)| i);
    raw[..comment].trim_end()
}

/// `lines` appended after `content` with one blank line between, in the file's own
/// line ending.
fn append_block(content: &str, lines: &[String]) -> String {
    let nl = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(nl);
    for line in lines {
        out.push_str(line);
        out.push_str(nl);
    }
    out
}

/// Swap `key`'s line for `assignment`, keeping its indent, `export` and line ending.
fn replace_value(content: &str, key: &str, assignment: &str) -> String {
    key_line(key)
        .replace(content, |captures: &regex::Captures| {
            format!("{}{assignment}", &captures[1])
        })
        .into_owned()
}

fn env_assignment(key: &str, value: &str) -> Result<String, InitError> {
    // Literal quoting keeps dotenv readers and the MCP shell in agreement.
    let quote = if value.contains(['$', '`', '\\', '"']) {
        '\''
    } else {
        '"'
    };
    if value.contains(quote) || value.contains(['\n', '\r']) {
        return Err(InitError::InvalidEnvValue {
            key: key.to_string(),
        });
    }
    Ok(format!("{key}={quote}{value}{quote}"))
}

/// Set a key in a dotenv-style file. Appends with a provenance comment; an existing
/// key is never clobbered - same value reads as unchanged, a different one is kept.
pub(crate) fn plan_env_set(
    dir: &Path,
    rel: &str,
    key: &str,
    value: &str,
) -> Result<FileAction, InitError> {
    let line = env_assignment(key, value)?;
    let Some(content) = read_for_planning(dir, rel)? else {
        return Ok(FileAction::Write {
            rel: rel.to_string(),
            content: format!("{PROVENANCE}\n{line}\n"),
            status: Status::Created,
            note: String::new(),
        });
    };
    match value_in(&content, key) {
        Some(existing) if existing == value => Ok(FileAction::Unchanged {
            rel: rel.to_string(),
        }),
        Some(_) => Ok(FileAction::Kept {
            rel: rel.to_string(),
            note: format!(
                "existing {key} left untouched (ours would be {})",
                mask_url(value)
            ),
        }),
        None => Ok(FileAction::Write {
            rel: rel.to_string(),
            content: append_block(&content, &[PROVENANCE.to_string(), line]),
            status: Status::Updated,
            note: String::new(),
        }),
    }
}

/// Like [`plan_env_set`], but with explicit consent to supersede: a different
/// existing value is replaced in place and the note names the old one (masked).
/// Used only when the user explicitly chose a database source.
pub(crate) fn plan_env_replace(
    dir: &Path,
    rel: &str,
    key: &str,
    value: &str,
) -> Result<FileAction, InitError> {
    let content = read_for_planning(dir, rel)?.unwrap_or_default();
    match value_in(&content, key) {
        Some(old) if old != value => {
            let assignment = env_assignment(key, value)?;
            Ok(FileAction::Write {
                rel: rel.to_string(),
                content: replace_value(&content, key, &assignment),
                status: Status::Updated,
                note: format!("{key} replaced (was {})", mask_url(&old)),
            })
        }
        _ => plan_env_set(dir, rel, key, value),
    }
}

/// Set several keys as one provenance block. Never-clobber per key: absent keys are
/// added, present-and-identical ignored, a placeholder filled in place, anything
/// else different kept (named, never echoed). `base` is the file content this block
/// plans against - callers planning
/// several blocks into one file thread each Write's content into the next call, so
/// later blocks see earlier ones instead of a stale disk read.
pub(crate) fn plan_env_set_block(
    dir: &Path,
    rel: &str,
    base: Option<String>,
    entries: &[(String, String)],
) -> Result<(FileAction, Option<String>), InitError> {
    let content = match base {
        Some(content) => Some(content),
        None => read_for_planning(dir, rel)?,
    };
    let mut current = content.clone().unwrap_or_default();
    let mut added = Vec::new();
    let mut filled = Vec::new();
    let mut kept = Vec::new();
    let mut lines = vec![PROVENANCE.to_string()];
    for (key, value) in entries {
        match value_in(&current, key) {
            Some(existing) if existing == *value => {}
            Some(existing) if !is_configured(&existing) && is_configured(value) => {
                current = replace_value(&current, key, &env_assignment(key, value)?);
                filled.push(key.as_str());
            }
            Some(_) => kept.push(key.as_str()),
            None => {
                added.push(key.as_str());
                lines.push(env_assignment(key, value)?);
            }
        }
    }
    if !added.is_empty() || !filled.is_empty() {
        let new_content = match &content {
            None => format!("{}\n", lines.join("\n")),
            Some(_) if added.is_empty() => current,
            Some(_) => append_block(&current, &lines),
        };
        let mut note = Vec::new();
        if !added.is_empty() {
            note.push(added.join(", "));
        }
        if !filled.is_empty() {
            note.push(format!("{} filled in", filled.join(", ")));
        }
        return Ok((
            FileAction::Write {
                rel: rel.to_string(),
                content: new_content.clone(),
                status: if content.is_none() {
                    Status::Created
                } else {
                    Status::Updated
                },
                note: note.join("; "),
            },
            Some(new_content),
        ));
    }
    if !kept.is_empty() {
        return Ok((
            FileAction::Kept {
                rel: rel.to_string(),
                note: format!("existing {} left untouched", kept.join(", ")),
            },
            content,
        ));
    }
    Ok((
        FileAction::Unchanged {
            rel: rel.to_string(),
        },
        content,
    ))
}

/// Refuse the layouts where the credentials would not stay in an ignored `.env`:
/// writes follow a `.env` symlink into its target (often a committed file), git
/// does not read `.gitignore` through a symlink, and an `.env` that is also
/// `.env.example` hands the committed example the credentials.
pub(crate) fn refuse_unsafe_links(dir: &Path) -> Result<(), InitError> {
    for (rel, consequence) in [
        (".env", "init would write the credentials into that file"),
        (
            ".gitignore",
            "git does not read .gitignore through a symlink, so .env would not be ignored",
        ),
    ] {
        if let Ok(target) = std::fs::read_link(dir.join(rel)) {
            return Err(InitError::WriteFailed {
                rel: rel.to_string(),
                message: format!(
                    "{rel} is a symlink to {}, and {consequence}. Replace the link with a regular file and re-run",
                    target.display()
                ),
            });
        }
    }
    if same_file(&dir.join(".env"), &dir.join(".env.example")) {
        return Err(InitError::WriteFailed {
            rel: ".env".to_string(),
            message: ".env and .env.example are the same file, so the committed example would get the credentials. Give each its own file and re-run".to_string(),
        });
    }
    Ok(())
}

/// Whether both paths exist and are one file: a hard link, or a link either way.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!(
            (std::fs::metadata(a), std::fs::metadata(b)),
            (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino())
        )
    }
    #[cfg(not(unix))]
    {
        matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
    }
}

/// Make sure `.env` is ignored before credentials land in it. In a git work tree
/// git decides, so every ignore source and negation counts; elsewhere the
/// `.gitignore` text does.
pub(crate) fn plan_gitignore_env(dir: &Path) -> Result<FileAction, InitError> {
    let content = read_for_planning(dir, ".gitignore")?;
    // `--no-index`: a tracked `.env` is still covered by its pattern.
    let covered = match sh_in(dir, "git", &["check-ignore", "--no-index", "-q", ".env"]).status {
        0 => true,
        1 => false,
        // Not a work tree, or no git.
        _ => content
            .as_deref()
            .unwrap_or("")
            .lines()
            .any(|line| matches!(line.trim(), ".env" | ".env*" | "*.env")),
    };
    if covered {
        return Ok(FileAction::Unchanged {
            rel: ".gitignore".to_string(),
        });
    }
    let status = if content.is_none() {
        Status::Created
    } else {
        Status::Updated
    };
    Ok(FileAction::Write {
        rel: ".gitignore".to_string(),
        content: append_block(
            content.as_deref().unwrap_or_default(),
            &[
                format!("{PROVENANCE} - never commit credentials"),
                ".env".to_string(),
            ],
        ),
        status,
        note: String::new(),
    })
}

/// Check whether the final `.env` adds a credential. Refuse tracked files and
/// warn about existing files readable by group or others on Unix.
pub(crate) fn check_secret_write(
    dir: &Path,
    planned: Option<&str>,
    secrets: &[(&str, &str)],
) -> Result<Option<String>, InitError> {
    let Some(planned) = planned.filter(|_| !secrets.is_empty()) else {
        return Ok(None);
    };
    let current = read_if(dir, ".env");
    let previous = current.as_deref().unwrap_or_default();
    let adds_secret = adds_credential_assignment(previous, planned, secrets);
    if (adds_secret || contains_new_legacy_secret(previous, planned, secrets))
        && sh_in(dir, "git", &["ls-files", "--error-unmatch", ".env"]).status == 0
    {
        return Err(InitError::WriteFailed {
            rel: ".env".to_string(),
            message: ".env is tracked by git, so the secret would be committed. Untrack it first: git rm --cached .env".to_string(),
        });
    }
    #[cfg(unix)]
    if adds_secret
        && current.is_some()
        && let Ok(metadata) = std::fs::metadata(dir.join(".env"))
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = metadata.permissions().mode() & 0o7777;
        if mode & 0o044 != 0 {
            return Ok(Some(format!(
                ".env is group- or world-readable (mode {mode:04o}). Run `chmod 600 .env` to restrict access before adding credentials."
            )));
        }
    }
    Ok(None)
}

fn adds_credential_assignment(current: &str, planned: &str, secrets: &[(&str, &str)]) -> bool {
    // Planning rejects duplicate managed keys before comparing their values.
    secrets.iter().any(|&(key, secret)| {
        (key != "REDIS_URL" || redis_url_has_password(secret))
            && value_in(planned, key).as_deref() == Some(secret)
            && value_in(current, key).as_deref() != Some(secret)
    })
}

/// Preserve the tracked-file guard's conservative scan of the whole file,
/// including malformed URL inputs and text outside the expected assignment.
fn contains_new_legacy_secret(current: &str, planned: &str, secrets: &[(&str, &str)]) -> bool {
    secrets.iter().any(|&(key, secret)| {
        (key != "REDIS_URL" || mask_url(secret) != secret)
            && planned.contains(secret)
            && !current.contains(secret)
    })
}

/// Redis URLs carry their password in the authority, before the last `@`.
/// This also recognizes the credential slot in the Cloud preflight URL.
fn redis_url_has_password(url: &str) -> bool {
    url.split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .and_then(|authority| authority.rsplit_once('@'))
        .and_then(|(userinfo, _)| userinfo.split_once(':'))
        .is_some_and(|(_, password)| !password.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn redis_password_detection_checks_the_url_authority() {
        for (url, expected) in [
            ("redis://alice:****@localhost:6379", true),
            ("rediss://alice:p@ssword@localhost:6379", true),
            ("redis://alice:@localhost:6379", false),
            ("redis://alice@localhost:6379", false),
            ("redis://localhost:6379/?label=a:b@c", false),
        ] {
            assert_eq!(redis_url_has_password(url), expected);
        }
    }

    #[test]
    fn tracked_env_fallback_recognizes_legacy_credential_text() {
        for url in [
            "redis://alice:test/slash@localhost:6379",
            "redis://alice:test?query@localhost:6379",
            "redis://alice:test#fragment@localhost:6379",
        ] {
            let secrets = [("REDIS_URL", url)];
            let planned = format!("REDIS_URL=redis://localhost:6379\nexport REDIS_URL='{url}'\n");
            assert!(contains_new_legacy_secret("", &planned, &secrets));
            assert!(!contains_new_legacy_secret(&planned, &planned, &secrets));
        }
    }

    #[test]
    fn credential_assignment_detection_compares_unquoted_values() {
        let url = "redis://alice:****@localhost:6379";
        let product_key = "test$key";
        let secrets = [("REDIS_URL", url), ("LANGCACHE_API_KEY", product_key)];
        let planned = format!("REDIS_URL=\"{url}\"\nLANGCACHE_API_KEY='{product_key}'\n");
        let quoted =
            format!("export REDIS_URL = '{url}' # kept\nLANGCACHE_API_KEY=\"{product_key}\"\n");
        for secret in secrets {
            assert!(adds_credential_assignment("", &planned, &[secret]));
            assert!(!adds_credential_assignment(&quoted, &planned, &[secret]));
        }
    }

    #[test]
    fn planning_names_the_blocked_parent_without_writing() {
        for parent in [
            ".agents",
            ".agents/skills",
            ".agents/skills/redis-project-setup",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(parent);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "user content").unwrap();
            let error =
                read_for_planning(dir.path(), ".agents/skills/redis-project-setup/SKILL.md")
                    .unwrap_err()
                    .to_string();
            assert!(error.contains(&format!("'{parent}'")), "{error}");
            assert!(error.contains("not a directory"), "{error}");
            assert_eq!(fs::read_to_string(path).unwrap(), "user content");
        }
    }

    #[cfg(unix)]
    #[test]
    fn planning_keeps_directory_symlinks_supported() {
        let dir = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(target.path(), dir.path().join(".agents")).unwrap();
        assert!(
            read_for_planning(dir.path(), ".agents/skills/setup/SKILL.md")
                .unwrap()
                .is_none()
        );
        assert!(std::fs::read_dir(target.path()).unwrap().next().is_none());
    }

    #[test]
    fn read_env_key_handles_export_spaces_and_quotes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(".env"),
            "# comment\nexport REDIS_URL = \"redis://localhost:6379\"\nOTHER='x'\nBARE=y\n",
        )
        .unwrap();
        let read = |key| read_env_key(dir.path(), ".env", key);
        assert_eq!(read("REDIS_URL").as_deref(), Some("redis://localhost:6379"));
        assert_eq!(read("OTHER").as_deref(), Some("x"));
        assert_eq!(read("BARE").as_deref(), Some("y"));
        assert_eq!(read("MISSING"), None);
    }

    #[test]
    fn env_set_creates_the_file_with_a_provenance_comment() {
        let dir = tempfile::tempdir().unwrap();
        let action =
            plan_env_set(dir.path(), ".env", "REDIS_URL", "redis://localhost:6379").unwrap();
        let change = action.perform(dir.path()).unwrap();
        assert_eq!(change.status, Status::Created);
        assert_eq!(
            fs::read_to_string(dir.path().join(".env")).unwrap(),
            "# Added by redisctl init\nREDIS_URL=\"redis://localhost:6379\"\n"
        );
    }

    #[test]
    fn env_set_appends_without_touching_existing_content() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "EXISTING=1").unwrap();
        plan_env_set(dir.path(), ".env", "REDIS_URL", "redis://localhost:6379")
            .unwrap()
            .perform(dir.path())
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".env")).unwrap(),
            "EXISTING=1\n\n# Added by redisctl init\nREDIS_URL=\"redis://localhost:6379\"\n"
        );
    }

    #[test]
    fn env_set_same_value_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(".env"),
            "REDIS_URL=\"redis://localhost:6379\"\n",
        )
        .unwrap();
        let action =
            plan_env_set(dir.path(), ".env", "REDIS_URL", "redis://localhost:6379").unwrap();
        assert_eq!(action.preview().status, Status::Unchanged);
    }

    #[test]
    fn env_replace_swaps_the_value_and_masks_the_old_one_in_the_note() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(".env"),
            "A=1\nREDIS_URL=\"redis://old:secret@h:1\"\nB=2\n",
        )
        .unwrap();
        let action = plan_env_replace(dir.path(), ".env", "REDIS_URL", "redis://new:6379").unwrap();
        let FileAction::Write {
            content,
            status,
            note,
            ..
        } = action
        else {
            panic!("expected a write");
        };
        assert_eq!(status, Status::Updated);
        assert!(
            content.contains("REDIS_URL=\"redis://new:6379\""),
            "{content}"
        );
        assert!(!content.contains("secret"), "{content}");
        assert!(
            content.contains("A=1") && content.contains("B=2"),
            "{content}"
        );
        assert!(note.contains("redis://old:****@h:1"), "{note}");
        assert!(!note.contains("secret"), "{note}");
    }

    #[test]
    fn env_replace_reads_unchanged_on_same_value_and_appends_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "REDIS_URL=\"redis://h:1\"\n").unwrap();
        assert!(matches!(
            plan_env_replace(dir.path(), ".env", "REDIS_URL", "redis://h:1").unwrap(),
            FileAction::Unchanged { .. }
        ));
        let fresh = tempfile::tempdir().unwrap();
        assert!(matches!(
            plan_env_replace(fresh.path(), ".env", "REDIS_URL", "redis://h:1").unwrap(),
            FileAction::Write {
                status: Status::Created,
                ..
            }
        ));
    }

    #[test]
    fn env_set_never_clobbers_a_different_value_and_masks_ours_in_the_note() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "REDIS_URL=\"redis://keep-me:1\"\n").unwrap();
        let action = plan_env_set(
            dir.path(),
            ".env",
            "REDIS_URL",
            "redis://default:secret@h:2",
        )
        .unwrap();
        let change = action.perform(dir.path()).unwrap();
        assert_eq!(change.status, Status::Kept);
        assert!(
            change.note.contains("redis://default:****@h:2"),
            "{}",
            change.note
        );
        assert!(!change.note.contains("secret"));
        assert_eq!(
            fs::read_to_string(dir.path().join(".env")).unwrap(),
            "REDIS_URL=\"redis://keep-me:1\"\n"
        );
    }

    #[test]
    fn an_existing_but_unreadable_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), [0xff, 0xfe, 0x00]).unwrap();
        let err = plan_env_set(dir.path(), ".env", "REDIS_URL", "redis://h:1").unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"), "{err}");
        assert_eq!(
            fs::read(dir.path().join(".env")).unwrap(),
            [0xff, 0xfe, 0x00]
        );
    }

    #[test]
    fn gitignore_gains_env_once_and_respects_globs() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".gitignore"), "node_modules\n").unwrap();
        plan_gitignore_env(dir.path())
            .unwrap()
            .perform(dir.path())
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
            "node_modules\n\n# Added by redisctl init - never commit credentials\n.env\n"
        );

        let glob_dir = tempfile::tempdir().unwrap();
        fs::write(glob_dir.path().join(".gitignore"), "*.env\n").unwrap();
        let action = plan_gitignore_env(glob_dir.path()).unwrap();
        assert_eq!(action.preview().status, Status::Unchanged);
    }

    /// A throwaway repository, isolated from the machine's git config; `None` when
    /// git is not installed.
    fn git_repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status();
        match status {
            Ok(status) if status.success() => Some(dir),
            _ => {
                eprintln!("skipping: git is not installed");
                None
            }
        }
    }

    #[test]
    fn in_a_repository_git_decides_whether_env_is_covered() {
        // A later negation un-ignores `.env`, though the text lists it.
        let Some(negated) = git_repo() else { return };
        fs::write(negated.path().join(".gitignore"), ".env\n!.env\n").unwrap();
        let action = plan_gitignore_env(negated.path()).unwrap();
        assert_eq!(action.preview().status, Status::Updated);
        action.perform(negated.path()).unwrap();
        let ignored = sh_in(negated.path(), "git", &["check-ignore", "-q", ".env"]);
        assert_eq!(ignored.status, 0, "{}", ignored.stderr);

        // Ignored outside .gitignore: nothing to add.
        let Some(excluded) = git_repo() else { return };
        fs::write(excluded.path().join(".git/info/exclude"), ".env\n").unwrap();
        let action = plan_gitignore_env(excluded.path()).unwrap();
        assert_eq!(action.preview().status, Status::Unchanged);
    }

    #[cfg(unix)]
    #[test]
    fn secret_path_links_are_refused() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1\n").unwrap();
        assert!(refuse_unsafe_links(dir.path()).is_ok());

        symlink(".env", dir.path().join(".env.example")).unwrap();
        let err = refuse_unsafe_links(dir.path()).unwrap_err().to_string();
        assert!(
            err.contains(".env and .env.example are the same file"),
            "{err}"
        );

        let dangling = tempfile::tempdir().unwrap();
        symlink("nowhere", dangling.path().join(".env")).unwrap();
        let err = refuse_unsafe_links(dangling.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains(".env is a symlink to nowhere"), "{err}");
    }

    #[test]
    fn missing_gitignore_is_created() {
        let dir = tempfile::tempdir().unwrap();
        plan_gitignore_env(dir.path())
            .unwrap()
            .perform(dir.path())
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
            "\n# Added by redisctl init - never commit credentials\n.env\n"
        );
    }
}

#[cfg(test)]
mod block_tests {
    use super::*;

    fn write_block(
        dir: &Path,
        base: Option<String>,
        entries: &[(&str, &str)],
    ) -> (FileAction, Option<String>) {
        let owned: Vec<(String, String)> = entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        plan_env_set_block(dir, ".env", base, &owned).unwrap()
    }

    #[test]
    fn blocks_thread_content_so_a_second_product_sees_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let (first, carried) = write_block(
            dir.path(),
            None,
            &[
                ("AGENT_MEMORY_URL", "https://m"),
                ("AGENT_MEMORY_API_KEY", "<paste-from-redis-cloud>"),
            ],
        );
        let FileAction::Write { note, .. } = &first else {
            panic!("expected write");
        };
        assert_eq!(note, "AGENT_MEMORY_URL, AGENT_MEMORY_API_KEY");
        let (second, carried) = write_block(
            dir.path(),
            carried,
            &[("LANGCACHE_URL", "https://l"), ("LANGCACHE_API_KEY", "k")],
        );
        let FileAction::Write { content, .. } = &second else {
            panic!("expected write");
        };
        // One provenance block per product, both surviving in the final content.
        assert_eq!(content.matches("# Added by redisctl init").count(), 2);
        assert!(
            content.contains("AGENT_MEMORY_URL=\"https://m\""),
            "{content}"
        );
        assert!(content.contains("LANGCACHE_API_KEY=\"k\""), "{content}");
        assert!(carried.is_some());
    }

    #[test]
    fn existing_keys_are_kept_by_name_and_never_echoed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "LANGCACHE_API_KEY=\"s3cret\"\n").unwrap();
        let (action, _) = write_block(dir.path(), None, &[("LANGCACHE_API_KEY", "other")]);
        let FileAction::Kept { note, .. } = &action else {
            panic!("expected kept, got {action:?}");
        };
        assert_eq!(note, "existing LANGCACHE_API_KEY left untouched");
        assert!(!note.contains("s3cret") && !note.contains("other"));
    }

    #[test]
    fn identical_values_read_as_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "A=\"1\"\n").unwrap();
        let (action, _) = write_block(dir.path(), None, &[("A", "1")]);
        assert!(matches!(action, FileAction::Unchanged { .. }), "{action:?}");
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;
    use std::fs;

    fn read_all(content: &str, key: &str) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), content).unwrap();
        read_env_key(dir.path(), ".env", key)
    }

    #[test]
    fn read_env_key_follows_dotenv_quoting_and_comments() {
        for (content, expected) in [
            ("K=\"a#b\"\n", "a#b"),
            ("K='a#b c'\n", "a#b c"),
            ("K=\"quoted\" # note\n", "quoted"),
            ("K='single' # note\n", "single"),
            ("K=bare # note\n", "bare"),
            ("K=pa#ss\n", "pa#ss"),
            ("K=value   \n", "value"),
            ("K=\"value\"\r\n", "value"),
            ("K=bare\r\nL=2\r\n", "bare"),
            ("export\tK=exported\n", "exported"),
            ("  export K = spaced\n", "spaced"),
            ("# K=commented\nK=real\n", "real"),
        ] {
            assert_eq!(
                read_all(content, "K").as_deref(),
                Some(expected),
                "{content:?}"
            );
        }
        assert_eq!(read_all("KEY=1\nOTHER_K=2\n", "K"), None);
    }

    fn replaced(content: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), content).unwrap();
        let FileAction::Write { content, .. } =
            plan_env_replace(dir.path(), ".env", "REDIS_URL", "redis://new:1").unwrap()
        else {
            panic!("expected a write");
        };
        content
    }

    #[test]
    fn env_replace_changes_only_the_keys_line() {
        for (before, after) in [
            (
                "A=1\n\nREDIS_URL=redis://old\nB=2\n",
                "A=1\n\nREDIS_URL=\"redis://new:1\"\nB=2\n",
            ),
            (
                "A=1\r\n\r\nREDIS_URL=redis://old\r\nB=2\r\n",
                "A=1\r\n\r\nREDIS_URL=\"redis://new:1\"\r\nB=2\r\n",
            ),
            (
                "A=1\n  export REDIS_URL=\"redis://old\"\nB=2",
                "A=1\n  export REDIS_URL=\"redis://new:1\"\nB=2",
            ),
            (
                "REDIS_URL=redis://old\nREDIS_URL=redis://second\n",
                "REDIS_URL=\"redis://new:1\"\nREDIS_URL=redis://second\n",
            ),
        ] {
            assert_eq!(replaced(before), after, "{before:?}");
        }
    }

    #[test]
    fn appends_keep_the_files_line_ending() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1\r\n").unwrap();
        let FileAction::Write { content, .. } =
            plan_env_set(dir.path(), ".env", "REDIS_URL", "redis://h:1").unwrap()
        else {
            panic!("expected a write");
        };
        assert_eq!(
            content,
            "A=1\r\n\r\n# Added by redisctl init\r\nREDIS_URL=\"redis://h:1\"\r\n"
        );
        let entries = [("LANGCACHE_URL".to_string(), "https://l".to_string())];
        let (FileAction::Write { content, .. }, _) =
            plan_env_set_block(dir.path(), ".env", None, &entries).unwrap()
        else {
            panic!("expected a write");
        };
        assert_eq!(
            content,
            "A=1\r\n\r\n# Added by redisctl init\r\nLANGCACHE_URL=\"https://l\"\r\n"
        );
    }

    #[test]
    fn a_block_fills_a_placeholder_in_place_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let before = "A=1\r\n\r\nexport LANGCACHE_API_KEY=\"<paste-from-redis-cloud>\"\r\nB=2\r\n";
        fs::write(dir.path().join(".env"), before).unwrap();
        let entries = [("LANGCACHE_API_KEY".to_string(), "S3cretKey".to_string())];
        let (FileAction::Write { content, note, .. }, _) =
            plan_env_set_block(dir.path(), ".env", None, &entries).unwrap()
        else {
            panic!("expected a write");
        };
        assert_eq!(
            content,
            "A=1\r\n\r\nexport LANGCACHE_API_KEY=\"S3cretKey\"\r\nB=2\r\n"
        );
        assert_eq!(note, "LANGCACHE_API_KEY filled in");
    }
}

#[cfg(all(test, unix))]
mod atomic_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn init_replaces_existing_env_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "OTHER_SECRET=keep\nREDIS_URL=old\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let original = std::fs::File::open(&path).unwrap();
        let content = "OTHER_SECRET=keep\nREDIS_URL=new\n";
        FileAction::Write {
            rel: ".env".into(),
            content: content.into(),
            status: Status::Updated,
            note: String::new(),
        }
        .perform(dir.path())
        .unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_ne!(original.metadata().unwrap().ino(), metadata.ino());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }
}
