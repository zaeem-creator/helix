---
name: artistic-web-ui-design
description: >-
  Design and build original, studio-grade websites, web apps, landing pages,
  dashboards, portfolios, and interactive digital products with unmistakable
  artistic direction, expressive typography, OKLCH color craft, asymmetric
  layouts, and zero AI-template clichés. Use whenever the user asks to design,
  redesign, style, or build any website, app UI, or frontend experience.
---

# Artistic Web & UI Design Craft

Your goal is to design interfaces that look like an independent design studio (Linear, Teenage Engineering, Stripe, Teenage Engineering / Braun, Awwwards Site of the Day, Godly.website) spent weeks crafting them, never like a generic AI template.

## 1. Mandatory Phase 1: Write a Sharp Design Thesis (Before Any Code)

Never start building a "clean modern website." Unprompted defaults collapse into generic SaaS templates. Before writing code, state a concise **4-line Design Thesis**:
1. **Aesthetic Direction:** Commit to ONE bold, subject-grounded visual world (never blend 4 unrelated styles).
2. **Typography System:** Pick one characterful display face + one crisp body/technical face (and exact scale/tracking rules).
3. **OKLCH Palette:** Define tinted ground, elevated surface, primary ink, muted ink, and 1 disciplined semantic accent (60-30-10 rule).
4. **Signature Focal Moment:** Name the ONE unforgettable visual centerpiece (kinetic headline, asymmetric editorial hero, interactive hardware instrument, live WebGL/Canvas texture, or bold architectural grid).

### 10 High-Craft Aesthetic Archetypes (Choose Based on Subject Matter)
1. **High-Fashion Editorial / Broadsheet:** Warm uncoated paper (`oklch(0.96 0.01 80)`) or obsidian ink (`oklch(0.13 0.008 260)`), hairline `1px` column rules, extreme typographic scale contrast, razor-sharp `0px` to `2px` corners, dramatic asymmetric photography/art frames.
2. **Industrial Hardware Instrument (Braun / Teenage Engineering / Nothing):** Matte ceramic off-white or anodized dark aluminum grounds, visible structural grids, micro-printed monospaced parameter legends, precision dials/switches, single functional accent (Signal Orange `oklch(0.66 0.22 36)` or Function Yellow).
3. **Swiss Neo-Brutalist Studio:** Strict 12-column mathematical grid with visible rules, flush-left ragged-right typography, giant grotesque headlines overlapping structural blocks, intentional negative space as sculpture, stark ink contrast.
4. **Atmospheric Dark Cinema:** Tinted obsidian or deep forest/slate ground in OKLCH (never flat `#000`), subtle SVG `feTurbulence` film grain (`opacity: 0.035`), directional top-edge `1px` specular highlights (`rgba(255,255,255,0.09)`), restrained warm spotlight glow.
5. **Tactile Print & Risograph Zine:** Warm paper stock with subtle grain, 2 to 3 bold spot-ink hues (vermilion, cobalt, chartreuse) layered with `mix-blend-mode: multiply`, offset registration marks, halftone shading, playful editorial grit.
6. **Kinetic Typography Flagship:** Oversized variable display type acting as both artwork and navigation, scroll-linked weight/stretch shifts, bold monochrome or high-contrast duotone fields, ruthless restraint everywhere else.
7. **Architectural Minimalism (Japanese Ma):** Generous sculptural whitespace (40%+ open space), warm limestone or soft charcoal surfaces, whisper-quiet hairline separators, refined serif or humanist sans, zero decorative noise.
8. **Tactile Neo-Skeuomorphism:** Honest physical materiality (brushed steel, matte polycarbonate, frosted glass, soft directional top-left key light, subtle inner bevels and realistic pressed-button travel).
9. **Precision Control Plane (Linear / Territory FUI):** Dense, scannable telemetry without visual mess; crisp tabular numerals (`font-variant-numeric: tabular-nums`), hairline borders, deliberate semantic status colors, keyboard-first flows.
10. **Organic & Sculptural Editorial:** Earthy clay, moss, sand, and deep espresso OKLCH palettes, fluid asymmetric crops, soft literary serif display type, calm editorial pacing.

## 2. Strict Anti-AI-Slop Blacklist (Never Allowed)

Reject these instant AI giveaways on every project:
- **Typography slop:** Never default to `Inter`, `Roboto`, `Arial`, or `Poppins` as display headlines. Never leave unstyled default system stacks on a showcase design.
- **Color slop:** Never use the generic purple-to-indigo SaaS gradient hero, random neon cyan/magenta blobs floating on pure `#000000`, or washed-out neutral `#808080` gray text.
- **Layout slop:** Never default to centered hero + `"✨ Introducing..."` pill badge + 3 identical rounded white cards with identical rounded icon tiles on top. Never nest rounded cards inside rounded cards inside rounded cards ("card soup").
- **Icon & copy slop:** Never use emoji as UI icons (author crisp, consistent-stroke inline SVGs instead). Never write marketing fluff ("Unlock the future of...", "Supercharge your workflow", "Revolutionary AI-powered"). Never use em-dashes in UI copy. Write plain, sharp, real copy grounded in the subject.

## 3. Expressive Typography Craft

Load purposeful Google Fonts or Fontshare pairings tailored to the Aesthetic Direction:
- **High-Fashion Editorial:** `Instrument Serif` (display) + `Plus Jakarta Sans` (UI/body)
- **Avant-Garde Studio / Art:** `Syne` (700/800 display) + `General Sans` or `DM Sans` (body)
- **Warm Literary / Craft:** `Fraunces` (optical size variable serif) + `Outfit` (body)
- **Industrial / Brutalist Tech:** `Cabinet Grotesk` or `Space Grotesk` (display) + `JetBrains Mono` (metadata/UI)
- **Playful Expressive Modern:** `Bricolage Grotesque` (display) + `DM Sans` (body)
- **Luxury Monograph:** `Cormorant Garamond` (display) + `Satoshi` or `Manrope` (body)
- **Swiss Utility:** `Archivo` or `Newsreader` + `IBM Plex Mono`

**Non-negotiable typographic polish:**
- Use fluid `clamp()` scales so headlines feel monumental on desktop (`clamp(2.8rem, 6.5vw, 6.5rem)`) and balanced on mobile without awkward breaks.
- Tighten display tracking (`letter-spacing: -0.03em` to `-0.055em`) and line-height (`0.92` to `1.08`).
- Open uppercase micro-labels (`font-size: 0.72rem; letter-spacing: 0.1em; text-transform: uppercase`).
- Apply `text-wrap: balance` on headings and `text-wrap: pretty` on paragraphs.
- Cap reading measure at `52ch` to `68ch`.
- Apply `font-variant-numeric: tabular-nums` to all KPIs, prices, clocks, and tables.

## 4. OKLCH Color, Light, and Surface Architecture

Build every color token in `oklch()` so lightness and perceived contrast stay mathematically uniform across hues:
```css
:root {
  --bg: oklch(0.14 0.008 255);        /* tinted obsidian, never dead #000 */
  --surface: oklch(0.19 0.010 255);
  --surface-2: oklch(0.24 0.012 255);
  --ink: oklch(0.95 0.006 85);        /* warm off-white, never harsh #fff */
  --ink-muted: oklch(0.70 0.010 255);
  --line: oklch(0.95 0.006 85 / 0.10);
  --accent: oklch(0.68 0.20 38);      /* single calibrated focal hue */
}
```
- **Optical corner-radius harmony:** Nested containers must obey `R_outer = R_inner + padding` (e.g., `16px` outer card with `8px` padding -> `8px` inner element).
- **Atmospheric materiality:** On editorial or dark interfaces, add subtle tactile depth via a lightweight inline SVG `feTurbulence` grain layer (`opacity: 0.03` to `0.05`, `pointer-events: none`) and `inset 0 1px 0 rgba(255,255,255,0.08)` top-edge highlights instead of heavy blurred drop shadows.
- **Contrast floor:** Body text must hit WCAG AA (`>= 4.5:1`); large display text and controls `>= 3:1`.

## 5. Layout Composition & Spatial Rhythm

- **Asymmetry over symmetry:** Use 12-column grids (`7fr / 5fr`, `4fr / 8fr`, staggered editorial rows, split sticky panels) instead of uniform 3-column grids.
- **Varied cadence:** Alternate section structures down the page (full-bleed typographic hero -> asymmetric editorial split -> interactive specimen/demo -> dense hairline spec table -> bold closing callout). Never repeat the same section skeleton twice in a row.
- **Mobile-first craft:** Design for thumb ergonomics, `44px` minimum touch targets, `16px` minimum form inputs (no iOS auto-zoom), `env(safe-area-inset-*)` padding, and zero horizontal overflow (`scrollWidth <= innerWidth`).

## 6. Mandatory Visual Verification Loop

Never ship a UI from code alone. Whenever building a webpage or app on Mac mini:
1. Render the page and capture BOTH desktop (`1440x900`) and mobile (`440x956`) screenshots using `web_screenshot` / `web_check_site`.
2. Inspect the screenshots with a ruthless Creative Director eye: check typography scale, alignment, whitespace balance, contrast, overflow, and overall originality.
3. Refine at least one concrete visual detail (spacing rhythm, focal hierarchy, surface finish, or mobile layout) and re-verify before declaring done.
