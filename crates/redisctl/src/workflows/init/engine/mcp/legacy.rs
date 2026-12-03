//! Exact shell launchers emitted before the native launcher. Keep the released pins here.

use serde_json::Value;

const LOAD_FROM_ENV_FILE: &str = r#"load() { v=$(sed -n "s/^[[:space:]]*\(export[[:space:]][[:space:]]*\)\{0,1\}$1[[:space:]]*=[[:space:]]*//p" .env 2>/dev/null | tail -n 1 | sed -e "s/^\"\([^\"]*\)\".*/\1/" -e t -e "s/^'\([^']*\)'.*/\1/" -e t -e 's/[[:space:]]#.*//' -e 's/[[:space:]]*$//'); [ -z "$v" ] || export "$1=$v"; }"#;

fn launcher(keys: &[&str], command: &str) -> serde_json::Value {
    let loads: String = keys.iter().map(|key| format!(" load {key};")).collect();
    serde_json::json!({
        "command": "sh",
        "args": ["-c", format!("{LOAD_FROM_ENV_FILE};{loads} {command}")]
    })
}

const SPLIT_PASSWORD: &str = r#"REDIS_PWD=$(printf %s "$REDIS_URL" | sed -n 's~^rediss\{0,1\}://[^:@/]*:\(.*\)@.*~\1~p' | LC_ALL=C awk 'function d(c){return index("0123456789abcdef",tolower(c))-1}{s=$0;o="";while((i=index(s,"%"))>0){x=substr(s,i+1,2);if(x~/^[0-9A-Fa-f][0-9A-Fa-f]$/){o=o substr(s,1,i-1) sprintf("%c",d(substr(x,1,1))*16+d(substr(x,2,1)));s=substr(s,i+3)}else{o=o substr(s,1,i);s=substr(s,i+1)}}printf "%s",o s}'); export REDIS_PWD; url=$(printf %s "$REDIS_URL" | sed -e 's~^\(rediss\{0,1\}://[^:@/]*\):.*@~\1@~' -e 's~^\(rediss\{0,1\}://\)@~\1~')"#;

pub(super) fn entries(name: &str) -> Vec<Value> {
    match name {
        "redis" => [
            r#"exec uvx --from redis-mcp-server@latest redis-mcp-server --url "$url""#,
            r#"exec docker run --rm -i -e REDIS_PWD --add-host=host.docker.internal:host-gateway mcp/redis --url "$(printf %s "$url" | sed -E 's~^(rediss?://([^/]*@)?)(localhost|127\.0\.0\.1)([:/?#]|$)~\1host.docker.internal\4~')""#,
            r#"exec uvx --from redis-mcp-server==0.5.1 redis-mcp-server --url "$url""#,
            r#"exec docker run --rm -i -e REDIS_PWD --add-host=host.docker.internal:host-gateway mcp/redis@sha256:e886a7e9990a084a20d46adcea8e7c89d539271f1b453ffabdce4c3f96f27fa0 uv run redis-mcp-server --url "$(printf %s "$url" | sed -E 's~^(rediss?://([^/]*@)?)(localhost|127\.0\.0\.1)([:/?#]|$)~\1host.docker.internal\4~')""#,
        ]
        .into_iter()
        .map(|command| launcher(&["REDIS_URL"], &format!("{SPLIT_PASSWORD}; {command}")))
        .collect(),
        "context-retriever" => [
            r#"exec npx -y mcp-remote "$CONTEXT_RETRIEVER_MCP_URL" --header 'X-API-Key:${CONTEXT_RETRIEVER_AGENT_KEY}'"#,
            r#"exec npx -y mcp-remote@0.15.2 "$CONTEXT_RETRIEVER_MCP_URL" --header 'X-API-Key:${CONTEXT_RETRIEVER_AGENT_KEY}'"#,
        ]
        .into_iter()
        .map(|command| launcher(&["CONTEXT_RETRIEVER_MCP_URL", "CONTEXT_RETRIEVER_AGENT_KEY"], command))
        .collect(),
        _ => Vec::new(),
    }
}
