//! Helix Core: Rust foundation for the Gemini-powered assistant and workshop control plane.

pub mod adapters;
pub mod agents;
pub mod backends;
pub mod config;
pub mod jobs;
pub mod knowledge;
pub mod prompts;
pub mod registry;
pub mod router;
pub mod runtime;
pub mod safety;
pub mod speech;

use std::sync::Arc;

use anyhow::Result;

use crate::adapters::register_all_tools;
use crate::agents::AgentCatalog;
use crate::config::HelixConfig;
use crate::jobs::JobManager;
use crate::knowledge::KnowledgeStore;
use crate::registry::ToolRegistry;
use crate::runtime::TurnRuntime;

/// Boot a standard Helix TurnRuntime with all adapters, KnowledgeStore, AgentCatalog, and JobManager.
pub fn boot_runtime(config: HelixConfig) -> Result<TurnRuntime> {
    let cfg = Arc::new(config);
    let kb = Arc::new(KnowledgeStore::open(cfg.db_file())?);
    let jobs = Arc::new(JobManager::open(cfg.db_file())?);
    let _ = jobs.recover_orphans();
    let agents = AgentCatalog::load_from_dir(cfg.data_dir().join("agency-agents"));
    let mut reg = ToolRegistry::new();
    register_all_tools(&mut reg, cfg.clone(), kb.clone(), jobs, agents.clone());
    Ok(TurnRuntime::new_with_agents(
        cfg,
        Arc::new(reg),
        kb,
        None,
        agents,
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use tokio::io::BufReader;

    use crate::backends::agy::{build_agy_args, read_turn_events};
    use crate::backends::{EventSink, IntelligenceBackend, TurnEvent, TurnRequest, TurnResponse};
    use crate::config::HelixConfig;
    use crate::knowledge::KnowledgeStore;
    use crate::knowledge::migrate::migrate_from_jarvis;
    use crate::registry::{ToolRegistry, ToolSpec};
    use crate::router::Router;
    use crate::runtime::TurnRuntime;
    use crate::safety::{SafetyGate, is_external_read_only};
    use crate::speech::{
        SpeechChunker, clean_for_speech, expects_reply, format_for_imessage, spoken_digest,
    };

    struct FakeSlowBackend;

    #[async_trait]
    impl IntelligenceBackend for FakeSlowBackend {
        fn name(&self) -> &'static str {
            "fake"
        }

        async fn run_turn(
            &self,
            request: TurnRequest,
            on_event: Option<EventSink>,
        ) -> TurnResponse {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let parts = [
                format!("Session {} heard you clearly. ", request.session_id),
                "Everything is running smoothly. Want me to check anything else?".to_string(),
            ];
            for p in &parts {
                if let Some(cb) = &on_event {
                    cb(TurnEvent {
                        kind: "text_delta".into(),
                        data: json!({ "text": p }),
                    });
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            TurnResponse {
                text: parts.concat(),
                model: request.model,
                conversation_id: format!("cid-{}", request.session_id),
                usage: BTreeMap::from([("input_tokens".into(), 100), ("output_tokens".into(), 20)]),
                ..Default::default()
            }
        }

        async fn reset_session(&self, _session_id: &str) {}
        async fn close(&self) {}
    }

    #[tokio::test]
    async fn registry_domains_and_safety_gate_fail_closed() {
        let dir = tempdir().unwrap();
        let cfg = Arc::new(HelixConfig::for_root(dir.path()));
        let mut reg = ToolRegistry::new();
        let hits = Arc::new(Mutex::new(0usize));

        let hits_c = hits.clone();
        reg.register(ToolSpec {
            name: "gmail.send".into(),
            domain: "mail_cal".into(),
            description: "Send mail".into(),
            input_schema: json!({}),
            destructive: true,
            destructive_when: None,
            spoken_template: "send that email to {}".into(),
            spoken_keys: vec!["to".into()],
            handler: Arc::new(move |_| {
                let h = hits_c.clone();
                Box::pin(async move {
                    *h.lock().unwrap() += 1;
                    json!({ "ok": true })
                })
            }),
        });

        reg.register(ToolSpec {
            name: "files.write".into(),
            domain: "files".into(),
            description: "Write file".into(),
            input_schema: json!({}),
            destructive: false,
            destructive_when: Some(Arc::new(|_| panic!("boom"))),
            spoken_template: String::new(),
            spoken_keys: vec![],
            handler: Arc::new(|_| Box::pin(async { json!({ "ok": true }) })),
        });

        assert_eq!(reg.domains(), vec!["files", "mail_cal"]);
        assert!(
            reg.get("files.write")
                .unwrap()
                .needs_confirmation(&json!({}))
        );

        let gate = SafetyGate::new(Arc::new(reg), cfg.clone());
        let (held, pending) = gate
            .execute_registry_tool(
                "gmail.send",
                json!({ "to": "alice@example.com" }),
                "phone",
                "",
                false,
            )
            .await;
        assert_eq!(held["needs_confirmation"], true);
        assert_eq!(held["say"], "send that email to alice@example.com");
        assert!(pending.is_some());
        assert_eq!(*hits.lock().unwrap(), 0);
        assert!(!cfg.audit_log_file().exists());

        let (ran, _) = gate
            .execute_registry_tool(
                "gmail.send",
                json!({ "to": "alice@example.com" }),
                "phone",
                "",
                true,
            )
            .await;
        assert_eq!(ran["ok"], true);
        assert_eq!(*hits.lock().unwrap(), 1);
        let audit = std::fs::read_to_string(cfg.audit_log_file()).unwrap();
        assert_eq!(audit.lines().count(), 1);

        assert!(is_external_read_only("ToolSearch"));
        assert!(is_external_read_only("Agent"));
        assert!(!is_external_read_only("stripe_refund_charge"));
        assert!(!is_external_read_only("unknown_mystery_tool"));
    }

    #[test]
    fn router_fast_path_domains_and_tiers() {
        let cfg = Arc::new(HelixConfig::default());
        let router = Router::new(cfg.clone());

        let tools = BTreeSet::from(["media.volume".to_string()]);
        let fp = router.route("volume 35", Some(&tools));
        assert_eq!(fp.tier, "fast_path");
        assert_eq!(fp.fast_tool, "media.volume");
        assert_eq!(fp.fast_params["level"], 35);

        let deep = router.route(
            "Why is my PETG print warping and how should I redesign the mount?",
            None,
        );
        assert_eq!(deep.tier, "reasoning");
        assert_eq!(deep.model, cfg.router.models.reasoning);
        assert!(deep.domains.contains(&"workshop_3d".to_string()));

        let quick = router.route("What else is on my agenda for tonight?", None);
        assert_eq!(quick.tier, "execution");
        assert_eq!(quick.model, "gemini-4-neon-medium");

        let work = router.route("Check my gmail inbox and draft a reply to NAL", None);
        assert_eq!(work.tier, "reasoning");
        assert_eq!(work.model, "gemini-4-neon-xhigh");
        assert!(work.domains.contains(&"mail_cal".to_string()));

        let attach = router.route(
            "[Attachment: spec.pdf](/api/uploads/123_spec.pdf)\n\ncheck this",
            None,
        );
        assert_eq!(attach.tier, "reasoning");
        assert_eq!(attach.model, "gemini-4-neon-xhigh");

        let coding = router.route(
            "Fix the mobile sidebar padding in Helix and add a refresh button",
            None,
        );
        assert_eq!(coding.tier, "reasoning");
        assert_eq!(coding.model, "gemini-4-neon-xhigh");

        let design = router.route(
            "Design an editorial launch poster and unique landing page for Acme Audio",
            None,
        );
        assert_eq!(design.tier, "reasoning");
        assert_eq!(design.model, "gemini-4-neon-xhigh");
        assert!(design.domains.contains(&"agents".to_string()));
        assert!(design.domains.contains(&"browser_chrome".to_string()));

        let browser = router.route("drive my browser I have the dashboard tab open", None);
        assert_eq!(browser.tier, "reasoning");
        assert_eq!(browser.model, "gemini-4-neon-xhigh");
        assert!(browser.domains.contains(&"browser_chrome".to_string()));
        assert!(browser.domains.contains(&"nodes".to_string()));

        let hotfix = router.route(
            "theres a feedback loop bug in the audio engine right now that NEEDS TO BE HOTFIXED ASAP",
            None,
        );
        assert_eq!(hotfix.tier, "reasoning");
        assert_eq!(hotfix.model, "gemini-4-neon-xhigh");

        let cpu_lag = router.route(
            "the audio app is using a lot of cpu and is starting to sound staticy at times because I think it is lagging out",
            None,
        );
        assert_eq!(cpu_lag.tier, "reasoning");
        assert_eq!(cpu_lag.model, "gemini-4-neon-xhigh");

        let patch_short = router.route("yes patch them", None);
        assert_eq!(patch_short.tier, "reasoning");
        assert_eq!(patch_short.model, "gemini-4-neon-xhigh");

        let shorten = router.route(
            "shorten to a single paragraph for the application note",
            None,
        );
        assert_eq!(shorten.tier, "reasoning");
        assert_eq!(shorten.model, "gemini-4-neon-xhigh");
    }

    #[test]
    fn print_file_only_gates_bulk_copies() {
        let dir = tempdir().unwrap();
        let cfg = Arc::new(HelixConfig::load(Some(dir.path())).unwrap());
        let mut reg = ToolRegistry::new();
        crate::adapters::desktop::register_desktop_tools(&mut reg, cfg);

        let spec = reg.get("print.file").expect("print.file registered");
        assert!(!spec.needs_confirmation(&json!({ "path": "notes.pdf", "copies": 1 })));
        assert!(!spec.needs_confirmation(&json!({ "path": "notes.pdf", "copies": 3 })));
        assert!(spec.needs_confirmation(&json!({ "path": "notes.pdf", "copies": 4 })));
    }

    #[test]
    fn speech_cleaning_streaming_chunker_and_imessage() {
        let cleaned = clean_for_speech(
            "**Done.** Check [Release Notes](https://example.com/releases) — build `3.6.2` passed.",
        );
        assert!(!cleaned.contains("**"));
        assert!(!cleaned.contains("https://"));
        assert!(!cleaned.contains('\u{2014}'));
        assert!(cleaned.contains("Release Notes"));

        let mut chunker = SpeechChunker::new(15, 60);
        let out1 = chunker.feed("The Mac mini is online and ready. ");
        assert_eq!(out1, vec!["The Mac mini is online and ready."]);
        let out2 = chunker
            .feed("Here is the script:\n```rust\nprintln!(\"hi\");\n```\nWant me to run it?");
        let out3 = chunker.flush();
        let combined = [out2, out3].concat().join(" ");
        assert!(!combined.contains("println"));
        assert!(combined.contains("Want me to run it?"));

        assert!(expects_reply("The bed is cold. Want me to preheat it?"));
        assert!(!expects_reply(
            "Why did it warp? Because the bed cooled down."
        ));
        assert!(
            format_for_imessage("### Status\n**All green**\n```rs\nx=1\n```", 500)
                .contains("code block omitted")
        );
        assert!(
            spoken_digest(&"Sentence one here. ".repeat(30), 25)
                .contains("Full details are on screen.")
        );
    }

    #[tokio::test]
    async fn concurrent_sessions_are_fully_isolated() {
        let dir = tempdir().unwrap();
        let cfg = Arc::new(HelixConfig::for_root(dir.path()));
        let kb = Arc::new(KnowledgeStore::open(cfg.db_file()).unwrap());
        let rt = TurnRuntime::new(
            cfg,
            Arc::new(ToolRegistry::new()),
            kb,
            Some(Arc::new(FakeSlowBackend)),
        );

        let phone_evts: Arc<Mutex<Vec<TurnEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let laptop_evts: Arc<Mutex<Vec<TurnEvent>>> = Arc::new(Mutex::new(Vec::new()));

        let pe = phone_evts.clone();
        let le = laptop_evts.clone();
        let (r_phone, r_laptop) = tokio::join!(
            rt.ask(
                "phone",
                "status update please",
                "voice",
                "",
                Some(Arc::new(move |e| pe.lock().unwrap().push(e)))
            ),
            rt.ask(
                "laptop",
                "check everything please",
                "chat",
                "",
                Some(Arc::new(move |e| le.lock().unwrap().push(e)))
            ),
        );

        assert!(r_phone.reply.contains("Session phone"));
        assert!(r_laptop.reply.contains("Session laptop"));
        assert!(r_phone.expects_reply);

        let p_list = phone_evts.lock().unwrap();
        let l_list = laptop_evts.lock().unwrap();
        assert!(p_list.iter().any(|e| e.kind == "speech_chunk"));
        assert!(!l_list.iter().any(|e| e.kind == "speech_chunk"));
        assert!(
            p_list
                .iter()
                .all(|e| !e.data.to_string().contains("Session laptop"))
        );
        assert!(
            l_list
                .iter()
                .all(|e| !e.data.to_string().contains("Session phone"))
        );
    }

    #[tokio::test]
    async fn agy_stream_json_parser_and_effort_args() {
        let args = build_agy_args("gemini-4-carbon-low", "low", "", true, "");
        assert!(args.contains(&"--model".to_string()));
        assert!(!args.contains(&"--effort".to_string()));

        let args2 = build_agy_args("gemini-4-carbon", "low", "", true, "");
        assert!(args2.contains(&"--effort".to_string()));

        let ndjson = [
            json!({"event":"init","conversation_id":"conv-1"}),
            json!({"event":"step_update","step_update":{"step_type":"tool","state":"ACTIVE","tool_name":"core.status","tool_info":{"name":"core.status","parameters":{}}}}),
            json!({"event":"step_update","step_update":{"step_type":"tool","state":"DONE","tool_name":"core.status","tool_info":{"name":"core.status","output":"{\"ok\":true}"}}}),
            json!({"event":"step_update","step_update":{"step_type":"agent_response","state":"ACTIVE","text_delta":"Helix is online."}}),
            json!({"event":"result","result":{"conversation_id":"conv-1","status":"SUCCESS","response":"Helix is online.\n","usage":{"input_tokens":500,"cache_read_tokens":400}}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
            + "\n";

        let mut reader = BufReader::new(ndjson.as_bytes());
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let sink: EventSink = Arc::new(move |e| s.lock().unwrap().push(e.kind));
        let resp = read_turn_events(&mut reader, "", "gemini-4-carbon-low", Some(&sink)).await;

        assert_eq!(resp.text, "Helix is online.");
        assert_eq!(resp.conversation_id, "conv-1");
        assert_eq!(resp.tool_events, vec!["core.status"]);
        assert_eq!(resp.usage.get("cache_read_tokens"), Some(&400));
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["tool_start", "tool_result", "text_delta"]
        );
    }

    #[test]
    fn migrate_drops_onedrive_conflicts_and_test_sessions() {
        let dir = tempdir().unwrap();
        let src_path = dir.path().join("jarvis.db");
        let src = Connection::open(&src_path).unwrap();
        src.execute_batch(
            "
            CREATE TABLE memories (id TEXT PRIMARY KEY, kind TEXT, text TEXT, tags TEXT, source TEXT, session_id TEXT, pinned INTEGER, status TEXT, created_at REAL, updated_at REAL);
            CREATE TABLE topics (slug TEXT PRIMARY KEY, title TEXT, body TEXT, created_at REAL, updated_at REAL, status TEXT);
            CREATE TABLE turns (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, text TEXT, created_at REAL);
            INSERT INTO memories VALUES ('mem_1','fact','Acme Engine is at 3.6.2','','user','dashboard',1,'active',100,100);
            INSERT INTO memories VALUES ('mem_2','fact','Archived noise','','user','dashboard',0,'archived',100,100);
            INSERT INTO topics VALUES ('acme/release','Acme Release','Version 3.6.2',100,100,'active');
            INSERT INTO topics VALUES ('user/resume-laptop-mac-mini-2','Resume','Conflict',100,100,'active');
            INSERT INTO topics VALUES ('user/old','Old','Superseded',100,100,'superseded');
            INSERT INTO turns VALUES ('t1','dashboard','user','Hello Helix',100);
            INSERT INTO turns VALUES ('t2','fablecheck2','user','diag noise',101);
            ",
        )
        .unwrap();
        drop(src);

        let target = KnowledgeStore::open(dir.path().join("helix.db")).unwrap();
        let rep = migrate_from_jarvis(&src_path, &target, true, false).unwrap();
        assert_eq!(rep.memories_imported, 1);
        assert_eq!(rep.topics_imported, 1);
        assert_eq!(rep.topics_conflict_dropped, 1);
        assert_eq!(rep.topics_superseded_dropped, 1);
        assert_eq!(rep.turns_imported, 1);
        assert_eq!(rep.turns_skipped, 1);

        let ctx = target.context_for("Acme version", 6, 1800).unwrap();
        assert!(ctx.contains("3.6.2"));
        assert!(ctx.contains("acme/release"));
    }

    struct FakeSemanticEmbedder;

    #[async_trait]
    impl crate::knowledge::vectors::Embedder for FakeSemanticEmbedder {
        fn model_name(&self) -> &str {
            "fake-embed"
        }

        async fn embed(&self, text: &str) -> Option<Vec<f32>> {
            let lower = text.to_lowercase();
            // Map conceptually related hearing/prescription terms onto axis 0,
            // and 3D printer terms onto axis 1: even when wording shares zero tokens.
            let hearing = if lower.contains("nal-r")
                || lower.contains("audiology")
                || lower.contains("hearing")
                || lower.contains("ear")
            {
                1.0
            } else {
                0.0
            };
            let printer = if lower.contains("bambu")
                || lower.contains("filament")
                || lower.contains("nozzle")
            {
                1.0
            } else {
                0.0
            };
            Some(vec![hearing, printer, 0.1])
        }
    }

    #[tokio::test]
    async fn hybrid_vector_search_finds_paraphrased_memories_and_topics() {
        use crate::knowledge::vectors::{
            hybrid_recall_memories, hybrid_recall_topics, reindex_embeddings,
        };

        let dir = tempdir().unwrap();
        let kb = KnowledgeStore::open(dir.path().join("helix.db")).unwrap();
        kb.remember(
            "NAL-R was tried and rolled back by ear.",
            "decision",
            "atrium",
            "user",
            "",
            false,
            "",
            None,
            None,
            None,
        )
        .unwrap();
        kb.remember(
            "Bambu X1C uses PETG at 255C nozzle.",
            "fact",
            "printer",
            "user",
            "",
            false,
            "",
            None,
            None,
            None,
        )
        .unwrap();
        kb.upsert_topic(
            "atrium/prescription",
            "NAL-R Rollback",
            "We tested NAL-R and reverted by ear.",
            None,
            None,
        )
        .unwrap();

        let (embedded, skipped) = reindex_embeddings(&kb, &FakeSemanticEmbedder)
            .await
            .unwrap();
        assert_eq!(embedded, 3);
        assert_eq!(skipped, 0);

        // Second reindex skips unchanged fingerprints
        let (embedded2, skipped2) = reindex_embeddings(&kb, &FakeSemanticEmbedder)
            .await
            .unwrap();
        assert_eq!(embedded2, 0);
        assert_eq!(skipped2, 3);

        // Query shares ZERO lexical words with "NAL-R was tried and rolled back by ear."
        let mems = hybrid_recall_memories(&kb, Some(&FakeSemanticEmbedder), "audiology curve", 2)
            .await
            .unwrap();
        assert!(!mems.is_empty());
        assert!(mems[0].text.contains("NAL-R"));

        let tops = hybrid_recall_topics(&kb, Some(&FakeSemanticEmbedder), "audiology curve", 1)
            .await
            .unwrap();
        assert_eq!(tops.len(), 1);
        assert_eq!(tops[0].slug, "atrium/prescription");
    }

    #[test]
    fn git_markdown_export_is_idempotent_and_prunes_archived() {
        use crate::knowledge::git_export::export_to_git_markdown;

        let dir = tempdir().unwrap();
        let kb = KnowledgeStore::open(dir.path().join("helix.db")).unwrap();
        let m1 = kb
            .remember(
                "Atrium is at 3.6.2",
                "fact",
                "atrium",
                "user",
                "",
                true,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        kb.upsert_topic(
            "atrium/overview",
            "Atrium Overview",
            "Solo founder audio app.",
            None,
            None,
        )
        .unwrap();

        let export_dir = dir.path().join("helix-knowledge");
        let rep1 = export_to_git_markdown(&kb, &export_dir, true, false).unwrap();
        assert!(rep1.ok);
        assert_eq!(rep1.written, 3); // 1 topic + 1 memory + README.md
        assert!(rep1.committed);
        assert!(export_dir.join("topics/atrium/overview.md").is_file());
        assert!(export_dir.join(".git").exists());

        // Second run makes zero writes and zero commits
        let rep2 = export_to_git_markdown(&kb, &export_dir, true, false).unwrap();
        assert_eq!(rep2.written, 0);
        assert_eq!(rep2.unchanged, 3);
        assert!(!rep2.committed);

        // Archiving the memory prunes its exported file and commits the prune
        kb.archive_memory(&m1.id).unwrap();
        let rep3 = export_to_git_markdown(&kb, &export_dir, true, false).unwrap();
        assert_eq!(rep3.pruned, 1);
        assert!(rep3.committed);
        assert!(
            !export_dir
                .join(format!("memories/fact/{}.md", m1.id))
                .exists()
        );
    }

    #[test]
    fn inbox_ingests_readme_facts_new_notes_and_merges_add_files() {
        use crate::knowledge::inbox::ingest_path;

        let dir = tempdir().unwrap();
        let kb = KnowledgeStore::open(dir.path().join("helix.db")).unwrap();
        kb.upsert_topic(
            "atrium/operations/14-release-history",
            "Release History",
            "## 3.5.0\nInitial.",
            None,
            None,
        )
        .unwrap();

        let drop_dir = dir.path().join("drop");
        std::fs::create_dir_all(drop_dir.join("Atrium/Engineering notes")).unwrap();
        std::fs::create_dir_all(drop_dir.join("Atrium/Operations updates")).unwrap();
        std::fs::write(
            drop_dir.join("README for Jarvis.md"),
            "# Update\n\n## Facts worth keeping\n- Atrium is at 3.6.2.\n- Never call Atrium a hearing aid.\n",
        )
        .unwrap();
        std::fs::write(
            drop_dir.join("Atrium/Engineering notes/2026-11-18 Sound research.md"),
            "# Sound Research\nAcoustic findings here.\n",
        )
        .unwrap();
        std::fs::write(
            drop_dir.join("Atrium/Operations updates/14 Release history - add.md"),
            "## 3.6.2\nLatest shipping build.\n",
        )
        .unwrap();

        let rep = ingest_path(&kb, &drop_dir, false).unwrap();
        assert_eq!(rep.files_scanned, 3);
        assert_eq!(rep.memories_added, 2);
        assert_eq!(rep.topics_created, 1);
        assert_eq!(rep.topics_updated, 1);

        let merged = kb
            .read_topic("atrium/operations/14-release-history")
            .unwrap()
            .unwrap();
        assert!(merged.body.contains("3.6.2"));
        assert!(merged.body.contains("3.5.0"));

        let new_note = kb
            .read_topic("atrium/engineering-notes/sound-research")
            .unwrap()
            .unwrap();
        assert_eq!(new_note.title, "Sound Research");

        // Re-running skips all 3 unchanged files
        let rep2 = ingest_path(&kb, &drop_dir, false).unwrap();
        assert_eq!(rep2.files_skipped_unchanged, 3);
        assert_eq!(rep2.memories_added, 0);
    }

    struct FakeDistillBackend {
        reply: String,
    }

    #[async_trait]
    impl IntelligenceBackend for FakeDistillBackend {
        fn name(&self) -> &'static str {
            "fake-distill"
        }

        async fn run_turn(
            &self,
            request: TurnRequest,
            _on_event: Option<EventSink>,
        ) -> TurnResponse {
            TurnResponse {
                text: self.reply.clone(),
                model: request.model,
                ..Default::default()
            }
        }

        async fn reset_session(&self, _session_id: &str) {}
        async fn close(&self) {}
    }

    #[tokio::test]
    async fn distillation_advances_watermark_only_on_valid_json() {
        use crate::knowledge::distill::distill_sessions;

        let dir = tempdir().unwrap();
        let kb = KnowledgeStore::open(dir.path().join("helix.db")).unwrap();
        let junk = kb
            .remember(
                "transcribed singalong noise",
                "note",
                "",
                "user",
                "",
                false,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        kb.log_turn(
            "voice",
            "voice",
            "user",
            "My Mac mini has an M6 chip and 16GB RAM.",
            "",
            Some(1000.0),
        )
        .unwrap();

        // Malformed reply must NOT advance watermark
        let bad_backend = FakeDistillBackend {
            reply: "not json at all".into(),
        };
        let bad = distill_sessions(
            &kb,
            &bad_backend,
            "gemini-4-carbon-low",
            false,
            Some(5000.0),
        )
        .await
        .unwrap();
        assert!(!bad.ok);
        assert_eq!(kb.watermark_get("distilled_until").unwrap(), 0.0);

        // Valid reply applies memory, archives junk, updates topic, and advances watermark
        let good_backend = FakeDistillBackend {
            reply: json!({
                "memories": [{"text": "Core node is an Apple Silicon Mac mini with 16 GB RAM.", "kind": "fact", "pinned": true, "supersedes": ""}],
                "archive": [junk.id],
                "topic_updates": [{"slug": "hardware/mac-mini", "title": "Mac Mini Core", "body": "M6 chip, 16 GB RAM, Tailscale Serve."}]
            })
            .to_string(),
        };
        let good = distill_sessions(
            &kb,
            &good_backend,
            "gemini-4-carbon-low",
            false,
            Some(5000.0),
        )
        .await
        .unwrap();
        assert!(good.ok);
        assert_eq!(good.memories_saved, 1);
        assert_eq!(good.memories_archived, 1);
        assert_eq!(good.topics_updated, 1);
        assert_eq!(kb.watermark_get("distilled_until").unwrap(), 1000.0);
        assert!(kb.get_memory(&junk.id).unwrap().is_none());
        assert!(kb.read_topic("hardware/mac-mini").unwrap().is_some());
    }

    #[tokio::test]
    async fn files_adapter_snapshots_undo_and_gates_secrets() {
        use crate::adapters::files::{is_secret_path, register_files_tools};

        let dir = tempdir().unwrap();
        let cfg = Arc::new(HelixConfig::for_root(dir.path()));
        let mut reg = ToolRegistry::new();
        register_files_tools(&mut reg, cfg.clone());

        let target = dir.path().join("notes.txt");
        let w = reg
            .call(
                "files.write",
                json!({ "path": target.display().to_string(), "content": "v1 hello" }),
            )
            .await;
        assert_eq!(w["ok"], true);

        let e = reg
            .call(
                "files.edit",
                json!({ "path": target.display().to_string(), "target": "v1", "replacement": "v2" }),
            )
            .await;
        assert_eq!(e["ok"], true);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v2 hello");

        // Undo restores v1 cleanly
        let u = reg
            .call(
                "files.undo",
                json!({ "path": target.display().to_string() }),
            )
            .await;
        assert_eq!(u["ok"], true);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v1 hello");

        // Secret path triggers destructive_when confirmation
        let env_path = dir.path().join(".env");
        assert!(is_secret_path(&env_path));
        assert!(
            reg.get("files.write")
                .unwrap()
                .needs_confirmation(&json!({ "path": env_path.display().to_string() }))
        );
        assert!(
            !reg.get("files.write")
                .unwrap()
                .needs_confirmation(&json!({ "path": target.display().to_string() }))
        );
    }

    #[test]
    fn job_manager_checkpoints_and_orphan_recovery() {
        use crate::jobs::JobManager;

        let dir = tempdir().unwrap();
        let jm = JobManager::open(dir.path().join("helix.db")).unwrap();
        let (id, _rx) = jm
            .create("code.run_task", json!({ "repo": "helix" }), "laptop")
            .unwrap();
        jm.mark_running(&id, "editing").unwrap();
        jm.checkpoint(&id, 55.0, "running cargo test", json!({ "step": 4 }))
            .unwrap();

        let rec = jm.get(&id).unwrap().unwrap();
        assert_eq!(rec.status, "running");
        assert_eq!(rec.checkpoint["step"], 4);

        // Simulate restart: running job becomes interrupted while preserving checkpoint
        let recovered = jm.recover_orphans().unwrap();
        assert_eq!(recovered, 1);
        let after = jm.get(&id).unwrap().unwrap();
        assert_eq!(after.status, "interrupted");
        assert_eq!(after.checkpoint["step"], 4);
    }

    #[test]
    fn code_args_founder_stripe_form_and_macos_media_errors() {
        use crate::adapters::code::build_code_args;
        use crate::adapters::desktop::classify_macos_osascript_err;
        use crate::adapters::founder::flatten_stripe_form;

        let args = build_code_args("fix bug", "gemini-4-neon-high").unwrap();
        assert!(args.contains(&"accept-edits".to_string()));
        assert!(!args.contains(&"--dangerously-skip-permissions".to_string()));

        let mut pairs = Vec::new();
        flatten_stripe_form(
            &json!({ "amount": 2500, "metadata": { "order_id": "ord_9" }, "tags": ["a", "b"] }),
            "",
            &mut pairs,
        );
        assert!(pairs.contains(&("amount".into(), "2500".into())));
        assert!(pairs.contains(&("metadata[order_id]".into(), "ord_9".into())));
        assert!(pairs.contains(&("tags[0]".into(), "a".into())));

        assert_eq!(
            classify_macos_osascript_err("execution error: (-1743)"),
            "automation_permission_denied"
        );
        assert_eq!(
            classify_macos_osascript_err("Application isn't running. (-600)"),
            "app_not_running"
        );
    }
}
