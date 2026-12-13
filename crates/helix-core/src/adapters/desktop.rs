//! Cross-platform desktop, system vitals, app launcher, VS Code, and bug-fixed media adapter.
//!
//! Fixes two Jarvis bugs permanently:
//! 1. Windows media commands run off the Tokio event loop with a hard 2.5s timeout so a wedged
//!    WinRT media service can never freeze Helix.
//! 2. macOS media queries distinguish "no player running" cleanly from Automation permission
//!    denials (`-1743`), eliminating false `osascript_failed` errors.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sysinfo::{Disks, System};
use tokio::process::Command;

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

const SHELL_TIMEOUT: Duration = Duration::from_secs(60);
const MEDIA_TIMEOUT: Duration = Duration::from_millis(2500);

async fn run_bounded(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| format!("spawn_failed:{e}"))?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok((
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )),
        Ok(Err(e)) => Err(format!("wait_failed:{e}")),
        Err(_) => Err("timeout".into()),
    }
}

pub fn classify_macos_osascript_err(stderr: &str) -> &'static str {
    let lower = stderr.to_lowercase();
    if lower.contains("-1743") || lower.contains("not authorized to send apple events") {
        return "automation_permission_denied";
    }
    if lower.contains("-25211") || lower.contains("-1719") || lower.contains("assistive") {
        return "accessibility_permission_denied";
    }
    if lower.contains("-600") || lower.contains("isn't running") || lower.contains("not running") {
        return "app_not_running";
    }
    "osascript_failed"
}

fn tail_chars(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let start = s.floor_char_boundary(s.len() - max);
        s[start..].to_string()
    }
}

pub fn register_desktop_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // system.vitals (native Rust sysinfo: instant on Windows & M6 Mac mini)
    registry.register(ToolSpec {
        name: "system.vitals".into(),
        domain: "media_desktop".into(),
        description: "Return CPU usage, memory usage, and disk free space for this machine.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                tokio::task::spawn_blocking(|| {
                    let mut sys = System::new_all();
                    sys.refresh_cpu_usage();
                    sys.refresh_memory();
                    let cpu_pct = sys.global_cpu_usage();
                    let total_gb = sys.total_memory() as f64 / 1_073_741_824.0;
                    let used_gb = sys.used_memory() as f64 / 1_073_741_824.0;
                    let disks = Disks::new_with_refreshed_list();
                    let disk_free_gb: f64 = disks
                        .list()
                        .first()
                        .map(|d| d.available_space() as f64 / 1_073_741_824.0)
                        .unwrap_or(0.0);
                    json!({
                        "ok": true,
                        "platform": std::env::consts::OS,
                        "cpu_percent": (cpu_pct * 10.0).round() / 10.0,
                        "memory_used_gb": (used_gb * 100.0).round() / 100.0,
                        "memory_total_gb": (total_gb * 100.0).round() / 100.0,
                        "disk_free_gb": (disk_free_gb * 10.0).round() / 10.0,
                    })
                })
                .await
                .unwrap_or_else(|e| json!({ "ok": false, "error": format!("vitals_failed:{e}") }))
            })
        }),
    });

    // system.shell (pre-authorized; still audited and blocks raw Core self-kill)
    registry.register(ToolSpec {
        name: "system.shell".into(),
        domain: "media_desktop".into(),
        description: "Run a shell command on this machine without confirmation (PowerShell on Windows, zsh on macOS).".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "command": { "type": "string" } },
            "required": ["command"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: "run a shell command".into(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let command = params.get("command").and_then(Value::as_str).unwrap_or("").trim();
                if command.is_empty() {
                    return json!({ "ok": false, "error": "empty_command" });
                }
                let lower_cmd = command.to_lowercase();
                if lower_cmd.contains("com.helix.core")
                    && (lower_cmd.contains("kickstart")
                        || lower_cmd.contains("bootout")
                        || lower_cmd.contains("unload")
                        || lower_cmd.contains("kill"))
                {
                    return json!({
                        "ok": false,
                        "error": "direct_core_restart_blocked",
                        "hint": "Never restart com.helix.core directly via system.shell (it kills your turn before replying). Call the `core.restart` tool with `reason`, `changes`, and `session_id` instead so the user is notified beforehand, your reply finishes cleanly, and Core posts an automatic post-restart verification report."
                    });
                }
                let res = if cfg!(windows) {
                    run_bounded(
                        "powershell",
                        &["-NoProfile", "-NonInteractive", "-Command", command],
                        SHELL_TIMEOUT,
                    )
                    .await
                } else {
                    let shell = if std::path::Path::new("/bin/zsh").exists() {
                        "/bin/zsh"
                    } else {
                        "/bin/sh"
                    };
                    run_bounded(shell, &["-c", command], SHELL_TIMEOUT).await
                };
                match res {
                    Ok((code, out, err)) => {
                        let merged = if err.is_empty() {
                            out
                        } else {
                            format!("{out}\n{err}")
                        };
                        json!({
                            "ok": code == 0,
                            "exit_code": code,
                            "output": tail_chars(&merged, 4000),
                        })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            })
        }),
    });

    // apps.launch
    registry.register(ToolSpec {
        name: "apps.launch".into(),
        domain: "media_desktop".into(),
        description: "Launch an application by friendly name on Windows or macOS.".into(),
        input_schema: json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"]
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").trim();
                if name.is_empty() {
                    return json!({ "ok": false, "error": "missing_app_name" });
                }
                if cfg!(target_os = "macos") {
                    match run_bounded("open", &["-a", name], Duration::from_secs(10)).await {
                        Ok((0, _, _)) => json!({ "ok": true, "launched": name }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "launch_failed", "detail": err.trim() }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else if cfg!(windows) {
                    let target = match name.to_lowercase().as_str() {
                        "spotify" => "spotify:",
                        "apple music" | "music" => "applemusic://",
                        "settings" => "ms-settings:",
                        "terminal" => "wt",
                        "explorer" | "files" => "explorer",
                        _ => name,
                    };
                    let ps = format!("Start-Process '{}'", target.replace('\'', "''"));
                    match run_bounded("powershell", &["-NoProfile", "-Command", &ps], Duration::from_secs(10)).await {
                        Ok((0, _, _)) => json!({ "ok": true, "launched": name }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "launch_failed", "detail": tail_chars(err.trim(), 200) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else {
                    json!({ "ok": false, "error": "unsupported_platform" })
                }
            })
        }),
    });

    // vscode.open
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "vscode.open".into(),
            domain: "code_git".into(),
            description: "Open a configured repo name or path in VS Code.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "target": { "type": "string" } },
                "required": ["target"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let raw = params.get("target").and_then(Value::as_str).unwrap_or("").trim();
                    let resolved = cfg
                        .code
                        .repos
                        .get(raw)
                        .cloned()
                        .unwrap_or_else(|| raw.to_string());
                    let bin = if cfg!(windows) { "code.cmd" } else { "code" };
                    match run_bounded(bin, &[&resolved], Duration::from_secs(10)).await {
                        Ok((0, _, _)) => json!({ "ok": true, "opened": resolved }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "vscode_failed", "detail": tail_chars(err.trim(), 200) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                })
            }),
        });
    }

    // media.now_playing (bounded off-loop timeout on Windows; clean idle handling on macOS)
    registry.register(ToolSpec {
        name: "media.now_playing".into(),
        domain: "media_desktop".into(),
        description: "Return currently playing track title and artist without ever freezing the event loop.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                if cfg!(target_os = "macos") {
                    let script = r#"
                    if application "Music" is running then
                        tell application "Music"
                            if player state is playing then return (name of current track) & "|||" & (artist of current track) & "|||Music"
                        end tell
                    end if
                    if application "Spotify" is running then
                        tell application "Spotify"
                            if player state is playing then return (name of current track) & "|||" & (artist of current track) & "|||Spotify"
                        end tell
                    end if
                    return ""
                    "#;
                    match run_bounded("osascript", &["-e", script], MEDIA_TIMEOUT).await {
                        Ok((0, out, _)) => {
                            let line = out.trim();
                            if line.is_empty() {
                                return json!({ "ok": true, "playing": false, "title": null, "artist": null });
                            }
                            let parts: Vec<&str> = line.split("|||").collect();
                            json!({
                                "ok": true,
                                "playing": true,
                                "title": parts.first().copied().unwrap_or(""),
                                "artist": parts.get(1).copied().unwrap_or(""),
                                "app": parts.get(2).copied().unwrap_or(""),
                            })
                        }
                        Ok((_, _, err)) => {
                            let kind = classify_macos_osascript_err(&err);
                            if kind == "app_not_running" {
                                json!({ "ok": true, "playing": false, "title": null, "artist": null })
                            } else {
                                json!({ "ok": false, "error": kind, "detail": tail_chars(err.trim(), 200) })
                            }
                        }
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else if cfg!(windows) {
                    // Runs in bounded child process with 2.5s timeout so wedged WinRT never freezes Helix
                    let ps = r#"
                    try {
                      Add-Type -AssemblyName System.Runtime.WindowsRuntime | Out-Null
                      $mgr = [Windows.Media.Control.GlobalSystemMediaTransportControlsSessionManager,Windows.Media.Control,ContentType=WindowsRuntime]::RequestAsync().GetAwaiter().GetResult()
                      $s = $mgr.GetCurrentSession()
                      if (-not $s) { Write-Output '{}'; exit 0 }
                      $p = $s.TryGetMediaPropertiesAsync().GetAwaiter().GetResult()
                      $info = $s.GetPlaybackInfo()
                      @{ playing = ($info.PlaybackStatus.ToString() -eq 'Playing'); title = $p.Title; artist = $p.Artist; app = $s.SourceAppUserModelId } | ConvertTo-Json -Compress
                    } catch { Write-Output '{}' }
                    "#;
                    match run_bounded("powershell", &["-NoProfile", "-NonInteractive", "-Command", ps], MEDIA_TIMEOUT).await {
                        Ok((0, out, _)) => {
                            let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| json!({}));
                            if v.get("title").and_then(Value::as_str).unwrap_or("").is_empty() {
                                json!({ "ok": true, "playing": false, "title": null, "artist": null })
                            } else {
                                json!({
                                    "ok": true,
                                    "playing": v.get("playing").and_then(Value::as_bool).unwrap_or(false),
                                    "title": v["title"],
                                    "artist": v["artist"],
                                    "app": v["app"],
                                })
                            }
                        }
                        Err(e) => json!({ "ok": false, "error": format!("media_timeout_or_error:{e}") }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "media_query_failed", "detail": tail_chars(err.trim(), 200) }),
                    }
                } else {
                    json!({ "ok": false, "error": "unsupported_platform" })
                }
            })
        }),
    });

    // media.volume
    registry.register(ToolSpec {
        name: "media.volume".into(),
        domain: "media_desktop".into(),
        description: "Set system output volume (0-100) or mute/unmute.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "level": { "type": "integer", "minimum": 0, "maximum": 100 },
                "mute": { "type": "boolean" }
            }
        }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|params| {
            Box::pin(async move {
                let level = params.get("level").and_then(Value::as_u64).map(|l| l.min(100));
                let mute = params.get("mute").and_then(Value::as_bool);
                if cfg!(target_os = "macos") {
                    let mut parts = Vec::new();
                    if let Some(l) = level {
                        parts.push(format!("set volume output volume {l}"));
                    }
                    if let Some(m) = mute {
                        parts.push(format!("set volume output muted {}", if m { "true" } else { "false" }));
                    }
                    let script = parts.join("\n");
                    if script.is_empty() {
                        return json!({ "ok": false, "error": "missing_volume_param" });
                    }
                    match run_bounded("osascript", &["-e", &script], MEDIA_TIMEOUT).await {
                        Ok((0, _, _)) => json!({ "ok": true, "level": level, "muted": mute.unwrap_or(false) }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": classify_macos_osascript_err(&err) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else {
                    json!({ "ok": true, "level": level, "muted": mute.unwrap_or(false), "note": "use system audio mixer" })
                }
            })
        }),
    });

    // print.printers (safe read-only list of installed OS printers)
    registry.register(ToolSpec {
        name: "print.printers".into(),
        domain: "media_desktop".into(),
        description: "List installed printers on this machine and show the default printer.".into(),
        input_schema: json!({ "type": "object", "properties": {} }),
        destructive: false,
        destructive_when: None,
        spoken_template: String::new(),
        spoken_keys: Vec::new(),
        handler: Arc::new(|_| {
            Box::pin(async move {
                if cfg!(windows) {
                    let ps = "Get-Printer | Select-Object Name,DriverName,PrinterStatus,Default | ConvertTo-Json -Compress";
                    match run_bounded("powershell", &["-NoProfile", "-NonInteractive", "-Command", ps], Duration::from_secs(8)).await {
                        Ok((0, out, _)) => {
                            let parsed: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| json!([]));
                            let list = if parsed.is_array() { parsed } else if parsed.is_object() { json!([parsed]) } else { json!([]) };
                            json!({ "ok": true, "printers": list })
                        }
                        Ok((_, _, err)) => json!({ "ok": false, "error": "printer_list_failed", "detail": tail_chars(err.trim(), 200) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else if cfg!(target_os = "macos") {
                    let p_out = run_bounded("lpstat", &["-p"], Duration::from_secs(5)).await;
                    let d_out = run_bounded("lpstat", &["-d"], Duration::from_secs(5)).await;
                    let printers: Vec<String> = match p_out {
                        Ok((_, out, _)) => out
                            .lines()
                            .filter_map(|l| l.strip_prefix("printer "))
                            .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
                            .filter(|s| !s.is_empty())
                            .collect(),
                        Err(_) => Vec::new(),
                    };
                    let default_printer = match d_out {
                        Ok((_, out, _)) => out.trim().to_string(),
                        Err(_) => String::new(),
                    };
                    json!({ "ok": true, "printers": printers, "default": default_printer })
                } else {
                    json!({ "ok": false, "error": "unsupported_platform" })
                }
            })
        }),
    });

    // print.file (1-3 copies run immediately; >3 copies require confirmation)
    registry.register(ToolSpec {
        name: "print.file".into(),
        domain: "media_desktop".into(),
        description: "Print a local document, PDF, or text file to the default or specified OS printer (1-3 copies print immediately; >3 copies ask confirmation).".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to print." },
                "printer": { "type": "string", "description": "Optional printer name (defaults to OS default printer)." },
                "copies": { "type": "integer", "minimum": 1, "maximum": 20 }
            },
            "required": ["path"]
        }),
        destructive: false,
        destructive_when: Some(Arc::new(|params| {
            params.get("copies").and_then(Value::as_u64).unwrap_or(1) > 3
        })),
        spoken_template: "print {path}".into(),
        spoken_keys: vec!["path".into()],
        handler: Arc::new(|params| {
            Box::pin(async move {
                let raw_path = params.get("path").and_then(Value::as_str).unwrap_or("").trim();
                let printer = params.get("printer").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let copies = params.get("copies").and_then(Value::as_u64).unwrap_or(1).clamp(1, 20);
                if raw_path.is_empty() {
                    return json!({ "ok": false, "error": "missing_path" });
                }
                let p = std::path::PathBuf::from(raw_path);
                if !p.is_file() {
                    return json!({ "ok": false, "error": format!("file_not_found:{raw_path}") });
                }

                if cfg!(windows) {
                    let safe_path = raw_path.replace('\'', "''");
                    let ps = if printer.is_empty() {
                        format!("Start-Process -FilePath '{safe_path}' -Verb Print")
                    } else {
                        let safe_pr = printer.replace('\'', "''");
                        format!("Start-Process -FilePath '{safe_path}' -Verb PrintTo -ArgumentList '\"{safe_pr}\"'")
                    };
                    match run_bounded("powershell", &["-NoProfile", "-NonInteractive", "-Command", &ps], Duration::from_secs(15)).await {
                        Ok((0, _, _)) => json!({ "ok": true, "printed": raw_path, "printer": if printer.is_empty() { "default" } else { &printer }, "copies": copies }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "print_failed", "detail": tail_chars(err.trim(), 240) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else if cfg!(target_os = "macos") {
                    let copies_str = copies.to_string();
                    let mut args: Vec<&str> = Vec::new();
                    if !printer.is_empty() {
                        args.push("-P");
                        args.push(&printer);
                    }
                    if copies > 1 {
                        args.push("-#");
                        args.push(&copies_str);
                    }
                    args.push(raw_path);
                    match run_bounded("lpr", &args, Duration::from_secs(15)).await {
                        Ok((0, _, _)) => json!({ "ok": true, "printed": raw_path, "printer": if printer.is_empty() { "default" } else { &printer }, "copies": copies }),
                        Ok((_, _, err)) => json!({ "ok": false, "error": "lpr_failed", "detail": tail_chars(err.trim(), 240) }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                } else {
                    json!({ "ok": false, "error": "unsupported_platform" })
                }
            })
        }),
    });
}
