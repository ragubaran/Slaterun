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
    /// Reach only the hosts in `net_allow`, through a loopback proxy the runtime starts for the child.
    Proxy,
}

impl std::fmt::Display for SandboxNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SandboxNet::Deny => f.write_str("deny"),
            SandboxNet::Allow => f.write_str("allow"),
            SandboxNet::Proxy => f.write_str("proxy"),
        }
    }
}

/// One `sandbox.net_allow` entry: a bare host, or a host with the ports it may be reached on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum NetAllow {
    Host(String),
    Rule {
        host: String,
        #[serde(default)]
        ports: Vec<u16>,
    },
}

impl NetAllow {
    pub fn host(&self) -> &str {
        match self {
            NetAllow::Host(h) | NetAllow::Rule { host: h, .. } => h,
        }
    }
    pub fn ports(&self) -> &[u16] {
        match self {
            NetAllow::Host(_) => &[],
            NetAllow::Rule { ports, .. } => ports,
        }
    }
}

fn net_default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxCfg {
    #[serde(default)]
    pub fs: SandboxFs,
    #[serde(default)]
    pub net: SandboxNet,
    /// Hosts reachable when `net: proxy`. Ignored otherwise.
    #[serde(default)]
    pub net_allow: Vec<NetAllow>,
    /// Block loopback, link-local, RFC 1918 and the cloud metadata address even if `net_allow` names them,
    /// checked against the address actually resolved (so DNS rebinding cannot bypass it).
    #[serde(default = "net_default_true")]
    pub net_deny_private: bool,
    /// Record a `net.request` event per connect attempt.
    #[serde(default = "net_default_true")]
    pub net_log: bool,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub writable: Vec<PathBuf>,
}

impl Default for SandboxCfg {
    fn default() -> Self {
        Self {
            fs: SandboxFs::default(),
            net: SandboxNet::default(),
            net_allow: Vec::new(),
            net_deny_private: true,
            net_log: true,
            env: Vec::new(),
            writable: Vec::new(),
        }
    }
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
    if !sb.net_allow.is_empty() && sb.net != SandboxNet::Proxy {
        errs.push(format!("{scope}: `net_allow` only applies when `net: proxy`"));
    }
    for rule in &sb.net_allow {
        let host = rule.host();
        if host.is_empty() || host.chars().any(char::is_whitespace) || host.contains('/') {
            errs.push(format!("{scope}: invalid `net_allow` host `{host}`"));
        }
        if rule.ports().contains(&0) {
            errs.push(format!("{scope}: `net_allow` port must be 1-65535, got 0 for `{host}`"));
        }
    }
}

/// All semantic errors at once; empty means valid.
pub fn validate(cfg: &Config) -> Vec<String> {
    let mut errs = Vec::new();
    validate_sandbox("sandbox", &cfg.sandbox, &mut errs);
    let known = |k: &str| cfg.board.contains_key(k);
    if cfg.run.budget.usd.is_some_and(|u| !u.is_finite() || u < 0.0) {
        errs.push("`run.budget.usd` must be a finite, non-negative number".into());
    }
    for (model, p) in &cfg.models {
        for (field, v) in [("input", p.input), ("output", p.output)] {
            if !v.is_finite() || v < 0.0 {
                errs.push(format!("model `{model}`: `{field}` price must be a finite, non-negative number"));
            }
        }
        for (field, v) in [("cached_input", p.cached_input), ("cache_write", p.cache_write)] {
            if v.is_some_and(|v| !v.is_finite() || v < 0.0) {
                errs.push(format!("model `{model}`: `{field}` price must be a finite, non-negative number"));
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
        // The budget reserves from `max_tokens`; an `extra` override would silently raise the real limit.
        for k in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
            if a.extra.contains_key(k) {
                errs.push(format!("agent `{name}`: set `max_tokens` on the agent, not `{k}` under `extra`"));
            }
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
#[path = "tests/config.rs"]
mod tests;
