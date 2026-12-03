//! Error types for redisctl
//!
//! Defines structured error types using thiserror for better error handling and user experience.

use colored::Colorize;
use thiserror::Error;

/// Cargo-style diagnostic formatter for CLI errors.
///
/// Produces structured output like:
/// ```text
/// error: cannot determine platform for 'database'
///   You have both cloud and enterprise profiles.
///
///   tip: be explicit about the platform:
///       redisctl cloud database list
///       redisctl enterprise database list
/// ```
pub struct CliDiagnostic {
    message: String,
    detail: Option<String>,
    tips: Vec<(String, Vec<String>)>,
}

impl CliDiagnostic {
    /// Start a new error diagnostic with the given message.
    pub fn error(message: &str) -> Self {
        Self {
            message: message.to_string(),
            detail: None,
            tips: Vec::new(),
        }
    }

    /// Add a detail line below the error message.
    pub fn detail(mut self, text: &str) -> Self {
        self.detail = Some(text.to_string());
        self
    }

    /// Add a tip with optional example commands.
    pub fn tip(mut self, description: &str, commands: &[&str]) -> Self {
        self.tips.push((
            description.to_string(),
            commands.iter().map(|s| s.to_string()).collect(),
        ));
        self
    }

    /// Print the diagnostic to stderr with colored formatting.
    pub fn print(&self) {
        eprint!("{}{}", "error".red().bold(), ": ".bold());
        eprintln!("{}", self.message);

        if let Some(detail) = &self.detail {
            eprintln!("  {}", detail);
        }

        for (description, commands) in &self.tips {
            eprintln!();
            eprint!("  {}{}", "tip".yellow().bold(), ": ".bold());
            eprintln!("{}", description);
            for cmd in commands {
                eprintln!("      {}", cmd);
            }
        }
    }
}

/// Process exit codes, so a script can branch on the kind of failure rather
/// than on the text of the message.
///
/// `USAGE` is 2 to match clap, which already exits 2 when argument parsing
/// fails: both mean the invocation itself was wrong. `GENERIC` stays 1 so
/// anything not yet classified keeps the previous behavior.
pub mod exit_code {
    /// An error with no more specific classification.
    pub const GENERIC: i32 = 1;
    /// The command was invoked incorrectly.
    pub const USAGE: i32 = 2;
    /// Local configuration or profile problem.
    pub const CONFIG: i32 = 3;
    /// Credentials were rejected by the server.
    pub const AUTH: i32 = 4;
    /// The requested resource does not exist.
    pub const NOT_FOUND: i32 = 5;
    /// Input was well-formed but not valid.
    pub const VALIDATION: i32 = 6;
    /// The request conflicts with the current server state.
    pub const CONFLICT: i32 = 7;
    /// The server failed to service an otherwise valid request.
    pub const UPSTREAM: i32 = 8;
    /// The server is rate limiting; retry later.
    pub const RATE_LIMITED: i32 = 9;
    /// The server could not be reached.
    pub const NETWORK: i32 = 10;
    /// The operation did not complete in time.
    pub const TIMEOUT: i32 = 11;
    /// The operation was not confirmed, so nothing was done.
    pub const CANCELLED: i32 = 12;
}

/// Main error type for the redisctl application
#[derive(Error, Debug)]
pub enum RedisCtlError {
    #[error("Configuration error: {0}")]
    Configuration(String),

    #[error("{0}")]
    Other(String),

    #[error("Profile '{name}' not found")]
    ProfileNotFound { name: String },

    #[error("Profile '{name}' is type '{actual_type}' but command requires '{expected_type}'")]
    ProfileTypeMismatch {
        name: String,
        actual_type: String,
        expected_type: String,
        available_profiles: Vec<String>,
    },

    #[error("No {deployment_type} profiles configured. {suggestion}")]
    NoProfileConfigured {
        deployment_type: String,
        suggestion: String,
    },

    #[error("Missing credentials for profile '{name}': {missing_fields}")]
    MissingCredentials {
        name: String,
        missing_fields: String,
    },

    #[error("Authentication failed for profile '{profile_name}': {message}")]
    AuthenticationFailed {
        message: String,
        profile_name: String,
    },

    #[error("API error: {message}")]
    ApiError { message: String },

    /// HTTP response error. Enterprise's generic 5xx variant has no exact status.
    #[error("API error: {message}")]
    HttpApiError {
        status: Option<u16>,
        message: String,
    },

    #[error("Invalid input: {message}")]
    InvalidInput { message: String },

    #[error("Cancelled at the confirmation prompt: {prompt}")]
    Cancelled { prompt: String },

    #[error("Cancelled overwrite of existing file '{path}'")]
    OverwriteCancelled { path: String },

    #[error("Command not supported for deployment type '{deployment_type}'")]
    UnsupportedDeploymentType { deployment_type: String },
    #[error("File error for '{path}': {message}")]
    FileError { path: String, message: String },

    #[error("Connection error: {message}")]
    ConnectionError { message: String },

    #[error("Timeout: {message}")]
    Timeout { message: String },

    #[error("Output formatting error: {message}")]
    OutputError { message: String },

    /// A `redisctl init` failure. The message names its own remedy, so no generic
    /// tips apply.
    #[error("{message}")]
    Init {
        code: &'static str,
        exit_code: i32,
        message: String,
    },

    /// Agent-native surface error carrying a stable code + exit code (see
    /// [`crate::structured_error`]). Handled specially in `main` (JSON envelope to stdout,
    /// mapped exit code) rather than the generic 0/1 path.
    #[error("{0}")]
    Structured(Box<crate::structured_error::StructuredError>),
}

/// Result type for redisctl operations
pub type Result<T> = std::result::Result<T, RedisCtlError>;

impl From<crate::workflows::init::engine::InitError> for RedisCtlError {
    fn from(err: crate::workflows::init::engine::InitError) -> Self {
        use crate::workflows::init::engine::InitError;
        let (code, exit_code) = match &err {
            InitError::NoUrlInInput
            | InitError::InvalidEnvValue { .. }
            | InitError::ProductIncomplete { .. }
            | InitError::InsecureProductEndpoint { .. }
            | InitError::DuplicateEnvKey { .. }
            | InitError::NothingToComplete => ("invalid_input", exit_code::VALIDATION),
            InitError::NotReady { .. } => ("connection_error", exit_code::NETWORK),
            InitError::UnreadableFile { .. } | InitError::WriteFailed { .. } => {
                ("file_error", exit_code::GENERIC)
            }
            InitError::DockerUnavailable
            | InitError::DockerCommand { .. }
            | InitError::NoFreePort => ("error", exit_code::GENERIC),
        };
        RedisCtlError::init(code, exit_code, err.to_string())
    }
}

impl RedisCtlError {
    pub(crate) fn init(code: &'static str, exit_code: i32, message: impl Into<String>) -> Self {
        RedisCtlError::Init {
            code,
            exit_code,
            message: message.into(),
        }
    }

    /// Get helpful suggestions for resolving this error
    pub fn suggestions(&self) -> Vec<String> {
        match self {
            RedisCtlError::ProfileNotFound { name } => vec![
                "List available profiles: redisctl profile list".to_string(),
                format!("Create profile '{}': redisctl profile set {}", name, name),
                "Check profile name spelling".to_string(),
            ],
            RedisCtlError::NoProfileConfigured {
                deployment_type, ..
            } => vec![
                "Run the setup wizard: redisctl profile init".to_string(),
                format!(
                    "Or create manually: redisctl profile set <name> --type {deployment_type} ..."
                ),
                "View profile help: redisctl profile set --help".to_string(),
            ],
            RedisCtlError::MissingCredentials { name, .. } => vec![
                format!(
                    "Update the profile: redisctl profile set {} --type <type> ...",
                    name
                ),
                format!("Check current values: redisctl profile show {}", name),
                "If using environment variables, check they are exported in your shell".to_string(),
            ],
            RedisCtlError::AuthenticationFailed { profile_name, .. } => {
                let mut suggestions = vec![format!(
                    "Check credentials: redisctl profile show {}",
                    profile_name,
                )];
                suggestions.push(format!(
                    "Refresh credentials: redisctl profile set {} --type <type> ... (preserves other settings)",
                    profile_name,
                ));
                suggestions
                    .push("Test connectivity: redisctl profile validate --connect".to_string());
                suggestions
            }
            RedisCtlError::ConnectionError { message }
                if message.contains("certificate")
                    || message.contains("SSL")
                    || message.contains("tls") =>
            {
                vec![
                    "For self-signed certificates, recreate profile with --insecure".to_string(),
                    "Or provide a CA cert: --ca-cert /path/to/ca.pem".to_string(),
                    "Verify the URL uses the correct port (9443 for Enterprise admin)".to_string(),
                ]
            }
            RedisCtlError::ConnectionError { message }
                if message.contains("Connection refused") =>
            {
                vec![
                    "The server is not accepting connections on this address/port".to_string(),
                    "Verify the URL: redisctl profile show <profile>".to_string(),
                    "Check that the server is running and the port is correct".to_string(),
                ]
            }
            RedisCtlError::ConnectionError { message } if message.contains("timed out") => vec![
                "The server did not respond in time".to_string(),
                "Check network connectivity and firewall rules".to_string(),
                "Verify the URL: redisctl profile show <profile>".to_string(),
            ],
            RedisCtlError::ConnectionError { .. } => vec![
                "Check network connectivity to the server".to_string(),
                "Verify the URL: redisctl profile show <profile>".to_string(),
                "Test connectivity: redisctl profile validate --connect".to_string(),
            ],
            RedisCtlError::ApiError { .. } | RedisCtlError::HttpApiError { .. }
                if self.exit_code() == exit_code::NOT_FOUND =>
            {
                vec![
                    "Verify the resource ID is correct".to_string(),
                    "List available resources to find the correct ID".to_string(),
                    "Check that you're using the correct profile".to_string(),
                ]
            }
            RedisCtlError::ProfileTypeMismatch {
                expected_type,
                available_profiles,
                ..
            } => {
                let mut suggestions = Vec::new();
                if available_profiles.is_empty() {
                    suggestions.push(format!(
                        "No {} profiles found. Create one with: redisctl profile set <name> --type {}",
                        expected_type, expected_type
                    ));
                } else {
                    suggestions.push(format!(
                        "Available {} profiles: {}",
                        expected_type,
                        available_profiles.join(", ")
                    ));
                    suggestions.push(format!(
                        "Use one with: redisctl --profile {} <command>",
                        available_profiles[0]
                    ));
                }
                suggestions.push("List all profiles: redisctl profile list".to_string());
                suggestions
            }
            RedisCtlError::UnsupportedDeploymentType { .. } => vec![
                "Check the command documentation: redisctl <command> --help".to_string(),
                "Use the appropriate command for your deployment type".to_string(),
            ],
            RedisCtlError::InvalidInput { .. } => vec![
                "Check the command syntax: redisctl <command> --help".to_string(),
                "Verify input file format is correct (JSON/YAML)".to_string(),
            ],
            RedisCtlError::FileError { path, .. } => vec![
                format!("Check that file exists: {}", path),
                "Verify file permissions are correct".to_string(),
                "Ensure file path is correct (use absolute path if needed)".to_string(),
            ],
            // The init wizard has no --force; the wizard itself decides which
            // prompts are its own, so destructive confirmations keep their tip.
            RedisCtlError::Cancelled { prompt }
                if crate::workflows::init::wizard::is_wizard_prompt(prompt) =>
            {
                vec![
                    "Re-run with --defaults to take the defaults without prompts".to_string(),
                    "Flags answer questions up front: --url or --cloud, --agent, --skills-global or --no-skills, --install-cli or --no-install-cli"
                        .to_string(),
                ]
            }
            RedisCtlError::Cancelled { .. } => vec![
                "Re-run with --force to skip the confirmation prompt".to_string(),
                "Confirmation prompts require an interactive terminal".to_string(),
                "A declined or unanswerable prompt is a failure, not a no-op".to_string(),
            ],
            RedisCtlError::OverwriteCancelled { .. } => vec![
                "Choose a different output file with --file".to_string(),
                "Re-run with --force to skip only overwrite confirmation, or --skip-checks to skip all pre-flight checks".to_string(),
                "Overwrite confirmation requires an interactive terminal and human-readable output"
                    .to_string(),
            ],
            RedisCtlError::Configuration(_) => vec![
                "Check the profile: redisctl profile show <name>".to_string(),
                "Verify the config file syntax and required fields".to_string(),
            ],
            _ => vec![],
        }
    }

    /// Print a cargo-style diagnostic to stderr using colored formatting.
    /// A stable, machine-readable error code for the -o json/yaml envelope.
    /// Exhaustive on purpose: a new variant must declare its code.
    pub fn code(&self) -> &'static str {
        match self {
            RedisCtlError::Configuration(_) => "configuration",
            RedisCtlError::Other(_) => "error",
            RedisCtlError::ProfileNotFound { .. } => "profile_not_found",
            RedisCtlError::ProfileTypeMismatch { .. } => "profile_type_mismatch",
            RedisCtlError::NoProfileConfigured { .. } => "no_profile_configured",
            RedisCtlError::MissingCredentials { .. } => "missing_credentials",
            RedisCtlError::AuthenticationFailed { .. } => "authentication_failed",
            RedisCtlError::ApiError { .. } | RedisCtlError::HttpApiError { .. } => "api_error",
            RedisCtlError::InvalidInput { .. } => "invalid_input",
            RedisCtlError::Cancelled { .. } | RedisCtlError::OverwriteCancelled { .. } => {
                "cancelled"
            }
            RedisCtlError::UnsupportedDeploymentType { .. } => "unsupported_deployment_type",
            RedisCtlError::FileError { .. } => "file_error",
            RedisCtlError::ConnectionError { .. } => "connection_error",
            RedisCtlError::Timeout { .. } => "timeout",
            RedisCtlError::OutputError { .. } => "output_error",
            RedisCtlError::Init { code, .. } => code,
            // Agent-native surface errors carry their own stable code.
            RedisCtlError::Structured(se) => se.code,
        }
    }

    /// The process exit code for this error.
    ///
    /// Exhaustive on purpose: a new variant must declare its code. Several
    /// variants share one code, because the taxonomy classifies what a script
    /// should do about the failure, not which variant produced it.
    pub fn exit_code(&self) -> i32 {
        match self {
            // Local configuration: the profile is missing, incomplete, or the
            // wrong type for the command.
            RedisCtlError::Configuration(_)
            | RedisCtlError::ProfileNotFound { .. }
            | RedisCtlError::ProfileTypeMismatch { .. }
            | RedisCtlError::NoProfileConfigured { .. }
            | RedisCtlError::MissingCredentials { .. } => exit_code::CONFIG,

            RedisCtlError::AuthenticationFailed { .. } => exit_code::AUTH,

            RedisCtlError::HttpApiError { status, .. } => match status {
                Some(404) => exit_code::NOT_FOUND,
                Some(409) => exit_code::CONFLICT,
                Some(429) => exit_code::RATE_LIMITED,
                _ => exit_code::UPSTREAM,
            },

            // Preserve classification for callers that supply only a message.
            RedisCtlError::ApiError { message } => {
                if message.contains("404") {
                    exit_code::NOT_FOUND
                } else if message.contains("409") {
                    exit_code::CONFLICT
                } else if message.contains("429") {
                    exit_code::RATE_LIMITED
                } else {
                    exit_code::UPSTREAM
                }
            }

            RedisCtlError::InvalidInput { .. } => exit_code::VALIDATION,
            RedisCtlError::Cancelled { .. } | RedisCtlError::OverwriteCancelled { .. } => {
                exit_code::CANCELLED
            }

            // The command does not apply to this deployment, or names a file
            // that could not be read: in both cases the invocation was wrong.
            RedisCtlError::UnsupportedDeploymentType { .. } | RedisCtlError::FileError { .. } => {
                exit_code::USAGE
            }

            RedisCtlError::ConnectionError { .. } => exit_code::NETWORK,
            RedisCtlError::Timeout { .. } => exit_code::TIMEOUT,

            // `Other` is the anyhow catch-all and `OutputError` covers
            // serialization and IO; neither is classified yet.
            RedisCtlError::Other(_) | RedisCtlError::OutputError { .. } => exit_code::GENERIC,

            RedisCtlError::Init { exit_code, .. } => *exit_code,

            // The agent-native surface publishes its own 1-4 contract (see
            // docs/reference/agent-error-codes.md), where `retryable` is defined as exactly the
            // exit-3 class. Those numbers are carried through unchanged so a caller branching on
            // them keeps working. NOTE: 3 and 4 therefore mean something different here than in
            // the taxonomy above (CONFIG and AUTH) — reconciling the two is a separate decision.
            RedisCtlError::Structured(se) => se.exit_code as i32,
        }
    }

    /// The structured error object emitted under -o json/-o yaml.
    fn envelope(&self) -> serde_json::Value {
        serde_json::json!({
            "error": {
                "code": self.code(),
                "exit_code": self.exit_code(),
                "message": self.to_string(),
                "tips": self.suggestions(),
            }
        })
    }

    /// Print an error to stderr. Under -o json/-o yaml this is a structured
    /// envelope a script can parse; otherwise a cargo-style human diagnostic.
    /// Always stderr, so the -o json success payload on stdout stays clean.
    pub fn print_diagnostic(&self, format: crate::cli::OutputFormat) {
        use crate::cli::OutputFormat;
        match format {
            OutputFormat::Json => {
                let envelope = self.envelope();
                eprintln!(
                    "{}",
                    serde_json::to_string_pretty(&envelope)
                        .unwrap_or_else(|_| envelope.to_string())
                );
            }
            OutputFormat::Yaml => match serde_norway::to_string(&self.envelope()) {
                Ok(s) => eprint!("{}", s),
                Err(_) => self.print_human_diagnostic(),
            },
            OutputFormat::Auto | OutputFormat::Table => self.print_human_diagnostic(),
        }
    }

    fn print_human_diagnostic(&self) {
        let mut diag = CliDiagnostic::error(&format!("{}", self));

        for suggestion in self.suggestions() {
            diag = diag.tip(&suggestion, &[]);
        }

        diag.print();
    }
}

impl From<redis_cloud::CloudError> for RedisCtlError {
    fn from(err: redis_cloud::CloudError) -> Self {
        use redis_cloud::CloudError;

        let status = match err {
            CloudError::AuthenticationFailed { message } => {
                return RedisCtlError::AuthenticationFailed {
                    message,
                    profile_name: "<unknown>".to_string(),
                };
            }
            CloudError::ConnectionError(message) => {
                return RedisCtlError::ConnectionError { message };
            }
            CloudError::BadRequest { .. } => 400,
            CloudError::Forbidden { .. } => 403,
            CloudError::NotFound { .. } => 404,
            CloudError::PreconditionFailed => 412,
            CloudError::RateLimited { .. } => 429,
            CloudError::InternalServerError { .. } => 500,
            CloudError::ServiceUnavailable { .. } => 503,
            CloudError::ApiError { code, .. } => code,
            CloudError::Request(_) | CloudError::JsonError(_) => {
                return RedisCtlError::ApiError {
                    message: err.to_string(),
                };
            }
        };
        RedisCtlError::HttpApiError {
            status: Some(status),
            message: err.to_string(),
        }
    }
}

impl From<redis_enterprise::RestError> for RedisCtlError {
    fn from(err: redis_enterprise::RestError) -> Self {
        use redis_enterprise::RestError;

        let (status, message) = match err {
            RestError::AuthenticationFailed => {
                return RedisCtlError::AuthenticationFailed {
                    message: "Authentication failed".to_string(),
                    profile_name: "<unknown>".to_string(),
                };
            }
            RestError::Unauthorized => {
                return RedisCtlError::AuthenticationFailed {
                    message:
                        "401 Unauthorized: Invalid username or password. Check your credentials."
                            .to_string(),
                    profile_name: "<unknown>".to_string(),
                };
            }
            RestError::NotFound => (
                Some(404),
                "404 Not Found: The requested resource does not exist".to_string(),
            ),
            RestError::ApiError { code, message } => {
                (Some(code), format!("HTTP {code}: {message}"))
            }
            RestError::ServerError(message) => (None, format!("Server error (5xx): {message}")),
            RestError::AlreadyExists | RestError::Conflict(_) => (Some(409), err.to_string()),
            RestError::RateLimited { .. } => (Some(429), err.to_string()),
            RestError::ClusterBusy => (Some(503), err.to_string()),
            RestError::RequestFailed(message) | RestError::ConnectionError(message) => {
                return RedisCtlError::ConnectionError { message };
            }
            RestError::ValidationError(message) => {
                return RedisCtlError::InvalidInput { message };
            }
            _ => {
                return RedisCtlError::ApiError {
                    message: err.to_string(),
                };
            }
        };
        RedisCtlError::HttpApiError { status, message }
    }
}

impl From<serde_json::Error> for RedisCtlError {
    fn from(err: serde_json::Error) -> Self {
        RedisCtlError::OutputError {
            message: format!("JSON error: {}", err),
        }
    }
}

impl From<std::io::Error> for RedisCtlError {
    fn from(err: std::io::Error) -> Self {
        RedisCtlError::OutputError {
            message: format!("IO error: {}", err),
        }
    }
}

impl From<anyhow::Error> for RedisCtlError {
    fn from(err: anyhow::Error) -> Self {
        // {:#} renders the full anyhow context chain (message: cause: cause),
        // and Other keeps the message as-is, instead of dropping the cause and
        // mislabeling every anyhow-wrapped API, IO, or JSON error as a
        // "Configuration error".
        RedisCtlError::Other(format!("{:#}", err))
    }
}

impl From<redisctl_core::AuthError> for RedisCtlError {
    fn from(err: redisctl_core::AuthError) -> Self {
        match err {
            redisctl_core::AuthError::Network(e) => RedisCtlError::ConnectionError {
                message: e.to_string(),
            },
            redisctl_core::AuthError::Transport(m) => RedisCtlError::ConnectionError { message: m },
            other => RedisCtlError::AuthenticationFailed {
                message: other.to_string(),
                profile_name: "<login>".to_string(),
            },
        }
    }
}

impl From<redisctl_core::ConfigError> for RedisCtlError {
    fn from(err: redisctl_core::ConfigError) -> Self {
        match err {
            redisctl_core::ConfigError::ProfileNotFound { name } => {
                RedisCtlError::ProfileNotFound { name }
            }
            redisctl_core::ConfigError::NoProfilesOfType {
                deployment_type,
                suggestion,
            } => RedisCtlError::NoProfileConfigured {
                deployment_type,
                suggestion,
            },
            other => RedisCtlError::Configuration(other.to_string()),
        }
    }
}

impl From<redisctl_core::ConfigDocumentError> for RedisCtlError {
    fn from(err: redisctl_core::ConfigDocumentError) -> Self {
        match err {
            redisctl_core::ConfigDocumentError::Config(error) => error.into(),
            other => RedisCtlError::Configuration(other.to_string()),
        }
    }
}

impl From<redisctl_core::ClientResolutionError> for RedisCtlError {
    fn from(err: redisctl_core::ClientResolutionError) -> Self {
        match err {
            redisctl_core::ClientResolutionError::Config(config_error) => config_error.into(),
            redisctl_core::ClientResolutionError::ProfileTypeMismatch {
                name,
                actual_type,
                expected_type,
                available_profiles,
            } => RedisCtlError::ProfileTypeMismatch {
                name,
                actual_type: actual_type.to_string(),
                expected_type: expected_type.to_string(),
                available_profiles,
            },
            redisctl_core::ClientResolutionError::MissingCredentials {
                profile_name,
                missing_fields,
                ..
            } => RedisCtlError::MissingCredentials {
                name: profile_name,
                missing_fields,
            },
            redisctl_core::ClientResolutionError::CloudClient(cloud_error) => cloud_error.into(),
            redisctl_core::ClientResolutionError::EnterpriseClient(enterprise_error) => {
                enterprise_error.into()
            }
        }
    }
}

impl From<redisctl_core::error::CoreError> for RedisCtlError {
    fn from(err: redisctl_core::error::CoreError) -> Self {
        match err {
            redisctl_core::error::CoreError::TaskTimeout(duration) => RedisCtlError::Timeout {
                message: format!("Operation timed out after {} seconds", duration.as_secs()),
            },
            redisctl_core::error::CoreError::TaskFailed(msg) => RedisCtlError::ApiError {
                message: format!("Task failed: {}", msg),
            },
            redisctl_core::error::CoreError::Validation(msg) => {
                RedisCtlError::InvalidInput { message: msg }
            }
            redisctl_core::error::CoreError::Config(msg) => RedisCtlError::Configuration(msg),
            redisctl_core::error::CoreError::Cloud(cloud_err) => RedisCtlError::from(cloud_err),
            redisctl_core::error::CoreError::Enterprise(enterprise_err) => {
                RedisCtlError::from(enterprise_err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(message: &str) -> RedisCtlError {
        RedisCtlError::ApiError {
            message: message.to_string(),
        }
    }

    #[test]
    fn variants_map_to_their_taxonomy_codes() {
        assert_eq!(
            RedisCtlError::Configuration("bad".into()).exit_code(),
            exit_code::CONFIG
        );
        assert_eq!(
            RedisCtlError::ProfileNotFound { name: "p".into() }.exit_code(),
            exit_code::CONFIG
        );
        assert_eq!(
            RedisCtlError::AuthenticationFailed {
                message: "no".into(),
                profile_name: "p".into(),
            }
            .exit_code(),
            exit_code::AUTH
        );
        assert_eq!(
            RedisCtlError::InvalidInput {
                message: "no".into(),
            }
            .exit_code(),
            exit_code::VALIDATION
        );
        assert_eq!(
            RedisCtlError::Cancelled {
                prompt: "delete?".into(),
            }
            .exit_code(),
            exit_code::CANCELLED
        );
        assert_eq!(
            RedisCtlError::FileError {
                path: "/nope".into(),
                message: "missing".into(),
            }
            .exit_code(),
            exit_code::USAGE
        );
        assert_eq!(
            RedisCtlError::ConnectionError {
                message: "refused".into(),
            }
            .exit_code(),
            exit_code::NETWORK
        );
        assert_eq!(
            RedisCtlError::Timeout {
                message: "slow".into(),
            }
            .exit_code(),
            exit_code::TIMEOUT
        );
        assert_eq!(
            RedisCtlError::Other("unclassified".into()).exit_code(),
            exit_code::GENERIC
        );
    }

    #[test]
    fn api_errors_split_by_status() {
        assert_eq!(
            api("404 Not Found: no such database").exit_code(),
            exit_code::NOT_FOUND
        );
        assert_eq!(
            api("HTTP 409: database already exists").exit_code(),
            exit_code::CONFLICT
        );
        assert_eq!(
            api("HTTP 429: slow down").exit_code(),
            exit_code::RATE_LIMITED
        );
        assert_eq!(
            api("Server error (5xx): boom").exit_code(),
            exit_code::UPSTREAM
        );
        let legacy = api("HTTP 409: resource 404 already exists");
        assert_eq!(legacy.exit_code(), exit_code::NOT_FOUND);
        assert_eq!(legacy.suggestions().len(), 3);
    }

    const HTTP_STATUS_CASES: [(u16, &str, i32); 5] = [
        (
            404,
            "Conflict (409) while serving request 429",
            exit_code::NOT_FOUND,
        ),
        (409, "Resource 404 was not found", exit_code::CONFLICT),
        (
            429,
            "Resource 404 conflicts with request 409",
            exit_code::RATE_LIMITED,
        ),
        (
            500,
            "Upstream failed for resources 404, 409, and 429",
            exit_code::UPSTREAM,
        ),
        (
            503,
            "Upstream failed for resources 404, 409, and 429",
            exit_code::UPSTREAM,
        ),
    ];

    fn assert_api_diagnostic(err: RedisCtlError, expected_exit: i32, message: &str) {
        let tips = if expected_exit == exit_code::NOT_FOUND {
            vec![
                "Verify the resource ID is correct",
                "List available resources to find the correct ID",
                "Check that you're using the correct profile",
            ]
        } else {
            vec![]
        };
        assert_eq!(err.exit_code(), expected_exit, "{err}");
        assert_eq!(err.to_string(), message);
        assert_eq!(
            err.envelope(),
            serde_json::json!({
                "error": {
                    "code": "api_error",
                    "exit_code": expected_exit,
                    "message": message,
                    "tips": tips,
                }
            })
        );
    }

    #[test]
    fn cloud_api_diagnostics_use_http_status() {
        use redis_cloud::CloudError;

        for (code, message, expected_exit) in HTTP_STATUS_CASES {
            let err = CloudError::ApiError {
                code,
                message: message.into(),
            };
            assert_api_diagnostic(
                err.into(),
                expected_exit,
                &format!("API error: API error ({code}): {message}"),
            );

            let typed = match code {
                404 => CloudError::NotFound {
                    message: message.into(),
                },
                429 => CloudError::RateLimited {
                    message: message.into(),
                },
                500 => CloudError::InternalServerError {
                    message: message.into(),
                },
                503 => CloudError::ServiceUnavailable {
                    message: message.into(),
                },
                _ => continue,
            };
            let display = format!("API error: {typed}");
            assert_api_diagnostic(typed.into(), expected_exit, &display);
        }
    }

    #[test]
    fn enterprise_api_diagnostics_use_http_status() {
        use redis_enterprise::RestError;

        for (code, message, expected_exit) in HTTP_STATUS_CASES {
            let err = RestError::ApiError {
                code,
                message: message.into(),
            };
            assert_api_diagnostic(
                err.into(),
                expected_exit,
                &format!("API error: HTTP {code}: {message}"),
            );
        }

        for (err, expected_exit, display) in [
            (
                RestError::NotFound,
                exit_code::NOT_FOUND,
                "API error: 404 Not Found: The requested resource does not exist",
            ),
            (
                RestError::AlreadyExists,
                exit_code::CONFLICT,
                "API error: Resource already exists",
            ),
            (
                RestError::Conflict("Resource 404 was not found".into()),
                exit_code::CONFLICT,
                "API error: Conflict: Resource 404 was not found",
            ),
            (
                RestError::RateLimited {
                    retry_after: Some(std::time::Duration::from_secs(404)),
                },
                exit_code::RATE_LIMITED,
                "API error: Rate limited (retry after 404s)",
            ),
            (
                RestError::ServerError("Upstream failed for resources 404, 409, and 429".into()),
                exit_code::UPSTREAM,
                "API error: Server error (5xx): Upstream failed for resources 404, 409, and 429",
            ),
            (
                RestError::ClusterBusy,
                exit_code::UPSTREAM,
                "API error: Cluster is busy or unavailable",
            ),
        ] {
            assert_api_diagnostic(err.into(), expected_exit, display);
        }
    }

    // The envelope is the script-facing contract: it must carry the same exit
    // code the process actually returns.
    #[test]
    fn envelope_carries_the_exit_code() {
        let err = RedisCtlError::Timeout {
            message: "slow".into(),
        };
        let envelope = err.envelope();
        assert_eq!(envelope["error"]["exit_code"], exit_code::TIMEOUT);
        assert_eq!(envelope["error"]["code"], "timeout");
    }

    // Nothing is allowed to collapse back to a bare 1 except the two variants
    // that are explicitly unclassified.
    #[test]
    fn classified_variants_do_not_return_generic() {
        for err in [
            RedisCtlError::NoProfileConfigured {
                deployment_type: "cloud".into(),
                suggestion: "create one".into(),
            },
            RedisCtlError::MissingCredentials {
                name: "p".into(),
                missing_fields: "api_key".into(),
            },
            RedisCtlError::UnsupportedDeploymentType {
                deployment_type: "cloud".into(),
            },
            api("HTTP 500: boom"),
        ] {
            assert_ne!(err.exit_code(), exit_code::GENERIC, "{err}");
        }
    }

    #[test]
    fn config_errors_keep_actionable_profile_types() {
        let missing = RedisCtlError::from(redisctl_core::ConfigError::ProfileNotFound {
            name: "missing".into(),
        });
        assert!(matches!(
            missing,
            RedisCtlError::ProfileNotFound { ref name } if name == "missing"
        ));

        let empty = RedisCtlError::from(redisctl_core::ConfigError::NoProfilesOfType {
            deployment_type: "cloud".into(),
            suggestion: "create one".into(),
        });
        assert!(matches!(
            empty,
            RedisCtlError::NoProfileConfigured {
                ref deployment_type,
                ref suggestion,
            } if deployment_type == "cloud" && suggestion == "create one"
        ));
    }
}
