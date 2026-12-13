//! 3D CAD and mesh engine (`cad` domain).
//!
//! Combines pure-Rust STL/OBJ mesh inspection and scene assembly with Python
//! `build123d` B-Rep modeling, `manifold3d` booleans, and Blender Cycles rendering.

pub mod mesh;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::config::HelixConfig;
use crate::registry::{ToolRegistry, ToolSpec};

use mesh::transform_point;
pub use mesh::{
    CadPart, CadScene, MeshStats, Tri, Vec3, build_part_mesh, build_scene_mesh, center_on_bed,
    compute_stats, parse_obj, parse_stl, write_binary_stl, write_obj,
};

pub fn models_dir(cfg: &HelixConfig) -> PathBuf {
    let dir = cfg.data_dir().join("models3d");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn sanitize_model_name(raw: &str) -> String {
    let s: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = s.trim_matches('-').to_string();
    if clean.is_empty() {
        "helix-part".into()
    } else {
        clean
    }
}

/// Ensure at least one showcase parametric CAD assembly exists so 3D Studio opens ready to inspect.
pub fn ensure_sample_scene(cfg: &HelixConfig) -> Result<()> {
    let dir = models_dir(cfg);
    let has_any = std::fs::read_dir(&dir)?.filter_map(Result::ok).any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.ends_with(".stl") || n.ends_with(".obj") || n.ends_with(".helix3d.json")
    });
    if has_any {
        return Ok(());
    }
    let scene = CadScene {
        name: "atrium-acoustic-stand".into(),
        notes: "Parametric desktop headphone & acoustic calibration stand (mm). Edit dimensions or add parts in Helix 3D Studio.".into(),
        parts: vec![
            CadPart {
                id: "base-disc".into(),
                name: "Weighted Base Plate".into(),
                shape: "cylinder".into(),
                pos: [0.0, 0.0, 5.0],
                rot_deg: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                params: json!({ "radius_bottom": 58.0, "radius_top": 54.0, "height": 10.0, "segments": 40 }),
            },
            CadPart {
                id: "base-ring".into(),
                name: "Trim Collar Ring".into(),
                shape: "tube".into(),
                pos: [0.0, 0.0, 12.0],
                rot_deg: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                params: json!({ "outer_radius": 22.0, "inner_radius": 14.0, "height": 8.0, "segments": 32 }),
            },
            CadPart {
                id: "spine-column".into(),
                name: "Vertical Spine Column".into(),
                shape: "box".into(),
                pos: [0.0, 0.0, 88.0],
                rot_deg: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                params: json!({ "width": 18.0, "depth": 14.0, "height": 156.0 }),
            },
            CadPart {
                id: "headband-cradle".into(),
                name: "Headband Cradle Arch".into(),
                shape: "cylinder".into(),
                pos: [0.0, 0.0, 168.0],
                rot_deg: [90.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                params: json!({ "radius": 24.0, "height": 42.0, "segments": 32 }),
            },
            CadPart {
                id: "cable-hook".into(),
                name: "Rear Cable Hook".into(),
                shape: "torus".into(),
                pos: [0.0, -14.0, 72.0],
                rot_deg: [90.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                params: json!({ "major_radius": 12.0, "minor_radius": 3.5, "segments": 24 }),
            },
        ],
    };
    save_scene_and_export(cfg, &scene)?;
    Ok(())
}

pub fn save_scene_and_export(cfg: &HelixConfig, scene: &CadScene) -> Result<Value> {
    let dir = models_dir(cfg);
    let slug = sanitize_model_name(&scene.name);
    let json_path = dir.join(format!("{slug}.helix3d.json"));
    let stl_path = dir.join(format!("{slug}.stl"));
    let obj_path = dir.join(format!("{slug}.obj"));

    let mut tris = build_scene_mesh(scene);
    center_on_bed(&mut tris);
    let stats = compute_stats(&tris);

    std::fs::write(&json_path, serde_json::to_string_pretty(scene)?)?;
    std::fs::write(
        &stl_path,
        write_binary_stl(&tris, &format!("Helix 3D: {slug}")),
    )?;
    std::fs::write(&obj_path, write_obj(&tris, &slug))?;

    Ok(json!({
        "ok": true,
        "name": slug,
        "scene_path": json_path.display().to_string(),
        "stl_path": stl_path.display().to_string(),
        "obj_path": obj_path.display().to_string(),
        "stats": stats,
    }))
}

pub fn load_mesh_file(path: &Path) -> Result<Vec<Tri>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext == "stl" {
        let bytes = std::fs::read(path)?;
        parse_stl(&bytes)
    } else if ext == "obj" {
        let text = std::fs::read_to_string(path)?;
        parse_obj(&text)
    } else if path.to_string_lossy().ends_with(".helix3d.json") {
        let text = std::fs::read_to_string(path)?;
        let scene: CadScene = serde_json::from_str(&text)?;
        let mut tris = build_scene_mesh(&scene);
        center_on_bed(&mut tris);
        Ok(tris)
    } else {
        bail!("unsupported_3d_format:{ext}")
    }
}

pub fn register_cad_tools(registry: &mut ToolRegistry, config: Arc<HelixConfig>) {
    // cad.list
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.list".into(),
            domain: "cad".into(),
            description: "List all 3D models (.stl, .obj, .helix3d.json) in Helix 3D Studio."
                .into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |_| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let _ = ensure_sample_scene(&cfg);
                    let dir = models_dir(&cfg);
                    let mut files = Vec::new();
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for ent in rd.flatten() {
                            let p = ent.path();
                            let name = ent.file_name().to_string_lossy().to_string();
                            let lower = name.to_lowercase();
                            if lower.ends_with(".stl")
                                || lower.ends_with(".obj")
                                || lower.ends_with(".step")
                                || lower.ends_with(".3mf")
                                || lower.ends_with(".py")
                                || lower.ends_with(".helix3d.json")
                            {
                                let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
                                files.push(json!({
                                    "name": name,
                                    "path": p.display().to_string(),
                                    "bytes": size,
                                }));
                            }
                        }
                    }
                    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                    json!({ "ok": true, "dir": dir.display().to_string(), "files": files })
                })
            }),
        });
    }

    // cad.inspect
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.inspect".into(),
            domain: "cad".into(),
            description: "Inspect a 3D file (.stl, .obj, or .helix3d.json) and return millimeter dimensions, triangle count, volume (cm3), and surface area.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Filename in data/models3d or absolute path." } },
                "required": ["path"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let raw = params.get("path").and_then(Value::as_str).unwrap_or("");
                    let p = resolve_model_path(&cfg, raw);
                    match load_mesh_file(&p) {
                        Ok(tris) => json!({ "ok": true, "path": p.display().to_string(), "stats": compute_stats(&tris) }),
                        Err(e) => json!({ "ok": false, "error": e.to_string() }),
                    }
                })
            }),
        });
    }

    // cad.build
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.build".into(),
            domain: "cad".into(),
            description: "Build or update a multi-part parametric 3D model (box, cylinder, tube, cone, sphere, torus) in millimeters and export editable .helix3d.json + printable binary .stl and .obj.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Model name, e.g. 'desk-cable-clip'" },
                    "notes": { "type": "string" },
                    "parts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "name": { "type": "string" },
                                "shape": { "type": "string", "enum": ["box", "cylinder", "tube", "cone", "sphere", "torus"] },
                                "pos": { "type": "array", "items": { "type": "number" } },
                                "rot_deg": { "type": "array", "items": { "type": "number" } },
                                "scale": { "type": "array", "items": { "type": "number" } },
                                "params": { "type": "object" }
                            },
                            "required": ["id", "name", "shape"]
                        }
                    }
                },
                "required": ["name", "parts"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    match serde_json::from_value::<CadScene>(params) {
                        Ok(scene) => match save_scene_and_export(&cfg, &scene) {
                            Ok(rep) => rep,
                            Err(e) => json!({ "ok": false, "error": e.to_string() }),
                        },
                        Err(e) => json!({ "ok": false, "error": format!("invalid_cad_scene:{e}") }),
                    }
                })
            }),
        });
    }

    // cad.transform
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.transform".into(),
            domain: "cad".into(),
            description: "Scale, rotate, mirror, or center-on-print-bed (Z=0) any existing .stl or .obj 3D file and write the updated binary .stl.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "output_name": { "type": "string" },
                    "scale": { "type": "number", "description": "Uniform scale factor (e.g. 1.25)." },
                    "rot_deg": { "type": "array", "items": { "type": "number" }, "description": "[rx, ry, rz] rotation in degrees." },
                    "mirror_x": { "type": "boolean" },
                    "center_bed": { "type": "boolean", "description": "Center X/Y and drop bottom to Z=0." }
                },
                "required": ["path"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let raw = params.get("path").and_then(Value::as_str).unwrap_or("");
                    let src = resolve_model_path(&cfg, raw);
                    let mut tris = match load_mesh_file(&src) {
                        Ok(t) => t,
                        Err(e) => return json!({ "ok": false, "error": e.to_string() }),
                    };
                    let sc = params.get("scale").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                    let rot: Vec3 = params
                        .get("rot_deg")
                        .and_then(Value::as_array)
                        .map(|a| {
                            [
                                a.first().and_then(Value::as_f64).unwrap_or(0.0) as f32,
                                a.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32,
                                a.get(2).and_then(Value::as_f64).unwrap_or(0.0) as f32,
                            ]
                        })
                        .unwrap_or([0.0; 3]);
                    let mirror_x = params.get("mirror_x").and_then(Value::as_bool).unwrap_or(false);
                    let do_center = params.get("center_bed").and_then(Value::as_bool).unwrap_or(true);

                    let scale_v = [if mirror_x { -sc } else { sc }, sc, sc];
                    for t in tris.iter_mut() {
                        t.a = transform_point(t.a, [0.0; 3], rot, scale_v);
                        t.b = transform_point(t.b, [0.0; 3], rot, scale_v);
                        t.c = transform_point(t.c, [0.0; 3], rot, scale_v);
                        if mirror_x {
                            std::mem::swap(&mut t.b, &mut t.c);
                        }
                    }
                    if do_center {
                        center_on_bed(&mut tris);
                    }
                    let out_slug = params
                        .get("output_name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(sanitize_model_name)
                        .unwrap_or_else(|| {
                            src.file_stem()
                                .and_then(|s| s.to_str())
                                .map(sanitize_model_name)
                                .unwrap_or_else(|| "transformed".into())
                        });
                    let dst = models_dir(&cfg).join(format!("{out_slug}.stl"));
                    if let Err(e) = std::fs::write(&dst, write_binary_stl(&tris, &format!("Helix 3D: {out_slug}"))) {
                        return json!({ "ok": false, "error": e.to_string() });
                    }
                    json!({
                        "ok": true,
                        "stl_path": dst.display().to_string(),
                        "stats": compute_stats(&tris),
                    })
                })
            }),
        });
    }

    // cad.run_script (build123d OpenCASCADE B-Rep parametric CAD -> STL + STEP + 3MF + OBJ + DFM)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.run_script".into(),
            domain: "cad".into(),
            description: "Execute a parametric build123d (OpenCASCADE B-Rep) or trimesh Python script to build precision 3D parts with real fillets, chamfers, lofts, sweeps, and booleans. Exports .stl, .step, .3mf, .obj, saves the .py script, and runs an automatic 3D-printing DFM audit. Assign final BuildPart/Part/Compound to `result`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Model slug, e.g. 'enclosure-base' or 'atrium-headphone-stand'." },
                    "script": { "type": "string", "description": "Python script using build123d (imported as `bd` or `from build123d import *`). Assign final solid/part to `result`." }
                },
                "required": ["name", "script"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let name = sanitize_model_name(params.get("name").and_then(Value::as_str).unwrap_or("part"));
                    let script = params.get("script").and_then(Value::as_str).unwrap_or("");
                    if script.trim().is_empty() {
                        return json!({ "ok": false, "error": "empty_script" });
                    }
                    let out_dir = models_dir(&cfg);
                    run_cad_engine(
                        &cfg,
                        &[
                            "run-script",
                            "--name",
                            &name,
                            "--script",
                            "-",
                            "--out-dir",
                            &out_dir.display().to_string(),
                        ],
                        Some(script.as_bytes()),
                        60,
                    )
                    .await
                })
            }),
        });
    }

    // cad.boolean (manifold3d guaranteed-watertight CSG union / difference / intersection)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.boolean".into(),
            domain: "cad".into(),
            description: "Run a watertight manifold3d CSG Boolean operation (union, difference, or intersection) on two 3D models in data/models3d/ and export STL/OBJ/3MF + DFM report.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "a": { "type": "string", "description": "First model filename or path (e.g. 'body.stl')." },
                    "b": { "type": "string", "description": "Second model filename or path (e.g. 'cutout.stl')." },
                    "op": { "type": "string", "enum": ["union", "difference", "intersection"] },
                    "output_name": { "type": "string", "description": "Output model slug." },
                    "offset_b": { "type": "array", "items": { "type": "number" }, "description": "Optional [dx, dy, dz] mm translation applied to mesh B before boolean." },
                    "center_bed": { "type": "boolean" }
                },
                "required": ["a", "b", "op", "output_name"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let a = resolve_model_path(&cfg, params.get("a").and_then(Value::as_str).unwrap_or(""));
                    let b = resolve_model_path(&cfg, params.get("b").and_then(Value::as_str).unwrap_or(""));
                    let op = params.get("op").and_then(Value::as_str).unwrap_or("union");
                    let out = sanitize_model_name(params.get("output_name").and_then(Value::as_str).unwrap_or("boolean-out"));
                    let out_dir = models_dir(&cfg);
                    let offset_str = params
                        .get("offset_b")
                        .and_then(Value::as_array)
                        .filter(|v| v.len() == 3)
                        .map(|v| {
                            format!(
                                "{},{},{}",
                                v[0].as_f64().unwrap_or(0.0),
                                v[1].as_f64().unwrap_or(0.0),
                                v[2].as_f64().unwrap_or(0.0)
                            )
                        })
                        .unwrap_or_default();
                    let a_s = a.display().to_string();
                    let b_s = b.display().to_string();
                    let out_s = out_dir.display().to_string();
                    let mut args = vec![
                        "boolean", "--a", &a_s, "--b", &b_s, "--op", op, "--out", &out, "--out-dir", &out_s,
                    ];
                    if !offset_str.is_empty() {
                        args.extend(["--offset-b", &offset_str]);
                    }
                    if params.get("center_bed").and_then(Value::as_bool).unwrap_or(true) {
                        args.push("--center-bed");
                    }
                    run_cad_engine(&cfg, &args, None, 45).await
                })
            }),
        });
    }

    // cad.dfm_check (3D printing DFM & mesh integrity audit + optional auto-repair)
    {
        let cfg = config.clone();
        registry.register(ToolSpec {
            name: "cad.dfm_check".into(),
            domain: "cad".into(),
            description: "Audit a 3D model for 3D printing DFM: watertightness, overhangs >45/55 deg, PLA/PETG filament grams, bed footprint, and optional mesh repair.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Filename in data/models3d or absolute path." },
                    "repair": { "type": "boolean", "description": "Set true to fix normals, fill holes, and re-center on Z=0." }
                },
                "required": ["path"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let p = resolve_model_path(&cfg, params.get("path").and_then(Value::as_str).unwrap_or(""));
                    let p_s = p.display().to_string();
                    let mut args = vec!["dfm", "--path", &p_s];
                    if params.get("repair").and_then(Value::as_bool).unwrap_or(false) {
                        args.push("--repair");
                    }
                    run_cad_engine(&cfg, &args, None, 30).await
                })
            }),
        });
    }

    // cad.render (headless Blender Cycles Metal GPU studio render)
    {
        let cfg = config;
        registry.register(ToolSpec {
            name: "cad.render".into(),
            domain: "cad".into(),
            description: "Render a photorealistic studio PNG of any 3D model using headless Blender Cycles on Apple Silicon Metal GPU.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Filename in data/models3d (e.g. 'atrium-acoustic-stand.stl')." },
                    "preset": { "type": "string", "enum": ["studio_dark", "studio_light", "clay"] },
                    "material": { "type": "string", "enum": ["anodized_aluminum", "matte_black", "brushed_titanium", "copper", "ceramic_white", "amber_acrylic", "warm_pla", "carbon_fiber"] },
                    "samples": { "type": "integer", "description": "Cycles samples (16-64, default 32)." },
                    "res": { "type": "integer", "description": "Square resolution in px (512-1600, default 1024)." }
                },
                "required": ["path"]
            }),
            destructive: false,
            destructive_when: None,
            spoken_template: String::new(),
            spoken_keys: Vec::new(),
            handler: Arc::new(move |params| {
                let cfg = cfg.clone();
                Box::pin(async move {
                    let p = resolve_model_path(&cfg, params.get("path").and_then(Value::as_str).unwrap_or(""));
                    let preset = params.get("preset").and_then(Value::as_str).unwrap_or("studio_dark");
                    let material = params.get("material").and_then(Value::as_str).unwrap_or("anodized_aluminum");
                    let samples = params.get("samples").and_then(Value::as_u64).unwrap_or(32).to_string();
                    let res = params.get("res").and_then(Value::as_u64).unwrap_or(1024).to_string();
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(sanitize_model_name)
                        .unwrap_or_else(|| "model".into());
                    let renders_dir = models_dir(&cfg).join("renders");
                    let _ = std::fs::create_dir_all(&renders_dir);
                    let fname = format!("{stem}_{preset}_{material}.png");
                    let out_path = renders_dir.join(&fname);
                    let p_s = p.display().to_string();
                    let out_s = out_path.display().to_string();
                    let mut out = run_cad_engine(
                        &cfg,
                        &[
                            "render",
                            "--path",
                            &p_s,
                            "--out",
                            &out_s,
                            "--preset",
                            preset,
                            "--material",
                            material,
                            "--samples",
                            &samples,
                            "--res",
                            &res,
                        ],
                        None,
                        120,
                    )
                    .await;
                    if out.get("ok").and_then(Value::as_bool) == Some(true)
                        && let Some(obj) = out.as_object_mut()
                    {
                        obj.insert("render_url".into(), json!(format!("/api/cad/renders/{fname}")));
                        obj.insert("render_file".into(), json!(fname));
                    }
                    out
                })
            }),
        });
    }
}

pub fn find_cad_python(cfg: &HelixConfig) -> PathBuf {
    let candidates = [
        cfg.root_dir.join(".venv-cad").join("bin").join("python"),
        cfg.root_dir
            .join(".venv-cad")
            .join("Scripts")
            .join("python.exe"),
    ];
    for c in candidates {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from(if cfg!(windows) { "python" } else { "python3" })
}

pub async fn run_cad_engine(
    cfg: &HelixConfig,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout_secs: u64,
) -> Value {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let py = find_cad_python(cfg);
    let script = cfg.root_dir.join("scripts").join("cad_engine.py");
    if !script.is_file() {
        return json!({ "ok": false, "error": format!("cad_engine_missing:{}", script.display()) });
    }

    let mut cmd = tokio::process::Command::new(&py);
    cmd.arg(&script)
        .args(args)
        .current_dir(&cfg.root_dir)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": format!("cad_python_spawn_failed:{e}") }),
    };

    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(bytes).await;
        let _ = stdin.shutdown().await;
    }

    let output = match tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        child.wait_with_output(),
    )
    .await
    {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return json!({ "ok": false, "error": format!("cad_engine_io:{e}") }),
        Err(_) => return json!({ "ok": false, "error": "cad_engine_timeout" }),
    };

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    // Parse last JSON line emitted by cad_engine.py
    if let Some(line) = stdout.lines().rev().find(|l| l.trim().starts_with('{'))
        && let Ok(val) = serde_json::from_str::<Value>(line)
    {
        return val;
    }
    json!({
        "ok": false,
        "error": format!("cad_engine_exit_{}", output.status.code().unwrap_or(-1)),
        "stdout": stdout,
        "stderr": stderr,
    })
}

pub fn resolve_model_path(cfg: &HelixConfig, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_file() {
        p
    } else {
        models_dir(cfg).join(raw)
    }
}
