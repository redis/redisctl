//! MCP registration per agent. Generated configs contain only launch commands.

use std::path::Path;

use crate::workflows::init::engine::InitError;
use crate::workflows::init::engine::change::{Change, Status};
use crate::workflows::init::engine::docker::daemon_available;
use crate::workflows::init::engine::env::{FileAction, read_for_planning};
use crate::workflows::init::engine::launcher::{self, LaunchTarget};
use crate::workflows::init::engine::project::Agent;
use crate::workflows::init::engine::util::has_bin;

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

/// One agent's registration, decided at plan time.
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
    let mut registered_agents = Vec::new();
    // No servers means no config files at all - a products-only run without an MCP
    // product writes nothing here.
    if !servers.is_empty() {
        for agent in agents {
            let action = match agent {
                Agent::Claude => upsert(cwd, ".mcp.json", "mcpServers", &servers, false)?,
                Agent::Cursor => upsert(cwd, ".cursor/mcp.json", "mcpServers", &servers, false)?,
                Agent::Vscode => upsert(cwd, ".vscode/mcp.json", "servers", &servers, true)?,
                Agent::Codex => McpAction::Report(Change::new(
                    "mcp (codex)",
                    Status::Skipped,
                    "codex MCP config is user-scoped (~/.codex/config.toml); the skills cover it",
                )),
            };
            if !matches!(
                &action,
                McpAction::Report(Change {
                    status: Status::Kept | Status::Skipped,
                    ..
                })
            ) {
                registered_agents.push(*agent);
            }
            actions.push(action);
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
    let has_registration = !registered_agents.is_empty();
    Ok(McpPlan {
        actions,
        uvx_missing: uvx_missing && has_registration,
        launcher_missing: has_registration
            && (inputs.database || inputs.context_retriever == Some(true))
            && !has_bin("redisctl"),
        redis_agents: if inputs.database {
            registered_agents
        } else {
            Vec::new()
        },
    })
}

fn kept_invalid(rel: &str) -> McpAction {
    McpAction::Report(Change::new(
        rel,
        Status::Kept,
        "existing file is not valid JSON; left untouched",
    ))
}

fn upsert(
    cwd: &Path,
    rel: &str,
    top_key: &str,
    servers: &[(&str, serde_json::Value, String)],
    stdio: bool,
) -> Result<McpAction, InitError> {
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
    let mut notes = Vec::new();
    for (name, entry, fresh_note) in servers {
        let mut server = entry.clone();
        if stdio {
            server["type"] = "stdio".into();
        }
        match map.get(*name) {
            Some(previous) if *previous == server => {}
            Some(_) => {
                notes.push(format!("replaced existing {name} server"));
                map.insert((*name).to_string(), server);
            }
            None => {
                notes.push(fresh_note.clone());
                map.insert((*name).to_string(), server);
            }
        }
    }
    if notes.is_empty() {
        return Ok(McpAction::Report(Change::new(rel, Status::Unchanged, "")));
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
    Ok(McpAction::File(FileAction::Write {
        rel: rel.to_string(),
        content,
        status,
        note,
    }))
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
    fn a_different_existing_redis_server_is_replaced_without_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"redis":{"command":"redis-mcp","args":["--url","redis://default:s3cret@h:1"]}}}"#,
        )
        .unwrap();
        let plan = plan_for(dir.path(), &[Agent::Claude]);
        let change = plan.actions[0].preview();
        assert_eq!(change.status, Status::Updated);
        assert!(change.note.contains("replaced existing redis server"));
        assert_eq!(change.note, "replaced existing redis server");
        assert!(!change.note.contains("s3cret"));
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
