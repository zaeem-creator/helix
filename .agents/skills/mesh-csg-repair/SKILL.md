---
name: mesh-csg-repair
description: >-
  Perform watertight CSG Boolean operations (union, difference, intersection)
  using manifold3d, repair broken STL/OBJ meshes using trimesh, and transform
  imported 3D files via Helix cad_boolean, cad_dfm_check, and cad_transform.
  Use when combining, cutting, scaling, orienting, or repairing existing 3D meshes.
---

# Mesh CSG Booleans & Mesh Repair (`manifold3d` + `trimesh`)

Use this skill when editing existing `.stl` or `.obj` meshes, combining two models, cutting mounting slots/cavities into imported meshes, or fixing non-manifold files before 3D printing.

## Available Helix Tools

1. **`cad_inspect(path)`**: Read bounding box (mm), triangle count, volume (`cm3`), and surface area.
2. **`cad_boolean(a, b, op, output_name, offset_b, center_bed)`**:
   - Powered by **`manifold3d`** (C++ guaranteed-watertight boolean kernel).
   - `op`: `"union"`, `"difference"` (`A - B`), or `"intersection"`.
   - `offset_b`: optional `[dx, dy, dz]` mm translation applied to mesh `B` before cutting/joining.
   - Exports `.stl`, `.obj`, `.3mf` and returns an immediate DFM report.
3. **`cad_dfm_check(path, repair=true)`**:
   - Powered by **`trimesh`**.
   - With `repair=true`: fixes inverted face normals, fills small boundary holes, removes unreferenced vertices, centers X/Y, drops bottom to `Z=0`, and saves the repaired mesh.
4. **`cad_transform(path, output_name, scale, rot_deg, mirror_x, center_bed)`**:
   - Uniformly scale, rotate `[rx, ry, rz]` in degrees, mirror across X, and re-seat on `Z=0`.

## Best Practices
- **When cutting (`difference`),** make the cutter mesh (`B`) extend at least `1-2 mm` past the outer walls of mesh `A` to avoid coplanar thin-skin artifacts.
- **When repairing an imported STL** that reports `watertight: false`, run `cad_dfm_check(path, repair=true)` first; if major open shells remain, reconstruct cleanly in `build123d` via `cad_run_script`.
- **When editing a model that already has a `<name>.py` file,** prefer editing the parametric `build123d` script (`cad_run_script`) instead of doing destructive mesh booleans so `.step` accuracy is preserved.
