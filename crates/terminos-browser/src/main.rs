//! TerminOS Browser binary entrypoint + `--paths` & `--benchmark` headless diagnostics.

use browser_core::{BrowserPaths, InterceptDecision, OutgoingRequest, ResourceKind};
use browser_dom::DomDocument;
use browser_extensions::{load_extensions_from_dir, ExtensionHost};
use browser_net::NetworkPipeline;
use browser_tabs::TabManager;
use browser_vault::{MockBiometricGate, PasswordVault, VaultCredential};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = BrowserPaths::discover();
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--paths") {
        println!("TerminOS Portable Root: {}", paths.root.display());
        println!("Data Dir (no C: drive): {}", paths.data_dir.display());
        println!("Assets Dir: {}", paths.assets_dir.display());
        println!("Filters Dir: {}", paths.filters_dir.display());
        println!("Extensions Dir: {}", paths.extensions_dir.display());
        return Ok(());
    }

    if args.iter().any(|a| a == "--benchmark") {
        return run_end_to_end_benchmark(&paths);
    }

    paths.ensure_dirs()?;
    browser_ui::TerminOsApp::launch(paths)?;
    Ok(())
}

fn run_end_to_end_benchmark(paths: &BrowserPaths) -> Result<(), Box<dyn std::error::Error>> {
    paths.ensure_dirs()?;
    println!("=== TerminOS Browser Pure-Rust Benchmark ===");

    // 1. Network AdBlock Filter check
    let net = NetworkPipeline::new(paths)?;
    let ad_decision = net.inspect_only(&OutgoingRequest {
        url: "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js".into(),
        source_url: "https://youtube.com".into(),
        kind: ResourceKind::Script,
        method: "GET".into(),
    });
    println!("AdBlock pre-parser decision: {ad_decision:?}");
    assert!(matches!(ad_decision, InterceptDecision::Block { .. }));

    // 2. 30-Tab Creation & Hibernation Memory Drop
    let mut tabs = TabManager::new(paths.hibernation_dir.clone());
    let sample_html = br#"<html><head><title>Next.js App</title></head><body><main id="app"><h1>Hello TerminOS</h1></main><script>let s = 21 + 21; console.log(s);</script></body></html>"#;
    for i in 2..=30 {
        let url = format!("https://tab-{i}.terminos.local/");
        let tid = tabs.open_tab(&url, format!("Tab {i}"), false);
        if let Some(t) = tabs.tabs.iter_mut().find(|t| t.id == tid) {
            t.load_html(&url, sample_html, 1280.0);
        }
    }
    let before = tabs.telemetry(net.blocked_count(), 0, 0);
    let freed = tabs.hibernate_inactive();
    let after = tabs.telemetry(net.blocked_count(), 0, 0);
    println!(
        "30 Tabs Loaded -> Tab Engine RAM: {:.2} MB | OS RSS: {:.1} MB",
        before.estimated_tab_ram_mb(),
        before.process_rss_mb()
    );
    println!(
        "After Hibernating 29 Tabs -> Freed {:.2} MB | Remaining Tab Engine RAM: {:.2} MB | OS RSS: {:.1} MB",
        freed as f64 / (1024.0 * 1024.0),
        after.estimated_tab_ram_mb(),
        after.process_rss_mb()
    );

    // 3. Vault + Biometric Autofill check
    let vault = PasswordVault::open(&paths.vault_db, false)?;
    let bench_val = format!("bench-tok-{}", std::process::id());
    vault.save_credential(&VaultCredential {
        origin: "https://app.terminos.dev/login".into(),
        username: "bench@terminos.dev".into(),
        password: bench_val,
    })?;
    let mut doc = DomDocument::from_html_bytes(
        "https://app.terminos.dev/login",
        br#"<html><body><form><input type="email"/><input type="password"/></form></body></html>"#,
        1024.0,
    );
    let filled = vault.detect_and_autofill(&mut doc, &MockBiometricGate { should_verify: true }, 1024.0)?;
    assert!(filled.is_some());
    println!("Vault Biometric Autofill: OK");

    // 4. Extensions MV3 check
    let exts = load_extensions_from_dir(&paths.extensions_dir);
    let _host = ExtensionHost::spawn(exts.clone());
    println!("Loaded Manifest V3 Extensions: {}", exts.len());
    println!("Portable Root (non-C:): {}", paths.root.display());
    Ok(())
}
