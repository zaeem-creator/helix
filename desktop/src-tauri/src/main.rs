//! Helix Tauri 2 desktop app (pure native GUI, zero terminal window).
//!
//! - Windows: starts the local `helix.exe serve --port 7700` Body daemon silently
//!   (`CREATE_NO_WINDOW`) so this laptop connects to Mac mini Core over Tailscale,
//!   and opens the unified Mac mini Core workspace (falling back to local offline).
//! - macOS: kickstarts LaunchAgent `com.helix.core` and opens localhost:7701/7700.
#![windows_subsystem = "windows"]

use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::NewWindowResponse;
use tauri::{Manager, Theme, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};

const HOST: &str = "127.0.0.1";
const PORT: u16 = 7700;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

struct Backend(Mutex<Option<Child>>);
struct Pinned(AtomicBool);

fn is_port_open() -> bool {
    TcpStream::connect_timeout(
        &format!("{HOST}:{PORT}").parse().expect("valid addr"),
        Duration::from_millis(250),
    )
    .is_ok()
}

fn find_helix_repo() -> PathBuf {
    if let Ok(env_root) = std::env::var("HELIX_HOME")
        && !env_root.trim().is_empty()
    {
        return PathBuf::from(env_root);
    }
    let mut dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    for _ in 0..7 {
        if dir.join("Cargo.toml").is_file() && dir.join("crates").is_dir() {
            return dir;
        }
        if !dir.pop() {
            break;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(target_os = "macos")]
fn ensure_backend(_repo: &Path) -> Option<Child> {
    if is_port_open() {
        return None;
    }
    let uid = std::env::var("UID").unwrap_or_else(|_| "501".into());
    let _ = Command::new("launchctl")
        .args(["kickstart", "-k", &format!("gui/{uid}/com.helix.core")])
        .spawn();
    None
}

#[cfg(not(target_os = "macos"))]
fn ensure_backend(repo: &Path) -> Option<Child> {
    if is_port_open() {
        return None;
    }
    let bin_name = if cfg!(windows) { "helix.exe" } else { "helix" };
    let candidates = [
        repo.join("target").join("release").join(bin_name),
        repo.join("target").join("debug").join(bin_name),
    ];
    let bin = candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(bin_name));

    let mut cmd = Command::new(bin);
    cmd.args(["serve", "--host", HOST, "--port", &PORT.to_string()])
        .current_dir(repo);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().ok()
}

fn read_core_ui_url(repo: &Path) -> Option<String> {
    let cfg_raw = std::fs::read_to_string(repo.join("config.toml")).ok()?;
    let cfg = cfg_raw.trim_start_matches('\u{feff}');
    let mut role = String::new();
    let mut core_url = String::new();
    let mut in_node = false;
    for raw in cfg.lines() {
        let line = raw
            .trim_start_matches('\u{feff}')
            .split('#')
            .next()
            .unwrap_or("")
            .trim();
        if line.starts_with('[') {
            in_node = line == "[node]";
            continue;
        }
        if !in_node {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if key == "role" {
                role = val.to_lowercase();
            } else if key == "core_url" {
                core_url = val.trim_end_matches('/').to_string();
            }
        }
    }
    if role != "body" || core_url.is_empty() {
        return None;
    }
    let env_raw = std::fs::read_to_string(repo.join(".env")).unwrap_or_default();
    let env_txt = env_raw.trim_start_matches('\u{feff}');
    let token = env_txt
        .lines()
        .find_map(|l| {
            l.trim()
                .trim_start_matches('\u{feff}')
                .strip_prefix("HELIX_REMOTE_TOKEN=")
        })
        .map(|s| s.trim().trim_matches('"').trim_matches('\''))
        .unwrap_or("");
    if token.is_empty() {
        Some(format!("{core_url}/"))
    } else {
        Some(format!("{core_url}/?token={token}"))
    }
}

fn is_core_reachable(url: &str) -> bool {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host_port = stripped.split('/').next().unwrap_or("");
    let addr_str = if host_port.contains(':') {
        host_port.to_string()
    } else if url.starts_with("https://") {
        format!("{host_port}:443")
    } else {
        format!("{host_port}:80")
    };
    addr_str
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .map(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(900)).is_ok())
        .unwrap_or(false)
}

fn pick_initial_url(repo: &Path) -> WebviewUrl {
    if let Some(core_target) = read_core_ui_url(repo)
        && is_core_reachable(&core_target)
        && let Ok(parsed) = core_target.parse()
    {
        return WebviewUrl::External(parsed);
    }
    // Wait briefly for local helix.exe Body server if offline
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if is_port_open() {
            if let Ok(parsed) = format!("http://{HOST}:{PORT}/").parse() {
                return WebviewUrl::External(parsed);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    WebviewUrl::App("index.html".into())
}

fn is_helix_origin(url: &Url) -> bool {
    match url.scheme() {
        "tauri" | "about" | "blob" | "data" => true,
        "http" | "https" => url.host_str().is_some_and(|h| {
            let low = h.to_ascii_lowercase();
            low == "127.0.0.1" || low == "localhost" || low.ends_with(".ts.net")
        }),
        _ => false,
    }
}

fn open_external_url(url: &Url) {
    if !matches!(url.scheme(), "http" | "https" | "mailto") {
        return;
    }
    let raw = url.as_str();
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", raw])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(raw).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(raw).spawn();
    }
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn main() {
    let repo = find_helix_repo();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .manage(Backend(Mutex::new(None)))
        .manage(Pinned(AtomicBool::new(false)))
        .setup(move |app| {
            let child = ensure_backend(&repo);
            *app.state::<Backend>().0.lock().expect("backend lock") = child;

            let initial_url = pick_initial_url(&repo);
            let win = WebviewWindowBuilder::new(app, "main", initial_url)
                .title("Helix")
                .inner_size(1340.0, 860.0)
                .min_inner_size(480.0, 400.0)
                .center()
                .theme(Some(Theme::Dark))
                .visible(true)
                .on_new_window(|url, _features| {
                    if !is_helix_origin(&url) {
                        open_external_url(&url);
                    }
                    NewWindowResponse::Deny
                })
                .on_navigation(|url| {
                    if is_helix_origin(url) {
                        true
                    } else {
                        open_external_url(url);
                        false
                    }
                })
                .on_download(|_webview, _event| true)
                .build()?;
            let _ = win.show();
            let _ = win.set_focus();

            let show = MenuItem::with_id(app, "show", "Show / Hide Helix", true, None::<&str>)?;
            let reconnect_core = MenuItem::with_id(
                app,
                "reconnect_core",
                "Switch to Mac Mini Core",
                true,
                None::<&str>,
            )?;
            let pin = MenuItem::with_id(app, "pin", "Toggle Always on Top", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Helix", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &reconnect_core, &pin, &quit])?;

            // Auto-reconnect from local offline fallback (127.0.0.1) back to Mac mini Core once reachable.
            let watch_handle = app.handle().clone();
            let watch_repo = repo.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(15));
                    let Some(core_target) = read_core_ui_url(&watch_repo) else {
                        continue;
                    };
                    let Some(win) = watch_handle.get_webview_window("main") else {
                        continue;
                    };
                    let on_local_fallback = win.url().ok().is_some_and(|u| {
                        u.host_str().is_some_and(|h| {
                            h.eq_ignore_ascii_case("127.0.0.1")
                                || h.eq_ignore_ascii_case("localhost")
                        })
                    });
                    if on_local_fallback
                        && is_core_reachable(&core_target)
                        && let Ok(parsed) = core_target.parse()
                    {
                        let _ = win.navigate(parsed);
                    }
                }
            });

            let repo_for_menu = repo.clone();

            let mut tray = TrayIconBuilder::new().menu(&menu).tooltip("Helix");
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            let _ = tray
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .on_menu_event(move |app, ev| match ev.id.as_ref() {
                    "show" => {
                        if let Some(win) = app.get_webview_window("main") {
                            if win.is_visible().unwrap_or(false) {
                                let _ = win.hide();
                            } else {
                                show_main_window(app);
                            }
                        }
                    }
                    "reconnect_core" => {
                        if let Some(core_target) = read_core_ui_url(&repo_for_menu)
                            && is_core_reachable(&core_target)
                            && let Ok(parsed) = core_target.parse()
                            && let Some(win) = app.get_webview_window("main")
                        {
                            let _ = win.navigate(parsed);
                            show_main_window(app);
                        }
                    }
                    "pin" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let pinned = app.state::<Pinned>();
                            let next = !pinned.0.load(Ordering::SeqCst);
                            pinned.0.store(next, Ordering::SeqCst);
                            let _ = win.set_always_on_top(next);
                        }
                    }
                    "quit" => {
                        if let Some(mut child) = app
                            .state::<Backend>()
                            .0
                            .lock()
                            .expect("backend lock")
                            .take()
                        {
                            let _ = child.kill();
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app);

            Ok(())
        })
        .on_window_event(|win, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                api.prevent_close();
                let _ = win.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error running Helix desktop");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_url_and_token_with_utf8_bom() {
        let tmp = std::env::temp_dir().join(format!("helix-desktop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join("config.toml"),
            "\u{feff}[node]\nrole = \"body\"\ncore_url = \"https://core.example.ts.net/\"\n",
        )
        .unwrap();
        std::fs::write(tmp.join(".env"), "\u{feff}HELIX_REMOTE_TOKEN=secret123\r\n").unwrap();
        assert_eq!(
            read_core_ui_url(&tmp).as_deref(),
            Some("https://core.example.ts.net/?token=secret123")
        );
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(is_helix_origin(
            &Url::parse("https://core-node.tail00000.ts.net/").unwrap()
        ));
        assert!(is_helix_origin(
            &Url::parse("http://127.0.0.1:7700/").unwrap()
        ));
        assert!(!is_helix_origin(
            &Url::parse("https://docs.google.com/document/d/abc").unwrap()
        ));
    }
}
