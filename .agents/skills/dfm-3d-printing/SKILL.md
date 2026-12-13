---
name: dfm-3d-printing
description: >-
  Engineering rules for Designing for Additive Manufacturing (FDM/FFF and SLA
  3D printing): wall thickness multiples, overhang angles, teardrop holes,
  bottom chamfers, mating clearances, heat-set insert bosses, and layer
  orientation. Use when designing printable parts or running cad_dfm_check.
---

# 3D Printing DFM Engineering Handbook

Apply these exact mechanical tolerances whenever designing parts intended for FDM/FFF 3D printing (0.4 mm standard nozzle unless the user specifies another nozzle).

## 1. Wall Thickness (Nozzle-Width Multiples)
- Standard 0.4 mm nozzle extrusion width is `0.42-0.45 mm`.
- **Minimum structural walls:**
  - PLA: `>= 1.2 mm` (3 perimeters: `1.35 mm` or `1.6 mm` preferred).
  - PETG / ABS / ASA: `>= 1.6 mm`.
  - Enclosures & load-bearing brackets: `2.0-3.2 mm` plus triangular ribs/gussets (`>= 1.6 mm` thick) instead of solid blocks.

## 2. Overhangs, Bridges & Bottom Edges
- **Unsupported overhangs:** Keep angles `<= 45 deg` from vertical (`50 deg` max with strong cooling).
- **Bridging:** Keep unsupported flat spans `<= 12 mm` (PLA/PETG) or `<= 8 mm` (ABS/ASA).
- **Bottom-edge rule (critical):** Never place a fillet directly touching the `Z=0` build plate (starts at a 0-degree overhang and droops). Always use a **45-degree chamfer (`0.5-1.0 mm`)** on bottom edges to eliminate elephant's foot cleanly.
- **Horizontal holes:** Circular holes printed sideways droop at the crown. For precision horizontal pins/shafts, either oversize by `+0.2 mm` or use a **teardrop profile** peaking at `105 deg` at the top.

## 3. Clearances for Mating Parts (Per Side)
Never model zero-gap mating parts. Add clearance **per side**:
- **Press fit (pins, permanent):** `0.05-0.10 mm`
- **Snug / slip fit (lids, alignment tabs):** `0.15-0.20 mm`
- **Sliding fit (drawers, rails, clips):** `0.25-0.30 mm`
- **Free rotating / print-in-place hinge:** `0.40-0.50 mm`

## 4. Fasteners & Heat-Set Inserts
- **Vertical hole shrinkage:** FDM holes shrink `0.1-0.2 mm`. Model M3 clearance holes at `3.4 mm`, M4 at `4.4 mm`, M5 at `5.4 mm`.
- **Self-tapping metal screws into plastic:** Pilot hole = `0.85 * screw OD` (e.g. `2.55 mm` for M3).
- **Brass heat-set inserts (preferred for repeatable assembly):**
  - **M2:** hole `3.2 mm`, min boss OD `7.2 mm`
  - **M3:** hole `4.0-4.2 mm`, min boss OD `8.0 mm`
  - **M4:** hole `5.6-5.8 mm`, min boss OD `10.0 mm`
  - **M5:** hole `6.4-6.6 mm`, min boss OD `11.5 mm`
  - Always maintain at least `2.0 mm` radial wall around the insert boss and add a `0.5 mm` lead-in chamfer at the top of the hole.

## 5. Layer Orientation & Strength
- Parts are strongest along the XY raster plane and weakest in tension across Z layers.
- Orient brackets, hooks, and clips so bending loads pull along XY lines rather than peeling layers apart.

## 6. Mandatory Validation Loop
After building or modifying any model, run `cad_dfm_check(path="<name>.stl")`:
- Confirm `watertight: true` and `fits_256_bed: true`.
- Check `overhang_45_pct` and `overhang_55_pct`. If `overhang_55_pct > 4%`, re-orient (`cad_transform`) or redesign with 45-degree chamfers/gussets.
- Report exact millimeter dimensions, estimated PLA grams, and any warnings plainly to the user.
