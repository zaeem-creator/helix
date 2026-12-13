# Helix

[![CI](https://github.com/zaeem-creator/helix/actions/workflows/ci.yml/badge.svg)](https://github.com/zaeem-creator/helix/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-2024_Edition-orange)
![Tauri](https://img.shields.io/badge/Desktop-Tauri_2-24C8DB)
![License](https://img.shields.io/badge/License-MIT-green)

Helix is a distributed personal AI assistant and workshop control plane built in Rust and Tauri 2. It runs an always-on Core node (macOS) paired with Thin Body nodes (Windows desktop + iOS PWA) over Tailscale HTTPS, unifying persistent memory, native voice, browser automation, parametric 3D CAD, and multi-agent orchestration under one MCP server.

## Architecture

```mermaid
flowchart LR
    subgraph Clients["Thin Bodies & Clients"]
        Win["Windows Laptop Body<br/>Tauri 2 HUD + Local RPC + Persistent Chrome CDP"]
        Phone["iPhone PWA & iMessage<br/>Push-to-Talk + Live Turn Resume"]
    end

    subgraph Core["Always-On Core Node (macOS / Linux)"]
        Axum["Axum HTTP/WS Server<br/>Fail-Closed Tailscale Auth + Live Turn Hub"]
        Mesh["Node Mesh Hub<br/>Persistent /ws/node RPC + 80ms Wake Arbitrator"]
        MCP["Streamable HTTP MCP Server (/mcp)<br/>90 Tools Across 11 Domains"]
        Brain["Persistent Session Workers<br/>Tiered Model Router + Specialist Orchestrator"]
        KB["Single-Writer SQLite Knowledge Base<br/>FTS5 + Vector Embeddings + Git Markdown Mirror"]
        Auto["24/7 Autonomy & Scheduler<br/>Self-Wakeups, Watchdogs, Inbox Triage, Nightly Distill"]
    end

    Win <-->|"Tailscale HTTPS + /ws/node"| Axum
    Phone <-->|"Tailscale HTTPS + /ws/chat"| Axum
    Axum <--> Mesh
    Axum <--> Brain
    Brain <--> MCP
    MCP <--> Mesh
    Brain <--> KB
    Auto <--> KB
    Auto <--> Brain
```

## Key Engineering Decisions

| Subsystem | Design Choice | Why |
| :--- | :--- | :--- |
| **State & Memory** | Single-writer SQLite Core (`FTS5` + local cosine vector search) with Git Markdown export | Eliminates multi-device sync conflicts that corrupt file-synced databases. |
| **Multi-Device Mesh** | One persistent WebSocket (`/ws/node`) with concurrent RPC dispatch | Core can drive desktop Chrome, files, apps, and printers on a Windows laptop over Tailscale without exposing ports. |
| **Browser Automation** | Native Rust CDP client reading `DevToolsActivePort` over one persistent flattened-session WebSocket | Works with Chrome 136/144+ `chrome://inspect/#remote-debugging` (where `/json/list` is disabled) and avoids repeated permission prompts per tool call. |
| **Turn Resilience** | Server-side `live_turns` hub + broadcast event replay on reconnect | Switching apps on mobile or dropping Wi-Fi never aborts an active agent turn. |
| **Concurrency & Safety** | Per-session `Mutex<SessionState>`, fail-closed Tailscale auth, and `destructive_when` predicates | Prevents cross-session state leaks and gates destructive or secret-touching calls behind explicit confirmation and `actions.log` auditing. |
| **Voice Pipeline** | Native `cpal` audio capture, energy VAD, local Whisper STT, streaming clause-level TTS with barge-in, and 80ms same-room wake arbitration | Prevents two machines in the same room from answering the same wake word at once. |

## Workspace Layout

- [`crates/helix-core`](crates/helix-core): Runtime, config, tiered router, safety gate, tool registry, hybrid SQLite + vector knowledge store, nightly distiller, Git export, persistent worker manager, specialist catalog, and native adapters (persistent Chrome CDP, files with undo snapshots, Gmail/Calendar, Brightspace ICS, Cloudflare/Stripe/GitHub, parametric `build123d` CAD + Blender Cycles rendering, local Ollama).
- [`crates/helix-server`](crates/helix-server): Axum HTTP/WebSocket server, fail-closed Tailscale auth, Core/Body mesh hub, 80ms wake arbitrator, macOS iMessage bridge, 24/7 autonomy scheduler, Streamable HTTP MCP server, and embedded desktop/mobile web UI.
- [`crates/helix-voice`](crates/helix-voice): Native `cpal` capture, resampling, energy VAD, local `whisper-cli` wrapper with hallucination filtering, wake-word arbitration client, and streaming TTS queue.
- [`crates/helix-cli`](crates/helix-cli): Single `helix` binary (`serve`, `chat`, `voice`, `tools`, `run`, `route`, `knowledge`, `migrate-jarvis`).
- [`desktop`](desktop): Tauri 2 desktop HUD and system tray shell.

## Quickstart

```bash
cp config.toml.example config.toml
cp .env.example .env

# Run tests and lint checks
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Start the local server (desktop UI on /, mobile PWA on /mobile)
cargo run -p helix-cli -- serve --host 127.0.0.1 --port 7700
```

For the Tauri 2 desktop shell:

```bash
cd desktop
npm install
npm run dev
```

For always-on macOS Core installation with LaunchAgents and Tailscale Serve:

```bash
bash scripts/macos/install.sh
```

## Verification

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

[MIT](LICENSE)
