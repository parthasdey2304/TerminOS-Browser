# TerminOS Browser

> **Ultra-Low-RAM Modular Desktop Web Browser Written Strictly in Pure Rust**  
> Engineered to break the 300–400 MB-per-tab Chromium bloat on 16 GB machines running 20–30+ concurrent tabs—combining zero-copy HTML/CSS parsing, a contiguous `SlotMap` arena DOM, `taffy` layout, bytecode-first `boa_engine` JS execution, aggressive background tab hibernation, built-in Brave `adblock` filtering, `redb` disk-backed persistence, Argon2id/AES-256-GCM biometric password autofill, CDP DevTools, Manifest V3 extensions, and an ultra-compact single-line frameless UI with Comet-inspired 3D visuals.

<p align="center">
  <img src="assets/terminos_app_icon.jpg" alt="TerminOS Browser Icon" width="120" />
</p>

<p align="center">
  <img src="assets/terminos_comet_hero.jpg" alt="TerminOS Browser Three.js-style 3D Orbital Hero" width="760" />
</p>

---

## Why TerminOS Browser Was Built (Reason & Main Aim)

Modern Chromium-based browsers (Chrome, Microsoft Edge, Brave) commonly consume **300–400 MB of RAM per tab**. With 25–30 tabs open simultaneously on a 16 GB laptop, browser memory quickly balloons to **3–4+ GB** due to:

1. **Duplicate heap-allocated DOM & CSS string graphs** (`Rc<RefCell<Node>>` pointer chasing and GC/reference-cycle overhead).
2. **Eager JIT machine code buffers** kept alive in V8 across inactive background tabs.
3. **Unblocked third-party ad/tracker/telemetry scripts** inflating DOM size, network traffic, and JS execution before page render even starts.
4. **Live background tabs** holding full decoded assets, DOM trees, and JS heaps while idle.
5. **Wasted vertical window chrome** stacking separate OS title bars, tab strips, and toolbar rows.

**TerminOS Browser** solves this from first principles in **100% pure Rust** (no Chromium, CEF, WebKit, V8, or C SQLite FFI wrappers):

- **Drastic Memory Reduction:** Arena-allocated `SlotMap` DOM with `lasso` string interning (`O(1)` tab drop), bytecode-baseline `boa_engine` execution (eliminating upfront JIT machine-code RAM), and automatic background **Tab Hibernation** that flushes minimal state to disk and drops inactive DOM arenas + JS heaps near **0 MB**.
- **Pre-Parser Ad & Telemetry Blocking:** Brave's pure-Rust `adblock` crate inspects every outgoing request *before* HTML/CSS/JS parsers touch it—removing ad domains, trackers, and YouTube ad/telemetry requests to save both bandwidth and DOM/JS RAM.
- **Zero-Idle-RAM Persistence:** `redb` embedded ACID storage keeps HTTP caches, bookmarks, `localStorage`, and AES-256-GCM encrypted session cookies on disk so users remain logged in across restarts.
- **Biometric-Gated Password Vault:** Local Argon2id + AES-256-GCM credential vault protected by the OS keyring (`keyring`) and gated behind **Windows Hello** (`UserConsentVerifier`, with clean cross-platform `BiometricGate` traits) that automatically detects `<form>` / `<input type="password">` login fields and autofills upon verification.
- **Single-Line Frameless Chrome + 3D AI Start Page:** A 38 px frameless top bar (`eframe` + `wgpu` + `egui`) uniting navigation, compact live-RAM tab pills, omnibox, AdBlock counter, bookmark toggle, biometric vault icon, profile badge, Manifest V3 Extensions Pop-Up, DevTools toggle, and right-aligned Minimize/Maximize/Close controls—paired with a native 60 fps 3D particle-orbital shader and Three.js-inspired Comet aesthetic.
- **Portable Workspace Installation (No `C:\` Bloat):** Designed so compiled binaries, assets, filters, extensions, and runtime `redb`/hibernation data stay strictly inside the working directory rather than filling `C:\` (`AppData` / `Program Files`).

---

## UI & Design System (Stitch + 3D Assets)

Iteratively designed using **Google Stitch** (project `9313081961760171472`, [`design/stitch/DESIGN.md`](design/stitch/DESIGN.md)) and custom 3D renders in [`assets/`](assets):

| Main Window & Comet 3D Home | DevTools, Extensions Pop-Up & Biometric Vault |
| :---: | :---: |
| ![Main Window](design/stitch/screen2_obsidian_cyan_refined.png) | ![DevTools and Extensions](design/stitch/screen3_devtools_extensions_vault.png) |

---

## Cargo Workspace Architecture

```text
TerminOS-Browser/
├── Cargo.toml                  # Cargo Workspace (edition 2024, pure-Rust dependencies)
├── .cargo/config.toml          # Local target-dir & MinGW64 GNU linker configuration
├── rust-toolchain.toml         # Pinned stable-x86_64-pc-windows-gnu toolchain
├── install.ps1                 # Portable PWD installer (refuses C:\ installation)
├── assets/                     # 3D Comet hero, installer neural mesh banner & app icon
├── design/stitch/              # Exported Stitch HTML/PNG screens & DESIGN.md tokens
├── filters/                    # Default EasyList + EasyPrivacy + YouTube ad/telemetry rules
├── extensions/                 # Pre-bundled Chrome-compatible Manifest V3 extensions
└── crates/
    ├── browser-core/           # Core traits (ExecutionTier, RequestInterceptor, BiometricGate), BrowserPaths, telemetry
    ├── browser-dom/            # html5ever TreeSink -> SlotMap arena, lasso interning, cssparser, taffy layout
    ├── browser-js/             # boa_engine bytecode VM, ExecutionTier profiler, loop/stack caps, DOM/console bindings
    ├── browser-net/            # tokio + reqwest async pipeline, Brave adblock crate, redb disk cache & encrypted cookies
    ├── browser-tabs/           # TabManager lifecycle, memory accounting, disk-backed hibernation & O(1) drop
    ├── browser-vault/          # Argon2id + AES-256-GCM vault, OS keyring, Windows Hello UserConsentVerifier & autofill
    ├── browser-devtools/       # CDP JSON-RPC dispatcher (DOM.*, Runtime.*, Network.*, Memory.*) & Inspect Mode state
    ├── browser-extensions/     # Manifest V3 parser, tokio::sync::mpsc isolated host, isolated Boa content script world
    ├── browser-ui/             # Frameless 38px single-line UI shell (eframe/wgpu), native 3D orbital scene & popovers
    └── terminos-browser/       # Binary entrypoint with --paths and --benchmark diagnostics
```

---

## Measured Verification & Benchmarks

Verified after Phase 5 completion with `cargo test --workspace` and the release binary (`TerminOS-Browser-Installed\terminos-browser.exe`):

- **Workspace Test Suite (`cargo test --workspace`):** **13 passed, 0 failed** across all crates (`browser-core`, `browser-net`, `browser-dom`, `browser-js`, `browser-tabs`, `browser-vault`, `browser-devtools`, `browser-extensions`, `terminos-browser`).
- **Release Benchmark (`terminos-browser.exe --benchmark`):**
  - **AdBlock Pre-Parser Gate:** Blocked `https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js` before parser/DOM instantiation.
  - **30 Loaded HTML + JS Tabs:** `Tab Engine RAM: 7.96 MB` | `OS RSS: 26.2 MB`.
  - **After Hibernating 29 Inactive Tabs:** `Freed 7.70 MB` | `Remaining Tab Engine RAM: 0.26 MB` | `OS RSS: 17.4 MB`.
  - **Biometric Vault Form Autofill:** `OK` (verified `<form>` / `<input type="password">` detection + AES-256-GCM decrypt + arena injection).
  - **Manifest V3 Extensions Loaded:** `3` (`ublock-pure-mv3`, `dark-reader-rust`, `terminos-page-tools`).

---

## TerminOS Terminal & Subagent Integration

`TerminOS Browser` integrates directly with `TerminOS` (`terminos-core`):

- **Terminal Browsing (`--terminal-view`):** Render any page inline inside a terminal (`terminos-browser.exe --terminal-view https://example.com`) or inside `terminos` via `/browser -t <url>`.
- **GUI Launch from Terminal:** Run `/browser [url]` in `terminos` to spawn or focus the frameless browser window.
- **Authenticated Subagent Bridge (`127.0.0.1` + 256-bit Bearer token in `data/agent_bridge.json`):** Enables `terminos` and its subagents to call `browser_open`, `browser_navigate`, `browser_read`, `browser_interact` (`click` / `type` / `eval` / `back` / `forward` / `reload`), and `browser_tabs` (`list` / `new` / `switch` / `hibernate`).

---

## Portable Build & Installation (PWD Only — Never `C:\`)

```powershell
# Build release binary and install cleanly inside .\TerminOS-Browser-Installed
powershell -ExecutionPolicy Bypass -File .\install.ps1

# Verify all portable directories resolve outside C:\
.\TerminOS-Browser-Installed\terminos-browser.exe --paths

# Run the headless 30-tab memory & hibernation benchmark
.\TerminOS-Browser-Installed\terminos-browser.exe --benchmark

# Launch TerminOS Browser GUI
.\Launch-TerminOS-Browser.cmd
```

---

## Origin Conversation History

Below is the full ideation and architectural conversation from the beginning of the project ([original Gemini conversation](https://share.gemini.google/WdDTDvuaUTdK)) that shaped TerminOS Browser's design and engineering constraints:

<details>
<summary>Expand full original conversation transcript (Gemini Ideation → Master Prompt)</summary>

### 1. Problem Discovery: 300–400 MB/Tab Bloat on 16 GB RAM
- **User:** Initiated the project because mainstream Chromium browsers (Microsoft Edge, Google Chrome, and Brave) consume massive RAM on a 16 GB machine—often 300–400 MB per tab, reaching 3–4 GB with ~28 concurrent tabs open. Wanted a new browser built **purely in Rust** (not C++) featuring:
  - Full HTML, CSS, and JavaScript support (including modern frameworks like Next.js).
  - Built-in Brave-style ad blocking (including stripping ads from YouTube).
  - Password saving gated behind laptop fingerprint/biometric authentication with automatic login form detection & autofill.
  - Built-in Inspect Mode + JavaScript Console.
  - Ultra-low DOM/JS RAM footprint with zero memory leaks.
- **Assistant:** Recommended replacing heavy upfront JIT machine-code compilation with a **bytecode interpreter**, using **arena allocation** for DOM nodes to remove `Rc<RefCell<_>>` pointer overhead, and asked whether to fork Servo or build modular components from scratch.

### 2. Servo vs. Modular Pure-Rust Pipeline & Security/AdBlock
- **User:** Asked how Servo helps reduce DOM memory and whether everything has to be built from scratch in Rust, then asked how to implement ad blocking, disk caching, and biometric-locked saved passwords (like Edge prompting fingerprint on login screens and autofilling credentials).
- **Assistant:** Explained Servo's parallel/memory-safe Rust architecture and outlined routing outgoing requests through an interceptor layer (`hyper` + blocklist crate) *before* reaching the DOM, caching static assets to a local store, and storing encrypted credentials locally via the OS keyring gated by biometric auth.

### 3. Hybrid Bytecode vs. JIT Execution & Real-World Web Compatibility
- **User:** Asked about the trade-offs of a pure bytecode interpreter on heavy sites like YouTube and Next.js apps, proposing an execution strategy that keeps baseline memory tiny while handling heavy initial/hot execution smoothly without stutter, and asked whether interpreters consume more or less RAM than compiled machine code.
- **Assistant:** Clarified that compilers consume extra RAM holding emitted machine code while interpreters trade raw execution speed for drastically lower baseline RAM—leading to a **Memory-Efficient DOM Pipeline**:
  1. **Zero-Copy Parsing:** Byte-slice / interned HTML & CSS parsing avoiding per-node string allocations.
  2. **Arena Allocation:** Contiguous typed arena / `SlotMap` DOM eliminating pointer overhead.
  3. **Hybrid Execution & Aggressive GC:** Bytecode baseline + `ExecutionTier` hot-path profiling, strict per-tab heap limits, aggressive GC, and purging cold caches/JIT state when tabs lose focus.
  4. **Background Tab Hibernation:** Serializing minimal tab state to disk and dropping the DOM arena + JS heap for inactive tabs.

### 4. Persistent Sessions, Single-Line Top Bar & Chrome Extensions Host
- **User:** Highlighted persistent sessions ("stay logged in the next day") via disk cache without RAM overhead, and specified an **ultra-compact single-line top bar** to reclaim wasted vertical title-bar space:
  - Right-aligned window controls (`Minimize`, `Maximize/Restore`, `Close`) integrated directly into the single top bar.
  - Navigation controls, tab pills, address bar with bookmark & tools, and an **Extensions icon** that opens an anchored pop-up showing Chrome Web Store-compatible extensions.
- **Assistant:** Designed the disk-backed session/token store (zero idle RAM) and an isolated extension host communicating over an async message-passing queue (`tokio::sync::mpsc`) to intercept requests and inject content scripts into isolated page JS worlds.

### 5. Crystallized Master Engineering Specification
- **User:** Reaffirmed that the entire engine must be written strictly in **pure Rust** with RAM reduction as the #1 constraint, and asked for a complete structured **Master Prompt for AntiGravity** synthesizing the entire conversation.
- **Resulting Master Architecture (delivered in this repository):**
  1. `browser-dom`: Zero-copy/interned HTML5 + CSS parsing (`html5ever`, `cssparser`, `lasso`), contiguous `slotmap` arena DOM, and `taffy` Flexbox/Grid layout.
  2. `browser-js` & `browser-tabs`: Pure-Rust `boa_engine` bytecode interpreter, `ExecutionTier` trait, strict limits, aggressive GC, and automatic disk-backed tab hibernation.
  3. `browser-net`: `tokio` + `reqwest` request interceptor, Brave `adblock` crate (EasyList/EasyPrivacy + YouTube ad/telemetry rules), and `redb` disk cache + AES-256-GCM encrypted cookies/sessions.
  4. `browser-vault`: AES-256-GCM + Argon2id credential vault, OS `keyring`, Windows Hello biometric gate, and automatic `<form>`/`<input type="password">` autofill.
  5. `browser-devtools`: Built-in Inspect Mode (DOM/Taffy tree, Boa JS REPL console, Net/RAM monitor) with Chrome DevTools Protocol (CDP) JSON-RPC schemas.
  6. `browser-extensions`: Manifest V3 loader, isolated async IPC host (`tokio::sync::mpsc`), permission-checked request interception, and isolated content script execution.
  7. `browser-ui`: Frameless single-line top bar (`eframe`/`wgpu`), anchored Extensions Pop-Up, live per-tab RAM telemetry, and phased `cargo check`/`cargo test` verification.

</details>
