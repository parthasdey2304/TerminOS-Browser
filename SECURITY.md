# Security Policy

## Security Architecture of TerminOS Browser

TerminOS Browser is built in **100% pure Rust** to eliminate C/C++ memory-corruption vulnerabilities (buffer overflows, use-after-free, double-free) in HTML/CSS parsing, DOM storage, JavaScript execution, and network filtering:

- **Memory Safety & Arena DOM:** DOM nodes live in a contiguous `slotmap::SlotMap` without `Rc<RefCell<_>>` cycles or raw pointer graphs.
- **Network & SSRF Hardening (`browser-net`):**
  - Every outgoing request is inspected by Brave's `adblock` crate before touching parsers or DOM.
  - Unsafe URI schemes (`javascript:`, `data:`, `file:` from remote pages) and cross-origin SSRF targets (`169.254.169.254`, `metadata.google.internal`, loopback/private IPs from public origins) are blocked.
  - Responses are capped at `16 MB` and redirects are bounded (`5` hops).
  - Persisted cookies are encrypted at rest with **AES-256-GCM** and respect `Secure` flags.
- **Biometric Password Vault (`browser-vault`):**
  - Master keys are stored via the OS keyring (`keyring`) and derived using **Argon2id**, encrypting credentials with **AES-256-GCM**.
  - Key material is zeroized in memory on `Drop`.
  - Autofill requires explicit **Windows Hello** (`UserConsentVerifier`) verification (no silent bypass).
- **Sandboxed JS & Extensions (`browser-js`, `browser-extensions`):**
  - Page scripts and extension content scripts run in separate `boa_engine` contexts with strict loop iteration, recursion, and stack limits.
  - DevTools/extension log forwarding uses structured Rust APIs rather than string-interpolated `eval`.

## Reporting a Vulnerability

Please open a private GitHub Security Advisory on `parthasdey2304/TerminOS-Browser` rather than filing a public issue for security vulnerabilities.
