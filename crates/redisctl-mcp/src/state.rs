//! Application state and credential resolution

#[cfg(all(test, feature = "database"))]
mod database_url_policy_tests;

#[cfg(any(feature = "cloud", feature = "enterprise", feature = "database"))]
use std::collections::HashMap;
#[cfg(feature = "database")]
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(feature = "database")]
use std::sync::{Mutex, PoisonError};

#[cfg(any(feature = "cloud", feature = "enterprise", feature = "database"))]
use anyhow::Context;
use anyhow::Result;
#[cfg(feature = "cloud")]
use redis_cloud::CloudClient;
#[cfg(feature = "enterprise")]
use redis_enterprise::EnterpriseClient;
#[cfg(any(feature = "cloud", feature = "enterprise"))]
use redisctl_core::ClientResolver;
use redisctl_core::Config;
#[cfg(feature = "database")]
use tokio::sync::Mutex as AsyncMutex;
#[cfg(any(feature = "cloud", feature = "enterprise", feature = "database"))]
use tokio::sync::RwLock;

use crate::policy::{Policy, SafetyTier, ToolSafety};
#[cfg(feature = "database")]
use crate::tools::redis::RedisConnection;

#[cfg(any(feature = "cloud", feature = "enterprise"))]
/// The Cloud API recognises the `redisctl/` prefix as a trusted client for some operations, so the
/// MCP server sends the shared string rather than a name of its own.
const REDISCTL_MCP_USER_AGENT: &str = redisctl_core::USER_AGENT;

/// How credentials are resolved
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum CredentialSource {
    /// Resolve from redisctl profiles (local mode)
    /// Empty vec means use default profiles from config
    Profiles(Vec<String>),
}

/// Cached API clients (per-profile for multi-cluster support)
#[cfg(any(feature = "cloud", feature = "enterprise"))]
pub(crate) struct CachedClients {
    #[cfg(feature = "cloud")]
    pub(crate) cloud: HashMap<String, CloudClient>,
    #[cfg(feature = "enterprise")]
    pub(crate) enterprise: HashMap<String, EnterpriseClient>,
}

#[cfg(feature = "database")]
const DATABASE_CACHE_CAPACITY: usize = 16;

#[cfg(feature = "database")]
#[derive(Default)]
struct DatabaseConnections {
    // Oldest insertion first.
    cached: RwLock<VecDeque<(String, Arc<RedisConnection>)>>,
    active: Mutex<HashMap<String, ActiveDatabaseTarget>>,
}

#[cfg(feature = "database")]
#[derive(Default)]
struct ActiveDatabaseTarget {
    gate: Arc<AsyncMutex<()>>,
    users: usize,
}

#[cfg(feature = "database")]
struct DatabaseTargetLease<'a> {
    connections: &'a DatabaseConnections,
    url: &'a str,
    gate: Arc<AsyncMutex<()>>,
}

#[cfg(feature = "database")]
impl DatabaseConnections {
    async fn snapshot(&self, url: &str) -> Option<Arc<RedisConnection>> {
        self.cached
            .read()
            .await
            .iter()
            .find(|(key, _)| key == url)
            .map(|(_, connection)| connection.clone())
    }

    async fn healthy(connection: &RedisConnection) -> Option<RedisConnection> {
        let mut connection = connection.clone();
        redis::cmd("PING")
            .query_async::<String>(&mut connection)
            .await
            .ok()
            .map(|_| connection)
    }

    fn lease<'a>(&'a self, url: &'a str) -> DatabaseTargetLease<'a> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let target = active.entry(url.to_owned()).or_default();
        target.users += 1;
        DatabaseTargetLease {
            connections: self,
            url,
            gate: target.gate.clone(),
        }
    }
}

#[cfg(feature = "database")]
impl Drop for DatabaseTargetLease<'_> {
    fn drop(&mut self) {
        // The lease also releases its registration if a caller is cancelled.
        let mut active = self
            .connections
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(target) = active.get_mut(self.url) {
            target.users -= 1;
            if target.users == 0 {
                active.remove(self.url);
            }
        }
    }
}

/// Shared application state
pub struct AppState {
    /// Credential source configuration
    pub(crate) credential_source: CredentialSource,
    /// Resolved policy for granular tool access control
    pub(crate) policy: Arc<Policy>,
    /// Optional Redis database URL for direct connections
    pub(crate) database_url: Option<String>,
    /// Enable Redis Cluster mode (handles MOVED/ASK redirections)
    pub(crate) cluster: bool,
    /// Client name for CLIENT SETNAME (identifies connections in CLIENT LIST)
    pub(crate) client_name: Option<String>,
    /// redisctl config (for profile-based auth)
    config: Option<Config>,
    /// Configured profiles (for multi-cluster support)
    profiles: Vec<String>,
    /// Cached API clients (keyed by profile name, "_default" for default)
    #[cfg(any(feature = "cloud", feature = "enterprise"))]
    clients: RwLock<CachedClients>,
    #[cfg(feature = "database")]
    database_connections: DatabaseConnections,
    /// Session-scoped command aliases (name → list of command arg arrays)
    #[cfg(feature = "database")]
    aliases: RwLock<HashMap<String, Vec<Vec<String>>>>,
}

impl AppState {
    /// Create new application state
    pub fn new(
        credential_source: CredentialSource,
        policy: Arc<Policy>,
        database_url: Option<String>,
        cluster: bool,
        client_name: Option<String>,
    ) -> Result<Self> {
        // Extract profiles list
        let CredentialSource::Profiles(profiles) = &credential_source;
        let profiles = profiles.clone();

        // Load config from profiles
        let config = Config::load().ok();

        Ok(Self {
            credential_source,
            policy,
            database_url,
            cluster,
            client_name,
            config,
            profiles,
            #[cfg(any(feature = "cloud", feature = "enterprise"))]
            clients: RwLock::new(CachedClients {
                #[cfg(feature = "cloud")]
                cloud: HashMap::new(),
                #[cfg(feature = "enterprise")]
                enterprise: HashMap::new(),
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        })
    }

    /// Isolated handler-test state: no configuration IO, credentials, or live clients.
    #[cfg(test)]
    pub(crate) fn without_config_for_tests(policy: Arc<Policy>) -> Self {
        Self {
            credential_source: CredentialSource::Profiles(Vec::new()),
            policy,
            database_url: None,
            cluster: false,
            client_name: None,
            config: None,
            profiles: Vec::new(),
            #[cfg(any(feature = "cloud", feature = "enterprise"))]
            clients: RwLock::new(CachedClients {
                #[cfg(feature = "cloud")]
                cloud: HashMap::new(),
                #[cfg(feature = "enterprise")]
                enterprise: HashMap::new(),
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        }
    }

    #[cfg(all(test, feature = "database"))]
    pub(crate) fn with_database_config_for_tests(mut self, config: Config) -> Self {
        self.config = Some(config);
        self
    }

    #[cfg(all(test, feature = "database"))]
    pub(crate) async fn rerun_with_fixture_credentials(test: &str) -> bool {
        // Profile resolution prefers process overrides to offline fixtures.
        let overrides = ["REDIS_HOST", "REDIS_USERNAME", "REDIS_PASSWORD"];
        if overrides
            .iter()
            .all(|name| std::env::var_os(name).is_none())
        {
            return false;
        }
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", test]).kill_on_drop(true);
        for name in overrides {
            child.env_remove(name);
        }
        let output = tokio::time::timeout(std::time::Duration::from_secs(10), child.output())
            .await
            .expect("isolated credential fixture must finish")
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        true
    }

    /// Return the credential source used to resolve platform clients.
    pub fn credential_source(&self) -> &CredentialSource {
        &self.credential_source
    }

    /// Return the resolved safety policy installed on this state.
    pub fn policy(&self) -> &Arc<Policy> {
        &self.policy
    }

    /// Return the configured direct Redis URL, if any.
    pub fn database_url(&self) -> Option<&str> {
        self.database_url.as_deref()
    }

    /// Return whether Redis Cluster redirection handling is enabled.
    pub fn cluster_mode(&self) -> bool {
        self.cluster
    }

    /// Return the Redis client name used by direct database connections.
    pub fn client_name(&self) -> Option<&str> {
        self.client_name.as_deref()
    }

    /// Get the list of configured profiles
    pub fn available_profiles(&self) -> &[String] {
        &self.profiles
    }

    /// Get or create Cloud API client for a specific profile
    ///
    /// If profile is None, uses the first configured profile or default from config
    #[cfg(feature = "cloud")]
    pub async fn cloud_client_for_profile(&self, profile: Option<&str>) -> Result<CloudClient> {
        let cache_key = profile.unwrap_or("_default").to_string();

        // Check cache first
        {
            let clients = self.clients.read().await;
            if let Some(client) = clients.cloud.get(&cache_key) {
                return Ok(client.clone());
            }
        }

        // Create new client
        let client = self.create_cloud_client(profile).await?;

        // Cache it
        {
            let mut clients = self.clients.write().await;
            clients.cloud.insert(cache_key, client.clone());
        }

        Ok(client)
    }

    /// Get or create Cloud API client (uses default profile)
    #[cfg(feature = "cloud")]
    pub async fn cloud_client(&self) -> Result<CloudClient> {
        self.cloud_client_for_profile(None).await
    }

    /// Get or create Enterprise API client for a specific profile
    ///
    /// If profile is None, uses the first configured profile or default from config
    #[cfg(feature = "enterprise")]
    pub async fn enterprise_client_for_profile(
        &self,
        profile: Option<&str>,
    ) -> Result<EnterpriseClient> {
        let cache_key = profile.unwrap_or("_default").to_string();

        // Check cache first
        {
            let clients = self.clients.read().await;
            if let Some(client) = clients.enterprise.get(&cache_key) {
                return Ok(client.clone());
            }
        }

        // Create new client
        let client = self.create_enterprise_client(profile).await?;

        // Cache it
        {
            let mut clients = self.clients.write().await;
            clients.enterprise.insert(cache_key, client.clone());
        }

        Ok(client)
    }

    /// Get or create Enterprise API client (uses default profile)
    #[cfg(feature = "enterprise")]
    pub async fn enterprise_client(&self) -> Result<EnterpriseClient> {
        self.enterprise_client_for_profile(None).await
    }

    /// Create a new Cloud client from credentials
    #[cfg(feature = "cloud")]
    async fn create_cloud_client(&self, profile: Option<&str>) -> Result<CloudClient> {
        match &self.credential_source {
            CredentialSource::Profiles(profiles) => {
                let config = self
                    .config
                    .as_ref()
                    .context("No redisctl config available")?;

                // Use specified profile, first configured profile, or let config resolve default
                let profile_to_use = profile
                    .map(|s| s.to_string())
                    .or_else(|| profiles.first().cloned());

                ClientResolver::new(config)
                    .user_agent(REDISCTL_MCP_USER_AGENT)
                    .build_cloud_client(profile_to_use.as_deref())
                    .context("Failed to resolve Redis Cloud client")
            }
        }
    }

    /// Create a new Enterprise client from credentials
    #[cfg(feature = "enterprise")]
    async fn create_enterprise_client(&self, profile: Option<&str>) -> Result<EnterpriseClient> {
        match &self.credential_source {
            CredentialSource::Profiles(profiles) => {
                let config = self
                    .config
                    .as_ref()
                    .context("No redisctl config available")?;

                // Use specified profile, first configured profile, or let config resolve default
                let profile_to_use = profile
                    .map(|s| s.to_string())
                    .or_else(|| profiles.first().cloned());

                ClientResolver::new(config)
                    .user_agent(REDISCTL_MCP_USER_AGENT)
                    .build_enterprise_client(profile_to_use.as_deref())
                    .context("Failed to resolve Redis Enterprise client")
            }
        }
    }

    /// Resolve a Redis database URL from a profile
    ///
    /// If profile is `None`, uses the first configured profile or default from config
    #[cfg(feature = "database")]
    pub fn database_url_for_profile(&self, profile: Option<&str>) -> Result<String> {
        self.resolve_database_profile_url(profile)
            .map(|(url, _)| url)
    }

    #[cfg(feature = "database")]
    pub(crate) fn resolve_database_profile_url(
        &self,
        profile: Option<&str>,
    ) -> Result<(String, &str)> {
        let config = self
            .config
            .as_ref()
            .context("No redisctl config available")?;

        let profile_to_use = profile
            .map(|s| s.to_string())
            .or_else(|| self.profiles.first().cloned());

        let resolved_name = config
            .resolve_database_profile(profile_to_use.as_deref())
            .context("Failed to resolve database profile")?;

        let (configured_name, profile_config) = config
            .profiles
            .get_key_value(&resolved_name)
            .with_context(|| format!("Profile '{}' not found", resolved_name))?;

        let (host, port, password, tls, username, database) = profile_config
            .resolve_database_credentials()
            .context("Failed to resolve database credentials")?
            .context("No database credentials in profile")?;

        // Build Redis URL: redis[s]://[username[:password]@]host:port[/database]
        let scheme = if tls { "rediss" } else { "redis" };
        let auth = match (username.as_str(), password) {
            ("", None) | ("default", None) => String::new(),
            (user, Some(pass)) => format!(
                "{}:{}@",
                urlencoding::encode(user),
                urlencoding::encode(&pass)
            ),
            (user, None) => format!("{}@", urlencoding::encode(user)),
        };
        let db_path = if database > 0 {
            format!("/{}", database)
        } else {
            String::new()
        };

        Ok((
            format!("{}://{}{}:{}{}", scheme, auth, host, port, db_path),
            configured_name.as_str(),
        ))
    }

    /// Get or create a cached Redis connection for a resolved URL.
    ///
    /// Connections are cached by URL. If a cached connection fails a PING
    /// health check, it is evicted and a fresh connection is created.
    /// At capacity, insertion evicts the oldest cached connection.
    ///
    /// Returns a `RedisConnection` (standalone or cluster) based on the
    /// `cluster` flag in AppState.
    #[cfg(feature = "database")]
    pub async fn redis_connection_for_url(&self, url: &str) -> Result<RedisConnection> {
        let connections = &self.database_connections;
        let snapshot = connections.snapshot(url).await;
        if let Some(cached) = &snapshot
            && let Some(healthy) = DatabaseConnections::healthy(cached).await
        {
            return Ok(healthy);
        }

        // Only misses and reconnects share a per-target gate. Healthy callers
        // can send PING concurrently over the multiplexed connection.
        let lease = connections.lease(url);
        let _target_guard = lease.gate.lock().await;
        if let Some(current) = connections.snapshot(url).await {
            // Another caller may have replaced a stale connection while this
            // caller was waiting. Check that replacement before evicting it.
            if snapshot
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, &current))
                && let Some(healthy) = DatabaseConnections::healthy(&current).await
            {
                return Ok(healthy);
            }
            connections
                .cached
                .write()
                .await
                .retain(|(key, _)| key != url);
        }

        let conn = self.connect_to_redis(url).await?;
        let mut cached = connections.cached.write().await;
        if cached.len() == DATABASE_CACHE_CAPACITY {
            cached.pop_front();
        }
        cached.push_back((url.to_owned(), Arc::new(conn.clone())));
        Ok(conn)
    }

    #[cfg(feature = "database")]
    async fn connect_to_redis(&self, url: &str) -> Result<RedisConnection> {
        let conn = if self.cluster {
            let client = redis::cluster::ClusterClient::new(vec![url])
                .context("Failed to create Redis cluster client")?;
            let mut cluster_conn = client
                .get_async_connection()
                .await
                .context("Failed to connect to Redis cluster")?;

            // Set client name if configured
            if let Some(ref name) = self.client_name {
                let _ = redis::cmd("CLIENT")
                    .arg("SETNAME")
                    .arg(name)
                    .query_async::<String>(&mut cluster_conn)
                    .await;
            }

            RedisConnection::Cluster(cluster_conn)
        } else {
            let client = redis::Client::open(url).context("Failed to create Redis client")?;
            let mut standalone_conn = client
                .get_multiplexed_async_connection()
                .await
                .context("Failed to connect to Redis")?;

            // Set client name if configured
            if let Some(ref name) = self.client_name {
                let _ = redis::cmd("CLIENT")
                    .arg("SETNAME")
                    .arg(name)
                    .query_async::<String>(&mut standalone_conn)
                    .await;
            }

            RedisConnection::Standalone(standalone_conn)
        };

        Ok(conn)
    }

    /// Check if write operations are allowed by the global policy tier.
    ///
    /// Returns `true` for `ReadWrite` and `Full` tiers.
    /// Used for defense-in-depth in non-destructive write tool handlers.
    pub fn is_write_allowed(&self) -> bool {
        matches!(
            self.policy.global_tier(),
            SafetyTier::ReadWrite | SafetyTier::Full
        )
    }

    /// Check if destructive operations are allowed by the global policy tier.
    ///
    /// Returns `true` only for `Full` tier.
    /// Used for defense-in-depth in destructive tool handlers.
    pub fn is_destructive_allowed(&self) -> bool {
        matches!(self.policy.global_tier(), SafetyTier::Full)
    }

    /// Check a specific tool invocation against the fully resolved policy.
    ///
    /// Unlike the legacy global-tier helpers, this honors toolset overrides,
    /// explicit allow/deny entries, category denies, and the registered tool
    /// map used by the router.
    pub(crate) fn is_tool_allowed(&self, name: &str, safety: ToolSafety) -> bool {
        self.policy.is_named_tool_allowed(name, safety)
    }

    /// Check dynamically classified behavior that is more dangerous than a
    /// tool's advertised/base safety. Explicit allows do not raise this ceiling.
    #[cfg(feature = "database")]
    pub(crate) fn is_dynamic_safety_allowed(&self, name: &str, safety: ToolSafety) -> bool {
        self.policy.is_dynamic_safety_allowed(name, safety)
    }

    /// Store a named command alias (session-scoped, in-memory only).
    #[cfg(feature = "database")]
    pub async fn set_alias(&self, name: String, commands: Vec<Vec<String>>) {
        let mut aliases = self.aliases.write().await;
        aliases.insert(name, commands);
    }

    /// Retrieve a named command alias.
    #[cfg(feature = "database")]
    pub async fn get_alias(&self, name: &str) -> Option<Vec<Vec<String>>> {
        let aliases = self.aliases.read().await;
        aliases.get(name).cloned()
    }

    /// List all aliases with their command counts.
    #[cfg(feature = "database")]
    pub async fn list_aliases(&self) -> Vec<(String, usize)> {
        let aliases = self.aliases.read().await;
        let mut entries: Vec<_> = aliases.iter().map(|(k, v)| (k.clone(), v.len())).collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries
    }

    /// Delete a named alias. Returns true if it existed.
    #[cfg(feature = "database")]
    pub async fn delete_alias(&self, name: &str) -> bool {
        let mut aliases = self.aliases.write().await;
        aliases.remove(name).is_some()
    }
}

impl Clone for AppState {
    fn clone(&self) -> Self {
        // Note: We don't clone the clients cache, each clone gets fresh cache
        Self {
            credential_source: self.credential_source.clone(),
            policy: self.policy.clone(),
            database_url: self.database_url.clone(),
            cluster: self.cluster,
            client_name: self.client_name.clone(),
            config: self.config.clone(),
            profiles: self.profiles.clone(),
            #[cfg(any(feature = "cloud", feature = "enterprise"))]
            clients: RwLock::new(CachedClients {
                #[cfg(feature = "cloud")]
                cloud: HashMap::new(),
                #[cfg(feature = "enterprise")]
                enterprise: HashMap::new(),
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        }
    }
}

/// Test helpers for creating AppState with pre-configured clients
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
impl AppState {
    fn test_tool_mapping() -> std::collections::HashMap<String, crate::policy::ToolsetKind> {
        let mut mapping = std::collections::HashMap::new();

        #[cfg(feature = "cloud")]
        for name in crate::tools::cloud::tool_names() {
            mapping.insert(name, crate::policy::ToolsetKind::Cloud);
        }
        #[cfg(feature = "enterprise")]
        for name in crate::tools::enterprise::tool_names() {
            mapping.insert(name, crate::policy::ToolsetKind::Enterprise);
        }
        #[cfg(feature = "database")]
        for name in crate::tools::redis::tool_names() {
            mapping.insert(name, crate::policy::ToolsetKind::Database);
        }
        for name in crate::tools::profile::tool_names() {
            mapping.insert(name, crate::policy::ToolsetKind::App);
        }

        mapping
    }

    /// Replace the active policy in integration tests.
    pub fn set_test_policy(&mut self, policy: Arc<Policy>) {
        self.policy = policy;
    }

    /// Create a default read-only policy for tests
    pub fn test_policy() -> Arc<Policy> {
        Arc::new(Policy::new(
            crate::policy::PolicyConfig::default(),
            Self::test_tool_mapping(),
            "test".to_string(),
        ))
    }

    /// Create a read-write policy for tests that exercise write tools
    pub fn test_write_policy() -> Arc<Policy> {
        Arc::new(Policy::new(
            crate::policy::PolicyConfig {
                tier: SafetyTier::ReadWrite,
                ..Default::default()
            },
            Self::test_tool_mapping(),
            "test".to_string(),
        ))
    }

    /// Create a full policy for tests that exercise destructive tools
    pub fn test_full_policy() -> Arc<Policy> {
        Arc::new(Policy::new(
            crate::policy::PolicyConfig {
                tier: SafetyTier::Full,
                ..Default::default()
            },
            Self::test_tool_mapping(),
            "test".to_string(),
        ))
    }

    /// Create test state with a pre-configured Cloud client and write access
    /// enabled, for tests that exercise write tools.
    #[cfg(feature = "cloud")]
    pub fn with_cloud_client_write(client: CloudClient) -> Self {
        let mut state = Self::with_cloud_client(client);
        state.policy = Self::test_write_policy();
        state
    }

    /// Create test state with a pre-configured Cloud client
    #[cfg(feature = "cloud")]
    pub fn with_cloud_client(client: CloudClient) -> Self {
        let mut cloud = HashMap::new();
        cloud.insert("_default".to_string(), client);
        Self {
            credential_source: CredentialSource::Profiles(vec![]),
            policy: Self::test_policy(),
            database_url: None,
            cluster: false,
            client_name: None,
            config: None,
            profiles: vec![],
            clients: RwLock::new(CachedClients {
                cloud,
                #[cfg(feature = "enterprise")]
                enterprise: HashMap::new(),
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        }
    }

    /// Create test state with a pre-configured Enterprise client
    #[cfg(feature = "enterprise")]
    pub fn with_enterprise_client(client: EnterpriseClient) -> Self {
        let mut enterprise = HashMap::new();
        enterprise.insert("_default".to_string(), client);
        Self {
            credential_source: CredentialSource::Profiles(vec![]),
            policy: Self::test_policy(),
            database_url: None,
            cluster: false,
            client_name: None,
            config: None,
            profiles: vec![],
            clients: RwLock::new(CachedClients {
                #[cfg(feature = "cloud")]
                cloud: HashMap::new(),
                enterprise,
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        }
    }

    /// Create test state with both Cloud and Enterprise clients
    #[cfg(all(feature = "cloud", feature = "enterprise"))]
    pub fn with_clients(cloud: CloudClient, enterprise: EnterpriseClient) -> Self {
        let mut cloud_map = HashMap::new();
        cloud_map.insert("_default".to_string(), cloud);
        let mut enterprise_map = HashMap::new();
        enterprise_map.insert("_default".to_string(), enterprise);
        Self {
            credential_source: CredentialSource::Profiles(vec![]),
            policy: Self::test_policy(),
            database_url: None,
            cluster: false,
            client_name: None,
            config: None,
            profiles: vec![],
            clients: RwLock::new(CachedClients {
                cloud: cloud_map,
                enterprise: enterprise_map,
            }),
            #[cfg(feature = "database")]
            database_connections: DatabaseConnections::default(),
            #[cfg(feature = "database")]
            aliases: RwLock::new(HashMap::new()),
        }
    }
}
