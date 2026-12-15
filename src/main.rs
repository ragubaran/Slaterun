use anyhow::Result;
use clap::{Parser, Subcommand};
use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::{audit, check, config, diff, sandbox, scheduler, testing, ui};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "slaterun", version, about = "Agent runtime with a built-in flight recorder")]
struct Cli {
    /// SQLite file holding runs and events
    #[arg(long, global = true, default_value = "slaterun.db")]
    db: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate a config and print its trigger table
    Check { file: PathBuf },
    /// Run a config live (or with `--tools-recorded <run-id>` serving recorded tool/MCP results)
    Run {
        file: PathBuf,
        /// Serve recorded `tool.call` and `mcp.list` outputs from an existing run
        #[arg(long = "tools-recorded")]
        tools_recorded: Option<String>,
    },
    /// Replay a recorded run without calling anything outside
    Replay { run_id: String },
    /// Continue a stopped or crashed run: serve its recorded effects, then go live
    Resume { run_id: String, file: PathBuf },
    /// Branch a recorded run at event sequence `--at <seq>` and continue live
    Fork {
        run_id: String,
        #[arg(long)]
        at: i64,
        file: PathBuf,
    },
    /// Compare two runs: shared hash prefix, board/effect changes, tokens, cost and duration
    Diff {
        old_run_id: String,
        new_run_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Freeze runs into CI fixtures (`test add`) or run the fixture suite (`test` / `test run`)
    Test {
        #[command(subcommand)]
        action: Option<TestCmd>,
        #[arg(long, default_value = "tests/slaterun")]
        dir: PathBuf,
        #[arg(long = "tools-recorded")]
        tools_recorded: Option<PathBuf>,
        #[arg(long)]
        allow_unverified: bool,
    },
    /// Check a run for repeated work, unresolved failures and an unverified finish
    Audit { run_id: String },
    /// List runs
    Runs,
    /// Print a run's events
    Show { run_id: String },
    /// Serve the trace viewer on 127.0.0.1
    Ui {
        #[arg(long, default_value_t = 7878)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum TestCmd {
    /// Export a recorded run into `<dir>/<name>.json` for offline CI regression testing
    Add {
        run_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "tests/slaterun")]
        dir: PathBuf,
    },
    /// Replay and audit every `.json` fixture in `<dir>`
    Run {
        #[arg(long, default_value = "tests/slaterun")]
        dir: PathBuf,
        #[arg(long = "tools-recorded")]
        tools_recorded: Option<PathBuf>,
        #[arg(long)]
        allow_unverified: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match real_main(Cli::parse()).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Warnings printed before a live run: `check` warnings, plus a note when a `shell` tool could rewrite the run log.
fn warn_before_run(cfg: &config::Config) {
    for w in check::check(cfg).warnings {
        eprintln!("warning: {w}");
    }
    let shell = |a: &config::AgentCfg| a.toolsets.iter().any(|t| matches!(t, config::Toolset::Shell { .. }));
    for (name, agent) in cfg.agents.iter().filter(|(_, a)| shell(a)) {
        if cfg!(target_os = "linux") && sandbox::run_log_exposed(&cfg.base_dir, cfg.sandbox_for(agent)) {
            eprintln!(
                "warning: agent `{name}` has a shell tool and the run log is inside a directory its sandbox can write (the project or a temp dir); \
                 Linux cannot protect it, so point `--db` somewhere else"
            );
        }
    }
}

async fn real_main(cli: Cli) -> Result<ExitCode> {
    sandbox::protect_run_log(&cli.db);
    match cli.cmd {
        Cmd::Check { file } => {
            let (cfg, _) = config::load(&file)?;
            let report = check::check(&cfg);
            for line in &report.table {
                println!("{line}");
            }
            for w in &report.warnings {
                println!("warning: {w}");
            }
            println!("sandbox: fs={}, net={}", cfg.sandbox.fs, cfg.sandbox.net);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Run { file, tools_recorded } => {
            let (cfg, text) = config::load(&file)?;
            warn_before_run(&cfg);
            let log = Log::open(&cli.db)?;
            let out = match tools_recorded {
                Some(from) => scheduler::run_tools_recorded(&log, &from, &cfg, &text).await?,
                None => scheduler::run(&cfg, &text, &log, Mode::Live, None).await?,
            };
            println!("run {}: {}", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Resume { run_id, file } => {
            let (cfg, text) = config::load(&file)?;
            warn_before_run(&cfg);
            let log = Log::open(&cli.db)?;
            let out = scheduler::resume(&log, &run_id, &cfg, &text).await?;
            println!("run {}: {} (resumed from {run_id})", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Fork { run_id, at, file } => {
            let (cfg, text) = config::load(&file)?;
            warn_before_run(&cfg);
            let log = Log::open(&cli.db)?;
            let out = scheduler::fork(&log, &run_id, at, &cfg, &text).await?;
            println!("run {}: {} (forked from {run_id}@#{at})", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Diff { old_run_id, new_run_id, json } => {
            let report = diff::diff_runs(&Log::open(&cli.db)?, &old_run_id, &new_run_id)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", diff::format_report(&report));
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Test { action, dir, tools_recorded, allow_unverified } => match action {
            Some(TestCmd::Add { run_id, name, dir }) => {
                let path = testing::add_fixture(&Log::open(&cli.db)?, &run_id, &dir, name.as_deref())?;
                println!("saved fixture {}", path.display());
                eprintln!("note: a fixture holds every recorded request, tool argument and model body verbatim; review it for secrets before committing");
                Ok(ExitCode::SUCCESS)
            }
            Some(TestCmd::Run { dir, tools_recorded, allow_unverified }) => {
                run_test_cli(&dir, tools_recorded.as_deref(), allow_unverified).await
            }
            None => run_test_cli(&dir, tools_recorded.as_deref(), allow_unverified).await,
        },
        Cmd::Replay { run_id } => {
            let log = Log::open(&cli.db)?;
            let (out, identical) = scheduler::replay(&log, &run_id).await?;
            let head = out.head.clone().unwrap_or_default();
            if identical {
                println!("identical (replay run {}, head {head})", out.run_id);
                Ok(ExitCode::SUCCESS)
            } else {
                let original = log.run(&run_id)?.and_then(|(i, _)| i.head).unwrap_or_default();
                println!(
                    "diverged: replay run {} head {head} != original head {original} (status {})",
                    out.run_id, out.status
                );
                Ok(ExitCode::FAILURE)
            }
        }
        Cmd::Audit { run_id } => {
            let report = audit::audit_run(&Log::open(&cli.db)?, &run_id)?;
            for (title, lines) in [("repeated work", &report.repeated), ("unresolved failures", &report.failures)] {
                println!("{title}");
                if lines.is_empty() {
                    println!("  none");
                }
                for line in lines {
                    println!("  {line}");
                }
            }
            println!("completion\n  {}", report.completion.as_deref().unwrap_or("ok"));
            println!("{}", report.summary);
            Ok(if report.clean() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Runs => {
            for r in Log::open(&cli.db)?.runs()? {
                let lineage = match (r.replay_of, r.resumed_from, r.fork_seq) {
                    (Some(o), _, _) => format!("  replay of {o}"),
                    (_, Some(o), Some(at)) => format!("  forked from {o}@#{at}"),
                    (_, Some(o), None) => format!("  resumed from {o}"),
                    _ => String::new(),
                };
                println!("{}  {:<8}  {}{lineage}", r.run_id, r.status, r.started_ms);
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Show { run_id } => {
            for e in Log::open(&cli.db)?.events(&run_id, 0)? {
                let short: String = e.payload.to_string().chars().take(120).collect();
                println!("#{:<4} {:<14} {:<12} {short}", e.seq, e.kind, e.agent.unwrap_or_default());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ui { port } => {
            ui::serve(&cli.db, port).await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn run_test_cli(
    dir: &std::path::Path,
    tools_recorded: Option<&std::path::Path>,
    allow_unverified: bool,
) -> Result<ExitCode> {
    let results = testing::run_suite(dir, tools_recorded, allow_unverified).await?;
    let mut passed = 0usize;
    for r in &results {
        let tag = if r.passed { "PASS" } else { "FAIL" };
        println!("{tag} {}: {}", r.name, r.detail);
        if r.passed {
            passed += 1;
        }
    }
    println!("{passed}/{} fixtures passed", results.len());
    Ok(if passed == results.len() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[cfg(test)]
#[path = "tests/main.rs"]
mod tests;
