---
name: expert-json
description: Model Redis JSON documents and diagnose path reads with bounded examples for the available MCP tools
---

# Redis JSON expertise

Use JSON for nested documents addressed by key and path. Reading a known field
starts with a known key. For queries across documents, see
[index-advisor](../index-advisor/SKILL.md) and [expert-search](../expert-search/SKILL.md).

## Check the target and tools

Use the operator-selected target. Read `redisctl://skills`, check
`available_tools` against the callable inventory, and call `show_policy` when
available. Confirm JSON support and the implementation version on that target
when known. JSONPath arrived in RedisJSON 2.0. When support is unknown, or a
required tool is absent or denied, continue with advice only. Keep the target
and policy in place, keep credentials out of chat and tool arguments, and avoid
raw-command fallbacks.

## Read a known field

These calls assume an existing synthetic document `demo:product:42` with a
small numeric `price`. Use a known key and a specific path. A single matched
value still costs work to serialize in proportion to its size. Wildcards and
recursive descent can traverse much of the document and return many values.
Avoid full-document reads, wildcard paths, and broad scans for diagnosis.

Use `redis_json_type` with `path` set to the expected field.

```json
{"name":"redis_json_type","arguments":{"key":"demo:product:42","path":"$.price"}}
```

Use `redis_json_get` with `paths` set to an array of explicit paths.

```json
{"name":"redis_json_get","arguments":{"key":"demo:product:42","paths":["$.price"]}}
```

## Interpret the reply

- A path starting with `$` uses JSONPath. A single-path GET returns JSON text
  containing an array of matches, even for one scalar, such as `[42]`. With
  multiple JSONPaths, the text contains an object mapping paths to arrays.
  Legacy paths such as `.price` return a bare JSON value for a single path.
  Treat the modern match array as an outer layer around each value.
  [JSON paths](https://redis.io/docs/latest/develop/data-types/json/path/) ·
  [JSON.GET](https://redis.io/docs/latest/commands/json.get/)
- GET reports a missing key as `Key 'demo:product:42' does not exist`. On an
  existing document, `[]` means no JSONPath match, `[null]` matches a JSON
  null, and `[[]]` matches an empty array.

TYPE returns protocol-dependent display text. These forms were observed on
Redis 8.10.3. Use them as diagnostic cues and read only the expected field.
[JSON.TYPE](https://redis.io/docs/latest/commands/json.type/)

| Case | RESP2 display | RESP3 display |
| --- | --- | --- |
| JSONPath matches an integer | `[integer]` | `[[integer]]` |
| JSONPath has no match | `[]` | `[[]]` |
| JSONPath matches a JSON null | `[null]` | `[[null]]` |
| Legacy path matches an integer | `integer` | `[integer]` |
| Legacy path is missing | `(nil)` | `[(nil)]` |

For no matches, check the field spelling, case, parent type and array index.
For a wrong-type or unknown-command error, check the key's Redis type or the
target's JSON support. Use [data-explorer](../data-explorer/SKILL.md) for
scoped key inspection. Keep diagnosis read-only.
