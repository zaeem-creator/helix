#!/usr/bin/env python3
"""Helix 3D CAD, Mesh CSG, DFM Audit, and Headless Blender Studio Renderer.

Runs inside ~/helix/.venv-cad (Python 3.12 with build123d, trimesh, manifold3d,
numpy, scipy, pillow) and invokes headless Blender Cycles (Apple Silicon Metal)
for studio product renders.

All subcommands emit a single JSON object on stdout for Rust/MCP consumption.
"""

from __future__ import annotations

import argparse
import io
import json
import math
import os
import re
import subprocess
import sys
import tempfile
import time
import traceback
from contextlib import redirect_stdout
from pathlib import Path
from typing import Any

BLENDER_CANDIDATES = [
    "/Applications/Blender.app/Contents/MacOS/Blender",
    "/opt/homebrew/bin/blender",
    "/usr/local/bin/blender",
    r"C:\Program Files\Blender Foundation\Blender 4.3\blender.exe",
    r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe",
]


def find_blender() -> str | None:
    env_b = os.environ.get("HELIX_BLENDER_PATH", "").strip()
    if env_b and Path(env_b).is_file():
        return env_b
    for cand in BLENDER_CANDIDATES:
        if Path(cand).is_file():
            return cand
    return None


def sanitize_slug(raw: str) -> str:
    slug = "".join(
        c.lower() if c.isalnum() or c in "-_" else "-"
        for c in (raw or "").strip()
    ).strip("-_")
    return slug or "model"


def load_trimesh(path: Path):
    import trimesh

    loaded = trimesh.load(str(path), force="mesh")
    if isinstance(loaded, trimesh.Scene):
        geoms = [g for g in loaded.geometry.values() if isinstance(g, trimesh.Trimesh)]
        if not geoms:
            raise ValueError(f"no mesh geometry in {path}")
        loaded = trimesh.util.concatenate(geoms)
    if not isinstance(loaded, trimesh.Trimesh) or len(loaded.faces) == 0:
        raise ValueError(f"empty mesh: {path}")
    return loaded


def center_mesh_on_bed(mesh) -> None:
    bounds = mesh.bounds
    cx = float((bounds[0][0] + bounds[1][0]) * 0.5)
    cy = float((bounds[0][1] + bounds[1][1]) * 0.5)
    min_z = float(bounds[0][2])
    mesh.apply_translation([-cx, -cy, -min_z])


def analyze_dfm(mesh, bed_mm: tuple[float, float, float] = (256.0, 256.0, 256.0)) -> dict[str, Any]:
    import numpy as np

    bounds = mesh.bounds
    size = bounds[1] - bounds[0]
    sx, sy, sz = float(size[0]), float(size[1]), float(size[2])
    vol_mm3 = abs(float(mesh.volume)) if mesh.is_watertight else abs(float(mesh.volume))
    vol_cm3 = vol_mm3 / 1000.0
    area_cm2 = float(mesh.area) / 100.0

    # Estimate practical FDM filament mass (3 perimeters ~1.25mm shell + 20% infill)
    shell_vol_cm3 = min(vol_cm3, area_cm2 * 0.125)
    est_print_vol_cm3 = shell_vol_cm3 + max(0.0, vol_cm3 - shell_vol_cm3) * 0.22
    pla_solid_g = vol_cm3 * 1.24
    pla_est_g = est_print_vol_cm3 * 1.24
    petg_est_g = est_print_vol_cm3 * 1.27

    # Overhang analysis: downward-facing triangles above the build plate (Z > min_z + 0.35mm)
    normals = mesh.face_normals
    areas = mesh.area_faces
    centroids_z = mesh.triangles_center[:, 2]
    min_z = float(bounds[0][2])
    above_bed = centroids_z > (min_z + 0.35)
    total_area = float(np.sum(areas)) or 1.0

    # Angle from vertical: nz = -cos(overhang_angle_from_horizontal); 45 deg overhang => nz < -0.7071
    # Wait: vertical wall has nz=0; horizontal ceiling has nz=-1.
    # A 45-degree overhang from vertical has nz = -sin(45 deg) = -0.7071; 55-deg overhang has nz < -0.8192.
    overhang_45_mask = above_bed & (normals[:, 2] < -0.7071)
    overhang_55_mask = above_bed & (normals[:, 2] < -0.8192)
    overhang_45_pct = round(float(np.sum(areas[overhang_45_mask])) / total_area * 100.0, 2)
    overhang_55_pct = round(float(np.sum(areas[overhang_55_mask])) / total_area * 100.0, 2)

    # Bottom contact footprint area (within 0.3mm of min_z facing down)
    bed_mask = (centroids_z <= (min_z + 0.30)) & (normals[:, 2] < -0.9)
    bed_area_cm2 = round(float(np.sum(areas[bed_mask])) / 100.0, 2)

    watertight = bool(mesh.is_watertight)
    winding_ok = bool(mesh.is_winding_consistent)
    bodies = int(mesh.body_count) if hasattr(mesh, "body_count") else 1
    fits_bed = sx <= bed_mm[0] and sy <= bed_mm[1] and sz <= bed_mm[2]

    checks = []
    if watertight:
        checks.append({"level": "pass", "code": "watertight", "msg": "Mesh is watertight and manifold."})
    else:
        checks.append({"level": "fail", "code": "non_watertight", "msg": "Mesh is not watertight (open edges or holes). Run repair or build with build123d."})

    if fits_bed:
        checks.append({"level": "pass", "code": "bed_fit", "msg": f"Fits standard {int(bed_mm[0])}x{int(bed_mm[1])}x{int(bed_mm[2])} mm build plate."})
    else:
        checks.append({"level": "warn", "code": "exceeds_bed", "msg": f"Exceeds {int(bed_mm[0])}mm plate ({sx:.1f}x{sy:.1f}x{sz:.1f} mm). Scale or split."})

    if overhang_55_pct > 4.0:
        checks.append({"level": "warn", "code": "steep_overhangs", "msg": f"{overhang_55_pct}% of surface exceeds 55 deg overhang (needs supports or re-orientation)."})
    elif overhang_45_pct > 8.0:
        checks.append({"level": "warn", "code": "moderate_overhangs", "msg": f"{overhang_45_pct}% of surface exceeds 45 deg overhang (check cooling/chamfers)."})
    else:
        checks.append({"level": "pass", "code": "overhangs_clean", "msg": f"Overhangs look support-free ({overhang_45_pct}% > 45 deg)."})

    if bed_area_cm2 < 1.5 and sz > 25.0:
        checks.append({"level": "warn", "code": "small_footprint", "msg": f"Small bed contact ({bed_area_cm2} cm2) for {sz:.1f} mm height. Add a brim or wider base."})
    else:
        checks.append({"level": "pass", "code": "bed_adhesion", "msg": f"Bed contact footprint: {bed_area_cm2} cm2."})

    if min(sx, sy, sz) < 1.2:
        checks.append({"level": "warn", "code": "thin_dimension", "msg": f"Minimum overall dimension is {min(sx, sy, sz):.2f} mm (FDM min wall >= 1.2 mm)."})

    return {
        "triangles": int(len(mesh.faces)),
        "vertices": int(len(mesh.vertices)),
        "bodies": bodies,
        "watertight": watertight,
        "winding_consistent": winding_ok,
        "euler_number": int(mesh.euler_number),
        "size_mm": [round(sx, 2), round(sy, 2), round(sz, 2)],
        "bounds_min_mm": [round(float(v), 2) for v in bounds[0]],
        "bounds_max_mm": [round(float(v), 2) for v in bounds[1]],
        "volume_cm3": round(vol_cm3, 3),
        "surface_area_cm2": round(area_cm2, 2),
        "bed_contact_cm2": bed_area_cm2,
        "est_pla_grams": round(pla_est_g, 1),
        "solid_pla_grams": round(pla_solid_g, 1),
        "est_petg_grams": round(petg_est_g, 1),
        "overhang_45_pct": overhang_45_pct,
        "overhang_55_pct": overhang_55_pct,
        "fits_256_bed": fits_bed,
        "checks": checks,
    }


def extract_cad_result(ns: dict[str, Any]):
    import build123d as bd
    import trimesh

    for key in ("result", "part", "model", "assembly", "solid", "shape", "mesh"):
        val = ns.get(key)
        if val is None:
            continue
        if isinstance(val, bd.BuildPart) and val.part is not None:
            return ("b123d", val.part)
        if isinstance(val, (bd.Part, bd.Compound, bd.Solid, bd.Shape)):
            return ("b123d", val)
        if isinstance(val, trimesh.Trimesh):
            return ("trimesh", val)
    # Fallback: scan namespace for last BuildPart or Shape
    for val in reversed(list(ns.values())):
        if isinstance(val, bd.BuildPart) and val.part is not None:
            return ("b123d", val.part)
        if isinstance(val, (bd.Part, bd.Compound, bd.Solid)):
            return ("b123d", val)
        if isinstance(val, trimesh.Trimesh):
            return ("trimesh", val)
    return (None, None)


def cmd_run_script(args: argparse.Namespace) -> dict[str, Any]:
    import build123d as bd
    import trimesh

    t0 = time.time()
    slug = sanitize_slug(args.name)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.script == "-":
        code = sys.stdin.read()
    else:
        code = Path(args.script).read_text(encoding="utf-8")

    if not code.strip():
        return {"ok": False, "error": "empty_script"}

    ns: dict[str, Any] = {"__name__": "__helix_cad__", "bd": bd, "math": math}
    stdout_buf = io.StringIO()
    try:
        with redirect_stdout(stdout_buf):
            exec(compile(code, f"{slug}.py", "exec"), ns)
    except Exception as exc:
        return {
            "ok": False,
            "error": f"script_error: {exc}",
            "traceback": traceback.format_exc(),
            "stdout": stdout_buf.getvalue(),
        }

    kind, obj = extract_cad_result(ns)
    if obj is None:
        return {
            "ok": False,
            "error": "no_result_produced: assign your final BuildPart/Shape/Part to `result` (or `part`).",
            "stdout": stdout_buf.getvalue(),
        }

    py_path = out_dir / f"{slug}.py"
    stl_path = out_dir / f"{slug}.stl"
    obj_path = out_dir / f"{slug}.obj"
    step_path = out_dir / f"{slug}.step"
    threemf_path = out_dir / f"{slug}.3mf"

    py_path.write_text(code, encoding="utf-8")
    exported: dict[str, str] = {"py": str(py_path)}

    if kind == "b123d":
        # Center on X/Y and rest bottom on Z=0 for printability
        bb = obj.bounding_box()
        cx = (bb.min.X + bb.max.X) * 0.5
        cy = (bb.min.Y + bb.max.Y) * 0.5
        moved = obj.locate(bd.Location((-cx, -cy, -bb.min.Z)))

        bd.export_step(moved, str(step_path))
        exported["step"] = str(step_path)

        bd.export_stl(moved, str(stl_path), tolerance=0.05, angular_tolerance=0.15)
        exported["stl"] = str(stl_path)

        try:
            mesher = bd.Mesher()
            mesher.add_shape(moved)
            mesher.write(str(threemf_path))
            if threemf_path.is_file():
                exported["3mf"] = str(threemf_path)
        except Exception:
            pass

        mesh = load_trimesh(stl_path)
        mesh.export(str(obj_path))
        exported["obj"] = str(obj_path)
    else:
        mesh = obj
        center_mesh_on_bed(mesh)
        mesh.export(str(stl_path))
        mesh.export(str(obj_path))
        exported["stl"] = str(stl_path)
        exported["obj"] = str(obj_path)
        try:
            mesh.export(str(threemf_path))
            exported["3mf"] = str(threemf_path)
        except Exception:
            pass

    dfm = analyze_dfm(mesh)
    return {
        "ok": True,
        "name": slug,
        "kernel": kind,
        "elapsed_s": round(time.time() - t0, 3),
        "exported": exported,
        "dfm": dfm,
        "stdout": stdout_buf.getvalue().strip(),
    }


def cmd_boolean(args: argparse.Namespace) -> dict[str, Any]:
    import trimesh

    t0 = time.time()
    op = args.op.lower().strip()
    if op not in ("union", "difference", "intersection"):
        return {"ok": False, "error": f"invalid_op:{op}"}

    mesh_a = load_trimesh(Path(args.a))
    mesh_b = load_trimesh(Path(args.b))

    if args.offset_b:
        parts = [float(x) for x in args.offset_b.split(",")]
        if len(parts) == 3:
            mesh_b.apply_translation(parts)

    if op == "union":
        out_mesh = trimesh.boolean.union([mesh_a, mesh_b], engine="manifold")
    elif op == "difference":
        out_mesh = trimesh.boolean.difference([mesh_a, mesh_b], engine="manifold")
    else:
        out_mesh = trimesh.boolean.intersection([mesh_a, mesh_b], engine="manifold")

    if out_mesh is None or len(out_mesh.faces) == 0:
        return {"ok": False, "error": "boolean_produced_empty_mesh"}

    if args.center_bed:
        center_mesh_on_bed(out_mesh)

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    slug = sanitize_slug(args.out)
    stl_path = out_dir / f"{slug}.stl"
    obj_path = out_dir / f"{slug}.obj"
    threemf_path = out_dir / f"{slug}.3mf"

    out_mesh.export(str(stl_path))
    out_mesh.export(str(obj_path))
    exported = {"stl": str(stl_path), "obj": str(obj_path)}
    try:
        out_mesh.export(str(threemf_path))
        exported["3mf"] = str(threemf_path)
    except Exception:
        pass

    return {
        "ok": True,
        "name": slug,
        "op": op,
        "elapsed_s": round(time.time() - t0, 3),
        "exported": exported,
        "dfm": analyze_dfm(out_mesh),
    }


def cmd_dfm(args: argparse.Namespace) -> dict[str, Any]:
    import trimesh

    p = Path(args.path)
    if not p.is_file():
        return {"ok": False, "error": f"not_found:{p}"}
    mesh = load_trimesh(p)
    repaired = False
    if args.repair:
        trimesh.repair.fix_normals(mesh)
        trimesh.repair.fix_inversion(mesh)
        trimesh.repair.fill_holes(mesh)
        mesh.remove_unreferenced_vertices()
        center_mesh_on_bed(mesh)
        mesh.export(str(p))
        repaired = True

    return {
        "ok": True,
        "path": str(p),
        "repaired": repaired,
        "dfm": analyze_dfm(mesh),
    }


MATERIALS = {
    "matte_black": {"base": (0.045, 0.045, 0.052, 1.0), "metallic": 0.05, "roughness": 0.42, "coat": 0.12},
    "anodized_aluminum": {"base": (0.58, 0.60, 0.64, 1.0), "metallic": 0.92, "roughness": 0.28, "coat": 0.1},
    "brushed_titanium": {"base": (0.36, 0.35, 0.34, 1.0), "metallic": 0.90, "roughness": 0.32, "coat": 0.08},
    "copper": {"base": (0.85, 0.43, 0.25, 1.0), "metallic": 0.96, "roughness": 0.22, "coat": 0.15},
    "ceramic_white": {"base": (0.86, 0.85, 0.82, 1.0), "metallic": 0.0, "roughness": 0.18, "coat": 0.65},
    "amber_acrylic": {"base": (0.95, 0.42, 0.12, 1.0), "metallic": 0.02, "roughness": 0.14, "coat": 0.85},
    "warm_pla": {"base": (0.78, 0.38, 0.18, 1.0), "metallic": 0.0, "roughness": 0.36, "coat": 0.20},
    "carbon_fiber": {"base": (0.06, 0.06, 0.07, 1.0), "metallic": 0.25, "roughness": 0.30, "coat": 0.45},
}


def cmd_render(args: argparse.Namespace) -> dict[str, Any]:
    t0 = time.time()
    blender = find_blender()
    if not blender:
        return {"ok": False, "error": "blender_not_installed"}

    model_path = Path(args.path).resolve()
    if not model_path.is_file():
        return {"ok": False, "error": f"model_not_found:{model_path}"}

    out_path = Path(args.out).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)

    mat_name = args.material if args.material in MATERIALS else "anodized_aluminum"
    mat = MATERIALS[mat_name]
    preset = args.preset
    res = max(384, min(2048, int(args.res)))
    samples = max(8, min(128, int(args.samples)))

    is_light = preset == "studio_light"
    bg_rgb = (0.86, 0.85, 0.83) if is_light else (0.022, 0.022, 0.026)
    floor_rgb = (0.80, 0.79, 0.77, 1.0) if is_light else (0.032, 0.032, 0.038, 1.0)
    if preset == "clay":
        mat = {"base": (0.68, 0.66, 0.63, 1.0), "metallic": 0.0, "roughness": 0.52, "coat": 0.0}

    blender_py = f"""
import bpy, math, mathutils
from pathlib import Path

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

model_path = r"{model_path}"
ext = Path(model_path).suffix.lower()
if ext == ".stl":
    if hasattr(bpy.ops.wm, "stl_import"):
        bpy.ops.wm.stl_import(filepath=model_path)
    else:
        bpy.ops.import_mesh.stl(filepath=model_path)
elif ext == ".obj":
    if hasattr(bpy.ops.wm, "obj_import"):
        bpy.ops.wm.obj_import(filepath=model_path)
    else:
        bpy.ops.import_scene.obj(filepath=model_path)
elif ext in (".glb", ".gltf"):
    bpy.ops.import_scene.gltf(filepath=model_path)
else:
    raise RuntimeError(f"Unsupported render input: {{ext}}")

meshes = [o for o in scene.objects if o.type == 'MESH']
if not meshes:
    raise RuntimeError("No mesh imported")

# Scale millimeters -> meters (Blender standard lighting/DoF scale)
for o in meshes:
    o.scale = (0.001, 0.001, 0.001)
bpy.context.view_layer.update()

# Compute combined world bounding box
min_v = mathutils.Vector((1e9, 1e9, 1e9))
max_v = mathutils.Vector((-1e9, -1e9, -1e9))
for o in meshes:
    for corner in o.bound_box:
        wc = o.matrix_world @ mathutils.Vector(corner)
        min_v.x = min(min_v.x, wc.x); min_v.y = min(min_v.y, wc.y); min_v.z = min(min_v.z, wc.z)
        max_v.x = max(max_v.x, wc.x); max_v.y = max(max_v.y, wc.y); max_v.z = max(max_v.z, wc.z)

center = (min_v + max_v) * 0.5
size = max_v - min_v
radius = max(size.length * 0.5, 0.02)

# Recenter X/Y at 0 and sit cleanly on Z=0 studio floor
offset = mathutils.Vector((-center.x, -center.y, -min_v.z))
for o in meshes:
    o.location += offset
bpy.context.view_layer.update()
target = mathutils.Vector((0.0, 0.0, size.z * 0.46))

# Build Principled BSDF studio material
mat = bpy.data.materials.new("HelixStudioMat")
mat.use_nodes = True
bsdf = mat.node_tree.nodes.get("Principled BSDF")
bsdf.inputs["Base Color"].default_value = {mat["base"]!r}
bsdf.inputs["Metallic"].default_value = {mat["metallic"]}
bsdf.inputs["Roughness"].default_value = {mat["roughness"]}
if "Coat Weight" in bsdf.inputs:
    bsdf.inputs["Coat Weight"].default_value = {mat["coat"]}

for o in meshes:
    o.data.materials.clear()
    o.data.materials.append(mat)
    for poly in o.data.polygons:
        poly.use_smooth = True

# Subtle studio ground plane
bpy.ops.mesh.primitive_plane_add(size=radius * 26.0, location=(0.0, 0.0, -0.0002))
floor = bpy.context.active_object
fmat = bpy.data.materials.new("StudioFloor")
fmat.use_nodes = True
fbsdf = fmat.node_tree.nodes.get("Principled BSDF")
fbsdf.inputs["Base Color"].default_value = {floor_rgb!r}
fbsdf.inputs["Roughness"].default_value = 0.48
fbsdf.inputs["Metallic"].default_value = 0.08
floor.data.materials.append(fmat)

# World backdrop
world = bpy.data.worlds.new("HelixWorld")
scene.world = world
world.use_nodes = True
bg = world.node_tree.nodes.get("Background")
bg.inputs[0].default_value = ({bg_rgb[0]}, {bg_rgb[1]}, {bg_rgb[2]}, 1.0)
bg.inputs[1].default_value = 0.55 if {str(is_light)} else 0.18

def aim_at(obj, pt):
    direction = pt - obj.location
    obj.rotation_euler = direction.to_track_quat('-Z', 'Y').to_euler()

# Three-point industrial design lighting (Key, Cool Fill, Warm Rim)
def add_area(name, loc, energy, sz, color):
    bpy.ops.object.light_add(type='AREA', location=loc)
    l = bpy.context.active_object
    l.name = name
    l.data.energy = energy
    l.data.size = sz
    l.data.color = color
    aim_at(l, target)

scale_e = (radius / 0.12) ** 2
add_area("Key", (radius * 2.4, -radius * 2.2, radius * 2.6), 28.0 * scale_e, radius * 1.6, (1.0, 0.96, 0.90))
add_area("Fill", (-radius * 2.8, -radius * 1.4, radius * 1.4), 10.0 * scale_e, radius * 2.2, (0.86, 0.92, 1.0))
add_area("Rim", (-radius * 1.0, radius * 2.8, radius * 2.0), 22.0 * scale_e, radius * 1.2, (1.0, 0.78, 0.56))

# Camera (55mm industrial design lens)
bpy.ops.object.camera_add(location=(radius * 2.45, -radius * 2.55, radius * 1.65))
cam = bpy.context.active_object
cam.data.lens = 55.0
cam.data.clip_start = 0.001
cam.data.clip_end = 100.0
aim_at(cam, target)
scene.camera = cam

# Configure Cycles (Apple Silicon CPU + OpenImageDenoise: ultra-fast & reliable headless)
scene.render.engine = 'CYCLES'
scene.cycles.device = 'CPU'
scene.cycles.samples = {samples}
scene.cycles.use_adaptive_sampling = True
scene.cycles.use_denoising = True
scene.cycles.max_bounces = 6
scene.cycles.diffuse_bounces = 3
scene.cycles.glossy_bounces = 3

scene.view_settings.view_transform = 'AgX' if 'AgX' in [i.identifier for i in scene.view_settings.bl_rna.properties['view_transform'].enum_items] else 'Filmic'
scene.render.resolution_x = {res}
scene.render.resolution_y = {res}
scene.render.image_settings.file_format = 'PNG'
scene.render.filepath = r"{out_path}"

bpy.ops.render.render(write_still=True)
print("HELIX_RENDER_OK")
"""

    with tempfile.NamedTemporaryFile("w", suffix=".py", delete=False, encoding="utf-8") as tf:
        tf.write(blender_py)
        script_path = Path(tf.name)

    try:
        proc = subprocess.run(
            [blender, "--background", "--factory-startup", "--python", str(script_path)],
            capture_output=True,
            text=True,
            timeout=120,
        )
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": "blender_render_timeout"}
    finally:
        script_path.unlink(missing_ok=True)

    if proc.returncode != 0 or not out_path.is_file():
        return {
            "ok": False,
            "error": "blender_render_failed",
            "returncode": proc.returncode,
            "stderr": (proc.stderr or "")[-1200:],
            "stdout": (proc.stdout or "")[-800:],
        }

    return {
        "ok": True,
        "render_path": str(out_path),
        "preset": preset,
        "material": mat_name,
        "resolution": res,
        "samples": samples,
        "elapsed_s": round(time.time() - t0, 2),
        "bytes": out_path.stat().st_size,
    }


def cmd_convert(args: argparse.Namespace) -> dict[str, Any]:
    """Convert .step / .stp / .3mf to a viewable .stl mesh and compute DFM stats."""
    t0 = time.time()
    src = Path(args.input).resolve()
    out_stl = Path(args.out_stl).resolve()
    if not src.is_file():
        return {"ok": False, "error": f"input_not_found:{src}"}
    out_stl.parent.mkdir(parents=True, exist_ok=True)
    ext = src.suffix.lower()

    if ext in (".step", ".stp"):
        import build123d as bd
        shape = bd.import_step(str(src))
        bb = shape.bounding_box()
        cx = (bb.min.X + bb.max.X) / 2.0
        cy = (bb.min.Y + bb.max.Y) / 2.0
        moved = shape.moved(bd.Location((-cx, -cy, -bb.min.Z)))
        bd.export_stl(moved, str(out_stl), tolerance=0.08, angular_tolerance=0.15)
    elif ext == ".3mf":
        exported = False
        try:
            import build123d as bd
            importer = bd.Mesher()
            shapes = importer.read(str(src))
            if shapes:
                comp = bd.Compound(children=shapes) if len(shapes) > 1 else shapes[0]
                bb = comp.bounding_box()
                cx = (bb.min.X + bb.max.X) / 2.0
                cy = (bb.min.Y + bb.max.Y) / 2.0
                moved = comp.moved(bd.Location((-cx, -cy, -bb.min.Z)))
                bd.export_stl(moved, str(out_stl), tolerance=0.08, angular_tolerance=0.15)
                exported = True
        except Exception:
            exported = False
        if not exported:
            mesh = load_trimesh(src)
            mesh.export(str(out_stl))
    else:
        mesh = load_trimesh(src)
        mesh.export(str(out_stl))

    mesh = load_trimesh(out_stl)
    dfm = analyze_dfm(mesh)
    return {
        "ok": True,
        "input": str(src),
        "stl": str(out_stl),
        "elapsed_s": round(time.time() - t0, 3),
        "dfm": dfm,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Helix 3D CAD & Rendering Engine")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_run = sub.add_parser("run-script")
    p_run.add_argument("--name", required=True)
    p_run.add_argument("--script", required=True)
    p_run.add_argument("--out-dir", required=True)

    p_bool = sub.add_parser("boolean")
    p_bool.add_argument("--a", required=True)
    p_bool.add_argument("--b", required=True)
    p_bool.add_argument("--op", required=True, choices=["union", "difference", "intersection"])
    p_bool.add_argument("--out", required=True)
    p_bool.add_argument("--out-dir", required=True)
    p_bool.add_argument("--offset-b", default="")
    p_bool.add_argument("--center-bed", action="store_true")

    p_dfm = sub.add_parser("dfm")
    p_dfm.add_argument("--path", required=True)
    p_dfm.add_argument("--repair", action="store_true")

    p_ren = sub.add_parser("render")
    p_ren.add_argument("--path", required=True)
    p_ren.add_argument("--out", required=True)
    p_ren.add_argument("--preset", default="studio_dark")
    p_ren.add_argument("--material", default="anodized_aluminum")
    p_ren.add_argument("--samples", type=int, default=32)
    p_ren.add_argument("--res", type=int, default=1024)

    p_conv = sub.add_parser("convert")
    p_conv.add_argument("--input", required=True)
    p_conv.add_argument("--out-stl", required=True)

    args = parser.parse_args()
    try:
        if args.cmd == "run-script":
            res = cmd_run_script(args)
        elif args.cmd == "boolean":
            res = cmd_boolean(args)
        elif args.cmd == "dfm":
            res = cmd_dfm(args)
        elif args.cmd == "render":
            res = cmd_render(args)
        elif args.cmd == "convert":
            res = cmd_convert(args)
        else:
            res = {"ok": False, "error": f"unknown_cmd:{args.cmd}"}
    except Exception as exc:
        res = {"ok": False, "error": str(exc), "traceback": traceback.format_exc()}

    print(json.dumps(res))
    return 0 if res.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
