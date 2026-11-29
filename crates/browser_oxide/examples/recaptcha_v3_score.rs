//! reCAPTCHA v3 score harness.
//!
//! Zero-rebuild iteration:
//!   * probe logic  -> `examples/recaptcha_probe.js`, read at RUNTIME
//!   * engine JS    -> set BROWSER_OXIDE_JS_DIR=crates/browser_oxide/src/js_runtime/js
//!                     and BROWSER_OXIDE_DEBUG_IFRAME=1 for an iframe trace
//!
//! Usage:
//!   ./target/release/examples/recaptcha_v3_score [profile] [--sitekey K] [--action A]
//!
//! Env:
//!   RECAPTCHA_PAGE   page to test (default: cleantalk's v3 score test)
//!   RECAPTCHA_SITEKEY / RECAPTCHA_ACTION   passed to the probe
//!   RECAPTCHA_JS     probe file (default: examples/recaptcha_probe.js)
//!
//! Exits as soon as the probe reports a result.

use browser_oxide::Page;
use std::time::{Duration, Instant};

const DEFAULT_PAGE: &str = "https://cleantalk.org/recaptcha-v3-score-test";
const DEFAULT_JS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/recaptcha_probe.js");

fn main() {
    let mut profile_name = String::from("chrome");
    let mut args = std::env::args().skip(1).peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--sitekey" => {
                if let Some(v) = args.next() {
                    std::env::set_var("RECAPTCHA_SITEKEY", v);
                }
            }
            "--action" => {
                if let Some(v) = args.next() {
                    std::env::set_var("RECAPTCHA_ACTION", v);
                }
            }
            "--page" => {
                if let Some(v) = args.next() {
                    std::env::set_var("RECAPTCHA_PAGE", v);
                }
            }
            _ => profile_name = a,
        }
    }

    let page_url = std::env::var("RECAPTCHA_PAGE").unwrap_or_else(|_| DEFAULT_PAGE.to_string());
    let js_path = std::env::var("RECAPTCHA_JS").unwrap_or_else(|_| DEFAULT_JS.to_string());
    let probe =
        std::fs::read_to_string(&js_path).unwrap_or_else(|e| panic!("cannot read {js_path}: {e}"));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let local = tokio::task::LocalSet::new();

    local.block_on(&rt, async move {
        let profile = match profile_name.as_str() {
            "firefox" => browser_oxide::stealth::presets::firefox_135_macos(),
            "iphone" => browser_oxide::stealth::presets::iphone_15_pro_safari_18(),
            "android" => browser_oxide::stealth::presets::pixel_9_pro_chrome_148(),
            _ => browser_oxide::stealth::presets::chrome_148_macos(),
        };

        let t_nav = Instant::now();
        let mut page = Page::navigate(&page_url, profile, 5)
            .await
            .expect("navigation failed");
        let nav_ms = t_nav.elapsed().as_millis();

        let url = page.url().to_string();
        let title = page.title();
        let bytes = page.content().len();
        let verdict = page.challenge_verdict().as_str().to_string();

        let wrapped = format!(
            r#"
window.__probeResult = null;
try {{
  Promise.resolve({probe})
    .then(v => {{ window.__probeResult = String(v); }},
          e => {{ window.__probeResult = 'ERR ' + ((e && e.stack) || e); }});
}} catch (e) {{ window.__probeResult = 'SYNC-ERR ' + ((e && e.stack) || e); }}
"#
        );

        // Fire the probe, then poll. The page never goes idle (its own polling
        // timers keep firing), so `run_until_idle` would always burn its full
        // budget; polling short slices returns the moment the result lands.
        let t0 = Instant::now();
        let _ = page.evaluate(&wrapped);
        let mut result = String::from("null");
        let mut polls = 0u32;
        let mut stages: Vec<(String, u128)> = Vec::new();
        while t0.elapsed() < Duration::from_secs(75) {
            polls += 1;
            let _ = page
                .evaluate_async("void 0", Duration::from_millis(50))
                .await;
            if let Ok(st) = page.evaluate("String(window.__stage || '')") {
                let st = st.trim().to_string();
                if !st.is_empty() && stages.last().map(|(s, _)| s != &st).unwrap_or(true) {
                    stages.push((st, t0.elapsed().as_millis()));
                }
            }
            result = page
                .evaluate("String(window.__probeResult)")
                .unwrap_or_default();
            if result != "null" && !result.is_empty() {
                break;
            }
        }
        let probe_ms = t0.elapsed().as_millis();
        if std::env::var("RECAPTCHA_DEBUG").as_deref() == Ok("1") {
            eprintln!("polls={polls} probe={probe_ms}ms stages={stages:?}");
        }

        let heap_mb = page.v8_heap_used_bytes() as f64 / (1024.0 * 1024.0);
        eprintln!(
            "nav={nav_ms}ms probe={probe_ms}ms v8heap={heap_mb:.1}MB url={url} bytes={bytes} verdict={verdict} title={title:?}"
        );

        // One-line summary; full JSON on stdout for the record.
        if let Ok(v) = deno_core::serde_json::from_str::<deno_core::serde_json::Value>(&result) {
            let score = v.get("score").cloned().unwrap_or(deno_core::serde_json::Value::Null);
            let token_len = v
                .get("tokenLen")
                .and_then(|t| t.as_u64())
                .unwrap_or(0);
            let ok = !score.is_null();
            println!(
                "[STATUS: {}] token={} chars | score={} | probe={}ms",
                if ok { "OK" } else { "NO SCORE" },
                token_len,
                score,
                probe_ms
            );
        } else {
            println!("[STATUS: RAW] {result}");
        }
        println!("{result}");

        if std::env::var("RECAPTCHA_DEBUG").as_deref() == Ok("1") {
            if let Ok(v) = page.evaluate("String(JSON.stringify(globalThis.__iflog||[]))") {
                eprintln!("IFLOG {v}");
            }
            if let Ok(v) = page.evaluate("String(JSON.stringify(globalThis.__probeLogs||[]))") {
                eprintln!("PROBELOGS {v}");
            }
        }
    });
}
