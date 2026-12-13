---
name: studio-3d-rendering
description: >-
  Create photorealistic industrial-design product renders, PBR materials,
  studio lighting setups, and visual presentation previews of 3D CAD models
  using headless Blender Cycles with OpenImageDenoise on Apple Silicon via Helix cad_render.
  Use when the user asks to render, visualize, light, or create studio images
  of a 3D model.
---

# Industrial 3D Studio Rendering (Blender Cycles + OpenImageDenoise)

Helix has headless **Blender 5.3 Cycles** with adaptive sampling and **OpenImageDenoise** on the Mac mini. Use `cad_render` to turn any `.stl` or `.obj` model in `data/models3d/` into a studio-lit product PNG.

## Quick Studio Render (`cad_render`)

Call `cad_render` with:
- `path`: filename in `data/models3d/` (e.g. `atrium-stand-brep.stl`).
- `preset`:
  - `studio_dark`: dark obsidian backdrop with subtle reflective floor, warm key + cool fill + rim light (ideal for hardware/audio/industrial hero shots).
  - `studio_light`: neutral warm-white cyclorama product sheet lighting (ideal for client reviews and documentation).
  - `clay`: matte neutral studio clay material for pure form, curvature, and surface continuity inspection.
- `material`:
  - `anodized_aluminum`, `matte_black`, `brushed_titanium`, `copper`, `ceramic_white`, `amber_acrylic`, `warm_pla`, `carbon_fiber`.
- `samples`: `16` (fast draft, ~2s), `32` (clean studio with Cycles denoiser, ~4s), `64` (hero quality).
- `res`: `1024` (default square hero) or `1600` (high-res presentation).

## Visual Design Principles for 3D Presentation
1. **Lens focal length:** Use `50-85 mm` focal lengths for product shots to avoid wide-angle perspective distortion on mechanical parts.
2. **Three-point studio lighting:**
   - **Key light:** Warm area softbox (`~5200K`) at 45 deg off camera axis to carve crisp form shadows.
   - **Fill light:** Larger, softer cool area light (`~6800K`) opposite the key at ~35% energy to keep shadows readable without flattening contrast.
   - **Rim light:** Rear-angled warm accent light to separate dark materials (`matte_black`, `carbon_fiber`) cleanly from a dark obsidian backdrop.
3. **Color management:** Always render with `AgX` (or `Filmic`) view transform so bright metallic specular highlights roll off naturally without clipping.
4. **Scale discipline:** CAD models live in millimeters; Blender lighting and depth-of-field operate in meters (`scale = 0.001`). Always verify scale before lighting or camera placement.
5. **Custom renders (turntables, multi-angle sheets, exploded views):** For custom camera paths or multi-material assemblies beyond `cad_render` presets, run headless Blender directly via `/Applications/Blender.app/Contents/MacOS/Blender --background --factory-startup --python <script.py>` and save outputs to `data/models3d/renders/`.
