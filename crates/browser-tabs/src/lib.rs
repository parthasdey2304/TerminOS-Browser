//! Tab lifecycle manager, live DOM + Boa JS heap accounting, and disk-backed background tab hibernation.

use browser_core::{BrowserTelemetry, TabId, TabMemoryFootprint};
use browser_dom::DomDocument;
use browser_js::JsRuntime;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabLifecycleState {
    Active,
    BackgroundWarm,
    Hibernated,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HibernatedSnapshot {
    pub id: TabId,
    pub url: String,
    pub title: String,
    pub scroll_y: f32,
    pub history: Vec<String>,
    pub history_index: usize,
}

pub struct BrowserTab {
    pub id: TabId,
    pub url: String,
    pub title: String,
    pub scroll_y: f32,
    pub history: Vec<String>,
    pub history_index: usize,
    pub state: TabLifecycleState,
    pub last_active: Instant,
    pub dom: Option<DomDocument>,
    pub js: Option<JsRuntime>,
    pub blocked_ads_on_tab: u64,
    pub footprint: TabMemoryFootprint,
}

impl BrowserTab {
    pub fn new(id: TabId, url: impl Into<String>, title: impl Into<String>, active: bool) -> Self {
        let url_str = url.into();
        let title_str = title.into();
        let base_dom = DomDocument::empty(url_str.clone(), title_str.clone());
        let js = JsRuntime::new(url_str.clone(), 16 * 1024 * 1024);
        let mut tab = Self {
            id,
            url: url_str.clone(),
            title: title_str,
            scroll_y: 0.0,
            history: vec![url_str],
            history_index: 0,
            state: if active {
                TabLifecycleState::Active
            } else {
                TabLifecycleState::BackgroundWarm
            },
            last_active: Instant::now(),
            dom: Some(base_dom),
            js: Some(js),
            blocked_ads_on_tab: 0,
            footprint: TabMemoryFootprint::default(),
        };
        tab.recalculate_footprint();
        tab
    }

    pub fn recalculate_footprint(&mut self) {
        if self.state == TabLifecycleState::Hibernated {
            self.footprint = TabMemoryFootprint::default();
            return;
        }
        let mut fp = self
            .dom
            .as_ref()
            .map(DomDocument::memory_footprint)
            .unwrap_or_default();
        if let Some(js) = &self.js {
            fp.js_heap_bytes = js.heap_bytes();
            fp.js_bytecode_bytes = js.bytecode_cache_bytes();
        }
        self.footprint = fp;
    }

    /// Loads HTML bytes into the SlotMap arena DOM, runs inline scripts (JIT-first -> Bytecode), and updates footprint.
    pub fn load_html(&mut self, url: &str, html_bytes: &[u8], viewport_width: f32) {
        let mut doc = DomDocument::from_html_bytes(url, html_bytes, viewport_width);
        let mut js = JsRuntime::new(url, 16 * 1024 * 1024);
        let scripts = doc.inline_scripts.clone();
        js.eval_batch_on_document(&scripts, &mut doc, viewport_width);
        self.load_prepared_document(doc, Some(js));
    }

    /// Attaches a background-parsed/laid-out `DomDocument` (with optional `JsRuntime`) cleanly.
    pub fn load_prepared_document(&mut self, doc: DomDocument, js: Option<JsRuntime>) {
        self.url = doc.url.clone();
        self.title = doc.title.clone();
        self.dom = Some(doc);
        if let Some(rt) = js {
            self.js = Some(rt);
        }
        self.last_active = Instant::now();
        self.recalculate_footprint();
    }

    /// Releases cached JS bytecode on tab blur while keeping lightweight DOM warm.
    pub fn on_blur(&mut self) {
        if self.state == TabLifecycleState::Active {
            self.state = TabLifecycleState::BackgroundWarm;
            if let Some(js) = &mut self.js {
                js.on_tab_blur_release();
            }
            self.recalculate_footprint();
        }
    }

    /// Flushes minimal snapshot to disk and drops DOM arena + Boa JS heap to bring RAM to 0 MB.
    pub fn hibernate(&mut self, hibernation_dir: &PathBuf) -> std::io::Result<usize> {
        self.recalculate_footprint();
        let freed = self.footprint.total_bytes();
        let snap = HibernatedSnapshot {
            id: self.id,
            url: self.url.clone(),
            title: self.title.clone(),
            scroll_y: self.scroll_y,
            history: self.history.clone(),
            history_index: self.history_index,
        };
        std::fs::create_dir_all(hibernation_dir)?;
        let path = hibernation_dir.join(format!("{}.json", self.id.0));
        let json = serde_json::to_vec(&snap).map_err(std::io::Error::other)?;
        std::fs::write(path, json)?;

        // O(1) arena & JS heap reclamation
        self.dom = None;
        if let Some(mut js) = self.js.take() {
            js.on_tab_blur_release();
            drop(js);
        }
        self.footprint = TabMemoryFootprint::default();
        self.state = TabLifecycleState::Hibernated;
        Ok(freed)
    }

    /// Restores navigation state from disk when user switches back to a hibernated tab.
    pub fn wake(&mut self, hibernation_dir: &PathBuf) -> std::io::Result<()> {
        let path = hibernation_dir.join(format!("{}.json", self.id.0));
        if path.exists() {
            let bytes = std::fs::read(&path)?;
            if let Ok(snap) = serde_json::from_slice::<HibernatedSnapshot>(&bytes) {
                self.url = snap.url;
                self.title = snap.title;
                self.scroll_y = snap.scroll_y;
                self.history = snap.history;
                self.history_index = snap.history_index;
            }
        }
        self.dom = Some(DomDocument::empty(self.url.clone(), self.title.clone()));
        self.js = Some(JsRuntime::new(self.url.clone(), 16 * 1024 * 1024));
        self.state = TabLifecycleState::Active;
        self.last_active = Instant::now();
        self.recalculate_footprint();
        Ok(())
    }
}

pub struct TabManager {
    pub tabs: Vec<BrowserTab>,
    pub active_tab: TabId,
    pub next_id: u64,
    pub hibernation_timeout: Duration,
    pub hibernation_dir: PathBuf,
}

impl TabManager {
    pub fn new(hibernation_dir: PathBuf) -> Self {
        let home = BrowserTab::new(TabId(1), "terminos://home", "TerminOS Home", true);
        Self {
            tabs: vec![home],
            active_tab: TabId(1),
            next_id: 2,
            hibernation_timeout: Duration::from_secs(60),
            hibernation_dir,
        }
    }

    pub fn open_tab(&mut self, url: impl Into<String>, title: impl Into<String>, activate: bool) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        if activate {
            for t in &mut self.tabs {
                t.on_blur();
            }
            self.active_tab = id;
        }
        self.tabs.push(BrowserTab::new(id, url, title, activate));
        id
    }

    pub fn switch_to(&mut self, id: TabId) {
        if !self.tabs.iter().any(|t| t.id == id) {
            return;
        }
        let dir = self.hibernation_dir.clone();
        for t in &mut self.tabs {
            if t.id == id {
                if t.state == TabLifecycleState::Hibernated {
                    let _ = t.wake(&dir);
                } else {
                    t.state = TabLifecycleState::Active;
                    t.last_active = Instant::now();
                }
            } else {
                t.on_blur();
            }
        }
        self.active_tab = id;
    }

    pub fn close_tab(&mut self, id: TabId) {
        if self.tabs.len() <= 1 {
            return;
        }
        self.tabs.retain(|t| t.id != id);
        if self.active_tab == id {
            let dir = self.hibernation_dir.clone();
            if let Some(first) = self.tabs.first_mut() {
                if first.state == TabLifecycleState::Hibernated {
                    let _ = first.wake(&dir);
                } else {
                    first.state = TabLifecycleState::Active;
                }
                self.active_tab = first.id;
            }
        }
    }

    pub fn hibernate_inactive(&mut self) -> usize {
        let active = self.active_tab;
        let dir = self.hibernation_dir.clone();
        let mut total_freed = 0;
        for t in &mut self.tabs {
            if t.id != active && t.state != TabLifecycleState::Hibernated {
                if let Ok(freed) = t.hibernate(&dir) {
                    total_freed += freed;
                }
            }
        }
        total_freed
    }

    pub fn hibernate_expired(&mut self) -> usize {
        let active = self.active_tab;
        let timeout = self.hibernation_timeout;
        let dir = self.hibernation_dir.clone();
        let mut total_freed = 0;
        for t in &mut self.tabs {
            if t.id != active
                && t.state != TabLifecycleState::Hibernated
                && t.last_active.elapsed() >= timeout
            {
                if let Ok(freed) = t.hibernate(&dir) {
                    total_freed += freed;
                }
            }
        }
        total_freed
    }

    pub fn active(&self) -> Option<&BrowserTab> {
        self.tabs.iter().find(|t| t.id == self.active_tab)
    }

    pub fn active_mut(&mut self) -> Option<&mut BrowserTab> {
        let id = self.active_tab;
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn telemetry(&self, blocked_requests: u64, cache_hits: u64, network_fetches: u64) -> BrowserTelemetry {
        let hibernated_tabs = self
            .tabs
            .iter()
            .filter(|t| t.state == TabLifecycleState::Hibernated)
            .count();
        let active_tabs = self.tabs.len().saturating_sub(hibernated_tabs);
        let estimated_tab_ram_bytes = self.tabs.iter().map(|t| t.footprint.total_bytes()).sum();
        BrowserTelemetry {
            total_tabs: self.tabs.len(),
            active_tabs,
            hibernated_tabs,
            estimated_tab_ram_bytes,
            process_rss_bytes: browser_core::sample_process_rss_bytes(),
            blocked_requests,
            cache_hits,
            network_fetches,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hibernating_30_loaded_tabs_drops_inactive_memory_to_zero_and_wakes_cleanly() {
        let tmp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test_tmp_tabs_p4");
        let _ = std::fs::remove_dir_all(&tmp);
        let mut mgr = TabManager::new(tmp.clone());

        let sample_html = br#"<html><head><title>Heavy App</title></head><body><main id="root">Content</main><script>console.log("loaded");</script></body></html>"#;
        for i in 2..=30 {
            let tid = mgr.open_tab(format!("https://example.com/{i}"), format!("Tab {i}"), false);
            if let Some(t) = mgr.tabs.iter_mut().find(|t| t.id == tid) {
                t.load_html(&format!("https://example.com/{i}"), sample_html, 1200.0);
            }
        }
        assert_eq!(mgr.tabs.len(), 30);

        let before: usize = mgr.tabs.iter().map(|t| t.footprint.total_bytes()).sum();
        let freed = mgr.hibernate_inactive();
        let after: usize = mgr.tabs.iter().map(|t| t.footprint.total_bytes()).sum();
        assert!(freed > 6 * 1024 * 1024);
        assert!(after < 512 * 1024);
        assert!(before > after * 10);

        // Verify waking a hibernated tab restores URL & title from disk
        mgr.switch_to(TabId(15));
        let woken = mgr.active().unwrap();
        assert_eq!(woken.state, TabLifecycleState::Active);
        assert_eq!(woken.url, "https://example.com/15");
        assert_eq!(woken.title, "Heavy App");

        let _ = std::fs::remove_dir_all(tmp);
    }
}
