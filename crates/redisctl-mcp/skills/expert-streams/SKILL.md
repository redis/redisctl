---
name: expert-streams
description: Model Redis Streams and diagnose retained entries, ordering and consumer-group behavior with bounded reads
---

# Redis Streams expertise

A stream is an append-only log of field-value entries with retention. Each
ID has a millisecond part and a sequence part, ordered within one stream.
Use the full ID as a cursor. The timestamp part of an auto-generated ID is
based on Redis time, so use a separate field if the producer's event time
matters. Trimming can remove earlier entries.
[Redis Streams](https://redis.io/docs/latest/develop/data-types/streams/)

## Check the target and tools

Use the operator-selected target. Read `redisctl://skills`, compare
`available_tools` with the callable inventory, and call `show_policy` when
available. Redis Streams start at Redis 5.0. Check the actual target's version
and capabilities. When a required tool or capability is absent or denied,
continue with advice only. Preserve the selected target and policy. Keep
credentials out of chat and tool arguments and avoid raw-command fallbacks.

## Inspect a known stream

These examples assume an existing synthetic stream `demo:orders:events`
with small, non-sensitive entries.
Start with `redis_xlen` for the retained entry count. It is a constant-time
metadata read without payloads. Zero can mean an empty or missing key.
[XLEN](https://redis.io/docs/latest/commands/xlen/)

```json
{"name":"redis_xlen","arguments":{"key":"demo:orders:events"}}
```

Use `redis_xrange` with `count` set to a small positive integer. The bounds
are inclusive by default and entries are returned in increasing ID order.
A count caps entries, so check expected payload size separately. Avoid
unbounded ranges or scanning keys to find a stream.
[XRANGE](https://redis.io/docs/latest/commands/xrange/)

```json
{
  "name": "redis_xrange",
  "arguments": {"key":"demo:orders:events","start":"1700000000000-0","end":"1700000001000-0","count":3}
}
```

For a next page, prefix the last returned full ID with `(` in the lower
bound, for example `(1700000000000-2`. Exclusive bounds require Redis 6.2 or
later. On earlier versions, use the last ID as an inclusive lower bound and
discard a repeated boundary entry within the same small read budget.
An empty range can mean the key is missing or the bounds match no retained
entries. Check the count, bounds and retention before expanding the range.

Use `redis_xinfo_stream` with `key` when you need metadata beyond length.
It issues plain XINFO STREAM and can report a group count and include first
and last entry payloads. Verify those payloads are small and safe to disclose.
XRANGE and XINFO STREAM return formatted display text. XINFO STREAM can
look like a map under RESP3. Treat it as human-readable output and avoid
parsing it as a stable schema.
[XINFO STREAM](https://redis.io/docs/latest/commands/xinfo-stream/)

```json
{"name":"redis_xinfo_stream","arguments":{"key":"demo:orders:events"}}
```

## Distinguish delivery from acknowledgement

XRANGE inspects retained entries without changing consumer-group state.
XREADGROUP with `>` delivers entries the group has never received. Unless
`NOACK` is used, delivered entries enter the group's pending entries list
(PEL) until acknowledged. XACK clears the pending record without deleting
the stream entry. Retained length, undelivered group lag and pending work
measure different things. [XREADGROUP](https://redis.io/docs/latest/commands/xreadgroup/)

Start with the tools callable on the selected target. Use read-only
equivalents of `XINFO GROUPS`, `XINFO CONSUMERS` and `XPENDING` when available
and permitted. Use a small positive count when requesting pending-entry
details. When a needed read is unavailable or denied, ask the operator for
the relevant metadata and give advice based on what they provide. The
fixed-target pilot in this version exposes no Streams tools.

`XREADGROUP` changes delivery state and `XACK` changes pending state. Keep
both out of read-only diagnosis, along with `XGROUP CREATE`, `XGROUP DESTROY`,
writes, claims, trims and deletes.
