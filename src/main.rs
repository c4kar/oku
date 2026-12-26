use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use oku::agent::trace::{format_trace_report, inspect_trace_file};
use oku::config::Config;
use oku::eval::{EvalOptions, format_eval_report_verbose, run_eval_suite};
use oku::store::{self, Mechanics, SessionKind, Store};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "oku", about = "Electron-free, Tern-native pedagogical learning harness driven by omp")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum MechanicsArg {
    Mc,
    Explain,
}

impl From<MechanicsArg> for Mechanics {
    fn from(v: MechanicsArg) -> Self {
        match v {
            MechanicsArg::Mc => Self::Mc,
            MechanicsArg::Explain => Self::Explain,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Start a new teaching session in Tern
    Learn {
        /// Optional topic to start learning
        topic: Option<String>,
        /// Question mechanics for this session
        #[arg(long, value_enum, default_value = "mc")]
        mechanics: MechanicsArg,
        /// Optional omp model override
        #[arg(long)]
        model: Option<String>,
        /// Optional omp thinking level override
        #[arg(long)]
        thinking: Option<String>,
        /// Optional JSONL trace file path (or set OKU_TRACE)
        #[arg(long)]
        trace: Option<PathBuf>,
    },
    /// Start a new practice session in Tern
    Practice {
        /// Optional topic or proposition target
        topic: Option<String>,
        /// Optional omp model override
        #[arg(long)]
        model: Option<String>,
        /// Optional omp thinking level override
        #[arg(long)]
        thinking: Option<String>,
        /// Optional JSONL trace file path (or set OKU_TRACE)
        #[arg(long)]
        trace: Option<PathBuf>,
    },
    /// Resume an existing session in Tern
    Resume {
        /// Session ID to resume (defaults to most recent)
        session_id: Option<String>,
        /// Optional omp model override
        #[arg(long)]
        model: Option<String>,
        /// Optional omp thinking level override
        #[arg(long)]
        thinking: Option<String>,
        /// Optional JSONL trace file path (or set OKU_TRACE)
        #[arg(long)]
        trace: Option<PathBuf>,
    },
    /// Open the Knowledge Graph explorer in Tern
    Graph,
    /// Import data from external sources
    Import {
        #[command(subcommand)]
        source: ImportSource,
    },
    /// Export Knowledge Graph and sessions to JSONL/JSON files
    Export {
        /// Destination directory
        out_dir: PathBuf,
    },
    /// List stored sessions
    Sessions {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print resolved Oku paths and detected omp binary
    Config,
    /// Run live omp prompt evaluations with Expected-vs-Actual assertions
    Eval {
        /// Optional substring filter for eval case IDs
        #[arg(long)]
        case: Option<String>,
        /// Optional omp model override
        #[arg(long)]
        model: Option<String>,
        /// Optional omp thinking level override
        #[arg(long)]
        thinking: Option<String>,
        /// Directory to persist JSONL traces for each eval case
        #[arg(long)]
        trace_dir: Option<PathBuf>,
        /// Show detailed Expected vs Actual assertions for PASS cases too
        #[arg(short, long)]
        verbose: bool,
        /// Output results as JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect structured JSONL debug traces
    Trace {
        #[command(subcommand)]
        action: TraceAction,
    },
}

#[derive(Subcommand)]
enum TraceAction {
    /// Summarize a JSONL trace timeline and flag protocol/tool anomalies
    Inspect {
        /// Path to the JSONL trace file
        path: PathBuf,
        /// Output report as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ImportSource {
    /// One-way idempotent import from a LearnHarness data or data/graph directory
    Learnharness {
        /// Path to LearnHarness data/ or data/graph/ directory
        dir: PathBuf,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("oku: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let cfg = Config::resolve();
    match cli.command {
        Commands::Config => {
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        Commands::Sessions { json } => {
            let store = Store::open(&cfg.db_path)?;
            let sessions = store.list_sessions()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
            } else if sessions.is_empty() {
                println!("No sessions yet.");
            } else {
                for s in sessions {
                    println!(
                        "{}\t{:?}\t{:?}\t{}\t{}",
                        s.id, s.kind, s.phase, s.updated_at, s.title
                    );
                }
            }
        }
        Commands::Import {
            source: ImportSource::Learnharness { dir },
        } => {
            let mut store = Store::open(&cfg.db_path)?;
            let report = store::import_lh::import_learnharness(&mut store, &dir)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::Export { out_dir } => {
            let store = Store::open(&cfg.db_path)?;
            let report = store::export::export_all(&store, &out_dir)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::Learn {
            topic,
            mechanics,
            model,
            thinking,
            trace,
        } => {
            let cfg = cfg.with_trace_path(trace);
            let store = Store::open(&cfg.db_path)?;
            let title = topic.clone().unwrap_or_else(|| "Yeni Öğrenme Oturumu".into());
            let id = format!("sess_{}", Uuid::new_v4().simple());
            let session = store.create_session(&id, SessionKind::Teach, &title, mechanics.into())?;
            oku::ui::run_session_surface(&cfg, &store, &session, model, thinking, topic)?;
        }
        Commands::Practice {
            topic,
            model,
            thinking,
            trace,
        } => {
            let cfg = cfg.with_trace_path(trace);
            let store = Store::open(&cfg.db_path)?;
            let title = topic.clone().unwrap_or_else(|| "Pratik Oturumu".into());
            let id = format!("sess_{}", Uuid::new_v4().simple());
            let session = store.create_session(&id, SessionKind::Practice, &title, Mechanics::Mc)?;
            oku::ui::run_session_surface(&cfg, &store, &session, model, thinking, topic)?;
        }
        Commands::Resume {
            session_id,
            model,
            thinking,
            trace,
        } => {
            let cfg = cfg.with_trace_path(trace);
            let store = Store::open(&cfg.db_path)?;
            let session = match session_id {
                Some(id) => store
                    .get_session(&id)?
                    .ok_or_else(|| format!("session not found: {id}"))?,
                None => store
                    .list_sessions()?
                    .into_iter()
                    .next()
                    .ok_or("no saved sessions to resume")?,
            };
            oku::ui::run_session_surface(&cfg, &store, &session, model, thinking, None)?;
        }
        Commands::Graph => {
            let store = Store::open(&cfg.db_path)?;
            oku::ui::run_graph_surface(&store)?;
        }
        Commands::Eval {
            case,
            model,
            thinking,
            trace_dir,
            verbose,
            json,
        } => {
            let opts = EvalOptions {
                model,
                thinking,
                trace_dir,
            };
            let results = run_eval_suite(&cfg, case.as_deref(), &opts);
            let all_ok = !results.is_empty() && results.iter().all(|r| r.passed);
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                print!("{}", format_eval_report_verbose(&results, verbose));
            }
            if !all_ok {
                return Ok(ExitCode::FAILURE);
            }
        }
        Commands::Trace {
            action: TraceAction::Inspect { path, json },
        } => {
            let report = inspect_trace_file(&path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", format_trace_report(&report));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}
