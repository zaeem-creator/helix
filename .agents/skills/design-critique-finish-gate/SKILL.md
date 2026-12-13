---
name: design-critique-finish-gate
description: >-
  Run a ruthless Creative Director critique and visual polish pass on any UI,
  website, graphic, poster, or brand deliverable before showing it to the user.
  Combines a 10-point Anti-AI-Slop audit, headless Chromium visual inspection,
  and multi-agent design studio orchestration across Helix's design specialists.
---

# Creative Director Critique & Finish Gate

Good designers build the first draft. Elite studios win in the critique and finish pass. Run this gate on every substantial website, app UI, poster, deck, or brand system before presenting your work.

## 1. The 10-Point Anti-AI-Slop & Craft Audit

Score every deliverable honestly against these 10 checks. Fix any failure immediately:
1. **Unmistakable Point of View:** If you cover the brand name, could this be mistaken for a generic Tailwind/AI SaaS template? If yes, sharpen the aesthetic direction, typography, or layout rhythm.
2. **Typography Hierarchy & Pairing:** Are headings set in a distinctive display face with tightened tracking (`-0.03em` to `-0.05em`) and fluid `clamp()` scale? Are `Inter`/`Roboto`/`Arial` banned from headlines? Are numbers `tabular-nums`?
3. **Color Restraint & OKLCH Polish:** Are neutrals subtly tinted instead of dead gray or flat `#000`? Is accent color disciplined (1 primary accent, max 2) instead of rainbow gradients or neon glow soup?
4. **Contrast & Legibility:** Does every piece of body text clear `4.5:1` contrast and every control/display element clear `3:1`? No muddy text over busy backgrounds.
5. **Layout Cadence & Asymmetry:** Does the layout break out of repetitive 3-column rounded icon-card grids? Is there zero "card inside card inside card" nesting?
6. **Optical Alignment & Spacing Rhythm:** Are radii mathematically nested (`R_outer = R_inner + padding`)? Do spacing steps follow a consistent rhythm (`4/8/12/16/24/32/48/64/96`)? Are icons optically centered with text baselines?
7. **Real Copy, Zero Fluff:** Zero Lorem Ipsum, zero marketing buzzwords ("revolutionize", "supercharge", "seamless"), zero em-dashes, zero emoji pretending to be UI icons.
8. **Bespoke Visual Craft:** Are illustrations, SVGs, textures, and motion actually crafted (proper paths, subtle grain, crisp strokes, smooth states) instead of empty placeholder boxes?
9. **Interactive & Responsive Integrity:** Do hover, focus-visible, active press, empty, and error states all exist? Does mobile (`440x956`) have zero horizontal overflow, clean spacing, `16px+` inputs, and `44px+` touch targets?
10. **Performance & Restraint:** Are animations GPU-composited (`transform`/`opacity`), snappy (`140ms–220ms` for UI), and gated by `prefers-reduced-motion`?

## 2. Live Browser Visual Inspection (Mac Mini Headless Chromium)

For any HTML/CSS/JS website, app, poster, or graphic artboard:
1. Capture a real screenshot at desktop (`1440x900`) and mobile (`440x956`) using `web_screenshot` and check console/overflow using `web_check_site`.
2. Look critically at the first-fold composition:
   - Does the hero immediately communicate the concept and mood above the fold?
   - Is anything cramped, misaligned, orphaned on a single word, or colliding?
   - Is whitespace generous and intentional?
3. Make at least one targeted refinement pass based on what you actually see in the rendered screenshot, then re-verify.

## 3. Multi-Agent Design Studio Orchestration

For flagship projects (new website, product launch campaign, brand overhaul, full product app, or major creative brief), orchestrate your installed Agency Design Specialists in parallel via `agents_orchestrate` before building:
- **`design-brand-guardian`:** Brand voice, color tokens, visual guardrails, and consistency.
- **`design-visual-storyteller`:** Art direction, narrative arc, editorial composition, and visual metaphors.
- **`design-ux-architect`:** Information hierarchy, user flows, responsive grid architecture, and interaction clarity.
- **`design-ui-designer`:** Component systems, typographic scale, optical spacing, and surface finish.
- **`design-whimsy-injector`:** Memorable micro-interactions, subtle surprise moments, and tactile personality (used with restraint).
- **`design-ui-finish-gate-reviewer`:** Brutal final QA critique against craft and visual polish standards.

Synthesize their strongest, boldest ideas into one cohesive, unified design rather than averaging them into a safe compromise.
