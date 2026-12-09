# TerminOS Browser Design System (Stitch Export)

**Stitch Project:** `projects/9313081961760171472`
**Design System ID:** `assets/858a886b084749939303b11e7860ffb0`
**Refined Screens:**
- `e5d24f631c3a4f9fb8997674ecea91e0` — *TerminOS Browser — Obsidian & Cyan Cosmic* (Main Window & Comet-style 3D Orbital AI Start Page)
- `28e64912f1c14ec5a15121ac567e66ec` — *TerminOS Browser — DevTools, Extensions & Biometric Autofill*

## Palette
- Base Canvas: `#060913` (`surface_container_lowest: #0a0e18`, `surface: #10131d`)
- Top Chrome Bar: `#0b101b` (`34px`–`36px` ultra-compact single-line frameless bar)
- Structural Borders: `1px solid #1e293b` (`outline_variant: #3c494c`)
- Primary Accent (Luminous Cyan): `#22d3ee` (`#8aebff` light tint)
- Tertiary Accent (Electric Teal): `#4fd1c5` (`#73f1e4` / `#10b981` AdBlock emerald)
- Secondary Accent (Cosmic Violet): `#7c3aed` (`#d2bbff`)
- Warning / Memory Cap Amber: `#f59e0b`
- Primary Text: `#e0e2f1`
- Secondary / Telemetry Text: `#bbc9cd` / `#859397`

## Typography
- Primary UI Chrome: `Inter` (`13px` body-md, `12px` body-sm)
- Monospace Telemetry, URLs, SlotMap Keys & RAM Metrics: `JetBrains Mono` (`11px`–`12px`)

## Key UX Invariants
1. **Zero Wasted Vertical Titlebar Space:** Frameless window combining navigation controls, compact live-RAM tab pills, omnibox + AI/AdBlock/Bookmark controls, Biometric Vault icon, Profile badge (`PV`), Extensions puzzle button, DevTools `</>` toggle, and Minimize/Maximize/Close controls into one single top bar.
2. **Comet-Inspired Three.js 3D Aesthetic:** Deep obsidian canvas with luminous cyan-teal particle orbital sphere, frosted glassmorphic rings catching violet & amber rim highlights, floating command capsule, and live RAM savings HUD.
3. **Anchored Popovers & Docked Inspect Mode:** Extensions MV3 popup anchored beneath the top-right puzzle button; Windows Hello biometric prompt anchored inline on `<input type="password">` login forms; docked right-side DevTools panel (`DOM & Taffy Layout`, `Boa Console`, `Net & RAM`).
