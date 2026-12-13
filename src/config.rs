use crate::board::{self, Fields, Kinds};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const BUILTIN_PROVIDERS: [&str; 4] = ["openai", "anthropic", "ollama", "fireworks"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub models: BTreeMap<String, Price>,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderCfg>,
    pub board: Kinds,
    #[serde(default)]
    pub functions: BTreeMap<String, FunctionCfg>,
    #[serde(default)]
    pub sandbox: SandboxCfg,
    pub agents: BTreeMap<String, AgentCfg>,
    pub run: RunCfg,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cached_input: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    Script,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCfg {
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub responses: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxFs {
    #[default]
    WorkspaceWrite,
    ReadOnly,
    Off,
}

impl std::fmt::Display for SandboxFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SandboxFs::WorkspaceWrite => f.write_str("workspace-write"),
            SandboxFs::ReadOnly => f.write_str("read-only"),
            SandboxFs::Off => f.write_str("off"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxNet {
    #[default]
    Deny,
    Allow,
}

impl std::fmt::Display for SandboxNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SandboxNet::Deny => f.write_str("deny"),
            SandboxNet::Allow => f.write_str("allow"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCfg {
    #[serde(default)]
    pub fs: SandboxFs,
    #[serde(default)]
    pub net: SandboxNet,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub writable: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approve {
    #[default]
    Ask,
    Auto,
    Deny,
}

fn approve_auto() -> Approve {
    Approve::Auto
}
fn default_timeout() -> u64 {
    30
}
fn default_max_tokens() -> u32 {
    16_000
}
fn default_max_turns() -> u32 {
    20
}
fn default_loop_threshold() -> u32 {
    3
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionCfg {
    pub description: String,
    #[serde(default)]
    pub input: Fields,
    pub run: Vec<String>,
    #[serde(default = "approve_auto")]
    pub approve: Approve,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Trigger {
    Kind(String),
    Min { kind: String, min: usize },
}

impl Trigger {
    pub fn kind(&self) -> &str {
        match self {
            Trigger::Kind(k) | Trigger::Min { kind: k, .. } => k,
        }
    }
    pub fn min(&self) -> usize {
        match self {
            Trigger::Kind(_) => 1,
            Trigger::Min { min, .. } => *min,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Toolset {
    Think,
    Fs {
        #[serde(default)]
        approve: Approve,
    },
    Shell {
        #[serde(default)]
        approve: Approve,
    },
    Mcp {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        approve: Approve,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewCfg {
    pub max: usize,
    #[serde(default)]
    pub pin: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCfg {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub run: Option<Vec<String>>,
    #[serde(default)]
    pub instruction: String,
    pub on: Trigger,
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub view: Option<ViewCfg>,
    #[serde(default)]
    pub sandbox: Option<SandboxCfg>,
    #[serde(default)]
    pub toolsets: Vec<Toolset>,
    #[serde(default)]
    pub functions: Vec<String>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    #[serde(default = "default_loop_threshold")]
    pub loop_threshold: u32,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCfg {
    #[serde(default)]
    pub post: BTreeMap<String, Value>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub budget: BudgetCfg,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetCfg {
    #[serde(default)]
    pub usd: Option<f64>,
    #[serde(default)]
    pub steps: Option<u32>,
}

/// Loads a config file; relative paths in it resolve against its directory.
pub fn load(path: &Path) -> Result<(Config, String)> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let base = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok((parse(&text, base)?, text))
}

pub fn parse(text: &str, base_dir: &Path) -> Result<Config> {
    let mut cfg: Config = serde_yaml_ng::from_str(text).context("invalid config")?;
    cfg.base_dir = base_dir.to_path_buf();
    let errors = validate(&cfg);
    if !errors.is_empty() {
        bail!("config errors:\n  - {}", errors.join("\n  - "));
    }
    Ok(cfg)
}

impl Config {
    /// Effective sandbox policy for `agent`: agent override if present, else top-level default.
    pub fn sandbox_for<'a>(&'a self, agent: &'a AgentCfg) -> &'a SandboxCfg {
        agent.sandbox.as_ref().unwrap_or(&self.sandbox)
    }
}

fn validate_sandbox(scope: &str, sb: &SandboxCfg, errs: &mut Vec<String>) {
    for var in &sb.env {
        if var.is_empty() || var.contains('=') || var.contains('\0') {
            errs.push(format!("{scope}: invalid env variable name `{var}`"));
        }
    }
    for p in &sb.writable {
        if p.as_os_str().is_empty() {
            errs.push(format!("{scope}: `writable` path must not be empty"));
        }
    }
}

/// All semantic errors at once; empty means valid.
pub fn validate(cfg: &Config) -> Vec<String> {
    let mut errs = Vec::new();
    validate_sandbox("sandbox", &cfg.sandbox, &mut errs);
    let known = |k: &str| cfg.board.contains_key(k);
    for (model, p) in &cfg.models {
        for (field, v) in [("input", p.input), ("output", p.output)] {
            if v < 0.0 {
                errs.push(format!("model `{model}`: `{field}` price must not be negative"));
            }
        }
        for (field, v) in [("cached_input", p.cached_input), ("cache_write", p.cache_write)] {
            if v.is_some_and(|v| v < 0.0) {
                errs.push(format!("model `{model}`: `{field}` price must not be negative"));
            }
        }
    }
    for (name, a) in &cfg.agents {
        if a.model.is_some() == a.run.is_some() {
            errs.push(format!("agent `{name}`: set exactly one of `model` and `run`"));
        }
        if a.run.as_ref().is_some_and(Vec::is_empty) {
            errs.push(format!("agent `{name}`: `run` is empty"));
        }
        if a.on.min() == 0 {
            errs.push(format!("agent `{name}`: `on.min` must be at least 1"));
        }
        if a.max_tokens == 0 {
            errs.push(format!("agent `{name}`: `max_tokens` must be at least 1"));
        }
        if a.max_turns == 0 {
            errs.push(format!("agent `{name}`: `max_turns` must be at least 1"));
        }
        if a.loop_threshold == 0 {
            errs.push(format!("agent `{name}`: `loop_threshold` must be at least 1"));
        }
        if a.timeout_secs == 0 {
            errs.push(format!("agent `{name}`: `timeout_secs` must be at least 1"));
        }
        if let Some(v) = &a.view {
            if v.max == 0 {
                errs.push(format!("agent `{name}`: `view.max` must be at least 1"));
            }
            for k in &v.pin {
                if !known(k) {
                    errs.push(format!("agent `{name}`: unknown kind `{k}`"));
                }
            }
        }
        if let Some(sb) = &a.sandbox {
            validate_sandbox(&format!("agent `{name}` sandbox"), sb, &mut errs);
        }
        let kinds = std::iter::once(a.on.kind())
            .chain(a.reads.iter().map(String::as_str))
            .chain(a.writes.iter().map(String::as_str));
        for k in kinds {
            if !known(k) {
                errs.push(format!("agent `{name}`: unknown kind `{k}`"));
            }
        }
        for f in &a.functions {
            if !cfg.functions.contains_key(f) {
                errs.push(format!("agent `{name}`: unknown function `{f}`"));
            }
        }
        if let Some(model) = &a.model {
            match model.split_once('/') {
                Some((prefix, id)) if !id.is_empty() => {
                    if !BUILTIN_PROVIDERS.contains(&prefix) && !cfg.providers.contains_key(prefix) {
                        errs.push(format!("agent `{name}`: unknown provider `{prefix}`"));
                    }
                    if cfg.run.budget.usd.is_some() && !cfg.models.contains_key(model) {
                        errs.push(format!("agent `{name}`: budget.usd is set but `models` has no price for `{model}`"));
                    }
                }
                _ => errs.push(format!("agent `{name}`: model `{model}` must look like provider/model-id")),
            }
        }
    }
    for (name, f) in &cfg.functions {
        if f.run.is_empty() {
            errs.push(format!("function `{name}`: `run` is empty"));
        }
    }
    for (name, p) in &cfg.providers {
        match p.kind {
            ProviderKind::Openai if p.base_url.is_none() => {
                errs.push(format!("provider `{name}`: kind openai needs base_url"))
            }
            ProviderKind::Script if p.responses.is_none() => {
                errs.push(format!("provider `{name}`: kind script needs responses"))
            }
            _ => {}
        }
    }
    for (kind, data) in &cfg.run.post {
        if let Err(e) = board::validate(&cfg.board, kind, data) {
            errs.push(format!("run.post `{kind}`: {e}"));
        }
    }
    if let Some(u) = &cfg.run.until
        && !known(u)
    {
        errs.push(format!("run.until: unknown kind `{u}`"));
    }
    errs
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
models:
  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }
board:
  question: { text: string }
  finding: { claim: string, source: string }
  answer: { text: string }
functions:
  lookup: { description: Look up., input: { email: string }, run: [./lookup] }
agents:
  researcher:
    model: anthropic/claude-sonnet-5-5
    on: question
    reads: [question, finding]
    writes: [finding]
    toolsets: [{ type: think }, { type: shell, approve: auto }, { type: mcp, command: npx, args: [srv] }]
    functions: [lookup]
  writer:
    model: anthropic/claude-sonnet-5-5
    on: { kind: finding, min: 3 }
    writes: [answer]
  validator:
    run: [python3, v.py]
    on: answer
    writes: [question]
run:
  post: { question: { text: "why?" } }
  until: answer
  budget: { usd: 1.5, steps: 10 }
"#;

    fn errors_of(yaml: &str) -> String {
        format!("{:#}", parse(yaml, Path::new(".")).unwrap_err())
    }

    #[test]
    fn parses_a_full_config_with_defaults() {
        let cfg = parse(GOOD, Path::new("/proj")).unwrap();
        let r = &cfg.agents["researcher"];
        assert_eq!(r.on, Trigger::Kind("question".into()));
        assert_eq!((r.max_tokens, r.max_turns, r.loop_threshold, r.timeout_secs), (16_000, 20, 3, 30));
        assert_eq!(r.toolsets[1], Toolset::Shell { approve: Approve::Auto });
        assert_eq!(r.toolsets[2], Toolset::Mcp { command: "npx".into(), args: vec!["srv".into()], approve: Approve::Ask });
        let w = &cfg.agents["writer"];
        assert_eq!((w.on.kind(), w.on.min()), ("finding", 3));
        assert_eq!(cfg.functions["lookup"].approve, Approve::Auto);
        assert_eq!(cfg.run.budget.usd, Some(1.5));
        assert_eq!(cfg.base_dir, PathBuf::from("/proj"));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(errors_of(&GOOD.replace("reads: [question, finding]", "raeds: [question]")).contains("unknown field `raeds`"));
        assert!(errors_of(&GOOD.replace("{ type: shell, approve: auto }", "{ type: shell, aprove: auto }")).contains("unknown field `aprove`"));
        let e = errors_of(&GOOD.replace("on: { kind: finding, min: 3 }", "on: { kind: finding, min: 3, typo: 1 }"));
        assert!(e.contains("did not match any variant of untagged enum Trigger"), "{e}");
    }

    #[test]
    fn reports_semantic_errors_together() {
        let bad = GOOD
            .replace("    run: [python3, v.py]\n", "    run: [python3, v.py]\n    model: anthropic/claude-sonnet-5-5\n")
            .replace("writes: [answer]", "writes: [answr]")
            .replace("model: anthropic/claude-sonnet-5-5\n    on: question", "model: nope-model\n    on: question");
        let e = errors_of(&bad);
        assert!(e.contains("agent `validator`: set exactly one of `model` and `run`"), "{e}");
        assert!(e.contains("agent `writer`: unknown kind `answr`"), "{e}");
        assert!(e.contains("model `nope-model` must look like provider/model-id"), "{e}");
    }

    #[test]
    fn budget_needs_prices_and_post_must_match_its_kind() {
        let no_prices = GOOD.replace(
            "models:\n  anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }\n",
            "models: {}\n",
        );
        assert!(errors_of(&no_prices).contains("no price for `anthropic/claude-sonnet-5-5`"));
        let bad_post = GOOD.replace("question: { text: \"why?\" }", "question: { txt: \"why?\" }");
        assert!(errors_of(&bad_post).contains("run.post `question`"));
    }

    #[test]
    fn rejects_negative_prices_and_zero_numeric_bounds() {
        let bad_price = GOOD.replace(
            "anthropic/claude-sonnet-5-5: { input: 2.0, output: 10.0, cached_input: 0.2 }",
            "anthropic/claude-sonnet-5-5: { input: -2.0, output: 10.0, cached_input: 0.2 }",
        );
        let e = errors_of(&bad_price);
        assert!(e.contains("model `anthropic/claude-sonnet-5-5`: `input` price must not be negative"), "{e}");

        let zero_timeout = GOOD.replace("run: [python3, v.py]", "run: [python3, v.py]\n    timeout_secs: 0");
        let e = errors_of(&zero_timeout);
        assert!(e.contains("agent `validator`: `timeout_secs` must be at least 1"), "{e}");

        let zero_turns = GOOD.replace("run: [python3, v.py]", "run: [python3, v.py]\n    max_turns: 0");
        let e = errors_of(&zero_turns);
        assert!(e.contains("agent `validator`: `max_turns` must be at least 1"), "{e}");
    }

    #[test]
    fn configured_providers_need_their_fields() {
        let yaml = format!("providers:\n  local: {{ kind: openai }}\n  fake: {{ kind: script }}\n{GOOD}");
        let e = errors_of(&yaml);
        assert!(e.contains("provider `local`: kind openai needs base_url"), "{e}");
        assert!(e.contains("provider `fake`: kind script needs responses"), "{e}");
    }
}
