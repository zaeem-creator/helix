---
name: cad-build123d-engineering
description: >-
  Design precision parametric 3D mechanical parts, enclosures, mounts, brackets,
  and assemblies using build123d (OpenCASCADE B-Rep kernel) and export
  manufacturing-ready STEP, 3MF, STL, and OBJ files via Helix's cad_run_script tool.
  Use whenever the user asks to design, model, modify, or engineer a 3D part.
---

# Parametric B-Rep CAD with `build123d`

Use `build123d` (backed by OpenCASCADE OCCT) as the primary CAD engine for all new mechanical parts, enclosures, brackets, stands, clips, and assemblies. Unlike polygon-only tools, `build123d` generates exact mathematical solids, true fillets and chamfers, and manufacturing-grade `.step` files alongside printable `.stl` and `.3mf` meshes.

## Tool Workflow (Always Follow This Loop)

1. **Design parametrically at the top of the script:** Define named millimeter constants (`L`, `W`, `H`, `wall`, `clearance`, `hole_d`) so later revisions take 1 line.
2. **Execute via `cad_run_script`:**
   - Pass `name` (lowercase slug, e.g. `atrium-dac-stand`) and `script` (Python using `from build123d import *`).
   - Always assign the final `Part`, `Compound`, or `Solid` to `result` (e.g. `result = part.part`).
   - `cad_run_script` automatically centers X/Y, rests the bottom at `Z=0`, saves `<name>.py`, exports `<name>.step`, `<name>.stl`, `<name>.3mf`, `<name>.obj`, and returns a `trimesh` DFM report.
3. **Inspect the returned DFM report:**
   - Verify `dfm.watertight == true`, `dfm.fits_256_bed == true`, and check `dfm.overhang_45_pct` / `dfm.overhang_55_pct`.
   - If the script fails with a B-Rep kernel error (usually an oversized fillet or self-intersecting sketch), fix the geometry and re-run `cad_run_script` until `ok: true` and `watertight: true`.
4. **Offer a studio preview:** Call `cad_render` (`studio_dark`, `anodized_aluminum` or `matte_black`) when the user wants a visual product render.

## Reliable `build123d` Patterns

### 1. Builder Mode (`with BuildPart() as part:`)
```python
from build123d import *

L, W, H = 80.0, 50.0, 24.0
wall = 2.0

with BuildPart() as part:
    with BuildSketch():
        RectangleRounded(L, W, radius=5.0)
    extrude(amount=H)

    # Bottom 45 deg chamfer (prevents FDM elephant's foot)
    bottom_edges = part.faces().sort_by(Axis.Z)[0].edges()
    chamfer(bottom_edges, length=0.8)

    # Shell interior from the top face
    top_face = part.faces().sort_by(Axis.Z)[-1]
    offset(amount=-wall, openings=top_face)

result = part.part
```

### 2. Clean Boolean Cuts & Holes (`Mode.SUBTRACT`)
```python
with Locations([(20, 12, 0), (-20, 12, 0), (20, -12, 0), (-20, -12, 0)]):
    Cylinder(
        radius=2.2,  # M4 clearance (4.4mm)
        height=H + 2,
        align=(Align.CENTER, Align.CENTER, Align.MIN),
        mode=Mode.SUBTRACT,
    )
```

### 3. Side-Face Features & Slots
```python
# Cut a USB-C port on the -Y front wall at Z=10mm
with Locations((0, -W / 2, 10.0)):
    with BuildSketch(Plane.XZ):
        SlotOverall(10.5, 4.4)
    extrude(amount=wall * 3, both=True, mode=Mode.SUBTRACT)
```

### 4. Lofting & Sweeping Organic / Ergonomic Profiles
```python
with BuildPart() as part:
    with BuildSketch(Plane.XY):
        Circle(30)
    with BuildSketch(Plane.XY.offset(60)):
        RectangleRounded(42, 24, 6)
    loft()
result = part.part
```

### 5. Revolved Parts (Knobs, Rings, Acoustic Horns)
```python
with BuildPart() as part:
    with BuildSketch(Plane.XZ):
        with BuildLine():
            Polyline((8, 0), (24, 0), (24, 18), (18, 22), (8, 22), (8, 0))
        make_face()
    revolve(axis=Axis.Z)
result = part.part
```

### 6. Avoiding Common OpenCASCADE Kernel Pitfalls
- **Never fillet edges larger than `wall * 0.45`** or larger than the shortest adjacent edge.
- **Filter edges explicitly** before `fillet()` / `chamfer()`:
  - Vertical edges: `part.edges().filter_by(Axis.Z)`
  - Bottom face edges: `part.faces().sort_by(Axis.Z)[0].edges()`
  - Top face edges: `part.faces().sort_by(Axis.Z)[-1].edges()`
- **Align primitives intentionally:** `Box` and `Cylinder` center on all three axes by default. Pass `align=(Align.CENTER, Align.CENTER, Align.MIN)` to sit cleanly on a Z plane.
- **Apply fillets and chamfers last** (after main extrusions, shells, and subtractions) so topology stays clean.
- **Keep parts manifold:** When joining two solids, overlap them by `0.05-0.5 mm` instead of tangent zero-thickness contact so OCCT fuses them cleanly into one solid.
