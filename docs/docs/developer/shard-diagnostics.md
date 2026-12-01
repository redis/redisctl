# Redis Software shard diagnostics

Use the configured Redis Software management profile to compare shards from the
same database during the incident window. Keep the database UID, shard UID and
observation time with each finding. Use only reads permitted by the policy.

## Shard snapshots and statistics

`GET /v1/bdbs/{bdb_uid}/shards` maps the database to its reported shard UIDs,
roles, and nodes. Record `report_timestamp` with that mapping so placement
claims refer to the time reported by the API.
[Database shard requests](https://redis.io/docs/latest/operate/rs/references/rest-api/requests/bdbs/shards/)

`GET /v1/shards/{uid}` accepts a repeated `extra_info_keys` query parameter.
Values such as `used_memory_rss` and `connected_clients` appear in
`redis_info` as selected shard `INFO` snapshot values. The database shard
listing documents the same query parameter. Treat these values as observations
at the report time. A connection count cannot identify a client. The redisctl
MCP tools `get_shard` and `list_shards` currently lack an `extra_info_keys` input.
[Shard requests](https://redis.io/docs/latest/operate/rs/references/rest-api/requests/shards/)

`GET /v1/shards/stats/{uid}` requires `view_shard_stats` and returns statistics
for time windows. Keep `interval`, `stime`, and `etime` with each sample.
Use the window bounds when comparing a metric with the time of a symptom.
[Shard statistics requests](https://redis.io/docs/latest/operate/rs/references/rest-api/requests/shards/stats/)

## Database evidence and attribution

For the December 1, 2026 review, the published REST reference at `redis/docs`
revision `06a0639` showed no direct per-shard slow log or client-list operation.
The redisctl CLI calls `GET /v1/bdbs/{id}/slowlog` and
`GET /v1/bdbs/{id}/clients` for database diagnostics. Neither route appears in
the database request table or its accompanying partial OpenAPI specification at
that revision. Support on installed versions is unverified.
[Database requests](https://redis.io/docs/latest/operate/rs/references/rest-api/requests/bdbs/) · [Reviewed OpenAPI specification](https://github.com/redis/docs/blob/06a06390466ccbfdbe189eaf84a38cda810442f9/content/operate/rs/references/rest-api/api-reference/openapi.json)

Redis documents `SLOWLOG GET` at the database endpoint and slow log viewing in
the UI. Scheduled diagnostic logs contain `bdb_client_list` and sanitized
`slowlog` per database and `shard_info` per shard. Use the collection timestamp
when citing a diagnostic log.
[Redis slow log](https://redis.io/docs/latest/operate/rs/clusters/logging/redis-slow-log/)
[Diagnostic logging](https://redis.io/docs/latest/operate/rs/clusters/logging/diagnostic-logging/)

If an approved connection to the same database already exists, label any
sample from it **database scope** and record its observation time. Describe
overlap with a shard statistics window as temporal correlation. A database
sample cannot establish that a reported key resides on the affected shard, or
attribute a command or client to that shard.

Runtime verification remains open. The follow-ups cover an audited connection
to the same database, a bounded key sample, and a local fixture with a known
shard-level symptom. [Target resolution #1266](https://github.com/redis/redisctl/issues/1266) ·
[Key sampling #1267](https://github.com/redis/redisctl/issues/1267) ·
[Local fixtures #1270](https://github.com/redis/redisctl/issues/1270)
