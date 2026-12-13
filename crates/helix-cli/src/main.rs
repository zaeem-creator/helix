//! `helix` CLI: tools, run, route, chat, and Jarvis DB migration.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use helix_core::boot_runtime;
use helix_core::config::HelixConfig;
use helix_core::knowledge::KnowledgeStore;
use helix_core::knowledge::distill::distill_sessions;
use helix_core::knowledge::git_export::export_to_git_markdown;
use helix_core::knowledge::inbox::ingest_path;
use helix_core::knowledge::migrate::migrate_from_jarvis;
use helix_core::knowledge::vectors::{
    OllamaEmbedder, hybrid_recall_memories, hybrid_recall_topics, reindex_embeddings,
};

#[derive(Parser)]
#[command(
    name = "helix",
    about = "Helix: Gemini-powered personal assistant and workshop control plane"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List all registered Helix tools
    Tools {
        #[arg(short, long)]
        domain: Option<String>,
    },
    /// Execute a registered Helix tool directly
    Run {
        tool: String,
        #[arg(short, long, default_value = "{}")]
        json: String,
    },
    /// Inspect how Helix routes a request (tier, model, domains, fast path)
    Route { text: String },
    /// Start an interactive streaming conversation with Helix
    Chat {
        #[arg(short, long, default_value = "cli")]
        session: String,
        #[arg(short, long, default_value = "chat")]
        mode: String,
    },
    /// Import active memories, clean topics, and human turns from legacy Jarvis SQLite
    MigrateJarvis {
        #[arg(long)]
        source: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        no_turns: bool,
    },
    /// Knowledge Base operations (stats, recall, ingest, export, reindex, distill)
    Knowledge {
        #[command(subcommand)]
        action: KnowledgeAction,
    },
    /// Run the Helix HTTP + WebSocket server (Phone PWA, Knowledge UI, Node Mesh, iMessage)
    Serve {
        #[arg(long)]
        host: Option<String>,
        #[arg(short, long)]
        port: Option<u16>,
    },
    /// Start a spoken voice session or always-listening "Hey Helix" wake mode
    Voice {
        #[arg(short, long, default_value = "voice")]
        session: String,
        /// Enable hands-free always-listening "Hey Helix" wake activation
        #[arg(long)]
        wake: bool,
        /// Microphone index (1-based) or name substring (e.g. "SIMGOT")
        #[arg(long)]
        mic: Option<String>,
        /// List available microphones on this machine and exit
        #[arg(long)]
        list_mics: bool,
        /// Speech energy threshold in dB for wake capture (default -38.0)
        #[arg(long, default_value_t = -38.0, allow_hyphen_values = true)]
        threshold: f32,
    },
}

#[derive(Subcommand)]
enum KnowledgeAction {
    /// Show counts of turns, memories, and topics
    Stats,
    /// Hybrid FTS5 + semantic recall query
    Recall {
        query: String,
        #[arg(short, long, default_value_t = 6)]
        limit: usize,
    },
    /// Ingest Markdown notes or a drop folder into Helix Knowledge Base
    Ingest {
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Export Knowledge Base to single-writer Git-backed Markdown
    Export {
        #[arg(short, long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        no_commit: bool,
        #[arg(long)]
        push: bool,
    },
    /// Compute local embeddings for unindexed memories and topics
    Reindex,
    /// Distill quiet conversation sessions into memories and topics
    Distill {
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let cfg = HelixConfig::load(None)?;

    match cli.command {
        Commands::Tools { domain } => {
            let rt = boot_runtime(cfg)?;
            let filter = domain.map(|d| vec![d]);
            let specs = rt.registry.list_specs(filter.as_deref());
            println!("Helix Tools ({}):", specs.len());
            for s in specs {
                let gate = if s.destructive {
                    "destructive"
                } else if s.destructive_when.is_some() {
                    "conditional"
                } else {
                    "safe"
                };
                println!(
                    "  [{:<12}] {:<24} ({:<11}) {}",
                    s.domain, s.name, gate, s.description
                );
            }
        }
        Commands::Run {
            tool,
            json: raw_json,
        } => {
            let params: Value = serde_json::from_str(&raw_json)?;
            let rt = boot_runtime(cfg)?;
            let out = rt.registry.call(&tool, params).await;
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Commands::Route { text } => {
            let rt = boot_runtime(cfg)?;
            let names = rt.registry.names();
            let d = rt.router.route(&text, Some(&names));
            println!("{}", serde_json::to_string_pretty(&json!(d))?);
        }
        Commands::MigrateJarvis {
            source,
            dry_run,
            no_turns,
        } => {
            let src = source.unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("jarvis")
                    .join("data")
                    .join("jarvis.db")
            });
            let kb = KnowledgeStore::open(cfg.db_file())?;
            let report = migrate_from_jarvis(&src, &kb, !no_turns, dry_run)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Commands::Knowledge { action } => match action {
            KnowledgeAction::Stats => {
                let kb = KnowledgeStore::open(cfg.db_file())?;
                println!("{}", serde_json::to_string_pretty(&kb.stats()?)?);
            }
            KnowledgeAction::Recall { query, limit } => {
                let kb = KnowledgeStore::open(cfg.db_file())?;
                let emb = OllamaEmbedder::new(
                    cfg.knowledge.embedding_endpoint.clone(),
                    cfg.knowledge.embedding_model.clone(),
                );
                let mems = hybrid_recall_memories(&kb, Some(&emb), &query, limit).await?;
                let topics = hybrid_recall_topics(&kb, Some(&emb), &query, 2).await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "memories": mems, "topics": topics }))?
                );
            }
            KnowledgeAction::Ingest { path, dry_run } => {
                let kb = KnowledgeStore::open(cfg.db_file())?;
                let rep = ingest_path(&kb, &path, dry_run)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
            KnowledgeAction::Export {
                dir,
                no_commit,
                push,
            } => {
                let target_dir = dir
                    .or_else(|| {
                        let s = cfg.knowledge.git_export_dir.trim();
                        (!s.is_empty()).then(|| PathBuf::from(s))
                    })
                    .unwrap_or_else(|| cfg.data_dir().join("knowledge-export"));
                let kb = KnowledgeStore::open(cfg.db_file())?;
                let rep = export_to_git_markdown(&kb, &target_dir, !no_commit, push)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
            KnowledgeAction::Reindex => {
                let kb = KnowledgeStore::open(cfg.db_file())?;
                let emb = OllamaEmbedder::new(
                    cfg.knowledge.embedding_endpoint.clone(),
                    cfg.knowledge.embedding_model.clone(),
                );
                let (embedded, skipped) = reindex_embeddings(&kb, &emb).await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "model": cfg.knowledge.embedding_model,
                        "embedded": embedded,
                        "skipped": skipped,
                    }))?
                );
            }
            KnowledgeAction::Distill { force } => {
                let model = cfg.router.models.background.clone();
                let rt = boot_runtime(cfg)?;
                let rep = distill_sessions(&rt.knowledge, rt.backend.as_ref(), &model, force, None)
                    .await?;
                rt.close().await;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        },
        Commands::Serve { host, port } => {
            let bind_host = host.unwrap_or_else(|| cfg.server.host.clone());
            let bind_port = port.unwrap_or(cfg.server.port);
            let rt = Arc::new(boot_runtime(cfg)?);
            helix_server::serve(rt, &bind_host, bind_port).await?;
        }
        Commands::Voice {
            session,
            wake,
            mic,
            list_mics,
            threshold,
        } => {
            if list_mics {
                let mics = helix_voice::audio::list_input_devices()?;
                if mics.is_empty() {
                    println!("No input microphones found.");
                } else {
                    println!("Available microphones ({}):", mics.len());
                    for (i, name) in mics.iter().enumerate() {
                        println!("  [{}] {}", i + 1, name);
                    }
                }
                return Ok(());
            }

            let rt = Arc::new(boot_runtime(cfg)?);
            let voice = helix_voice::VoiceSession::new(rt.clone());

            if wake {
                let mut chosen_mic = mic;
                if chosen_mic.is_none()
                    && let Ok(mics) = helix_voice::audio::list_input_devices()
                    && mics.len() > 1
                {
                    println!("Select microphone (Enter for OS default):");
                    for (i, name) in mics.iter().enumerate() {
                        println!("  [{}] {}", i + 1, name);
                    }
                    print!("mic> ");
                    io::stdout().flush()?;
                    let mut buf = String::new();
                    if io::stdin().read_line(&mut buf).is_ok() {
                        let pick = buf.trim().to_string();
                        if !pick.is_empty() {
                            chosen_mic = Some(pick);
                        }
                    }
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_sig = cancel.clone();
                tokio::spawn(async move {
                    if tokio::signal::ctrl_c().await.is_ok() {
                        cancel_sig.store(true, Ordering::SeqCst);
                    }
                });
                helix_voice::wake::run_hands_free_wake_loop(
                    &voice,
                    helix_voice::wake::WakeLoopOptions {
                        session_id: session,
                        mic_selector: chosen_mic,
                        speech_threshold_db: threshold,
                    },
                    cancel,
                )
                .await?;
                rt.close().await;
                return Ok(());
            }

            println!(
                "Helix Voice ready (session={session}). Type a prompt to hear streaming speech, '/stop' to interrupt, 'exit' to quit.\n"
            );
            let stdin = io::stdin();
            let mut lines = stdin.lock().lines();
            loop {
                print!("say> ");
                io::stdout().flush()?;
                let Some(Ok(line)) = lines.next() else {
                    break;
                };
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                if matches!(input.to_lowercase().as_str(), "exit" | "quit") {
                    break;
                }
                if input == "/stop" {
                    voice.interrupt();
                    println!("[interrupted]\n");
                    continue;
                }
                let out = voice.handle_utterance(&session, input).await;
                println!("helix> {}", out.reply);
                if out.expects_reply {
                    println!("[mic open for follow-up]");
                }
                println!("({:.2}s)\n", out.duration_s);
            }
            voice.interrupt();
            rt.close().await;
        }
        Commands::Chat { session, mode } => {
            let rt = boot_runtime(cfg)?;
            println!("Helix ready (session={session}, mode={mode}). Type 'exit' to quit.\n");
            let stdin = io::stdin();
            let mut lines = stdin.lock().lines();
            loop {
                print!("you> ");
                io::stdout().flush()?;
                let Some(Ok(line)) = lines.next() else {
                    break;
                };
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                if matches!(
                    input.to_lowercase().as_str(),
                    "exit" | "quit" | "/exit" | "/quit"
                ) {
                    break;
                }
                if input == "/reset" {
                    rt.reset_session(&session).await;
                    println!("[session reset]\n");
                    continue;
                }

                let streamed = Arc::new(AtomicBool::new(false));
                let s_flag = streamed.clone();
                let mode_c = mode.clone();
                let sink =
                    Arc::new(
                        move |evt: helix_core::backends::TurnEvent| match evt.kind.as_str() {
                            "route" => {
                                let tier = evt.data["tier"].as_str().unwrap_or("");
                                let model = evt.data["model"].as_str().unwrap_or("fast_path");
                                let reason = evt.data["reason"].as_str().unwrap_or("");
                                println!("[{tier} -> {model} | {reason}]");
                            }
                            "text_delta" => {
                                if !s_flag.swap(true, Ordering::SeqCst) {
                                    print!("helix> ");
                                }
                                print!("{}", evt.data["text"].as_str().unwrap_or(""));
                                let _ = io::stdout().flush();
                            }
                            "tool_start" => {
                                println!(
                                    "\n[running {}...]",
                                    evt.data["name"].as_str().unwrap_or("")
                                );
                            }
                            "speech_chunk" if mode_c == "voice" => {
                                println!("\n[speak] {}", evt.data["text"].as_str().unwrap_or(""));
                            }
                            _ => {}
                        },
                    );

                let cli_origin = format!(
                    "<device from=\"{}\" platform=\"{}\" client=\"cli\">The user is messaging from the local Helix CLI on {} ({}).</device>",
                    rt.config.node.name,
                    std::env::consts::OS,
                    rt.config.node.name,
                    std::env::consts::OS,
                );
                let outcome = rt
                    .ask(&session, input, &mode, &cli_origin, Some(sink))
                    .await;
                if streamed.load(Ordering::SeqCst) {
                    println!();
                } else {
                    println!("helix> {}", outcome.reply);
                }
                if !outcome.pending_spoken.is_empty() {
                    println!("[pending confirmation] {}", outcome.pending_spoken);
                }
                println!("({:.2}s)\n", outcome.duration_s);
            }
            rt.close().await;
        }
    }

    Ok(())
}
