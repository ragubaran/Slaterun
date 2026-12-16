use crate::config::{Config, ProviderCfg, ProviderKind};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    User(String),
    /// The provider's own assistant payload, sent back verbatim (keeps thinking blocks intact).
    Assistant { raw: Value },
    ToolResult { id: String, output: String, is_error: bool },
}

/// Token counts; `input` excludes cached tokens.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub raw_assistant: Value,
}

pub struct Request<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub msgs: &'a [Msg],
    pub tools: &'a [ToolDef],
    pub max_tokens: u32,
    pub extra: &'a Map<String, Value>,
    pub cache_key: &'a str,
}

#[derive(Debug, Clone)]
pub enum Provider {
    OpenAi { base_url: String, api_key_env: Option<String>, cache_key: bool, max_tokens_field: &'static str },
    Anthropic { base_url: String, api_key_env: String },
    /// Test provider: pops OpenAI-shaped responses from a JSONL file, loaded on first send.
    Script { name: String, path: PathBuf, queue: Arc<Mutex<Option<VecDeque<Value>>>> },
}

pub struct Providers {
    map: BTreeMap<String, Provider>,
}

impl Providers {
    pub fn new(cfg: &Config) -> Self {
        let openai = |base: &str, key: Option<&str>, cache_key: bool, field: &'static str| Provider::OpenAi {
            base_url: base.to_string(),
            api_key_env: key.map(str::to_string),
            cache_key,
            max_tokens_field: field,
        };
        let mut map = BTreeMap::from([
            ("openai".to_string(), openai("https://api.openai.com/v1", Some("OPENAI_API_KEY"), true, "max_completion_tokens")),
            ("fireworks".to_string(), openai("https://api.fireworks.ai/inference/v1", Some("FIREWORKS_API_KEY"), true, "max_tokens")),
            ("ollama".to_string(), openai("http://localhost:11434/v1", None, false, "max_tokens")),
            (
                "anthropic".to_string(),
                Provider::Anthropic { base_url: "https://api.anthropic.com".into(), api_key_env: "ANTHROPIC_API_KEY".into() },
            ),
        ]);
        for (name, p) in &cfg.providers {
            map.insert(name.clone(), Provider::from_cfg(name, p, &cfg.base_dir));
        }
        Self { map }
    }

    /// Splits `provider/model-id` at the first `/`.
    pub fn get<'a>(&'a self, model: &'a str) -> Result<(&'a Provider, &'a str)> {
        let (prefix, id) =
            model.split_once('/').ok_or_else(|| anyhow!("model `{model}` must look like provider/model-id"))?;
        let p = self.map.get(prefix).ok_or_else(|| anyhow!("unknown provider `{prefix}`"))?;
        Ok((p, id))
    }
}

impl Provider {
    fn from_cfg(name: &str, p: &ProviderCfg, base_dir: &Path) -> Self {
        match p.kind {
            ProviderKind::Openai => Provider::OpenAi {
                base_url: p.base_url.clone().unwrap_or_default(),
                api_key_env: p.api_key_env.clone(),
                cache_key: false,
                max_tokens_field: "max_tokens",
            },
            ProviderKind::Anthropic => Provider::Anthropic {
                base_url: p.base_url.clone().unwrap_or_else(|| "https://api.anthropic.com".into()),
                api_key_env: p.api_key_env.clone().unwrap_or_else(|| "ANTHROPIC_API_KEY".into()),
            },
            ProviderKind::Script => Provider::Script {
                name: name.to_string(),
                path: base_dir.join(p.responses.clone().unwrap_or_default()),
                queue: Arc::new(Mutex::new(None)),
            },
        }
    }

    /// URL and body. Deterministic, and contains no run IDs, paths or keys.
    pub fn render(&self, req: &Request) -> (String, Value) {
        match self {
            Provider::OpenAi { base_url, cache_key, max_tokens_field, .. } => (
                format!("{}/chat/completions", base_url.trim_end_matches('/')),
                openai_body(req, *cache_key, max_tokens_field),
            ),
            Provider::Script { name, .. } => (format!("script://{name}"), openai_body(req, false, "max_tokens")),
            Provider::Anthropic { base_url, .. } => {
                (format!("{}/v1/messages", base_url.trim_end_matches('/')), anthropic_body(req))
            }
        }
    }

    pub fn parse(&self, raw: &Value) -> Result<Reply> {
        match self {
            Provider::Anthropic { .. } => parse_anthropic(raw),
            _ => parse_openai(raw),
        }
    }

    pub async fn send(&self, client: &reqwest::Client, url: &str, body: &Value) -> Result<Value> {
        match self {
            Provider::Script { path, queue, .. } => {
                let mut q = queue.lock().expect("script queue lock");
                if q.is_none() {
                    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
                    let lines = text
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .map(serde_json::from_str::<Value>)
                        .collect::<Result<VecDeque<Value>, _>>()
                        .with_context(|| format!("parse {}", path.display()))?;
                    *q = Some(lines);
                }
                q.as_mut()
                    .and_then(VecDeque::pop_front)
                    .ok_or_else(|| anyhow!("script provider {} ran out of responses", path.display()))
            }
            Provider::OpenAi { api_key_env, .. } => {
                let mut headers = Vec::new();
                if let Some(Ok(key)) = api_key_env.as_ref().map(std::env::var) {
                    headers.push(("authorization", format!("Bearer {key}")));
                }
                post_json(client, url, body, &headers).await
            }
            Provider::Anthropic { api_key_env, .. } => {
                let key = std::env::var(api_key_env).with_context(|| format!("set {api_key_env}"))?;
                post_json(client, url, body, &[("x-api-key", key), ("anthropic-version", "2023-06-01".to_string())]).await
            }
        }
    }
}

fn openai_body(req: &Request, cache_key: bool, max_field: &str) -> Value {
    let mut messages = vec![json!({"role": "system", "content": req.system})];
    for m in req.msgs {
        messages.push(match m {
            Msg::User(text) => json!({"role": "user", "content": text}),
            Msg::Assistant { raw } => raw.clone(),
            Msg::ToolResult { id, output, .. } => json!({"role": "tool", "tool_call_id": id, "content": output}),
        });
    }
    let mut body = json!({"model": req.model, "messages": messages});
    body[max_field] = json!(req.max_tokens);
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}}))
            .collect();
    }
    if cache_key {
        body["prompt_cache_key"] = json!(req.cache_key);
    }
    for (k, v) in req.extra {
        body[k.as_str()] = v.clone();
    }
    body
}

fn anthropic_body(req: &Request) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for m in req.msgs {
        match m {
            Msg::User(text) => messages.push(json!({"role": "user", "content": [{"type": "text", "text": text}]})),
            Msg::Assistant { raw } => messages.push(json!({"role": "assistant", "content": raw})),
            Msg::ToolResult { id, output, is_error } => {
                let block = json!({"type": "tool_result", "tool_use_id": id, "content": output, "is_error": is_error});
                let merge = messages
                    .last()
                    .is_some_and(|last| last["role"] == "user" && last["content"][0]["type"] == "tool_result");
                if merge {
                    messages.last_mut().expect("checked").get_mut("content").and_then(Value::as_array_mut).expect("array").push(block);
                } else {
                    messages.push(json!({"role": "user", "content": [block]}));
                }
            }
        }
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
        "messages": messages,
        "cache_control": {"type": "ephemeral"},
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema}))
            .collect();
    }
    for (k, v) in req.extra {
        body[k.as_str()] = v.clone();
    }
    body
}

fn parse_openai(raw: &Value) -> Result<Reply> {
    let msg = &raw["choices"][0]["message"];
    if !msg.is_object() {
        bail!("response has no choices[0].message: {raw}");
    }
    let calls = msg["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .map(|c| {
                    let raw_args = &c["function"]["arguments"];
                    let args = if raw_args.is_null() {
                        json!({})
                    } else if let Some(text) = raw_args.as_str() {
                        serde_json::from_str::<Value>(text)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({"_invalid_json": text}))
                    } else if raw_args.is_object() {
                        raw_args.clone()
                    } else {
                        json!({"_invalid_json": raw_args.to_string()})
                    };
                    ToolCall {
                        id: c["id"].as_str().unwrap_or_default().to_string(),
                        name: c["function"]["name"].as_str().unwrap_or_default().to_string(),
                        args,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut raw_assistant = json!({"role": "assistant", "content": msg["content"]});
    if msg["tool_calls"].is_array() {
        raw_assistant["tool_calls"] = msg["tool_calls"].clone();
    }
    let u = &raw["usage"];
    let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
    let cached = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
    Ok(Reply {
        text: msg["content"].as_str().unwrap_or_default().to_string(),
        calls,
        usage: Usage {
            input: prompt.saturating_sub(cached),
            output: u["completion_tokens"].as_u64().unwrap_or(0),
            cache_read: cached,
            cache_write: 0,
        },
        raw_assistant,
    })
}

fn parse_anthropic(raw: &Value) -> Result<Reply> {
    let Some(content) = raw["content"].as_array() else { bail!("response has no content: {raw}") };
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => calls.push(ToolCall {
                id: block["id"].as_str().unwrap_or_default().into(),
                name: block["name"].as_str().unwrap_or_default().into(),
                args: block["input"].clone(),
            }),
            _ => {}
        }
    }
    let u = &raw["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    Ok(Reply {
        text,
        calls,
        usage: Usage {
            input: n("input_tokens"),
            output: n("output_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
        },
        raw_assistant: Value::Array(content.clone()),
    })
}

/// POST with up to 3 retries on 429 and 5xx, honouring `retry-after`.
async fn post_json(client: &reqwest::Client, url: &str, body: &Value, headers: &[(&str, String)]) -> Result<Value> {
    let mut attempt = 0u32;
    loop {
        let mut rb = client.post(url).json(body);
        for (k, v) in headers {
            rb = rb.header(*k, v);
        }
        let resp = rb.send().await.with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if status.is_success() {
            return resp.json::<Value>().await.with_context(|| format!("decode response from {url}"));
        }
        let retryable = status.as_u16() == 429 || status.is_server_error();
        let wait = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1u64 << attempt);
        let text = resp.text().await.unwrap_or_default();
        if !retryable || attempt == 3 {
            bail!("{url} returned {status}: {text}");
        }
        tokio::time::sleep(Duration::from_secs(wait.min(60))).await;
        attempt += 1;
    }
}

#[cfg(test)]
#[path = "tests/provider.rs"]
mod tests;
