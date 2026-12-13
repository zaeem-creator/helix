---
name: motion-shader-interaction-craft
description: >-
  Craft tactile, physics-driven micro-interactions, purposeful motion
  choreography, kinetic typography, scroll-driven storytelling, and 60fps
  Canvas 2D / WebGL GLSL shader visuals inspired by Emil Kowalski, Rauno
  Freiberg, and Awwwards creative development. Use when animating interfaces,
  designing interactive hero canvases, or polishing feel and responsiveness.
---

# Motion, Shader & Interaction Craft

Great motion is felt, not watched. Every transition must earn its existence by communicating spatial origin, physical feedback, or narrative focus, never slowing the user down.

## 1. Core Interaction Craft Rules (Kowalski / Freiberg Standards)

- **Motion as spatial truth:** Elements should enter from and exit back toward their logical anchor (menus expand from their trigger button, drawers slide back to their home edge, toasts dismiss in the swipe direction).
- **Discipline of restraint:** High-frequency utility controls (command palettes, context menus, keyboard shortcuts, tab switches) must be instant (`0ms` to `120ms`). Never punish power users with slow `600ms` fades.
- **The micro-scale rule:** Tactile button presses use subtle, nearly subconscious travel (`transform: scale(0.975)` at `120ms` to `160ms`). If the button visibly squishes like cartoon rubber, tone it down by half.
- **Velocity over distance:** For swipeable sheets, drawers, and carousels, track pointer velocity so a quick flick completes the gesture even if dragged less than 30% of the width.
- **Interruptibility:** Every animation must cleanly reverse or retarget mid-flight if the user clicks, hovers away, or scrolls back. Never lock pointer input during decorative reveals.

## 2. Calibrated Timing & Easing Tokens

Never use CSS `linear` for UI movement (except continuous rotation/progress bars) and never write `transition: all`. Animate ONLY GPU-composited properties (`transform`, `opacity`, `clip-path`).

```css
:root {
  --ease-snap: cubic-bezier(0.2, 0.8, 0.2, 1);       /* crisp controls, hovers, switches */
  --ease-editorial: cubic-bezier(0.16, 1, 0.3, 1);   /* hero reveals, drawers, page shifts */
  --ease-spring: cubic-bezier(0.34, 1.4, 0.64, 1);   /* subtle tactile pop (micro-elements only) */
  --dur-micro: 140ms;
  --dur-ui: 220ms;
  --dur-stage: 520ms;
}
```
- **Stagger discipline:** Keep list/hero staggers tight (`35ms` to `65ms` per item, total stagger span capped under `450ms`). Lead with the primary focal element first, secondary metadata second.
- **Accessibility floor:** Always wrap non-essential motion in `@media (prefers-reduced-motion: reduce)` that collapses transforms to instant opacity crossfades and pauses continuous shader/canvas loops.

## 3. Modern Zero-Bloat Browser Motion Patterns

Prefer lightweight native web platform capabilities before pulling in heavy libraries:
- **CSS Scroll-Driven Animations:** Use `animation-timeline: view()` with `animation-range: entry 0% cover 30%` for smooth GPU-thread scroll reveals, parallax image crops, and sticky progress bars with zero JS scroll-jank.
- **Entry animations with `@starting-style`:** Smoothly transition newly mounted dialogs, popovers, and banners without layout hacks.
- **View Transitions API:** Use `document.startViewTransition(...)` for fluid morphs between list items and detail views.
- **Kinetic Typography:** Drive variable font axes (`font-variation-settings: "wght" ..., "wdth" ..., "opsz" ...`) smoothly from scroll progress or damped pointer velocity, always clamping values so text stays legible and never causes horizontal reflow jitter.

## 4. Bespoke 60fps Canvas 2D & WebGL GLSL Visuals

When an artistic hero, interactive showcase, or music/audio experience calls for live visual atmosphere:
- **Purposeful visual concepts (never cliché glowing purple spheres):**
  - Reactive liquid glass / caustic light dispersion shader
  - Subtle topographic / acoustic frequency wave mesh responding to cursor or audio energy
  - Fine procedural paper/dither/film-grain shader field
  - Precision optical grid with localized magnetic cursor distortion
  - Real-time metallic/anodized light sweep tied to pointer angle
- **Strict performance discipline:**
  1. Cap device pixel ratio: `const dpr = Math.min(window.devicePixelRatio || 1, 2);`
  2. Pause the `requestAnimationFrame` loop automatically when `document.hidden` is true or when the canvas scrolls out of view (`IntersectionObserver`).
  3. Resize cleanly via `ResizeObserver` without thrashing GPU buffers.
  4. Provide a crisp static CSS/SVG fallback if WebGL context creation fails or `prefers-reduced-motion: reduce` is enabled.
