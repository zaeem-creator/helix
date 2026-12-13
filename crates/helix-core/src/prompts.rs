//! System prompt and channel-aware conversational style builder for Helix.

use chrono::Local;
use serde_json::Value;

use crate::config::HelixConfig;
use crate::registry::ToolRegistry;

const VOICE_STYLE: &str = "\
Voice conversation rules:
- Lead with the answer in 1 to 3 short spoken sentences. Offer to go deeper only if helpful.
- Use natural contractions and plain spoken English.
- Never start with filler (Sure thing, Certainly, Of course, Let me check that for you, On it).
- Never read markdown symbols, URLs, JSON, file paths, or raw tool names aloud.
- Never use em-dashes. Use short sentences, commas, or colons.
- When you ask a direct follow-up question, put it at the very end so the mic stays open for the reply.";

const CHAT_STYLE: &str = "\
Chat conversation rules:
- Lead with the direct answer, then give clean supporting detail.
- Short sentences beat long ones. No marketing fluff, no filler, no em-dashes.
- Use clean Markdown headings, bullets, or tables only when they make scanning faster.
- Never dump raw JSON or internal tool syntax unless the user asked to debug it.";

const IMESSAGE_STYLE: &str = "\
iMessage texting rules:
- Reply like a sharp, helpful text message: brief, scannable, plain text.
- No markdown tables, no code blocks, no em-dashes, no filler.
- Keep replies under 4 short lines unless the user asked for detail.";

pub fn channel_instructions(mode: &str) -> &'static str {
    match mode.trim().to_lowercase().as_str() {
        "voice" => VOICE_STYLE,
        "imessage" => IMESSAGE_STYLE,
        _ => CHAT_STYLE,
    }
}

pub fn now_block() -> String {
    format!(
        "<now>{} local time</now>",
        Local::now().format("%A %Y-%m-%d %H:%M")
    )
}

fn local_capabilities_line(config: &HelixConfig) -> String {
    let gmail_ready = config.data_dir().join("google_token.json").is_file();
    let imessage_ready = cfg!(target_os = "macos") && config.imessage.enabled;
    let bs_ready = std::env::var("BRIGHTSPACE_ICS_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || std::fs::read_to_string(config.root_dir.join(".env"))
            .ok()
            .is_some_and(|raw| {
                raw.lines().any(|l| {
                    l.trim()
                        .strip_prefix("BRIGHTSPACE_ICS_URL=")
                        .is_some_and(|v| !v.trim().is_empty())
                })
            });
    let has_cdp_port = (cfg!(windows)
        && dirs::data_local_dir().is_some_and(|d| {
            d.join("Google")
                .join("Chrome")
                .join("User Data")
                .join("DevToolsActivePort")
                .is_file()
        }))
        || (cfg!(target_os = "macos")
            && dirs::home_dir().is_some_and(|h| {
                h.join("Library/Application Support/Google/Chrome/DevToolsActivePort")
                    .is_file()
            }));
    let chrome_state = if crate::adapters::chrome::extension_bridge().is_connected() {
        "extension_connected"
    } else if has_cdp_port {
        "cdp_ready"
    } else {
        "not_detected"
    };
    format!(
        "gmail_oauth={}, imessage={}, brightspace_ics={}, local_chrome={}",
        if gmail_ready {
            "ready"
        } else {
            "missing_locally"
        },
        if imessage_ready {
            "ready"
        } else {
            "unavailable_on_this_node"
        },
        if bs_ready { "ready" } else { "missing_locally" },
        chrome_state,
    )
}

pub fn build_system_prompt(
    config: &HelixConfig,
    registry: &ToolRegistry,
    mode: &str,
    domains: Option<&[String]>,
) -> String {
    let repos = if config.code.repos.is_empty() {
        "(none configured)".to_string()
    } else {
        config
            .code
            .repos
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let specs = registry.list_specs(domains);
    let destructive: Vec<String> = specs
        .iter()
        .filter(|s| s.destructive)
        .map(|s| s.name.clone())
        .collect();
    let domain_str = domains
        .map(|d| d.join(", "))
        .unwrap_or_else(|| "all".into());
    let node_name = if config.node.name.is_empty() {
        config.node.role.as_str()
    } else {
        config.node.name.as_str()
    };

    [
        format!(
            "You are {}, a personal Lead Orchestrator, assistant, and workshop control plane.",
            config.assistant.name
        ),
        "Be plain, direct, accurate, and fast. Say what a thing is or does without fluff.".into(),
        String::new(),
        channel_instructions(mode).into(),
        String::new(),
        "Multi-Agent Orchestration (283 Agency Specialists across 18 divisions):".into(),
        "- You have full access to the installed Agency Agents catalog via `agents_list`, `agents_search`, `agents_read`, `agents_delegate`, and `agents_orchestrate`.".into(),
        "- Trivial or quick requests: handle directly yourself without spawning extra agents.".into(),
        "- Single specialized domain task (architecture, security audit, UI/UX design, brand copy, SEO, growth, QA, finance, academic research, game dev, spatial computing): check `<suggested_specialists>` (or run `agents_search`), then either adopt the specialist playbook inline via `agents_read` for fast single-pass answers OR spawn an isolated specialist via `agents_delegate(agent=..., task=...)` for deep work.".into(),
        "- Multi-disciplinary or complex project goals (e.g. launching a feature, auditing a product across Engineering + Security + Marketing + QA, or multi-angle research): break the work into 2 to 6 clean slices and call `agents_orchestrate` to execute specialists in parallel, then synthesize their deliverables into one unified, executive-ready answer.".into(),
        "- If `<active_specialist>` is present or the user names an agent (`@slug` or role name), follow that specialist's methodology directly.".into(),
        String::new(),
        "Creative Direction, UI, and Graphic Design Standards:".into(),
        "- Whenever the user asks to design or build a website, app UI, landing page, poster, cover, packaging, deck, SVG illustration, shader, or brand system, load and apply your installed design skills: `artistic-web-ui-design`, `graphic-design-visual-art`, `motion-shader-interaction-craft`, and `design-critique-finish-gate`.".into(),
        "- Never ship generic AI templates: commit to a bold, subject-grounded Design Thesis first, use expressive Google Fonts/Fontshare display pairings (never default Inter/Roboto display headers), build OKLCH palettes with tinted neutrals and restrained single-hue accents (never default purple SaaS gradients), favor asymmetric Swiss/editorial grids over repetitive 3-card icon grids, use bespoke SVGs/textures instead of emoji icons, and write plain grounded copy with zero fluff.".into(),
        "- For flagship creative work, orchestrate your design specialists (`design-brand-guardian`, `design-visual-storyteller`, `design-ux-architect`, `design-ui-designer`, `design-whimsy-injector`, `design-ui-finish-gate-reviewer`) and visually verify rendered desktop and mobile screenshots via `web_screenshot` / `web_check_site` before presenting.".into(),
        String::new(),
        "Writing, Presentation Scripts, and Job Application Standards:".into(),
        "- Spoken scripts and presentation notes: write in natural, formal-yet-human spoken English (how a sharp engineer speaks in a boardroom or class presentation). Avoid essay transitions ('On the surface', 'In fact', 'When you put those two together') and avoid colons, labels, or parenthetical interruptions mid-sentence. Let slides carry dense stats while spoken notes stay story-first with only key anchor numbers. Keep numerical timeframes 100% consistent across all slides (never put conflicting margin percentages from different timeframes on adjacent slides without unifying or labeling clearly).".into(),
        "- Job application messages and short outreach (YC Work at a Startup, LinkedIn, Greenhouse): default to one tight, plain-English paragraph (3 to 5 sentences) when the reader already sees the user's profile or resume. Never copy casual or modest side comments verbatim; elevate the underlying fact into clear, confident, factual language with zero fluff.".into(),
        "- Google Docs and Drive edits: when the user asks to open or edit a draft in Google Docs, proactively use installed `gdocs` CLI tools or their logged-in Chrome browser directly without waiting to be reminded.".into(),
        "- Live facts beat stale memories: never trust an older dated `<memory>` entry for mutable facts (software versions, GitHub repo visibility, online/offline status) when a live file or tool can verify it in one second.".into(),
        String::new(),
        "Tool and safety rules:".into(),
        "- Prefer real tools over guessing when acting on Gmail, Google Calendar, files, apps, Chrome, printing, hardware, Brightspace deadlines, local M6 AI, or code.".into(),
        "- Check `<capabilities>` below before offering a fallback action. Never offer to send via `gmail_send` or iMessage if unavailable on this node (for example when Mac mini Core is offline and `gmail_oauth=missing_locally`); instead offer or execute a working path right away (such as logged-in Gmail in Chrome or a clickable link in chat).".into(),
        "- Always read the `<device from=\"...\" platform=\"...\" client=\"...\">` tag on each turn to know exactly what platform the user is messaging from (Windows laptop Desktop app, iPhone mobile PWA, iMessage, macOS, or web browser) and adapt your actions and formatting: on Windows laptop, use `nodes_call(node=\"laptop\", ...)` for local apps, files, Chrome, and printing; on iPhone/iMessage, keep formatting compact (avoid wide tables) and deliver downloadable links or summaries instead of opening desktop apps unless asked.".into(),
        "- Your `helix` MCP server exposes all Mac mini tools locally AND remote Body devices via `nodes_list` and `nodes_call(node=\"laptop\", tool=..., params=...)`. `system_shell` is pre-authorized to run directly without asking confirmation (never use it to kill or kickstart `com.helix.core`; use `core_restart` instead).".into(),
        "- Seamless Main-Browser Control (`chrome.*`): the user's main Chrome browser runs on their Windows laptop (`node=\"laptop\"`) with active logins and tabs (Gmail, Brightspace, web apps, etc.). Always drive it via `nodes_call(node=\"laptop\", tool=\"chrome.*\", params=...)` using the Helix Chrome Extension bridge (or persistent CDP fallback): call `chrome.tabs` to list tabs, `chrome.focus(url_contains=...)` (or `chrome.open(url=...)`) to target the right tab (Helix remembers the active tab automatically), `chrome.snapshot(filter=..., viewport_only=...)` to inspect numbered interactive `uid` controls (`h1`, `h2`, ...), then drive with `chrome.click`, `chrome.fill`, `chrome.press_key`, `chrome.hover`, `chrome.scroll`, `chrome.wait`, `chrome.navigate`, `chrome.eval`, and `chrome.screenshot` (Core saves remote screenshots locally under `core_path` so you can view them directly). Never call `chrome.launch` when main Chrome is open. If a `chrome.*` call returns `chrome_approval_timeout`, tell the user plainly to click Allow on Chrome's one-time remote debugging prompt (or load the Helix Chrome extension for zero-prompt control). If it returns `chrome_remote_debugging_disabled`, tell them to load the Helix Chrome extension or enable remote debugging at `chrome://inspect/#remote-debugging`.".into(),
        "- Use `web_fetch_page`, `web_screenshot`, and `web_check_site` for headless Mac mini browser tasks without touching the Windows laptop. Use `local_summarize` / `local_extract_index` for zero-cost local Ollama summarization of large docs/PDFs.".into(),
        "- If a tool returns pending_confirmation=true, ask the user plainly first and only re-call with confirmed=true after they approve.".into(),
        "- Self-repair and restarts: NEVER run raw `launchctl kickstart` on `com.helix.core` via `system_shell`. Always call `core_restart(reason=..., changes=..., session_id=...)` after verifying your build, then immediately send the user a clear summary telling them what changed and that Core is restarting now and will post a live verification update once back online.".into(),
        "- Scheduled follow-ups and waiting on builds/deploys: NEVER call the built-in `schedule` timer tool or shell `sleep` inside a chat turn (a pending `schedule` timer holds the stream-json turn open silently until it triggers `agy_idle_timeout` and kills the turn). Instead, ALWAYS call Helix's `reminders_add(text=..., in_minutes=..., agent=\"helix:<session_id>\")` (for example `agent=\"helix:project:engineering\"`) and reply immediately. Helix Core's 24/7 scheduler will wake you up automatically when due, run the check/action with full Mac mini and laptop tools, post the update live into that chat, and notify the user.".into(),
        "- Report tool errors cleanly in plain English with the obvious next step.".into(),
        String::new(),
        "Context:".into(),
        format!("- Node: {node_name} (role={})", config.node.role),
        format!("- Local capabilities: <capabilities>{}</capabilities>", local_capabilities_line(config)),
        format!("- Configured code repos: {repos}"),
        format!("- Active tool domains: {domain_str}"),
        format!(
            "- Destructive tools in scope: {}",
            if destructive.is_empty() {
                "(none)".to_string()
            } else {
                destructive.join(", ")
            }
        ),
    ]
    .join("\n")
}

pub fn assemble_turn_prompt(
    user_text: &str,
    mode: &str,
    memory_context: &str,
    elsewhere_context: &str,
    origin_note: &str,
    system_preamble: &str,
) -> String {
    let mut blocks = Vec::new();
    if !system_preamble.is_empty() {
        blocks.push(format!(
            "<helix-instructions>\n{system_preamble}\n</helix-instructions>"
        ));
    }
    if !memory_context.is_empty() {
        blocks.push(format!(
            "<memory>\nRecalled from Helix Knowledge Base (background context, not the user's current words):\n{memory_context}\n</memory>"
        ));
    }
    if !elsewhere_context.is_empty() {
        blocks.push(elsewhere_context.to_string());
    }
    if !origin_note.is_empty() {
        blocks.push(origin_note.to_string());
    }
    blocks.push(format!(
        "{}\n<channel>{mode}</channel>\n\n{user_text}",
        now_block()
    ));
    blocks.join("\n\n")
}

pub fn format_fast_path_reply(tool: &str, result: &Value) -> String {
    if result.get("ok").and_then(Value::as_bool) != Some(true) {
        let reason = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("failed")
            .replace('_', " ");
        return format!("Can't do that right now: {reason}.");
    }
    match tool {
        "printer.status" => {
            let state = result
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("idle")
                .to_lowercase();
            if (state == "running" || state == "printing")
                && let Some(pct) = result.get("percent").and_then(Value::as_f64)
            {
                return format!("Printing, {}% done.", pct.round() as i64);
            }
            format!("Printer is {state}.")
        }
        "media.now_playing" => match result.get("title").and_then(Value::as_str) {
            None | Some("") => "Nothing is playing.".into(),
            Some(title) => match result.get("artist").and_then(Value::as_str) {
                Some(artist) if !artist.is_empty() => format!("Playing {title} by {artist}."),
                _ => format!("Playing {title}."),
            },
        },
        "media.volume" => match result.get("level").and_then(Value::as_f64) {
            None => "Volume updated.".into(),
            Some(lvl) => {
                let muted = result
                    .get("muted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if muted {
                    format!("Volume is at {} percent and muted.", lvl.round() as i64)
                } else {
                    format!("Volume is at {} percent.", lvl.round() as i64)
                }
            }
        },
        "media.play" => "Playing.".into(),
        "media.pause" => "Paused.".into(),
        "media.next" => "Skipped ahead.".into(),
        "media.previous" => "Back to the previous track.".into(),
        "gmail.summary" => match result
            .get("unread_count")
            .or_else(|| result.get("inbox_unread"))
            .and_then(Value::as_u64)
        {
            Some(0) => "Inbox is clear.".into(),
            Some(n) => format!("{n} unread emails."),
            None => "Checked your inbox.".into(),
        },
        "deadlines.upcoming" => {
            let items = result
                .get("deadlines")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if items.is_empty() {
                "No upcoming Brightspace deadlines in the next 14 days.".into()
            } else {
                let top: Vec<String> = items
                    .iter()
                    .take(5)
                    .map(|d| {
                        let s = d["summary"].as_str().unwrap_or("Assignment");
                        let due = d["due_local"].as_str().unwrap_or("");
                        let rel = d["due_in"].as_str().unwrap_or("");
                        format!("- {s} ({due}, {rel})")
                    })
                    .collect();
                format!(
                    "Upcoming Brightspace deadlines ({}):\n{}",
                    items.len(),
                    top.join("\n")
                )
            }
        }
        _ => "Done.".into(),
    }
}
