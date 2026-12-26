//! Token and cost figures an agent prints about its own run.
use serde_json::Value;

#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub(super) struct Usage {
    pub total_tokens: Option<u64>,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub tool_calls: u64,
    pub requests: Option<u64>,
    /// The agent itself reported that the run broke, for example a rate limit.
    pub broken: bool,
}

/// Reads `claude -p --output-format json|stream-json`, `codex exec --json`, `syc --json` and
/// `{"superfine":{"total_tokens":1,"cost_usd":0.1}}` from any other program.
pub(super) fn parse(stdout: &str) -> Usage {
    let mut usage = Usage::default();
    if let Ok(v) = serde_json::from_str::<Value>(stdout) {
        read(&v, &mut usage);
        return usage;
    }
    for line in stdout.lines().filter(|l| l.starts_with('{')) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            read(&v, &mut usage);
        }
    }
    usage
}

fn read(v: &Value, out: &mut Usage) {
    if let Some(list) = v.as_array() {
        list.iter().for_each(|v| read(v, out));
        return;
    }
    let own = &v["superfine"];
    if own.is_object() {
        out.total_tokens = own["total_tokens"].as_u64();
        out.output_tokens = own["output_tokens"].as_u64().unwrap_or(0);
        out.cost_usd = own["cost_usd"].as_f64();
        out.tool_calls = own["tool_calls"].as_u64().unwrap_or(0);
        return;
    }
    let u = &v["usage"];
    let n = |key: &str| u[key].as_u64().unwrap_or(0);
    match v["type"].as_str() {
        Some("result") => {
            out.cache_write = n("cache_creation_input_tokens");
            out.cache_read = n("cache_read_input_tokens");
            out.output_tokens = n("output_tokens");
            out.total_tokens = u["input_tokens"]
                .as_u64()
                .map(|input| input + out.cache_write + out.cache_read + out.output_tokens);
            out.cost_usd = v["total_cost_usd"].as_f64();
            out.requests = v["num_turns"].as_u64();
            out.broken = v["is_error"] == true;
        }
        // Cached input is part of input_tokens here. There is no price.
        Some("turn.completed") => {
            out.cache_read += n("cached_input_tokens");
            out.output_tokens += n("output_tokens");
            out.total_tokens =
                Some(out.total_tokens.unwrap_or(0) + n("input_tokens") + n("output_tokens"));
            out.requests = Some(out.requests.unwrap_or(0) + 1);
        }
        Some("turn.failed") => out.broken = true,
        // SynergyCoder: input excludes cache hits, one `agent_done` per agent run, no price.
        Some("agent_done") => {
            let u = &v["totalUsage"];
            let n = |key: &str| u[key].as_u64().unwrap_or(0);
            let (read, write, output) = (n("cacheRead"), n("cacheWrite"), n("outputTokens"));
            out.cache_read += read;
            out.cache_write += write;
            out.output_tokens += output;
            if let Some(input) = u["inputTokens"].as_u64() {
                out.total_tokens =
                    Some(out.total_tokens.unwrap_or(0) + input + read + write + output);
            }
            out.requests = Some(out.requests.unwrap_or(0) + v["totalTurns"].as_u64().unwrap_or(0));
        }
        Some("tool_call_start") => out.tool_calls += 1,
        Some("item.completed") if v["item"]["type"] == "command_execution" => out.tool_calls += 1,
        Some("assistant") => {
            let parts = v["message"]["content"].as_array();
            out.tool_calls += parts
                .into_iter()
                .flatten()
                .filter(|p| p["type"] == "tool_use")
                .count() as u64;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_codex_and_own_lines() {
        let claude = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"},{"type":"text"}]}}"#,
            "\n",
            r#"{"type":"result","is_error":false,"num_turns":3,"total_cost_usd":0.02,"usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":5}}"#
        );
        let u = parse(claude);
        assert_eq!((u.total_tokens, u.cost_usd), (Some(65), Some(0.02)));
        assert_eq!((u.tool_calls, u.requests, u.broken), (1, Some(3), false));
        let codex = concat!(
            r#"{"type":"item.completed","item":{"type":"command_execution"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":7}}"#
        );
        let u = parse(codex);
        assert_eq!(
            (u.total_tokens, u.cache_read, u.cost_usd),
            (Some(107), 60, None)
        );
        let own = "log line\n{\"superfine\":{\"total_tokens\":9,\"cost_usd\":0.5}}\n";
        assert_eq!(parse(own).total_tokens, Some(9));
        assert_eq!(parse("plain text"), Usage::default());
        assert!(parse(r#"{"type":"result","is_error":true}"#).broken);
    }

    #[test]
    fn reads_syc_json_lines() {
        let syc = concat!(
            r#"{"type":"tool_call_start","toolCallId":"a","name":"read"}"#,
            "\n",
            r#"{"type":"tool_call_end","toolCallId":"a"}"#,
            "\n",
            r#"{"type":"turn_end","usage":{"inputTokens":10,"outputTokens":5}}"#,
            "\n",
            r#"{"type":"agent_done","totalTurns":2,"totalUsage":{"inputTokens":10,"cacheRead":30,"cacheWrite":20,"outputTokens":5}}"#
        );
        let u = parse(syc);
        assert_eq!((u.total_tokens, u.cost_usd), (Some(65), None));
        assert_eq!((u.cache_read, u.cache_write, u.output_tokens), (30, 20, 5));
        assert_eq!((u.tool_calls, u.requests, u.broken), (1, Some(2), false));
        // Without input tokens the total stays unknown instead of too low.
        let partial = r#"{"type":"agent_done","totalTurns":1,"totalUsage":{"outputTokens":5}}"#;
        assert_eq!(parse(partial).total_tokens, None);
    }
}
