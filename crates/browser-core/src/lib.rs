//! Core types, traits, portable path resolution, and memory telemetry for TerminOS Browser.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use thiserror::Error;
use url::Url;

/// Unique identifier for a browser tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "tab-{}", self.0)
    }
}

/// Canonical scheme + host + port origin used for cookies, storage, and vault autofill.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl Origin {
    /// Parses a URL into an `Origin`, handling internal `terminos://` and standard `http(s)://` URLs.
    pub fn from_url(raw: &str) -> Result<Self, BrowserError> {
        let parsed = Url::parse(raw).map_err(|e| BrowserError::InvalidUrl(e.to_string()))?;
        let scheme = parsed.scheme().to_string();
        let host = parsed.host_str().unwrap_or("local").to_string();
        let port = parsed.port_or_known_default().unwrap_or(match scheme.as_str() {
            "https" => 443,
            "http" => 80,
            _ => 0,
        });
        Ok(Self { scheme, host, port })
    }

    pub fn as_key(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }
}

/// Shared error type across browser subsystems.
#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("blocked by AdBlock policy: {0}")]
    BlockedByPolicy(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("JavaScript execution error: {0}")]
    JavaScript(String),
    #[error("vault / biometric error: {0}")]
    Vault(String),
    #[error("extension error: {0}")]
    Extension(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Portable workspace/installation paths that never touch the C: drive when installed in PWD.
#[derive(Debug, Clone)]
pub struct BrowserPaths {
    pub root: PathBuf,
    pub data_dir: PathBuf,
    pub cache_db: PathBuf,
    pub vault_db: PathBuf,
    pub hibernation_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub filters_dir: PathBuf,
    pub extensions_dir: PathBuf,
}

impl BrowserPaths {
    /// Resolves paths relative to the current executable or workspace root.
    /// Ensures all runtime data, databases, and extensions remain self-contained inside `root`.
    pub fn discover() -> Self {
        if let Ok(explicit) = std::env::var("TERMINOS_HOME") {
            return Self::from_root(PathBuf::from(explicit));
        }

        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                if exe_dir.join("assets").exists() {
                    return Self::from_root(exe_dir.to_path_buf());
                }
                if let Some(parent) = exe_dir.parent() {
                    if parent.join("assets").exists() {
                        return Self::from_root(parent.to_path_buf());
                    }
                }
            }
        }

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if cwd.join("assets").exists() {
            return Self::from_root(cwd);
        }

        let fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .unwrap_or(cwd);
        Self::from_root(fallback)
    }

    pub fn from_root(root: PathBuf) -> Self {
        let data_dir = root.join("data");
        Self {
            cache_db: data_dir.join("terminos_store.redb"),
            vault_db: data_dir.join("terminos_vault.redb"),
            hibernation_dir: data_dir.join("hibernated_tabs"),
            assets_dir: root.join("assets"),
            filters_dir: root.join("filters"),
            extensions_dir: root.join("extensions"),
            data_dir,
            root,
        }
    }

    /// Creates portable directories inside `root` on startup.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(&self.hibernation_dir)?;
        std::fs::create_dir_all(&self.filters_dir)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        Ok(())
    }
}

/// Real-time per-tab and global memory telemetry used across UI, DevTools, and Tab Hibernation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabMemoryFootprint {
    pub dom_arena_bytes: usize,
    pub interner_bytes: usize,
    pub layout_tree_bytes: usize,
    pub js_heap_bytes: usize,
    pub js_bytecode_bytes: usize,
    pub decoded_image_bytes: usize,
}

impl TabMemoryFootprint {
    pub fn total_bytes(&self) -> usize {
        self.dom_arena_bytes
            + self.interner_bytes
            + self.layout_tree_bytes
            + self.js_heap_bytes
            + self.js_bytecode_bytes
            + self.decoded_image_bytes
    }

    pub fn total_mb(&self) -> f64 {
        self.total_bytes() as f64 / (1024.0 * 1024.0)
    }
}

/// Global browser memory & privacy telemetry summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrowserTelemetry {
    pub total_tabs: usize,
    pub active_tabs: usize,
    pub hibernated_tabs: usize,
    pub estimated_tab_ram_bytes: usize,
    pub process_rss_bytes: u64,
    pub blocked_requests: u64,
    pub cache_hits: u64,
    pub network_fetches: u64,
}

impl BrowserTelemetry {
    pub fn estimated_tab_ram_mb(&self) -> f64 {
        self.estimated_tab_ram_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn process_rss_mb(&self) -> f64 {
        self.process_rss_bytes as f64 / (1024.0 * 1024.0)
    }

    /// Rough comparison against ~350 MB per Chromium tab.
    pub fn estimated_savings_vs_chromium_gb(&self) -> f64 {
        let chromium_bytes = (self.total_tabs as f64) * 350.0 * 1024.0 * 1024.0;
        let ours = (self.process_rss_bytes as f64).max(self.estimated_tab_ram_bytes as f64);
        ((chromium_bytes - ours).max(0.0)) / (1024.0 * 1024.0 * 1024.0)
    }
}

/// Samples actual OS process resident memory (RSS) using pure-Rust `sysinfo`.
pub fn sample_process_rss_bytes() -> u64 {
    let Ok(mut sys) = System::new() else {
        return 0;
    };
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(pid).map(|p| p.memory()).unwrap_or(0)
}

/// Execution tier profiling contract for the JS engine (`browser-js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TierLevel {
    /// Cranelift pure-Rust native JIT compiler (Tier 1 fast path tried first).
    JitCompiled,
    /// Pure bytecode interpreter & compiled Script/CodeBlock cache fallback.
    BytecodeBaseline,
    /// Hot loop detected and promoted cleanly.
    HotProfiled,
    /// Inactive tab: cached bytecode/JIT buffers purged.
    ColdPurged,
}

pub trait ExecutionTier: Send {
    fn current_tier(&self) -> TierLevel;
    fn record_call(&mut self, function_name: &str) -> TierLevel;
    fn release_cold_caches(&mut self) -> usize;
    fn heap_limit_bytes(&self) -> usize;
    fn estimated_heap_bytes(&self) -> usize;
}

/// Network request classification for AdBlock and Extension interception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceKind {
    Document,
    Script,
    Stylesheet,
    Image,
    XhrFetch,
    Media,
    Other,
}

impl ResourceKind {
    pub fn as_adblock_type(&self) -> &'static str {
        match self {
            ResourceKind::Document => "document",
            ResourceKind::Script => "script",
            ResourceKind::Stylesheet => "stylesheet",
            ResourceKind::Image => "image",
            ResourceKind::XhrFetch => "xmlhttprequest",
            ResourceKind::Media => "media",
            ResourceKind::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutgoingRequest {
    pub url: String,
    pub source_url: String,
    pub kind: ResourceKind,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InterceptDecision {
    Allow,
    Block { reason: String, filter_rule: Option<String> },
}

pub trait RequestInterceptor: Send + Sync {
    fn inspect_request(&self, req: &OutgoingRequest) -> InterceptDecision;
}

/// Biometric authentication result for password vault unlocking & autofill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BiometricOutcome {
    Verified { method: String },
    Cancelled { reason: String },
    UnavailableFallback { reason: String },
}

pub trait BiometricGate: Send + Sync {
    fn platform_name(&self) -> &'static str;
    fn verify_user(&self, prompt_reason: &str) -> BiometricOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_parses_standard_and_internal_urls() {
        let https = Origin::from_url("https://example.com/login").unwrap();
        assert_eq!(https.as_key(), "https://example.com:443");

        let internal = Origin::from_url("terminos://home").unwrap();
        assert_eq!(internal.as_key(), "terminos://home:0");
    }

    #[test]
    fn portable_paths_stay_in_project_root() {
        let paths = BrowserPaths::discover();
        assert!(paths.data_dir.starts_with(&paths.root));
        assert!(paths.cache_db.starts_with(&paths.data_dir));
    }
}
