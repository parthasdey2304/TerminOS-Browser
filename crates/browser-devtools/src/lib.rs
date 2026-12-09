//! Built-in Inspect Mode, Chrome DevTools Protocol (CDP) JSON-RPC dispatcher,
//! DOM/Taffy tree inspector, Boa JS REPL, and Network/Memory monitor.

use browser_core::BrowserTelemetry;
use browser_dom::DomDocument;
use browser_js::{ConsoleEntry, JsRuntime};
use browser_net::NetworkLogEntry;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DevToolsTab {
    DomAndStyles,
    JsConsole,
    NetworkAndMemory,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpResponse {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<CdpError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpError {
    pub code: i32,
    pub message: String,
}

/// CDP-compatible JSON-RPC dispatcher operating over live arena DOM, Boa VM, and Network logs.
pub struct CdpDispatcher;

impl CdpDispatcher {
    pub fn dispatch(
        req: &CdpRequest,
        doc: Option<&mut DomDocument>,
        js: Option<&mut JsRuntime>,
        net_logs: &[NetworkLogEntry],
        telemetry: &BrowserTelemetry,
        viewport_width: f32,
    ) -> CdpResponse {
        match req.method.as_str() {
            "DOM.getDocument" => {
                let nodes = doc
                    .as_ref()
                    .map(|d| d.inspector_summaries.clone())
                    .unwrap_or_default();
                CdpResponse {
                    id: req.id,
                    result: Some(json!({
                        "root": {
                            "nodeCount": nodes.len(),
                            "nodes": nodes,
                        }
                    })),
                    error: None,
                }
            }
            "DOM.getBoxModel" => {
                let target_key = req
                    .params
                    .get("nodeKey")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let matched = doc.as_ref().and_then(|d| {
                    d.inspector_summaries
                        .iter()
                        .find(|s| s.key == target_key || s.id_attr.as_deref() == Some(target_key))
                        .cloned()
                });
                CdpResponse {
                    id: req.id,
                    result: Some(json!({ "model": matched })),
                    error: None,
                }
            }
            "Runtime.evaluate" => {
                let expr = req
                    .params
                    .get("expression")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match (js, doc) {
                    (Some(rt), Some(d)) => match rt.eval_on_document(expr, d, viewport_width) {
                        Ok(val) => CdpResponse {
                            id: req.id,
                            result: Some(json!({ "result": { "type": "string", "value": val } })),
                            error: None,
                        },
                        Err(err) => CdpResponse {
                            id: req.id,
                            result: None,
                            error: Some(CdpError {
                                code: -32000,
                                message: err.to_string(),
                            }),
                        },
                    },
                    (Some(rt), None) => match rt.eval_raw(expr) {
                        Ok(val) => CdpResponse {
                            id: req.id,
                            result: Some(json!({ "result": { "type": "string", "value": val } })),
                            error: None,
                        },
                        Err(err) => CdpResponse {
                            id: req.id,
                            result: None,
                            error: Some(CdpError {
                                code: -32000,
                                message: err.to_string(),
                            }),
                        },
                    },
                    _ => CdpResponse {
                        id: req.id,
                        result: None,
                        error: Some(CdpError {
                            code: -32603,
                            message: "Active tab JS runtime is hibernated".into(),
                        }),
                    },
                }
            }
            "Runtime.getConsoleLogs" => {
                let logs: Vec<ConsoleEntry> = js.map(|r| r.console_logs()).unwrap_or_default();
                CdpResponse {
                    id: req.id,
                    result: Some(json!({ "entries": logs })),
                    error: None,
                }
            }
            "Network.getLog" => CdpResponse {
                id: req.id,
                result: Some(json!({ "entries": net_logs })),
                error: None,
            },
            "Memory.getDOMCounters" => {
                let dom_nodes = doc.as_ref().map(|d| d.arena.nodes.len()).unwrap_or(0);
                let footprint = doc.as_ref().map(|d| d.memory_footprint()).unwrap_or_default();
                CdpResponse {
                    id: req.id,
                    result: Some(json!({
                        "documents": 1,
                        "nodes": dom_nodes,
                        "tabMemory": footprint,
                        "telemetry": telemetry,
                    })),
                    error: None,
                }
            }
            other => CdpResponse {
                id: req.id,
                result: None,
                error: Some(CdpError {
                    code: -32601,
                    message: format!("Method not found: {other}"),
                }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdp_json_rpc_inspects_dom_and_evaluates_js_in_boa() {
        let mut doc = DomDocument::from_html_bytes(
            "https://inspect.local",
            br#"<html><body><main id="app">Hello</main></body></html>"#,
            1024.0,
        );
        let mut js = JsRuntime::new("https://inspect.local", 8 * 1024 * 1024);
        let telemetry = BrowserTelemetry::default();

        let dom_resp = CdpDispatcher::dispatch(
            &CdpRequest {
                id: 1,
                method: "DOM.getDocument".into(),
                params: json!({}),
            },
            Some(&mut doc),
            Some(&mut js),
            &[],
            &telemetry,
            1024.0,
        );
        assert!(dom_resp.error.is_none());
        let root_val = &dom_resp.result.unwrap()["root"];
        let count = root_val["nodeCount"].as_u64().unwrap();
        assert!(count >= 2);

        let eval_resp = CdpDispatcher::dispatch(
            &CdpRequest {
                id: 2,
                method: "Runtime.evaluate".into(),
                params: json!({ "expression": "console.log('cdp'); 6 * 7" }),
            },
            Some(&mut doc),
            Some(&mut js),
            &[],
            &telemetry,
            1024.0,
        );
        assert_eq!(eval_resp.result.unwrap()["result"]["value"], "42");
        assert_eq!(js.console_logs().len(), 1);
    }
}
