//! Model Context Protocol (MCP) server library for BrowserOxide.
//!
//! Provides the interactive `BrowserState` managing an active page session,
//! interactive element references, form interactions, cookies, storage state,
//! and stdio JSON-RPC 2.0 dispatch.

use browser_oxide::host::StealthProfile;
use browser_oxide::Page;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

const SERVER_NAME: &str = "browser-oxide-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";
const DEFAULT_TEXT_LIMIT: usize = 4000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        RpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        RpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

pub fn tool_ok(id: Value, text: impl Into<String>) -> RpcResponse {
    RpcResponse::ok(
        id,
        json!({
            "content": [{ "type": "text", "text": text.into() }],
            "isError": false,
        }),
    )
}

pub fn tool_err(id: Value, message: impl Into<String>) -> RpcResponse {
    RpcResponse::ok(
        id,
        json!({
            "content": [{ "type": "text", "text": message.into() }],
            "isError": true,
        }),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveElementInfo {
    pub r#ref: String,
    pub tag: String,
    pub r#type: String,
    pub name: String,
    pub text: String,
}

pub struct BrowserState {
    pub page: Option<Page>,
    pub interactive_refs: HashMap<String, String>,
    pub ref_generation: u64,
    pub profile_name: String,
    pub stealth_profile: StealthProfile,
}

impl BrowserState {
    pub fn new(profile_name: Option<&str>) -> Self {
        let name = profile_name.unwrap_or("chrome").to_string();
        let stealth_profile = Self::profile_from_name(Some(&name));
        BrowserState {
            page: None,
            interactive_refs: HashMap::new(),
            ref_generation: 0,
            profile_name: name,
            stealth_profile,
        }
    }

    pub fn profile_from_name(name: Option<&str>) -> StealthProfile {
        use browser_oxide::host::stealth::presets;
        match name.unwrap_or("chrome") {
            "firefox" => presets::firefox_135_macos(),
            "iphone" => presets::iphone_15_pro_safari_18(),
            "pixel" => presets::pixel_9_pro_chrome_148(),
            _ => presets::chrome_148_macos(),
        }
    }

    pub fn page_mut(&mut self) -> Result<&mut Page, String> {
        self.page
            .as_mut()
            .ok_or_else(|| "No active page; navigate first via browser_navigate".to_string())
    }

    pub fn ref_to_selector(&self, r: &str) -> Result<String, String> {
        let clean = r.trim().trim_matches('[').trim_matches(']');
        if let Some(sel) = self.interactive_refs.get(clean) {
            return Ok(sel.clone());
        }
        if let Some(sel) = self.interactive_refs.get(r) {
            return Ok(sel.clone());
        }
        Err(format!(
            "unknown ref '{r}'; call browser_snapshot first to refresh the ref table"
        ))
    }

    pub fn resolve_target(&self, args: &Value) -> Result<String, String> {
        if let Some(r) = args.get("ref").and_then(Value::as_str) {
            return self.ref_to_selector(r);
        }
        if let Some(sel) = args.get("selector").and_then(Value::as_str) {
            return Ok(sel.to_string());
        }
        Err("Missing 'ref' or 'selector' parameter".to_string())
    }

    pub async fn settle_synthetic_navigation(&mut self) -> Result<bool, String> {
        if let Some(page) = self.page.as_mut() {
            let navigated = page
                .settle_synthetic_navigation()
                .await
                .map_err(|e| e.to_string())?;
            if navigated {
                self.interactive_refs.clear();
            }
            Ok(navigated)
        } else {
            Ok(false)
        }
    }

    pub fn rebuild_interactive_refs(&mut self) -> Result<Vec<InteractiveElementInfo>, String> {
        self.interactive_refs.clear();
        self.ref_generation = self.ref_generation.wrapping_add(1);
        let prefix = if self.ref_generation == 1 {
            "e".to_string()
        } else {
            format!("e{}_", self.ref_generation)
        };
        let page = self.page_mut()?;
        let js = format!(
            r#"(function(){{
                var sel = 'a[href], button, input:not([type=hidden]), select, textarea, [role=button], [role=link], [role=checkbox], [role=tab], [role=menuitem], [role=option], [onclick], [tabindex]:not([tabindex="-1"])';
                var els = document.querySelectorAll(sel);
                var items = [];
                for (var i = 0; i < els.length; i++) {{
                    var el = els[i];
                    var r = "{prefix}" + (i + 1);
                    el.setAttribute('data-ref', r);
                    var tag = (el.tagName || '').toLowerCase();
                    var type = el.getAttribute('type') || '';
                    var name = el.getAttribute('name') || '';
                    var text = (el.innerText || el.textContent || el.value || el.placeholder || el.getAttribute('aria-label') || '').trim().replace(/\s+/g, ' ').slice(0, 80);
                    items.push({{ ref: r, tag: tag, type: type, name: name, text: text }});
                }}
                return JSON.stringify(items);
            }})()"#
        );
        let json_str = page.evaluate(&js).map_err(|e| e.to_string())?;
        let items: Vec<InteractiveElementInfo> =
            serde_json::from_str(&json_str).unwrap_or_default();
        for item in &items {
            self.interactive_refs
                .insert(item.r#ref.clone(), format!("[data-ref=\"{}\"]", item.r#ref));
        }
        Ok(items)
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    let remaining = text.chars().count() - max_chars;
    format!("{head}\n...(truncated, {remaining} more chars)")
}

fn decode_data_url_html(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub async fn tool_navigate(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing 'url' parameter".to_string())?;
    if let Some(prof_name) = args.get("profile").and_then(Value::as_str) {
        state.profile_name = prof_name.to_string();
        state.stealth_profile = BrowserState::profile_from_name(Some(prof_name));
    }
    state.interactive_refs.clear();

    if url.starts_with("data:text/html") {
        let html_part = if let Some(idx) = url.find(',') {
            &url[idx + 1..]
        } else {
            ""
        };
        let decoded = decode_data_url_html(html_part);
        let new_page =
            Page::from_html_with_url(&decoded, "about:blank", Some(state.stealth_profile.clone()))
                .await
                .map_err(|e| format!("Failed to create page from data HTML: {e}"))?;
        state.page = Some(new_page);
    } else {
        let new_page = Page::navigate(url, state.stealth_profile.clone(), 30)
            .await
            .map_err(|e| format!("Failed to navigate to {url}: {e}"))?;
        state.page = Some(new_page);
    }

    let page = state.page.as_mut().unwrap();
    let title = page.title();
    let display_url = if url.starts_with("data:text/html") {
        url
    } else {
        page.url()
    };
    Ok(format!("Navigated to {display_url} — \"{title}\""))
}

pub fn tool_snapshot(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_TEXT_LIMIT);
    let items = state.rebuild_interactive_refs()?;
    let page = state.page_mut()?;
    let url = page.url().to_string();
    let title = page.title();
    let mut lines = Vec::new();
    lines.push(format!("URL: {url}"));
    lines.push(format!("Title: {title}\n"));
    lines.push("Interactive Elements:".to_string());
    if items.is_empty() {
        lines.push("  (none)".to_string());
    } else {
        for item in items {
            let mut desc = format!("  [{}] {}", item.r#ref, item.tag);
            if !item.r#type.is_empty() {
                desc.push_str(&format!("[type=\"{}\"]", item.r#type));
            }
            if !item.name.is_empty() {
                desc.push_str(&format!("[name=\"{}\"]", item.name));
            }
            if !item.text.is_empty() {
                desc.push_str(&format!(": \"{}\"", item.text));
            }
            lines.push(desc);
        }
    }
    lines.push("\nPage Text:".to_string());
    let text = page.text_content();
    lines.push(truncate(&text, max_chars));
    Ok(lines.join("\n"))
}

pub async fn tool_click(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let selector = state.resolve_target(args)?;
    let page = state.page_mut()?;
    let sel_json = serde_json::to_string(&selector).map_err(|e| e.to_string())?;
    let js = format!(
        r#"(function(){{
            var el = document.querySelector({sel_json});
            if (!el) return "error:element not found";
            try {{
                el.dispatchEvent(new MouseEvent('mousedown', {{bubbles: true, cancelable: true}}));
                el.dispatchEvent(new MouseEvent('mouseup', {{bubbles: true, cancelable: true}}));
                el.dispatchEvent(new MouseEvent('click', {{bubbles: true, cancelable: true}}));
                if (typeof el.click === 'function') {{
                    el.click();
                }}
            }} catch (e) {{
                return "error:" + e;
            }}
            return "ok";
        }})()"#
    );
    let res = page.evaluate(&js).map_err(|e| e.to_string())?;
    if res.starts_with("error:") {
        return Err(format!("Click failed on '{selector}': {res}"));
    }
    let navigated = state.settle_synthetic_navigation().await?;
    if navigated {
        let current_url = state
            .page
            .as_ref()
            .map(|p| p.url().to_string())
            .unwrap_or_default();
        Ok(format!("Clicked '{selector}' (navigated to {current_url})"))
    } else {
        Ok(format!("Clicked '{selector}'"))
    }
}

pub async fn tool_fill(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let selector = state.resolve_target(args)?;
    let value = args
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing 'value' parameter".to_string())?;
    let page = state.page_mut()?;
    let sel_json = serde_json::to_string(&selector).map_err(|e| e.to_string())?;
    let val_json = serde_json::to_string(value).map_err(|e| e.to_string())?;
    let js = format!(
        r#"(function(){{
            var el = document.querySelector({sel_json});
            if (!el) return "error:element not found";
            try {{
                if (typeof globalThis.__browserOxide_setFieldValue === 'function') {{
                    globalThis.__browserOxide_setFieldValue(el, "value", {val_json});
                }} else {{
                    el.value = {val_json};
                }}
                var evInput = new Event("input", {{bubbles: true}});
                if (typeof globalThis._markTrusted === 'function') globalThis._markTrusted(evInput);
                el.dispatchEvent(evInput);
                var evChange = new Event("change", {{bubbles: true}});
                if (typeof globalThis._markTrusted === 'function') globalThis._markTrusted(evChange);
                el.dispatchEvent(evChange);
            }} catch (e) {{
                return "error:" + e;
            }}
            return "ok";
        }})()"#
    );
    let res = page.evaluate(&js).map_err(|e| e.to_string())?;
    if res.starts_with("error:") {
        return Err(format!("Fill failed on '{selector}': {res}"));
    }
    state.settle_synthetic_navigation().await?;
    Ok(format!("Filled '{selector}' with value"))
}

pub async fn tool_type(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let selector = state.resolve_target(args)?;
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing 'text' parameter".to_string())?;
    let page = state.page_mut()?;
    let sel_json = serde_json::to_string(&selector).map_err(|e| e.to_string())?;
    let txt_json = serde_json::to_string(text).map_err(|e| e.to_string())?;
    let js = format!(
        r#"(function(){{
            var el = document.querySelector({sel_json});
            if (!el) return "error:element not found";
            try {{
                var toAppend = {txt_json};
                var current = el.value || "";
                for (var i = 0; i < toAppend.length; i++) {{
                    var ch = toAppend[i];
                    el.dispatchEvent(new KeyboardEvent('keydown', {{key: ch, bubbles: true}}));
                    el.dispatchEvent(new KeyboardEvent('keypress', {{key: ch, bubbles: true}}));
                    current += ch;
                    if (typeof globalThis.__browserOxide_setFieldValue === 'function') {{
                        globalThis.__browserOxide_setFieldValue(el, "value", current);
                    }} else {{
                        el.value = current;
                    }}
                    el.dispatchEvent(new KeyboardEvent('keyup', {{key: ch, bubbles: true}}));
                    var evInput = new Event("input", {{bubbles: true}});
                    if (typeof globalThis._markTrusted === 'function') globalThis._markTrusted(evInput);
                    el.dispatchEvent(evInput);
                }}
            }} catch (e) {{
                return "error:" + e;
            }}
            return "ok";
        }})()"#
    );
    let res = page.evaluate(&js).map_err(|e| e.to_string())?;
    if res.starts_with("error:") {
        return Err(format!("Type failed on '{selector}': {res}"));
    }
    state.settle_synthetic_navigation().await?;
    Ok(format!("Typed into '{selector}'"))
}

pub async fn tool_press_key(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing 'key' parameter".to_string())?;
    let target_expr = if args.get("ref").is_some() || args.get("selector").is_some() {
        let sel = state.resolve_target(args)?;
        let sel_json = serde_json::to_string(&sel).map_err(|e| e.to_string())?;
        format!("document.querySelector({sel_json})")
    } else {
        "(document.activeElement || document.body || document)".to_string()
    };
    let page = state.page_mut()?;
    let key_json = serde_json::to_string(key).map_err(|e| e.to_string())?;
    let js = format!(
        r#"(function(){{
            var target = {target_expr};
            if (!target) return "error:target not found";
            try {{
                var k = {key_json};
                target.dispatchEvent(new KeyboardEvent('keydown', {{key: k, bubbles: true, cancelable: true}}));
                if (k === 'Enter') {{
                    if (target.form && typeof target.form.requestSubmit === 'function') {{
                        target.form.requestSubmit(target.tagName.toLowerCase() === 'button' ? target : undefined);
                    }} else if (target.tagName && target.tagName.toLowerCase() === 'form' && typeof target.requestSubmit === 'function') {{
                        target.requestSubmit();
                    }}
                }}
                target.dispatchEvent(new KeyboardEvent('keyup', {{key: k, bubbles: true, cancelable: true}}));
            }} catch (e) {{
                return "error:" + e;
            }}
            return "ok";
        }})()"#
    );
    let res = page.evaluate(&js).map_err(|e| e.to_string())?;
    if res.starts_with("error:") {
        return Err(format!("Press key failed: {res}"));
    }
    state.settle_synthetic_navigation().await?;
    Ok(format!("Pressed key '{key}'"))
}

pub async fn tool_storage_state(state: &mut BrowserState) -> Result<String, String> {
    let page = state.page_mut()?;
    let val = page.export_storage_state().map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&val).map_err(|e| e.to_string())
}

pub async fn tool_set_storage_state(
    args: &Value,
    state: &mut BrowserState,
) -> Result<String, String> {
    let state_val = args.get("state").ok_or("Missing 'state' parameter")?;
    let page = state.page_mut()?;
    page.restore_storage_state(state_val)
        .map_err(|e| e.to_string())?;
    Ok("Storage state restored successfully.".to_string())
}

pub async fn tool_get_cookies(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let domain_filter = args.get("domain").and_then(Value::as_str);
    let cookies = if let Some(page) = state.page.as_ref() {
        page.cookies().await
    } else {
        browser_oxide::net::shared_session()
            .cookies
            .lock()
            .await
            .get_all_cookies()
    };
    let lines: Vec<String> = cookies
        .iter()
        .filter(|c| domain_filter.is_none() || c.domain.contains(domain_filter.unwrap()))
        .map(|c| {
            serde_json::to_string(&json!({
                "name": c.name,
                "value": c.value,
                "domain": c.domain,
                "path": c.path,
                "secure": c.secure,
                "http_only": c.http_only,
            }))
            .unwrap_or_default()
        })
        .collect();
    if lines.is_empty() {
        Ok("No cookies.".to_string())
    } else {
        Ok(lines.join("\n"))
    }
}

pub async fn tool_set_cookie(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .ok_or("Missing 'name' parameter")?;
    let value = args
        .get("value")
        .and_then(Value::as_str)
        .ok_or("Missing 'value' parameter")?;
    let domain = args
        .get("domain")
        .and_then(Value::as_str)
        .ok_or("Missing 'domain' parameter")?;
    let path = args.get("path").and_then(Value::as_str).unwrap_or("/");
    let secure = args.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let http_only = args
        .get("http_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let cookie = browser_oxide::net::CookieInfo {
        name: name.to_string(),
        value: value.to_string(),
        domain: domain.to_string(),
        path: path.to_string(),
        secure,
        http_only,
        same_site: String::new(),
        expires: None,
    };
    if let Some(page) = state.page.as_ref() {
        page.set_cookies(vec![cookie]).await;
    } else {
        browser_oxide::net::shared_session()
            .cookies
            .lock()
            .await
            .set_cookies_from_vec(vec![cookie]);
    }
    Ok(format!("Set cookie {name} on {domain}{path}"))
}

pub async fn tool_clear_cookies(state: &mut BrowserState) -> Result<String, String> {
    if let Some(page) = state.page.as_ref() {
        page.clear_cookies().await;
    } else {
        browser_oxide::net::shared_session()
            .cookies
            .lock()
            .await
            .clear_all();
    }
    Ok("Cleared all cookies.".to_string())
}

pub async fn tool_evaluate(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let js = args
        .get("js")
        .or_else(|| args.get("expression"))
        .and_then(Value::as_str)
        .ok_or("Missing 'js' or 'expression' parameter")?;
    let page = state.page_mut()?;
    let res = page.evaluate(js).map_err(|e| e.to_string())?;
    state.settle_synthetic_navigation().await?;
    Ok(res)
}

pub async fn tool_fetch_page(args: &Value, state: &mut BrowserState) -> Result<String, String> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or("Missing 'url' parameter")?;
    let format = args.get("format").and_then(Value::as_str).unwrap_or("text");
    let profile = state.stealth_profile.clone();
    let mut page = Page::navigate(url, profile, 30)
        .await
        .map_err(|e| e.to_string())?;
    let content = if format == "html" {
        page.content()
    } else {
        page.text_content()
    };
    let verdict = page.challenge_verdict();
    state.page = Some(page);
    state.interactive_refs.clear();
    Ok(format!("[Verdict: {}]\n{}", verdict.as_str(), content))
}

pub async fn tool_check_protection(
    args: &Value,
    state: &mut BrowserState,
) -> Result<String, String> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or("Missing 'url' parameter")?;
    let profile = state.stealth_profile.clone();
    let mut page = Page::navigate(url, profile, 30)
        .await
        .map_err(|e| e.to_string())?;
    let verdict = page.challenge_verdict();
    let is_challenge = verdict.is_challenge();
    let bytes = page.content().len();
    state.page = Some(page);
    state.interactive_refs.clear();
    let result = json!({
        "url": url,
        "verdict": verdict.as_str(),
        "is_challenge": is_challenge,
        "bytes": bytes,
    });
    Ok(serde_json::to_string_pretty(&result).unwrap_or_default())
}

pub async fn dispatch(
    method: &str,
    id: Value,
    params: &Value,
    state: &mut BrowserState,
) -> RpcResponse {
    match method {
        "initialize" => RpcResponse::ok(id, initialize_result()),
        "ping" => RpcResponse::ok(id, json!({})),
        "tools/list" => RpcResponse::ok(id, tools_list()),
        "tools/call" => handle_tool_call(id, params, state).await,
        _ => RpcResponse::err(id, -32601, format!("method not found: {method}")),
    }
}

async fn handle_tool_call(id: Value, params: &Value, state: &mut BrowserState) -> RpcResponse {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(Value::Null);

    let res = match name {
        "browser_navigate" => tool_navigate(&args, state).await,
        "browser_snapshot" => tool_snapshot(&args, state),
        "browser_click" => tool_click(&args, state).await,
        "browser_fill" => tool_fill(&args, state).await,
        "browser_type" => tool_type(&args, state).await,
        "browser_press_key" => tool_press_key(&args, state).await,
        "browser_storage_state" => tool_storage_state(state).await,
        "browser_set_storage_state" => tool_set_storage_state(&args, state).await,
        "browser_get_cookies" => tool_get_cookies(&args, state).await,
        "browser_set_cookie" => tool_set_cookie(&args, state).await,
        "browser_clear_cookies" => tool_clear_cookies(state).await,
        "browser_evaluate" | "evaluate" => tool_evaluate(&args, state).await,
        "fetch_page" => tool_fetch_page(&args, state).await,
        "check_protection" => tool_check_protection(&args, state).await,
        other => Err(format!("unknown tool: {other}")),
    };

    match res {
        Ok(text) => tool_ok(id, text),
        Err(msg) => tool_err(id, msg),
    }
}

pub fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
    })
}

pub fn tools_list() -> Value {
    let url_prop = json!({ "type": "string", "description": "Target URL to load" });
    let profile_prop = json!({
        "type": "string",
        "description": "Browser identity: chrome (default), firefox, iphone, pixel",
        "enum": ["chrome", "firefox", "iphone", "pixel"]
    });
    let ref_prop = json!({ "type": "string", "description": "Element reference from browser_snapshot (e.g. 'e1')" });
    let selector_prop =
        json!({ "type": "string", "description": "CSS selector fallback (e.g. '#search_btn')" });

    json!({
        "tools": [
            {
                "name": "browser_navigate",
                "description": "Navigate to a URL (HTTP, HTTPS, or data:text/html)",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": url_prop,
                        "profile": profile_prop,
                    },
                    "required": ["url"]
                }
            },
            {
                "name": "browser_snapshot",
                "description": "Snapshot the current page with interactive element references ([e1], [e2]...) and visible text",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "max_chars": { "type": "integer", "description": "Max text characters to include" }
                    }
                }
            },
            {
                "name": "browser_click",
                "description": "Click an interactive element by reference ('e1') or CSS selector",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ref": ref_prop,
                        "selector": selector_prop,
                    }
                }
            },
            {
                "name": "browser_fill",
                "description": "Fill an input/textarea with a value by ref or selector, dispatching input and change events",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ref": ref_prop,
                        "selector": selector_prop,
                        "value": { "type": "string", "description": "Value to set" }
                    },
                    "required": ["value"]
                }
            },
            {
                "name": "browser_type",
                "description": "Type text into an input element (appends text with keyboard events)",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ref": ref_prop,
                        "selector": selector_prop,
                        "text": { "type": "string", "description": "Text to type" }
                    },
                    "required": ["text"]
                }
            },
            {
                "name": "browser_press_key",
                "description": "Press a key (e.g. 'Enter', 'Tab', 'Escape') on an element or active document",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "Key name (Enter, Tab, Escape, etc.)" },
                        "ref": ref_prop,
                        "selector": selector_prop,
                    },
                    "required": ["key"]
                }
            },
            {
                "name": "browser_storage_state",
                "description": "Export session state (cookies + localStorage + sessionStorage) as a JSON object",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "browser_set_storage_state",
                "description": "Restore session state (cookies + localStorage + sessionStorage) from a JSON object",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "state": { "type": "object", "description": "Exported storage state object" }
                    },
                    "required": ["state"]
                }
            },
            {
                "name": "browser_get_cookies",
                "description": "Get cookies, optionally filtered by domain",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "domain": { "type": "string", "description": "Optional domain filter" }
                    }
                }
            },
            {
                "name": "browser_set_cookie",
                "description": "Set a cookie in the shared session jar",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "value": { "type": "string" },
                        "domain": { "type": "string" },
                        "path": { "type": "string", "description": "Default '/'" },
                        "secure": { "type": "boolean" },
                        "http_only": { "type": "boolean" }
                    },
                    "required": ["name", "value", "domain"]
                }
            },
            {
                "name": "browser_clear_cookies",
                "description": "Clear all cookies in the shared session jar",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "browser_evaluate",
                "description": "Evaluate a JavaScript expression in the active page",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "js": { "type": "string", "description": "JavaScript code to evaluate" },
                        "expression": { "type": "string", "description": "Alternative key for js" }
                    }
                }
            },
            {
                "name": "fetch_page",
                "description": "Render a URL and return its text or HTML content",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": url_prop,
                        "profile": profile_prop,
                        "format": { "type": "string", "enum": ["text", "html"], "description": "text (default) or html" }
                    },
                    "required": ["url"]
                }
            },
            {
                "name": "check_protection",
                "description": "Render a URL and report anti-bot protection verdict",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": url_prop,
                        "profile": profile_prop,
                    },
                    "required": ["url"]
                }
            }
        ]
    })
}

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    let mut reader = tokio::io::BufReader::new(stdin);
    let mut writer = stdout;

    let mut state = BrowserState::new(None);

    let mut line = String::new();
    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line).await?;
        if bytes_read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = RpcResponse::err(Value::Null, -32700, format!("parse error: {e}"));
                let mut body = serde_json::to_string(&err_resp)?;
                body.push('\n');
                writer.write_all(body.as_bytes()).await?;
                writer.flush().await?;
                continue;
            }
        };

        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        if id.is_null() && (method.starts_with("notifications/") || method == "initialized") {
            continue;
        }

        let response = dispatch(method, id, &params, &mut state).await;
        let mut body = serde_json::to_string(&response)?;
        body.push('\n');
        writer.write_all(body.as_bytes()).await?;
        writer.flush().await?;
    }
    Ok(())
}
