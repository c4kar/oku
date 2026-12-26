use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use oku::config::Config;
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
    if let Err(err) = run(cli) {
        eprintln!("oku: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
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
        } => {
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
        } => {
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
        } => {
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
    }
    Ok(())
}
