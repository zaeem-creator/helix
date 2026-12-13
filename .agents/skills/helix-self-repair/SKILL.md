---
name: helix-self-repair
description: >-
  Safely edit, fix, upgrade, rebuild, and restart Helix itself when the user asks
  to change something inside Helix (UI, server routes, tools, mobile view,
  voice, Admin panel, or CAD Studio). Use whenever the user asks in plain English
  to change or fix Helix without specifying build commands.
---

# Helix Self-Repair and Self-Upgrade Workflow

When the user asks you to fix a bug, tweak the UI, or add a feature inside Helix itself, you do not need them to give build or restart commands. Follow this exact safe procedure.

## 1. Where Helix Lives on Mac Mini Core
- Source root: `~/helix` (registered in `config.toml` as repo key `helix`).
- Key files:
  - UI & mobile PWA: `crates/helix-server/assets/app.html`
  - Atrium Admin UI: `crates/helix-server/assets/atrium_admin.js`
  - 3D Studio WebGL UI: `crates/helix-server/assets/cad_studio.js`
  - Axum HTTP/WS server & routes: `crates/helix-server/src/lib.rs`, `crates/helix-server/src/atrium.rs`, `crates/helix-server/src/mcp.rs`
  - Core tools, runtime, router, knowledge, `agy` backend: `crates/helix-core/src/`
  - 3D Python engine (no Rust rebuild needed): `scripts/cad_engine.py`
  - Live LaunchAgent service: `com.helix.core` running `~/helix/target/release/helix serve` on `127.0.0.1:7701`.

## 2. How to Execute a Self-Repair
For multi-file edits or Rust rebuilds, prefer launching a background coding job via `code_run_task` with:
- `repo`: `"helix"`
- `worktree`: `false` (the Mac mini directory is not a git worktree checkout)
- `model`: `"gemini-4-neon-xhigh"`
- `prompt`: Clear description of the requested fix plus the mandatory verification and delayed-restart steps below.

For quick targeted edits (such as `scripts/cad_engine.py` or a small tweak in `app.html`), you may edit directly and then run the verification + deploy step.

## 3. Mandatory Safe Verification & Zero-Brick Restart
Never restart `com.helix.core` if compilation, clippy, or tests fail. Always run in order:

```bash
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
cd ~/helix
# If app.html or any JS asset changed, syntax-check JS first
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p helix-cli
```

Only after all checks pass with exit code 0, trigger a **notified graceful restart** so the user is warned beforehand, your final reply finishes streaming and commits to SQLite BEFORE Core restarts, and Core automatically posts a live post-restart verification report back into chat (and iMessage):

- **From interactive Helix chat:** Call the `core_restart` MCP tool directly:
  ```json
  {
    "reason": "Short plain summary of the update",
    "changes": "Files changed + clippy/test/release build passed",
    "session_id": "project:general",
    "notify_imessage": true
  }
  ```
  Then immediately reply summarizing what you changed and noting that Core is restarting now and will post a live verification check in a few seconds.

- **From a headless `code_run_task` background worker (without MCP tools):** Trigger the exact same endpoint over loopback HTTP:
  ```bash
  curl -sf -X POST http://127.0.0.1:7701/api/core/restart \
    -H "Content-Type: application/json" \
    -d '{"reason":"Short summary","changes":"Files changed + checks passed","session_id":"project:general","notify_imessage":true}'
  ```

NEVER run raw `launchctl kickstart -k` on `com.helix.core` directly in a shell command (`system_shell` blocks it). Doing so kills the active turn mid-reply and leaves the user with no update.

## 4. Safety Rules
- Never touch or expose `.env`, `HELIX_REMOTE_TOKEN`, or `ATRIUM_ADMIN_TOKEN`.
- Never weaken `crates/helix-server/src/auth.rs` fail-closed auth.
- If `scripts/cad_engine.py` was the only file edited, skip the Rust rebuild and restart.
- Explain plainly what changed and remind the user to refresh (press `Ctrl + R` on desktop or reopen on iPhone).
