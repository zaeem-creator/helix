# Helix: Architecture and Conventions

Helix is a Gemini-powered personal assistant and workshop control plane, built as a Rust Cargo workspace + Tauri 2 desktop app.

## Core Design Rules

- **Single-writer Mac mini Core (`core-node`, Apple Silicon):** Owns `data/helix.db`, embeddings, Git Markdown export (`~/helix-knowledge/`), 24/7 watchers, and the iMessage bridge. Never uses OneDrive dual-writes.
- **Thin Bodies (`laptop` Windows, `mobile` iOS PWA):** Connect over Tailscale Serve HTTPS (`tailscale serve`). Bodies execute local OS tools via RPC and fall back locally only when Core is unreachable.
- **Subscription-backed Gemini Brain (`agy`):** Persistent per-session `agy --input-format stream-json --output-format stream-json` workers with prompt caching. Only pass `--effort` when the model ID does not already end with an effort suffix (`-low`, `-medium`, `-high`, `-xhigh`, `-max`).
- **Concurrency safety:** Every session holds its own async `Mutex<SessionState>` and isolated `PendingAction`. Never store per-turn state on a shared singleton.
- **Safety and audit:** Destructive tools set `destructive: true` or a fail-closed `destructive_when` predicate. `actions.log` records only real state-changing tool executions, never internal read/search tools.
- **Conversational voice and chat:** Lead with the answer, use natural contractions, no filler, no em-dashes, and stream clause-level `speech_chunk` events on `voice` turns.

## Workspace Layout

- `crates/helix-core`: Core library (config, registry, safety, speech, router, prompts, knowledge store + vectors + Git export + inbox + distill + Jarvis migrator, `agy` backend, jobs, adapters, runtime).
- `crates/helix-cli`: Native `helix` CLI binary (`tools`, `run`, `route`, `chat`, `voice`, `serve`, `knowledge`, `migrate-jarvis`).
- `crates/helix-server`: Axum HTTP/WebSocket server, fail-closed Tailscale auth, Core/Body mesh hub, 80ms wake arbitrator, Mac mini iMessage bridge, 24/7 Core scheduler, embedded desktop/mobile PWA, Knowledge UI.
- `crates/helix-voice`: Native `cpal` audio capture, energy VAD, local `whisper-cli` STT wrapper + hallucination filter, room wake-word arbitration client, and streaming TTS queue with barge-in.
- `desktop/`: Standalone Tauri 2 desktop HUD and system tray shell.

## Verification

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
