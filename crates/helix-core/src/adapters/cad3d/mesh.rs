//! Procedural triangle mesh builders, stats, and binary STL / Wavefront OBJ codecs.

use std::f32::consts::PI;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Vec3 = [f32; 3];

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Tri {
    pub a: Vec3,
    pub b: Vec3,
    pub c: Vec3,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshStats {
    pub triangles: usize,
    pub min: Vec3,
    pub max: Vec3,
    pub size_mm: Vec3,
    pub volume_cm3: f32,
    pub area_cm2: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CadPart {
    pub id: String,
    pub name: String,
    /// "box" | "cylinder" | "tube" | "cone" | "sphere" | "torus"
    pub shape: String,
    #[serde(default = "default_vec3_zero")]
    pub pos: Vec3,
    #[serde(default = "default_vec3_zero")]
    pub rot_deg: Vec3,
    #[serde(default = "default_vec3_one")]
    pub scale: Vec3,
    /// Shape-specific millimeter parameters (width, depth, height, radius, outer_radius, inner_radius, etc.)
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CadScene {
    pub name: String,
    #[serde(default)]
    pub notes: String,
    pub parts: Vec<CadPart>,
}

fn default_vec3_zero() -> Vec3 {
    [0.0, 0.0, 0.0]
}
fn default_vec3_one() -> Vec3 {
    [1.0, 1.0, 1.0]
}

fn sub(u: Vec3, v: Vec3) -> Vec3 {
    [u[0] - v[0], u[1] - v[1], u[2] - v[2]]
}

fn cross(u: Vec3, v: Vec3) -> Vec3 {
    [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ]
}

fn dot(u: Vec3, v: Vec3) -> f32 {
    u[0] * v[0] + u[1] * v[1] + u[2] * v[2]
}

fn norm(v: Vec3) -> Vec3 {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-9 {
        [0.0, 0.0, 1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn tri_normal(t: &Tri) -> Vec3 {
    norm(cross(sub(t.b, t.a), sub(t.c, t.a)))
}

fn rotate_xyz(p: Vec3, deg: Vec3) -> Vec3 {
    let (rx, ry, rz) = (
        deg[0].to_radians(),
        deg[1].to_radians(),
        deg[2].to_radians(),
    );
    // Rotate X
    let (sx, cx) = rx.sin_cos();
    let p1 = [p[0], p[1] * cx - p[2] * sx, p[1] * sx + p[2] * cx];
    // Rotate Y
    let (sy, cy) = ry.sin_cos();
    let p2 = [p1[0] * cy + p1[2] * sy, p1[1], -p1[0] * sy + p1[2] * cy];
    // Rotate Z
    let (sz, cz) = rz.sin_cos();
    [p2[0] * cz - p2[1] * sz, p2[0] * sz + p2[1] * cz, p2[2]]
}

pub(super) fn transform_point(p: Vec3, pos: Vec3, rot_deg: Vec3, scale: Vec3) -> Vec3 {
    let s = [p[0] * scale[0], p[1] * scale[1], p[2] * scale[2]];
    let r = rotate_xyz(s, rot_deg);
    [r[0] + pos[0], r[1] + pos[1], r[2] + pos[2]]
}

fn pf(params: &Value, key: &str, default: f32) -> f32 {
    params
        .get(key)
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .unwrap_or(default)
}

fn push_quad(out: &mut Vec<Tri>, a: Vec3, b: Vec3, c: Vec3, d: Vec3) {
    out.push(Tri { a, b, c });
    out.push(Tri { a, b: c, c: d });
}

/// Tessellate a single parametric `CadPart` into world-space triangles (in millimeters).
pub fn build_part_mesh(part: &CadPart) -> Vec<Tri> {
    let mut local = Vec::new();
    let p = &part.params;
    match part.shape.to_lowercase().as_str() {
        "box" | "cube" | "plate" => {
            let w = pf(p, "width", 40.0).max(0.2) * 0.5;
            let d = pf(p, "depth", 40.0).max(0.2) * 0.5;
            let h = pf(p, "height", 20.0).max(0.2) * 0.5;
            let v000 = [-w, -d, -h];
            let v100 = [w, -d, -h];
            let v110 = [w, d, -h];
            let v010 = [-w, d, -h];
            let v001 = [-w, -d, h];
            let v101 = [w, -d, h];
            let v111 = [w, d, h];
            let v011 = [-w, d, h];
            push_quad(&mut local, v001, v101, v111, v011); // +Z top
            push_quad(&mut local, v000, v010, v110, v100); // -Z bottom
            push_quad(&mut local, v000, v100, v101, v001); // -Y front
            push_quad(&mut local, v110, v010, v011, v111); // +Y back
            push_quad(&mut local, v100, v110, v111, v101); // +X right
            push_quad(&mut local, v010, v000, v001, v011); // -X left
        }
        "cylinder" | "cone" => {
            let r_bot = pf(p, "radius_bottom", pf(p, "radius", 20.0)).max(0.2);
            let r_top = if part.shape.eq_ignore_ascii_case("cone") {
                pf(p, "radius_top", 0.0).max(0.0)
            } else {
                pf(p, "radius_top", r_bot).max(0.0)
            };
            let h = pf(p, "height", 40.0).max(0.2) * 0.5;
            let segs = (pf(p, "segments", 32.0) as usize).clamp(6, 96);
            let bot_c = [0.0, 0.0, -h];
            let top_c = [0.0, 0.0, h];
            for i in 0..segs {
                let a0 = (i as f32 / segs as f32) * 2.0 * PI;
                let a1 = ((i + 1) as f32 / segs as f32) * 2.0 * PI;
                let (s0, c0) = a0.sin_cos();
                let (s1, c1) = a1.sin_cos();
                let b0 = [r_bot * c0, r_bot * s0, -h];
                let b1 = [r_bot * c1, r_bot * s1, -h];
                let t0 = [r_top * c0, r_top * s0, h];
                let t1 = [r_top * c1, r_top * s1, h];
                local.push(Tri {
                    a: bot_c,
                    b: b1,
                    c: b0,
                });
                if r_top > 0.001 {
                    push_quad(&mut local, b0, b1, t1, t0);
                    local.push(Tri {
                        a: top_c,
                        b: t0,
                        c: t1,
                    });
                } else {
                    local.push(Tri {
                        a: b0,
                        b: b1,
                        c: top_c,
                    });
                }
            }
        }
        "tube" | "ring" | "hollow_cylinder" => {
            let ro = pf(p, "outer_radius", pf(p, "radius", 25.0)).max(0.5);
            let ri = pf(p, "inner_radius", ro * 0.65).clamp(0.1, ro - 0.2);
            let h = pf(p, "height", 20.0).max(0.2) * 0.5;
            let segs = (pf(p, "segments", 36.0) as usize).clamp(8, 96);
            for i in 0..segs {
                let a0 = (i as f32 / segs as f32) * 2.0 * PI;
                let a1 = ((i + 1) as f32 / segs as f32) * 2.0 * PI;
                let (s0, c0) = a0.sin_cos();
                let (s1, c1) = a1.sin_cos();
                let ob0 = [ro * c0, ro * s0, -h];
                let ob1 = [ro * c1, ro * s1, -h];
                let ot0 = [ro * c0, ro * s0, h];
                let ot1 = [ro * c1, ro * s1, h];
                let ib0 = [ri * c0, ri * s0, -h];
                let ib1 = [ri * c1, ri * s1, -h];
                let it0 = [ri * c0, ri * s0, h];
                let it1 = [ri * c1, ri * s1, h];
                push_quad(&mut local, ob0, ob1, ot1, ot0); // outer wall
                push_quad(&mut local, ib1, ib0, it0, it1); // inner wall
                push_quad(&mut local, ot0, ot1, it1, it0); // top ring
                push_quad(&mut local, ib0, ib1, ob1, ob0); // bottom ring
            }
        }
        "sphere" => {
            let rad = pf(p, "radius", 20.0).max(0.2);
            let segs = (pf(p, "segments", 24.0) as usize).clamp(8, 64);
            let rings = (segs / 2).max(6);
            for r in 0..rings {
                let phi0 = PI * (r as f32 / rings as f32) - PI * 0.5;
                let phi1 = PI * ((r + 1) as f32 / rings as f32) - PI * 0.5;
                let (sp0, cp0) = phi0.sin_cos();
                let (sp1, cp1) = phi1.sin_cos();
                for s in 0..segs {
                    let th0 = 2.0 * PI * (s as f32 / segs as f32);
                    let th1 = 2.0 * PI * ((s + 1) as f32 / segs as f32);
                    let (st0, ct0) = th0.sin_cos();
                    let (st1, ct1) = th1.sin_cos();
                    let p00 = [rad * cp0 * ct0, rad * cp0 * st0, rad * sp0];
                    let p10 = [rad * cp0 * ct1, rad * cp0 * st1, rad * sp0];
                    let p11 = [rad * cp1 * ct1, rad * cp1 * st1, rad * sp1];
                    let p01 = [rad * cp1 * ct0, rad * cp1 * st0, rad * sp1];
                    if r > 0 {
                        local.push(Tri {
                            a: p00,
                            b: p10,
                            c: p11,
                        });
                    }
                    if r + 1 < rings {
                        local.push(Tri {
                            a: p00,
                            b: p11,
                            c: p01,
                        });
                    }
                }
            }
        }
        "torus" => {
            let r_maj = pf(p, "major_radius", 28.0).max(1.0);
            let r_min = pf(p, "minor_radius", 6.0).max(0.2);
            let u_segs = (pf(p, "segments", 32.0) as usize).clamp(8, 72);
            let v_segs = (u_segs / 2).clamp(8, 36);
            let pt = |u: f32, v: f32| -> Vec3 {
                let (su, cu) = u.sin_cos();
                let (sv, cv) = v.sin_cos();
                let rr = r_maj + r_min * cv;
                [rr * cu, rr * su, r_min * sv]
            };
            for i in 0..u_segs {
                let u0 = 2.0 * PI * (i as f32 / u_segs as f32);
                let u1 = 2.0 * PI * ((i + 1) as f32 / u_segs as f32);
                for j in 0..v_segs {
                    let v0 = 2.0 * PI * (j as f32 / v_segs as f32);
                    let v1 = 2.0 * PI * ((j + 1) as f32 / v_segs as f32);
                    push_quad(&mut local, pt(u0, v0), pt(u1, v0), pt(u1, v1), pt(u0, v1));
                }
            }
        }
        _ => {}
    }

    local
        .into_iter()
        .map(|t| Tri {
            a: transform_point(t.a, part.pos, part.rot_deg, part.scale),
            b: transform_point(t.b, part.pos, part.rot_deg, part.scale),
            c: transform_point(t.c, part.pos, part.rot_deg, part.scale),
        })
        .collect()
}

pub fn build_scene_mesh(scene: &CadScene) -> Vec<Tri> {
    let mut tris = Vec::new();
    for part in &scene.parts {
        tris.extend(build_part_mesh(part));
    }
    tris
}

pub fn compute_stats(tris: &[Tri]) -> MeshStats {
    if tris.is_empty() {
        return MeshStats {
            triangles: 0,
            min: [0.0; 3],
            max: [0.0; 3],
            size_mm: [0.0; 3],
            volume_cm3: 0.0,
            area_cm2: 0.0,
        };
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut vol6 = 0.0f64;
    let mut area2 = 0.0f64;

    for t in tris {
        for v in [t.a, t.b, t.c] {
            for k in 0..3 {
                if v[k] < min[k] {
                    min[k] = v[k];
                }
                if v[k] > max[k] {
                    max[k] = v[k];
                }
            }
        }
        // Signed volume of tetrahedron (0, a, b, c)
        let cr = cross(t.b, t.c);
        vol6 += f64::from(dot(t.a, cr));
        let e = cross(sub(t.b, t.a), sub(t.c, t.a));
        area2 +=
            (f64::from(e[0]).powi(2) + f64::from(e[1]).powi(2) + f64::from(e[2]).powi(2)).sqrt();
    }
    let size_mm = [
        ((max[0] - min[0]) * 100.0).round() / 100.0,
        ((max[1] - min[1]) * 100.0).round() / 100.0,
        ((max[2] - min[2]) * 100.0).round() / 100.0,
    ];
    let vol_cm3 = ((vol6.abs() / 6.0) / 1000.0) as f32;
    let area_cm2 = ((area2 * 0.5) / 100.0) as f32;
    MeshStats {
        triangles: tris.len(),
        min,
        max,
        size_mm,
        volume_cm3: (vol_cm3 * 100.0).round() / 100.0,
        area_cm2: (area_cm2 * 100.0).round() / 100.0,
    }
}

pub fn center_on_bed(tris: &mut [Tri]) {
    let st = compute_stats(tris);
    if st.triangles == 0 {
        return;
    }
    let cx = (st.min[0] + st.max[0]) * 0.5;
    let cy = (st.min[1] + st.max[1]) * 0.5;
    let z0 = st.min[2];
    for t in tris.iter_mut() {
        for v in [&mut t.a, &mut t.b, &mut t.c] {
            v[0] -= cx;
            v[1] -= cy;
            v[2] -= z0;
        }
    }
}

pub fn write_binary_stl(tris: &[Tri], header_label: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(84 + tris.len() * 50);
    let mut hdr = [0u8; 80];
    let bytes = header_label.as_bytes();
    let n = bytes.len().min(80);
    hdr[..n].copy_from_slice(&bytes[..n]);
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for t in tris {
        let nrm = tri_normal(t);
        for v in [nrm, t.a, t.b, t.c] {
            for f in v {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}

pub fn parse_stl(bytes: &[u8]) -> Result<Vec<Tri>> {
    if bytes.len() >= 84 {
        let count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if 84usize.saturating_add(count.saturating_mul(50)) == bytes.len() {
            let mut tris = Vec::with_capacity(count);
            let mut off = 84;
            let read_v3 = |b: &[u8], o: usize| -> Vec3 {
                [
                    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]),
                    f32::from_le_bytes([b[o + 4], b[o + 5], b[o + 6], b[o + 7]]),
                    f32::from_le_bytes([b[o + 8], b[o + 9], b[o + 10], b[o + 11]]),
                ]
            };
            for _ in 0..count {
                let a = read_v3(bytes, off + 12);
                let b = read_v3(bytes, off + 24);
                let c = read_v3(bytes, off + 36);
                tris.push(Tri { a, b, c });
                off += 50;
            }
            return Ok(tris);
        }
    }
    // ASCII STL fallback
    let text =
        std::str::from_utf8(bytes).context("invalid STL (neither binary nor UTF-8 ASCII)")?;
    let mut verts: Vec<Vec3> = Vec::new();
    let mut tris = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("vertex ") {
            let nums: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok())
                .collect();
            if nums.len() == 3 {
                verts.push([nums[0], nums[1], nums[2]]);
                if verts.len() == 3 {
                    tris.push(Tri {
                        a: verts[0],
                        b: verts[1],
                        c: verts[2],
                    });
                    verts.clear();
                }
            }
        }
    }
    if tris.is_empty() {
        bail!("stl_contains_no_triangles");
    }
    Ok(tris)
}

pub fn write_obj(tris: &[Tri], name: &str) -> String {
    let mut out = String::with_capacity(tris.len() * 72);
    out.push_str(&format!("# Helix 3D Studio OBJ export: {name}\no {name}\n"));
    for (i, t) in tris.iter().enumerate() {
        out.push_str(&format!(
            "v {:.4} {:.4} {:.4}\nv {:.4} {:.4} {:.4}\nv {:.4} {:.4} {:.4}\n",
            t.a[0], t.a[1], t.a[2], t.b[0], t.b[1], t.b[2], t.c[0], t.c[1], t.c[2]
        ));
        let base = i * 3 + 1;
        out.push_str(&format!("f {} {} {}\n", base, base + 1, base + 2));
    }
    out
}

pub fn parse_obj(text: &str) -> Result<Vec<Tri>> {
    let mut verts: Vec<Vec3> = Vec::new();
    let mut tris: Vec<Tri> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("v ") {
            let nums: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok())
                .collect();
            if nums.len() >= 3 {
                verts.push([nums[0], nums[1], nums[2]]);
            }
        } else if let Some(rest) = l.strip_prefix("f ") {
            let idxs: Vec<usize> = rest
                .split_whitespace()
                .filter_map(|tok| tok.split('/').next()?.parse::<isize>().ok())
                .filter_map(|i| {
                    if i > 0 {
                        Some((i - 1) as usize)
                    } else if i < 0 {
                        (verts.len() as isize + i).try_into().ok()
                    } else {
                        None
                    }
                })
                .collect();
            if idxs.len() >= 3 {
                for k in 1..(idxs.len() - 1) {
                    if let (Some(&a), Some(&b), Some(&c)) = (
                        verts.get(idxs[0]),
                        verts.get(idxs[k]),
                        verts.get(idxs[k + 1]),
                    ) {
                        tris.push(Tri { a, b, c });
                    }
                }
            }
        }
    }
    if tris.is_empty() {
        bail!("obj_contains_no_faces");
    }
    Ok(tris)
}
