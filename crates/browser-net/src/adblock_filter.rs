//! Brave `adblock` pure-Rust filter engine wrapper inspecting requests before DOM/JS.

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request as AdblockRequest;
use adblock::Engine as AdblockEngine;
use browser_core::{InterceptDecision, OutgoingRequest, RequestInterceptor};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const EMBEDDED_DEFAULT_RULES: &str = include_str!("../../../filters/default_easylist.txt");

/// Pure-Rust network-level ad & tracker blocker backed by Brave's `adblock` crate.
pub struct AdBlockInterceptor {
    engine: AdblockEngine,
    enabled: AtomicBool,
    blocked_count: AtomicU64,
}

impl AdBlockInterceptor {
    /// Loads filter rules from `filters_dir/default_easylist.txt` (plus embedded baseline rules).
    pub fn load_from_dir(filters_dir: &Path) -> Self {
        let mut set = FilterSet::new(false);
        set.add_filter_list(EMBEDDED_DEFAULT_RULES.to_string(), ParseOptions::default());

        let disk_list = filters_dir.join("default_easylist.txt");
        if let Ok(extra) = std::fs::read_to_string(&disk_list) {
            set.add_filter_list(extra, ParseOptions::default());
        }

        if let Ok(entries) = std::fs::read_dir(filters_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("txt")
                    && path.file_name().and_then(|s| s.to_str()) != Some("default_easylist.txt")
                {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        set.add_filter_list(content, ParseOptions::default());
                    }
                }
            }
        }

        Self {
            engine: AdblockEngine::new_with_filter_set(set),
            enabled: AtomicBool::new(true),
            blocked_count: AtomicU64::new(0),
        }
    }

    /// Creates an engine directly from custom filter list text (handy for tests & dynamic rule edits).
    pub fn from_rules_text(rules: &str) -> Self {
        let mut set = FilterSet::new(false);
        set.add_filter_list(rules.to_string(), ParseOptions::default());
        Self {
            engine: AdblockEngine::new_with_filter_set(set),
            enabled: AtomicBool::new(true),
            blocked_count: AtomicU64::new(0),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.load(Ordering::Relaxed)
    }

    /// Queries cosmetic hide selectors for a document URL (pure Rust cosmetic filtering).
    pub fn cosmetic_hide_selectors(&self, page_url: &str) -> Vec<String> {
        let res = self.engine.url_cosmetic_resources(page_url);
        res.hide_selectors.into_iter().collect()
    }
}

impl RequestInterceptor for AdBlockInterceptor {
    fn inspect_request(&self, req: &OutgoingRequest) -> InterceptDecision {
        if !self.enabled.load(Ordering::Relaxed) {
            return InterceptDecision::Allow;
        }
        // Internal terminos:// pages are never blocked
        if req.url.starts_with("terminos://") || req.url.starts_with("about:") {
            return InterceptDecision::Allow;
        }

        let source = if req.source_url.is_empty() || req.source_url.starts_with("terminos://") {
            &req.url
        } else {
            &req.source_url
        };

        let Ok(ab_req) = AdblockRequest::new(
            &req.url,
            source,
            req.kind.as_adblock_type(),
            &req.method,
        ) else {
            return InterceptDecision::Allow;
        };

        let blocker_res = self.engine.check_network_request(&ab_req);
        if blocker_res.should_block() {
            self.blocked_count.fetch_add(1, Ordering::Relaxed);
            InterceptDecision::Block {
                reason: "Blocked by TerminOS Pure-Rust AdBlock (EasyList/EasyPrivacy)".into(),
                filter_rule: blocker_res.filter.as_ref().map(|f| format!("{f:?}")),
            }
        } else {
            InterceptDecision::Allow
        }
    }
}
