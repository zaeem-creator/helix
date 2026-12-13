---
name: graphic-design-visual-art
description: >-
  Art-direct and create original graphic design deliverables beyond simple logos:
  posters, album and product covers, packaging layouts, editorial magazine
  spreads, pitch decks, launch graphics, bespoke SVG illustrations, technical
  schematics, generative art, and complete brand identity systems. Use whenever
  the user asks for graphic design, artwork, visual assets, posters, branding,
  decks, or print-ready designs.
---

# Graphic Design & Visual Art Direction

Graphic design is disciplined visual communication through form, typography, proportion, texture, and hierarchy. Never settle for clip-art shapes, generic icon-in-a-box graphics, or unaligned layouts.

## 1. Visual Hierarchy in Three Time Horizons

Every poster, deck slide, cover, social graphic, or editorial spread must pass the **3-Read Test**:
1. **0.5-Second Read (Impact):** One dominant silhouette, typographic monument, color field, or focal artwork visible from across a room or at thumbnail size.
2. **2-Second Read (Meaning):** Clear subject, title, or focal statement with strong figure-ground separation.
3. **10-Second Read (Craft & Detail):** Precision grid-aligned metadata (dates, edition number, specs, coordinates, caption, brand mark) set cleanly in small grotesque or monospaced type.

## 2. Compositional Frameworks (Pick One Intentionally)

- **Swiss Modular Grid (Müller-Brockmann):** Divide the artboard into a strict `6x8` or `8x12` grid with uniform gutters. Snap every text block, image crop, and geometric form to grid lines. Align text **flush-left, ragged-right**. Drive drama through extreme scale contrast (e.g., `140pt` display numeral next to `9pt` index column).
- **Editorial Spread / Asymmetric Tension:** Anchor a bold visual weight off-center (top-right or bottom-left bleed) and counterbalance it with a dense column of crisp type and generous open stock (35% to 50% negative space).
- **Bauhaus & Constructivist Geometry:** Dynamic diagonal axes (`15deg` to `30deg`), interlocking primary geometric cuts (circles, arcs, wedges, bars), overlapping transparent color fields using `mix-blend-mode: multiply`.
- **Technical Schematic / Industrial Spec Sheet:** Blueprint or matte drafting-paper ground, crisp `0.75px` to `1px` dimension callouts, crosshairs, registration ticks, orthographic vector drawings, monospaced legends (ideal for hardware and audio products).
- **Risograph & Print Poster Craft:** Uncoated warm paper ground, 2 to 3 saturated spot inks (vermilion, fluorescent pink, deep indigo, sunflower, forest green), deliberate halftone dot screens, paper grain filter, subtle 1px to 2px ink misregistration accents.

## 3. Crafting Real Artistic SVGs and Procedural Visuals

When creating vector art, posters, covers, diagrams, or illustrations in SVG or HTML5 Canvas:
- **Build with real geometry and optics:** Construct clean Bézier paths, tangent arcs, concentric harmonic rings, perspective wireframes, acoustic waveforms, topographic contours, or architectural silhouettes. Never draw crude childlike cartoon blobs.
- **Layer physical texture with SVG `<defs>` and `<filter>`:**
  - Authentic fine paper/film grain:
    ```xml
    <filter id="paper-grain" x="0%" y="0%" width="100%" height="100%">
      <feTurbulence type="fractalNoise" baseFrequency="0.82" numOctaves="3" stitchTiles="stitch" result="noise"/>
      <feColorMatrix type="saturate" values="0" in="noise" result="mono"/>
      <feComponentTransfer in="mono" result="soft">
        <feFuncA type="linear" slope="0.09"/>
      </feComponentTransfer>
      <feBlend in="SourceGraphic" in2="soft" mode="multiply"/>
    </filter>
    ```
  - Halftone / dot-matrix screens via repeating `<pattern>` tiles masked over gradients.
  - Lighting & materiality: multi-stop OKLCH/sRGB gradients, directional specular rim strokes (`stroke="rgba(255,255,255,0.22)"`), soft layered shadows, and `<clipPath>` clean framing.
- **Generative / Mathematical Artwork:** When a design calls for unique, non-repeatable artistry (album covers, launch hero banners, acoustic art, exhibition posters), write deterministic seeded procedural art in SVG or Canvas 2D:
  - Flow fields / Perlin curl lines
  - Acoustic interference & harmonic wave rings
  - Isometric or orthographic architectural linework
  - Modular Swiss typographic matrices & kinetic grids
  - Stippled dot-density portraits or topographies

## 4. Print, Deck, and Deliverable Standards

Match the canvas aspect ratio and safe margins to the real medium:
- **Posters:** `2:3` (e.g., `1200x1800` or `2400x3600`), `18x24 in` (`3:4`), or ISO A-series (`1:1.414`). Keep `6%` to `8%` outer safe margin unless intentionally bleeding artwork edge-to-edge.
- **Instagram / Social:** Portrait `4:5` (`1080x1350`), Square `1:1` (`1080x1080`), Story/Reel `9:16` (`1080x1920`). Keep top 14% and bottom 18% clear of critical copy on `9:16`.
- **Pitch Decks & Presentations:** `16:9` (`1920x1080`). One core message per slide, max 35 to 45 words per slide unless a data table, huge typographic contrast, zero cluttered bullet walls.
- **Product Packaging & Covers:** `1:1` (`2000x2000` album/single cover), dieline-aware fold panels, clear hierarchy between brand mark, product name, edition/SKU badge, and regulatory micro-copy.
- **Brand Identity Systems:** Always deliver a structured visual specimen containing: (1) Primary & secondary logotype/mark spacing rules, (2) OKLCH/Hex/CMYK color palette with usage percentages, (3) Display/Body/Mono type scale specimen, (4) Grid & layout ratios, (5) Graphic motif/texture system, and (6) Explicit "Do / Don't" visual guardrails.

## 5. High-Resolution Export Workflow on Mac Mini

When the user asks for an actual image, poster, graphic, or deck (not just code):
1. Author the artboard as a self-contained high-resolution HTML + SVG + Webfont document sized to exact pixel dimensions (or crisp standalone `.svg`).
2. Render at crisp Retina resolution using Helix's headless Chromium worker (`web_screenshot` or Playwright on Mac mini) into high-res PNG (and PDF for print/decks).
3. Visually inspect the rendered image: verify text kerning, margins, contrast, crop alignment, and zero clipped text or missing fonts before handing it over.
