//! 3D CAD Studio HTTP endpoints (models, binary meshes, scripts, booleans, DFM, renders).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use helix_core::adapters::cad3d::{
    self, CadScene, Tri, compute_stats, ensure_sample_scene, load_mesh_file, models_dir,
    resolve_model_path, sanitize_model_name, save_scene_and_export,
};

use crate::AppState;

fn flatten_tris(tris: &[Tri]) -> Vec<f32> {
    // Cap rendered preview at 16,000 triangles (evenly strided) so huge STLs stay 60fps in browser
    let max_tris = 16_000usize;
    let step = if tris.len() > max_tris {
        tris.len() / max_tris
    } else {
        1
    };
    let mut flat = Vec::with_capacity(tris.len().min(max_tris) * 9);
    for t in tris.iter().step_by(step) {
        flat.extend_from_slice(&t.a);
        flat.extend_from_slice(&t.b);
        flat.extend_from_slice(&t.c);
    }
    flat
}

pub(crate) async fn cad_models_list(State(state): State<AppState>) -> Json<Value> {
    let cfg = &state.runtime.config;
    let _ = ensure_sample_scene(cfg);
    let dir = models_dir(cfg);
    let mut by_stem: BTreeMap<String, Value> = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().to_string();
            let lower = fname.to_lowercase();
            let (stem, kind) = if let Some(s) = lower.strip_suffix(".helix3d.json") {
                (s.to_string(), "scene")
            } else if let Some(s) = lower.strip_suffix(".stl") {
                (s.to_string(), "stl")
            } else if let Some(s) = lower.strip_suffix(".obj") {
                (s.to_string(), "obj")
            } else if let Some(s) = lower.strip_suffix(".step") {
                (s.to_string(), "step")
            } else if let Some(s) = lower.strip_suffix(".3mf") {
                (s.to_string(), "3mf")
            } else if let Some(s) = lower.strip_suffix(".py") {
                (s.to_string(), "py")
            } else {
                continue;
            };
            let bytes = ent.metadata().map(|m| m.len()).unwrap_or(0);
            let entry = by_stem.entry(stem.clone()).or_insert_with(|| {
                json!({
                    "name": stem,
                    "has_scene": false,
                    "has_stl": false,
                    "has_obj": false,
                    "has_step": false,
                    "has_3mf": false,
                    "has_py": false,
                    "bytes": 0,
                    "primary_file": fname,
                })
            });
            match kind {
                "scene" => {
                    entry["has_scene"] = json!(true);
                    entry["primary_file"] = json!(fname);
                }
                "stl" => {
                    entry["has_stl"] = json!(true);
                    entry["bytes"] = json!(bytes);
                    if entry["has_scene"] != true {
                        entry["primary_file"] = json!(fname);
                    }
                }
                "obj" => entry["has_obj"] = json!(true),
                "step" => entry["has_step"] = json!(true),
                "3mf" => entry["has_3mf"] = json!(true),
                "py" => entry["has_py"] = json!(true),
                _ => {}
            }
        }
    }
    let models: Vec<Value> = by_stem.into_values().collect();
    Json(json!({ "ok": true, "dir": dir.display().to_string(), "models": models }))
}

fn resolve_cad_mesh_path(cfg: &helix_core::config::HelixConfig, name: &str) -> (String, PathBuf) {
    let dir = models_dir(cfg);
    let safe = sanitize_model_name(
        name.trim_end_matches(".helix3d.json")
            .trim_end_matches(".stl")
            .trim_end_matches(".obj")
            .trim_end_matches(".step")
            .trim_end_matches(".3mf")
            .trim_end_matches(".py"),
    );
    let stl_path = dir.join(format!("{safe}.stl"));
    let obj_path = dir.join(format!("{safe}.obj"));
    let scene_path = dir.join(format!("{safe}.helix3d.json"));
    let mesh_path = if stl_path.is_file() {
        stl_path
    } else if obj_path.is_file() {
        obj_path
    } else if scene_path.is_file() {
        scene_path
    } else {
        resolve_model_path(cfg, name)
    };
    (safe, mesh_path)
}

pub(crate) async fn cad_model_get(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> (StatusCode, Json<Value>) {
    let cfg = &state.runtime.config;
    let dir = models_dir(cfg);
    let (safe, mesh_path) = resolve_cad_mesh_path(cfg, &name);
    let scene_path = dir.join(format!("{safe}.helix3d.json"));
    let py_path = dir.join(format!("{safe}.py"));
    let step_path = dir.join(format!("{safe}.step"));
    let threemf_path = dir.join(format!("{safe}.3mf"));

    let scene: Option<CadScene> = if scene_path.is_file() {
        std::fs::read_to_string(&scene_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    } else {
        None
    };
    let script = if py_path.is_file() {
        std::fs::read_to_string(&py_path).ok()
    } else {
        None
    };

    // List any existing studio renders for this model
    let mut renders = Vec::new();
    let renders_dir = dir.join("renders");
    let prefix = format!("{safe}_");
    if let Ok(rd) = std::fs::read_dir(&renders_dir) {
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().to_string();
            if fname.starts_with(&prefix) && fname.ends_with(".png") {
                renders.push(format!("/api/cad/renders/{fname}"));
            }
        }
    }
    renders.sort();

    match load_mesh_file(&mesh_path) {
        Ok(tris) => {
            let stats = compute_stats(&tris);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "name": safe,
                    "file": mesh_path.file_name().and_then(|s| s.to_str()).unwrap_or(&name),
                    "scene": scene,
                    "script": script,
                    "has_step": step_path.is_file(),
                    "has_3mf": threemf_path.is_file(),
                    "has_py": py_path.is_file(),
                    "renders": renders,
                    "stats": stats,
                    "mesh_url": format!("/api/cad/mesh/{safe}"),
                })),
            )
        }
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

/// Fast binary Float32Array vertex + face normal stream for WebGL 2 viewport (up to 120k tris).
/// Layout: packed little-endian f32 tuples [ax,ay,az,nx,ny,nz, bx,by,bz,nx,ny,nz, cx,cy,cz,nx,ny,nz] per tri.
pub(crate) async fn cad_mesh_binary(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Response {
    let cfg = &state.runtime.config;
    let (_safe, mesh_path) = resolve_cad_mesh_path(cfg, &name);
    let Ok(tris) = load_mesh_file(&mesh_path) else {
        return (StatusCode::NOT_FOUND, "mesh_not_found").into_response();
    };
    const MAX_TRIS: usize = 120_000;
    let step = (tris.len() / MAX_TRIS).max(1);
    let est = (tris.len() / step + 1) * 18 * 4;
    let mut bytes = Vec::with_capacity(est);
    for t in tris.iter().step_by(step) {
        let ab = [t.b[0] - t.a[0], t.b[1] - t.a[1], t.b[2] - t.a[2]];
        let ac = [t.c[0] - t.a[0], t.c[1] - t.a[1], t.c[2] - t.a[2]];
        let nx = ab[1] * ac[2] - ab[2] * ac[1];
        let ny = ab[2] * ac[0] - ab[0] * ac[2];
        let nz = ab[0] * ac[1] - ab[1] * ac[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-8);
        let n = [nx / len, ny / len, nz / len];
        for v in [t.a, t.b, t.c] {
            for f in [v[0], v[1], v[2], n[0], n[1], n[2]] {
                bytes.extend_from_slice(&f.to_le_bytes());
            }
        }
    }
    (
        StatusCode::OK,
        [
            ("Content-Type", "application/octet-stream"),
            ("Cache-Control", "no-store"),
        ],
        bytes,
    )
        .into_response()
}

static AUTO_CAD_RENDER_SEM: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));

/// Background M6 Blender Cycles auto-preview renderer (never blocks chat or UI saves).
pub(crate) fn spawn_auto_cad_render(cfg: Arc<helix_core::config::HelixConfig>, model_stem: String) {
    if !cfg!(target_os = "macos") || model_stem.trim().is_empty() {
        return;
    }
    let sem = AUTO_CAD_RENDER_SEM.clone();
    tokio::spawn(async move {
        let Ok(_permit) = sem.try_acquire_owned() else {
            return;
        };
        let stem = sanitize_model_name(&model_stem);
        let stl = models_dir(&cfg).join(format!("{stem}.stl"));
        if !stl.is_file() {
            return;
        }
        let renders_dir = models_dir(&cfg).join("renders");
        let _ = std::fs::create_dir_all(&renders_dir);
        let out_png = renders_dir.join(format!("{stem}_studio_dark_anodized_aluminum.png"));
        let stl_s = stl.display().to_string();
        let out_s = out_png.display().to_string();
        let _ = cad3d::run_cad_engine(
            &cfg,
            &[
                "render",
                "--path",
                &stl_s,
                "--out",
                &out_s,
                "--preset",
                "studio_dark",
                "--material",
                "anodized_aluminum",
                "--samples",
                "24",
                "--res",
                "1024",
            ],
            None,
            120,
        )
        .await;
    });
}

pub(crate) async fn cad_run_script_api(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let out = state.runtime.registry.call("cad.run_script", req).await;
    if out.get("ok").and_then(Value::as_bool) == Some(true)
        && let Some(name) = out.get("name").and_then(Value::as_str)
    {
        spawn_auto_cad_render(state.runtime.config.clone(), name.to_string());
    }
    Json(out)
}

pub(crate) async fn cad_boolean_api(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let out = state.runtime.registry.call("cad.boolean", req).await;
    if out.get("ok").and_then(Value::as_bool) == Some(true)
        && let Some(name) = out.get("name").and_then(Value::as_str)
    {
        spawn_auto_cad_render(state.runtime.config.clone(), name.to_string());
    }
    Json(out)
}

pub(crate) async fn cad_dfm_api(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    Json(state.runtime.registry.call("cad.dfm_check", req).await)
}

pub(crate) async fn cad_render_api(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    Json(state.runtime.registry.call("cad.render", req).await)
}

pub(crate) async fn cad_render_image(
    State(state): State<AppState>,
    Path(file): Path<String>,
) -> Response {
    if file.contains("..") || file.contains('/') || file.contains('\\') || !file.ends_with(".png") {
        return (StatusCode::BAD_REQUEST, "invalid_render_file").into_response();
    }
    let p = models_dir(&state.runtime.config)
        .join("renders")
        .join(&file);
    match std::fs::read(&p) {
        Ok(bytes) => (
            StatusCode::OK,
            [("Content-Type", "image/png"), ("Cache-Control", "no-cache")],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "render_not_found").into_response(),
    }
}

pub(crate) async fn cad_scene_save(
    State(state): State<AppState>,
    Json(scene): Json<CadScene>,
) -> (StatusCode, Json<Value>) {
    let cfg = &state.runtime.config;
    match save_scene_and_export(cfg, &scene) {
        Ok(mut rep) => {
            let mut tris = cad3d::build_scene_mesh(&scene);
            cad3d::center_on_bed(&mut tris);
            if let Some(obj) = rep.as_object_mut() {
                obj.insert("verts".into(), json!(flatten_tris(&tris)));
                obj.insert(
                    "scene".into(),
                    serde_json::to_value(&scene).unwrap_or(Value::Null),
                );
            }
            if let Some(name) = rep.get("name").and_then(Value::as_str) {
                spawn_auto_cad_render(state.runtime.config.clone(), name.to_string());
            }
            (StatusCode::OK, Json(rep))
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

pub(crate) async fn cad_transform_mesh(
    State(state): State<AppState>,
    Json(req): Json<Value>,
) -> Json<Value> {
    let mut res = state.runtime.registry.call("cad.transform", req).await;
    if res.get("ok").and_then(Value::as_bool) == Some(true)
        && let Some(stl) = res.get("stl_path").and_then(Value::as_str)
        && let Ok(tris) = load_mesh_file(&PathBuf::from(stl))
        && let Some(obj) = res.as_object_mut()
    {
        obj.insert("verts".into(), json!(flatten_tris(&tris)));
    }
    Json(res)
}

pub(crate) async fn cad_upload_file(
    State(state): State<AppState>,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    if body.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "empty upload body" })),
        );
    }
    let lower = name.to_lowercase();
    let (ext, raw_stem) = if let Some(s) = lower.strip_suffix(".stl") {
        ("stl", s)
    } else if let Some(s) = lower.strip_suffix(".obj") {
        ("obj", s)
    } else if let Some(s) = lower.strip_suffix(".step") {
        ("step", s)
    } else if let Some(s) = lower.strip_suffix(".stp") {
        ("step", s)
    } else if let Some(s) = lower.strip_suffix(".3mf") {
        ("3mf", s)
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "supported 3D uploads: .stl, .obj, .step, .stp, .3mf"
            })),
        );
    };
    let stem = sanitize_model_name(raw_stem);
    let dir = models_dir(&state.runtime.config);
    let _ = std::fs::create_dir_all(&dir);
    let dst = dir.join(format!("{stem}.{ext}"));
    if let Err(e) = std::fs::write(&dst, &body) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        );
    }

    let mesh_path = if ext == "step" || ext == "3mf" {
        let stl_dst = dir.join(format!("{stem}.stl"));
        let dst_s = dst.display().to_string();
        let stl_s = stl_dst.display().to_string();
        let conv = cad3d::run_cad_engine(
            &state.runtime.config,
            &["convert", "--input", &dst_s, "--out-stl", &stl_s],
            None,
            60,
        )
        .await;
        if conv.get("ok").and_then(Value::as_bool) != Some(true) {
            let _ = std::fs::remove_file(&dst);
            let err = conv
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("3d_conversion_failed");
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err })),
            );
        }
        stl_dst
    } else {
        dst.clone()
    };

    match load_mesh_file(&mesh_path) {
        Ok(tris) => {
            let stats = compute_stats(&tris);
            spawn_auto_cad_render(state.runtime.config.clone(), stem.clone());
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "name": stem,
                    "file": format!("{stem}.{ext}"),
                    "stats": stats,
                    "verts": flatten_tris(&tris),
                })),
            )
        }
        Err(e) => {
            let _ = std::fs::remove_file(&dst);
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        }
    }
}

pub(crate) async fn cad_download_file(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Response {
    let lower = name.to_lowercase();
    let (ext, raw_stem) = if let Some(s) = lower.strip_suffix(".step") {
        ("step", s)
    } else if let Some(s) = lower.strip_suffix(".3mf") {
        ("3mf", s)
    } else if let Some(s) = lower.strip_suffix(".obj") {
        ("obj", s)
    } else if let Some(s) = lower.strip_suffix(".py") {
        ("py", s)
    } else {
        ("stl", lower.strip_suffix(".stl").unwrap_or(&lower))
    };
    let stem = sanitize_model_name(raw_stem);
    let file = format!("{stem}.{ext}");
    let p = models_dir(&state.runtime.config).join(&file);
    match std::fs::read(&p) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                ("Content-Type", "application/octet-stream".to_string()),
                (
                    "Content-Disposition",
                    format!("attachment; filename=\"{file}\""),
                ),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "model_not_found").into_response(),
    }
}
