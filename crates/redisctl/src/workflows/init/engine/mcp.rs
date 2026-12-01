//! MCP registration per agent. Generated configs contain only launch commands.

use std::path::Path;

use serde_json::Value;

use crate::workflows::init::engine::InitError;
use crate::workflows::init::engine::change::{Change, Status};
use crate::workflows::init::engine::docker::daemon_available;
use crate::workflows::init::engine::env::{FileAction, read_for_planning};
use crate::workflows::init::engine::launcher::{self, LaunchTarget};
use crate::workflows::init::engine::project::Agent;
use crate::workflows::init::engine::util::has_bin;

mod legacy;

/// How the launcher runs the server: uvx when available, a Docker bridge otherwise.
/// With neither, the config is still written for uvx and the caller shows a note.
enum Runner {
    Uvx,
    Docker,
    UvxMissing,
}

fn server_entry(runner: &Runner) -> serde_json::Value {
    match runner {
        Runner::Docker => LaunchTarget::RedisDocker,
        Runner::Uvx | Runner::UvxMissing => LaunchTarget::RedisUvx,
    }
    .entry()
}

/// A config write or a report about entries in an agent's config.
#[derive(Debug)]
pub(crate) enum McpAction {
    File(FileAction),
    Report(Change),
}

impl McpAction {
    pub(crate) fn preview(&self) -> Change {
        match self {
            McpAction::File(action) => action.preview(),
            McpAction::Report(change) => change.clone(),
        }
    }

    pub(crate) fn perform(&self, cwd: &Path) -> Result<Change, InitError> {
        match self {
            McpAction::File(action) => action.perform(cwd),
            McpAction::Report(change) => Ok(change.clone()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct McpPlan {
    pub(crate) actions: Vec<McpAction>,
    pub(crate) uvx_missing: bool,
    pub(crate) launcher_missing: bool,
    pub(crate) redis_agents: Vec<Agent>,
}

/// The control-plane server: credentials stay in the redisctl profile, so the
/// committed config carries only the launch command.
fn control_plane_entry(cloud: &crate::workflows::init::engine::CloudFacts) -> serde_json::Value {
    let args: Vec<String> = match &cloud.profile {
        Some(profile) => vec!["--profile".into(), profile.clone()],
        None => vec![],
    };
    serde_json::json!({ "command": "redisctl-mcp", "args": args })
}

/// What decides which servers get registered; probing stays with the caller so
/// this module never runs anything.
pub(crate) struct McpInputs<'a> {
    /// A database exists, so the data-plane `redis` server applies.
    pub(crate) database: bool,
    pub(crate) cloud: Option<(&'a crate::workflows::init::engine::CloudFacts, bool)>,
    /// `Some(npx_available)` when a Context Retriever product is wired.
    pub(crate) context_retriever: Option<bool>,
}

pub(crate) fn plan_mcp(
    cwd: &Path,
    agents: &[Agent],
    inputs: McpInputs<'_>,
) -> Result<McpPlan, InitError> {
    let mut servers = Vec::new();
    let mut uvx_missing = false;
    if inputs.database {
        let runner = if launcher::runner("uvx").is_ok() {
            Runner::Uvx
        } else if launcher::runner("docker").is_ok_and(daemon_available) {
            Runner::Docker
        } else {
            Runner::UvxMissing
        };
        uvx_missing = matches!(runner, Runner::UvxMissing);
        servers.push((
            "redis",
            server_entry(&runner),
            "redis: reads REDIS_URL from .env at launch".to_string(),
        ));
    }
    if let Some((cloud, true)) = inputs.cloud {
        servers.push((
            "redisctl",
            control_plane_entry(cloud),
            "redisctl: control plane, credentials stay in the redisctl profile".to_string(),
        ));
    }
    if inputs.context_retriever == Some(true) {
        servers.push((
            "context-retriever",
            LaunchTarget::ContextRetriever.entry(),
            "context-retriever: reads the MCP URL and scoped agent key from .env at launch"
                .to_string(),
        ));
    }
    let mut actions = Vec::new();
    let mut redis_agents = Vec::new();
    let mut needs_launcher = false;
    // No servers means no config files at all - a products-only run without an MCP
    // product writes nothing here.
    if !servers.is_empty() {
        for agent in agents {
            let registration = match agent {
                Agent::Claude => upsert(cwd, ".mcp.json", "mcpServers", &servers, false)?,
                Agent::Cursor => upsert(cwd, ".cursor/mcp.json", "mcpServers", &servers, false)?,
                Agent::Vscode => upsert(cwd, ".vscode/mcp.json", "servers", &servers, true)?,
                Agent::Codex => {
                    actions.push(McpAction::Report(Change::new(
                        "mcp (codex)",
                        Status::Skipped,
                        "codex MCP config is user-scoped (~/.codex/config.toml); the skills cover it",
                    )));
                    continue;
                }
            };
            if registration.redis {
                redis_agents.push(*agent);
            }
            needs_launcher |= registration.redis || registration.context_retriever;
            actions.extend(registration.actions);
        }
    }
    if let Some((_, false)) = inputs.cloud {
        actions.push(McpAction::Report(Change::new(
            "mcp (redisctl)",
            Status::Skipped,
            "redisctl-mcp not on PATH (cargo install redisctl-mcp) - the CLI still works",
        )));
    }
    if inputs.context_retriever == Some(false) {
        actions.push(McpAction::Report(Change::new(
            "mcp (context-retriever)",
            Status::Skipped,
            "npx is required for the remote MCP bridge; ctxctl remains available",
        )));
    }
    Ok(McpPlan {
        actions,
        uvx_missing: uvx_missing && !redis_agents.is_empty(),
        launcher_missing: needs_launcher && !has_bin("redisctl"),
        redis_agents,
    })
}

#[derive(Default)]
struct Registration {
    actions: Vec<McpAction>,
    redis: bool,
    context_retriever: bool,
}

fn kept_invalid(rel: &str) -> Registration {
    let mut registration = Registration::default();
    registration.actions.push(McpAction::Report(Change::new(
        rel,
        Status::Kept,
        "existing file is not valid JSON; left untouched",
    )));
    registration
}

fn with_stdio(mut entry: Value, stdio: bool) -> Value {
    if stdio {
        entry["type"] = "stdio".into();
    }
    entry
}

fn is_generated(name: &str, entry: &Value, stdio: bool) -> bool {
    let Some(fields) = entry.as_object() else {
        return false;
    };
    if fields.len() != 2 + usize::from(stdio) || (stdio && entry["type"] != "stdio") {
        return false;
    }
    match (name, entry["command"].as_str()) {
        ("redisctl", Some("redisctl-mcp")) => {
            // Init emitted either no flags or just an explicit profile selector.
            entry["args"]
                .as_array()
                .is_some_and(|args| match args.as_slice() {
                    [] => true,
                    [flag, profile] => {
                        flag == "--profile"
                            && profile.as_str().is_some_and(|name| {
                                !name.trim().is_empty() && !name.starts_with('-')
                            })
                    }
                    _ => false,
                })
        }
        ("redis", Some("redisctl")) => [LaunchTarget::RedisUvx, LaunchTarget::RedisDocker]
            .iter()
            .any(|target| *entry == with_stdio(target.entry(), stdio)),
        ("context-retriever", Some("redisctl")) => {
            *entry == with_stdio(LaunchTarget::ContextRetriever.entry(), stdio)
        }
        (_, Some("sh")) => legacy::entries(name)
            .into_iter()
            .any(|legacy| *entry == with_stdio(legacy, stdio)),
        _ => false,
    }
}

fn upsert(
    cwd: &Path,
    rel: &str,
    top_key: &str,
    servers: &[(&str, Value, String)],
    stdio: bool,
) -> Result<Registration, InitError> {
    let existing = read_for_planning(cwd, rel)?;
    let mut cfg = match &existing {
        None => serde_json::json!({}),
        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(value) => value,
            Err(_) => return Ok(kept_invalid(rel)),
        },
    };
    let Some(root) = cfg.as_object_mut() else {
        return Ok(kept_invalid(rel));
    };
    let entries = root.entry(top_key).or_insert_with(|| serde_json::json!({}));
    let Some(map) = entries.as_object_mut() else {
        return Ok(kept_invalid(rel));
    };
    let mut registration = Registration::default();
    let mut notes = Vec::new();
    let mut kept = Vec::new();
    for (name, entry, fresh_note) in servers {
        let server = with_stdio(entry.clone(), stdio);
        match map.get_mut(*name) {
            Some(previous) if *previous == server => {}
            Some(previous) if is_generated(name, previous, stdio) => {
                notes.push(format!("replaced existing {name} server"));
                previous["command"].clone_from(&server["command"]);
                previous["args"].clone_from(&server["args"]);
            }
            Some(_) => {
                kept.push(*name);
                continue;
            }
            None => {
                notes.push(fresh_note.clone());
                map.insert((*name).to_string(), server);
            }
        }
        registration.redis |= *name == "redis";
        registration.context_retriever |= *name == "context-retriever";
    }
    if !kept.is_empty() {
        let subject = if notes.is_empty() {
            rel.to_string()
        } else {
            format!("{rel} (existing servers)")
        };
        registration.actions.push(McpAction::Report(Change::new(
            subject,
            Status::Kept,
            format!("custom MCP entries left untouched ({})", kept.join(", ")),
        )));
    }
    if notes.is_empty() {
        if kept.is_empty() {
            registration
                .actions
                .push(McpAction::Report(Change::new(rel, Status::Unchanged, "")));
        }
        return Ok(registration);
    }
    let note = notes.join("; ");
    let status = if existing.is_some() {
        Status::Updated
    } else {
        Status::Created
    };
    let content = format!(
        "{}\n",
        serde_json::to_string_pretty(&cfg).map_err(|e| InitError::WriteFailed {
            rel: rel.to_string(),
            message: e.to_string(),
        })?
    );
    registration
        .actions
        .push(McpAction::File(FileAction::Write {
            rel: rel.to_string(),
            content,
            status,
            note,
        }));
    Ok(registration)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_for(dir: &Path, agents: &[Agent]) -> McpPlan {
        plan_mcp(
            dir,
            agents,
            McpInputs {
                database: true,
                cloud: None,
                context_retriever: None,
            },
        )
        .unwrap()
    }

    fn cloud_facts(profile: Option<&str>) -> crate::workflows::init::engine::CloudFacts {
        crate::workflows::init::engine::CloudFacts {
            name: "cloud-db".to_string(),
            subscription_id: "1".to_string(),
            database_id: "9".to_string(),
            tier: crate::workflows::init::engine::CloudTier::Essentials,
            profile: profile.map(str::to_string),
            created: false,
        }
    }

    #[test]
    fn cloud_registers_the_control_plane_server_alongside_redis() {
        let dir = tempfile::tempdir().unwrap();
        let cloud = cloud_facts(Some("qa"));
        let plan = plan_mcp(
            dir.path(),
            &[Agent::Claude, Agent::Vscode],
            McpInputs {
                database: true,
                cloud: Some((&cloud, true)),
                context_retriever: None,
            },
        )
        .unwrap();
        apply_all(dir.path(), &plan);

        let claude: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(claude["mcpServers"]["redisctl"]["command"], "redisctl-mcp");
        assert_eq!(claude["mcpServers"]["redisctl"]["args"][1], "qa");
        assert!(claude["mcpServers"]["redis"].is_object());
        // Credentials stay in the redisctl profile; the committed file has none.
        let raw = std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap();
        assert!(
            !raw.contains("api-key") && !raw.contains("api_secret"),
            "{raw}"
        );

        let vscode: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(".vscode/mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(vscode["servers"]["redisctl"]["type"], "stdio");
    }

    #[test]
    fn cloud_without_the_mcp_binary_reports_a_skip() {
        let dir = tempfile::tempdir().unwrap();
        let cloud = cloud_facts(None);
        let plan = plan_mcp(
            dir.path(),
            &[Agent::Claude],
            McpInputs {
                database: true,
                cloud: Some((&cloud, false)),
                context_retriever: None,
            },
        )
        .unwrap();
        let last = plan.actions.last().unwrap().preview();
        assert_eq!(last.status, Status::Skipped);
        assert_eq!(last.subject, "mcp (redisctl)");
        assert!(
            last.note.contains("cargo install redisctl-mcp"),
            "{}",
            last.note
        );
        // And the data-plane entry alone lands in the config.
        apply_all(dir.path(), &plan);
        let raw = std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap();
        assert!(!raw.contains("redisctl-mcp"), "{raw}");
    }

    fn apply_all(dir: &Path, plan: &McpPlan) -> Vec<Change> {
        plan.actions
            .iter()
            .map(|a| a.perform(dir).unwrap())
            .collect()
    }

    #[test]
    fn registers_per_agent_with_the_right_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(
            dir.path(),
            &[Agent::Claude, Agent::Cursor, Agent::Vscode, Agent::Codex],
        );
        let changes = apply_all(dir.path(), &plan);
        assert_eq!(changes[0].subject, ".mcp.json");
        assert_eq!(changes[1].subject, ".cursor/mcp.json");
        assert_eq!(changes[2].subject, ".vscode/mcp.json");
        assert_eq!(changes[3].status, Status::Skipped);

        let claude: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap())
                .unwrap();
        let redis = &claude["mcpServers"]["redis"];
        assert_eq!(redis["command"], "redisctl");
        assert_eq!(redis["args"][0], "__mcp-launch");
        assert!(matches!(
            redis["args"][1].as_str(),
            Some("redis-uvx" | "redis-docker")
        ));

        let vscode: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(".vscode/mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(vscode["servers"]["redis"]["type"], "stdio");
    }

    #[test]
    fn rerun_is_unchanged_and_foreign_servers_survive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"mine":{"command":"custom"}}}"#,
        )
        .unwrap();
        let plan = plan_for(dir.path(), &[Agent::Claude]);
        apply_all(dir.path(), &plan);
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["mcpServers"]["mine"]["command"], "custom");
        assert!(cfg["mcpServers"]["redis"].is_object());

        let rerun = plan_for(dir.path(), &[Agent::Claude]);
        assert_eq!(rerun.actions[0].preview().status, Status::Unchanged);
    }

    #[test]
    fn custom_servers_at_managed_names_are_kept_without_disclosing_details() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".mcp.json");
        let original = r#"{"mcpServers":{
            "redis":{"command":"uvx","args":["--from","redis-mcp-server==0.5.1","redis-mcp-server","--url","redis://u:fixture-password@h:1"]},
            "redisctl":{"command":"redisctl-mcp","args":["--profile","custom-profile","--tools","custom-tools"]},
            "context-retriever":{"command":"redisctl","args":["__mcp-launch","context-retriever"],"env":{"KEY":"fixture-key"}}
        }}"#;
        std::fs::write(&file, original).unwrap();
        let cloud = cloud_facts(Some("qa"));
        let plan = plan_mcp(
            dir.path(),
            &[Agent::Claude],
            McpInputs {
                database: true,
                cloud: Some((&cloud, true)),
                context_retriever: Some(true),
            },
        )
        .unwrap();
        assert!(plan.redis_agents.is_empty());
        assert!(!plan.launcher_missing && !plan.uvx_missing);
        for change in [
            plan.actions[0].preview(),
            apply_all(dir.path(), &plan).remove(0),
        ] {
            assert_eq!(change.status, Status::Kept);
            assert_eq!(change.subject, ".mcp.json");
            assert_eq!(
                change.note,
                "custom MCP entries left untouched (redis, redisctl, context-retriever)"
            );
        }
        assert_eq!(std::fs::read_to_string(file).unwrap(), original);
    }

    #[test]
    fn known_shell_forms_migrate_but_near_matches_are_kept() {
        for (name, target) in [
            ("redis", LaunchTarget::RedisUvx),
            ("context-retriever", LaunchTarget::ContextRetriever),
        ] {
            for legacy in legacy::entries(name) {
                for stdio in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let file = dir.path().join("mcp.json");
                    let old = with_stdio(legacy.clone(), stdio);
                    let mut custom = old.clone();
                    custom["args"][1] =
                        format!("{} --custom", old["args"][1].as_str().unwrap()).into();
                    for (entry, expected) in
                        [(old, Status::Updated), (custom.clone(), Status::Kept)]
                    {
                        let mut cfg = serde_json::json!({"servers": {}});
                        cfg["servers"][name] = entry;
                        std::fs::write(&file, cfg.to_string()).unwrap();
                        let servers = [(name, target.entry(), String::new())];
                        let registration =
                            upsert(dir.path(), "mcp.json", "servers", &servers, stdio).unwrap();
                        let change = registration.actions[0].perform(dir.path()).unwrap();
                        assert_eq!(change.status, expected);
                        let written: Value =
                            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
                        let expected_entry = if expected == Status::Updated {
                            with_stdio(target.entry(), stdio)
                        } else {
                            custom.clone()
                        };
                        assert_eq!(written["servers"][name], expected_entry);
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_updates_keep_custom_entries_and_migrate_generated_profile_and_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mcp.json");
        let cfg = serde_json::json!({
            "zeta": true,
            "servers": {
                "first": {"command":"foreign"},
                "redis": {"type":"stdio", "args":["__mcp-launch", "redis-docker"], "command":"redisctl"},
                "redisctl": {"command":"redisctl-mcp", "args":["--profile", "old"], "type":"stdio"},
                "context-retriever": {
                    "command":"redisctl", "args":["__mcp-launch", "context-retriever"],
                    "type":"stdio", "cwd":"fixture-override"
                },
                "last": {"command":"foreign"}
            },
            "alpha": false
        });
        std::fs::write(&file, cfg.to_string()).unwrap();
        let servers = [
            ("redis", LaunchTarget::RedisUvx.entry(), String::new()),
            (
                "redisctl",
                control_plane_entry(&cloud_facts(None)),
                String::new(),
            ),
            (
                "context-retriever",
                LaunchTarget::ContextRetriever.entry(),
                String::new(),
            ),
        ];
        let run = || {
            upsert(dir.path(), "mcp.json", "servers", &servers, true)
                .unwrap()
                .actions
                .iter()
                .map(|action| action.perform(dir.path()).unwrap().status)
                .collect::<Vec<_>>()
        };
        assert_eq!(run(), [Status::Kept, Status::Updated]);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut expected = cfg;
        for (name, entry, _) in &servers[..2] {
            expected["servers"][*name]["command"] = entry["command"].clone();
            expected["servers"][*name]["args"] = entry["args"].clone();
        }
        assert_eq!(written.to_string(), expected.to_string());
        assert_eq!(run(), [Status::Kept]);

        // A missing managed entry can also be initialized alongside a kept one.
        expected["servers"]
            .as_object_mut()
            .unwrap()
            .shift_remove("redis");
        std::fs::write(&file, expected.to_string()).unwrap();
        assert_eq!(run(), [Status::Kept, Status::Updated]);
        expected["servers"]["redis"] = with_stdio(LaunchTarget::RedisUvx.entry(), true);
        let written: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(written.to_string(), expected.to_string());
    }

    #[test]
    fn invalid_json_is_kept_untouched() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".mcp.json"), "{not json").unwrap();
        let plan = plan_for(dir.path(), &[Agent::Claude]);
        let change = plan.actions[0].preview();
        assert_eq!(change.status, Status::Kept);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".mcp.json")).unwrap(),
            "{not json"
        );
    }
}
