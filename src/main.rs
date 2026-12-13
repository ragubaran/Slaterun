use slaterun::effects::Mode;
use slaterun::log::Log;
use slaterun::{audit, check, config, scheduler, ui};
use anyhow::Result;
use clap::{Parser, Subcommand};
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
    /// Run a config live
    Run { file: PathBuf },
    /// Replay a recorded run without calling anything outside
    Replay { run_id: String },
    /// Continue a stopped or crashed run: serve its recorded effects, then go live
    Resume { run_id: String, file: PathBuf },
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

async fn real_main(cli: Cli) -> Result<ExitCode> {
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
        Cmd::Run { file } => {
            let (cfg, text) = config::load(&file)?;
            for w in check::check(&cfg).warnings {
                eprintln!("warning: {w}");
            }
            let log = Log::open(&cli.db)?;
            let out = scheduler::run(&cfg, &text, &log, Mode::Live, None).await?;
            println!("run {}: {}", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Resume { run_id, file } => {
            let (cfg, text) = config::load(&file)?;
            for w in check::check(&cfg).warnings {
                eprintln!("warning: {w}");
            }
            let log = Log::open(&cli.db)?;
            let out = scheduler::resume(&log, &run_id, &cfg, &text).await?;
            println!("run {}: {} (resumed from {run_id})", out.run_id, out.status);
            let ok = matches!(out.status.as_str(), "done" | "quiet");
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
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
                let replay = match (r.replay_of, r.resumed_from) {
                    (Some(o), _) => format!("  replay of {o}"),
                    (_, Some(o)) => format!("  resumed from {o}"),
                    _ => String::new(),
                };
                println!("{}  {:<8}  {}{replay}", r.run_id, r.status, r.started_ms);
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

#[cfg(test)]
#[path = "tests/main.rs"]
mod tests;
