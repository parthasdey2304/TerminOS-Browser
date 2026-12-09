//! TerminOS Browser binary entrypoint:
//! - `--paths`: print portable directory layout (never touching `C:`)
//! - `--benchmark`: run headless 30-tab hibernation + AdBlock + Vault verification
//! - `--terminal-view <url> [--json]`: render a webpage directly inside the terminal
//! - `[--url <url>] [--agent-server]`: launch frameless GUI + authenticated `127.0.0.1` agent bridge

mod agent_bridge;

use browser_core::{BrowserPaths, InterceptDecision, OutgoingRequest, ResourceKind};
use browser_dom::DomDocument;
use browser_extensions::{load_extensions_from_dir, ExtensionHost};
use browser_js::JsRuntime;
use browser_net::NetworkPipeline;
use browser_tabs::TabManager;
use browser_vault::{MockBiometricGate, PasswordVault, VaultCredential};
use std::sync::mpsc;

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

    if let Some(pos) = args.iter().position(|a| a == "--terminal-view") {
        let target = args
            .get(pos + 1)
            .cloned()
            .unwrap_or_else(|| "https://example.com".into());
        let as_json = args.iter().any(|a| a == "--json");
        return run_terminal_view(&paths, &target, as_json);
    }

    let initial_url = args
        .iter()
        .position(|a| a == "--url")
        .and_then(|i| args.get(i + 1).cloned())
        .or_else(|| {
            args.iter()
                .skip(1)
                .find(|a| !a.starts_with('-'))
                .cloned()
        });

    paths.ensure_dirs()?;
    let (agent_tx, agent_rx) = mpsc::channel();
    let (_descriptor, _bridge_guard) =
        agent_bridge::spawn_local_agent_bridge(&paths.data_dir, agent_tx)?;

    browser_ui::TerminOsApp::launch_with_bridge(paths, initial_url, Some(agent_rx))?;
    Ok(())
}

fn run_terminal_view(
    paths: &BrowserPaths,
    raw_url: &str,
    as_json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    paths.ensure_dirs()?;
    let normalized = if raw_url.starts_with("http://")
        || raw_url.starts_with("https://")
        || raw_url.starts_with("terminos://")
    {
        raw_url.to_string()
    } else {
        format!("https://{raw_url}")
    };

    let net = NetworkPipeline::new(paths)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let resp = rt.block_on(net.fetch(
        OutgoingRequest {
            url: normalized.clone(),
            source_url: "terminos://terminal".into(),
            kind: ResourceKind::Document,
            method: "GET".into(),
        },
        false,
    ))?;

    let mut doc = DomDocument::from_html_bytes(&resp.url, &resp.body, 1200.0);
    let mut js = JsRuntime::new(&resp.url, 16 * 1024 * 1024);
    for script in doc.inline_scripts.clone() {
        let _ = js.eval_on_document(&script, &mut doc, 1200.0);
    }

    let snap = doc.to_terminal_snapshot();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }

    println!("==================================================================");
    println!("TerminOS Terminal View · {}", snap.title);
    println!(
        "URL: {} | DOM Arena: {} KB | AdBlock Blocked: {}",
        snap.url,
        doc.memory_footprint().dom_arena_bytes / 1024,
        net.blocked_count()
    );
    println!("==================================================================");
    for line in snap.text_lines.iter().take(60) {
        println!("  {line}");
    }
    if !snap.inputs.is_empty() {
        println!("\n[Inputs]");
        for inp in &snap.inputs {
            println!(
                "  • {} [{}] placeholder=\"{}\"",
                inp.node_key, inp.input_type, inp.placeholder
            );
        }
    }
    if !snap.buttons.is_empty() {
        println!("\n[Buttons]: {}", snap.buttons.join(" | "));
    }
    if !snap.links.is_empty() {
        println!("\n[Links]");
        for link in snap.links.iter().take(35) {
            let resolved = resolve_url(&snap.url, &link.href);
            println!("  [{}] {} -> {}", link.index, link.text, resolved);
        }
    }
    Ok(())
}

fn resolve_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    url::Url::parse(base)
        .ok()
        .and_then(|b| b.join(href).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| href.to_string())
}

fn run_end_to_end_benchmark(paths: &BrowserPaths) -> Result<(), Box<dyn std::error::Error>> {
    paths.ensure_dirs()?;
    println!("=== TerminOS Browser Pure-Rust Benchmark ===");

    let net = NetworkPipeline::new(paths)?;
    let ad_decision = net.inspect_only(&OutgoingRequest {
        url: "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js".into(),
        source_url: "https://youtube.com".into(),
        kind: ResourceKind::Script,
        method: "GET".into(),
    });
    println!("AdBlock pre-parser decision: {ad_decision:?}");
    assert!(matches!(ad_decision, InterceptDecision::Block { .. }));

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

    let exts = load_extensions_from_dir(&paths.extensions_dir);
    let _host = ExtensionHost::spawn(exts.clone());
    println!("Loaded Manifest V3 Extensions: {}", exts.len());
    println!("Portable Root (non-C:): {}", paths.root.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::agent_bridge::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::mpsc;

    #[test]
    fn agent_bridge_enforces_bearer_token_and_serves_dom() {
        let dir = std::env::temp_dir().join(format!("terminos-bridge-test-{}", std::process::id()));
        let (tx, _rx) = mpsc::channel();
        let (desc, _guard) = spawn_local_agent_bridge(&dir, tx).expect("spawn bridge");

        // Unauthenticated GET /health -> 401
        let mut s = TcpStream::connect(format!("127.0.0.1:{}", desc.port)).unwrap();
        s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.contains("401 Unauthorized"));

        // Valid Bearer GET /health -> 200
        let mut s2 = TcpStream::connect(format!("127.0.0.1:{}", desc.port)).unwrap();
        let req = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            desc.token
        );
        s2.write_all(req.as_bytes()).unwrap();
        let mut out2 = String::new();
        s2.read_to_string(&mut out2).unwrap();
        assert!(out2.contains("200 OK"));
        assert!(out2.contains("terminos-browser"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
