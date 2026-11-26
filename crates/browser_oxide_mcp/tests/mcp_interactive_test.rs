use browser_oxide_mcp::{dispatch, BrowserState};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct TestServer {
    pub base_url: String,
    pub post_received_body: Arc<tokio::sync::Mutex<String>>,
    pub req_count: Arc<AtomicUsize>,
    _handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let post_received_body = Arc::new(tokio::sync::Mutex::new(String::new()));
        let post_body_clone = post_received_body.clone();
        let req_count = Arc::new(AtomicUsize::new(0));
        let req_count_clone = req_count.clone();

        let handle = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let body_store = post_body_clone.clone();
                let counter = req_count_clone.clone();

                tokio::spawn(async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let mut buf = vec![0u8; 8192];
                    let n = match socket.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req_str = String::from_utf8_lossy(&buf[..n]);

                    let (status, resp_body) = if req_str.starts_with("GET / ")
                        || req_str.starts_with("GET /index.html")
                    {
                        (
                            "200 OK",
                            r#"<!DOCTYPE html><html><head><title>BrowserOxide Search</title></head><body>
                                <h1>Search Engine</h1>
                                <form id="search_form" action="/search" method="POST">
                                    <input id="q_input" name="q" value="">
                                    <button id="search_btn" type="submit">Submit Search</button>
                                </form>
                            </body></html>"#
                                .to_string(),
                        )
                    } else if req_str.starts_with("POST /search") {
                        let body_part = if let Some(idx) = req_str.find("\r\n\r\n") {
                            req_str[idx + 4..].to_string()
                        } else {
                            String::new()
                        };
                        {
                            let mut store = body_store.lock().await;
                            *store = body_part.clone();
                        }
                        (
                            "200 OK",
                            format!(
                                "<!DOCTYPE html><html><head><title>Results</title></head><body><h1>Search Results for: {}</h1></body></html>",
                                body_part
                            ),
                        )
                    } else {
                        ("404 Not Found", "Not Found".to_string())
                    };

                    let response = format!(
                        "HTTP/1.1 {}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        resp_body.len(),
                        resp_body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });

        TestServer {
            base_url,
            post_received_body,
            req_count,
            _handle: handle,
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn test_mcp_interactive_flow() {
    let server = TestServer::start().await;
    let mut state = BrowserState::new(None);

    let test_html = format!(
        r#"<!DOCTYPE html><html><head><title>BrowserOxide Search</title></head><body>
            <h1>Search Engine</h1>
            <form id="search_form" action="{}/search" method="POST">
                <input id="q_input" name="q" value="">
                <button id="search_btn" type="submit">Submit Search</button>
            </form>
        </body></html>"#,
        server.base_url
    );
    let nav_url = format!("data:text/html,{}", test_html);

    // 1. browser_navigate to test html page
    let nav_res = dispatch(
        "tools/call",
        json!(1),
        &json!({
            "name": "browser_navigate",
            "arguments": { "url": &nav_url }
        }),
        &mut state,
    )
    .await;
    let nav_val = nav_res.result.expect("navigate result");
    assert_eq!(nav_val["isError"], false, "navigate failed: {nav_val:?}");
    let nav_text = nav_val["content"][0]["text"].as_str().unwrap();
    assert!(nav_text.contains("BrowserOxide Search"));

    // 2. browser_snapshot -> extract refs for input and button
    let snap_res = dispatch(
        "tools/call",
        json!(2),
        &json!({
            "name": "browser_snapshot",
            "arguments": {}
        }),
        &mut state,
    )
    .await;
    let snap_val = snap_res.result.expect("snapshot result");
    assert_eq!(snap_val["isError"], false);
    let snap_text = snap_val["content"][0]["text"].as_str().unwrap();
    assert!(snap_text.contains("Interactive Elements:"));
    assert!(snap_text.contains("Submit Search"));

    // Find ref for input: line containing [e...] and input or name="q"
    let input_ref = snap_text
        .lines()
        .find(|line| {
            line.contains('[')
                && line.contains(']')
                && (line.contains("name=\"q\"") || line.contains("input"))
        })
        .and_then(|line| {
            let start = line.find('[')?;
            let end = line.find(']')?;
            Some(line[start + 1..end].to_string())
        })
        .expect("must find input ref in snapshot");

    // Find ref for button: line containing [e...] and "Submit Search"
    let button_ref = snap_text
        .lines()
        .find(|line| line.contains('[') && line.contains(']') && line.contains("Submit Search"))
        .and_then(|line| {
            let start = line.find('[')?;
            let end = line.find(']')?;
            Some(line[start + 1..end].to_string())
        })
        .expect("must find button ref in snapshot");

    assert_ne!(input_ref, button_ref);

    // 3. browser_fill with "browser oxide"
    let fill_res = dispatch(
        "tools/call",
        json!(3),
        &json!({
            "name": "browser_fill",
            "arguments": {
                "ref": &input_ref,
                "value": "browser oxide"
            }
        }),
        &mut state,
    )
    .await;
    let fill_val = fill_res.result.expect("fill result");
    assert_eq!(fill_val["isError"], false, "fill failed: {fill_val:?}");

    // Verify input value via JS
    let check_val = state
        .page
        .as_mut()
        .unwrap()
        .evaluate("document.getElementById('q_input').value")
        .unwrap();
    assert_eq!(check_val, "browser oxide");

    // 4. browser_click on submit button
    let click_res = dispatch(
        "tools/call",
        json!(4),
        &json!({
            "name": "browser_click",
            "arguments": { "ref": &button_ref }
        }),
        &mut state,
    )
    .await;
    let click_val = click_res.result.expect("click result");
    assert_eq!(click_val["isError"], false, "click failed: {click_val:?}");

    let post_body = server.post_received_body.lock().await.clone();
    assert!(
        post_body.contains("q=browser+oxide") || post_body.contains("q=browser oxide"),
        "server must receive POST body with query: {post_body}"
    );

    let current_url = state.page.as_ref().unwrap().url().to_string();
    assert!(
        current_url.contains("/search"),
        "url should be /search: {current_url}"
    );

    // 5. browser_storage_state export
    let storage_res = dispatch(
        "tools/call",
        json!(5),
        &json!({
            "name": "browser_storage_state",
            "arguments": {}
        }),
        &mut state,
    )
    .await;
    let storage_val = storage_res.result.expect("storage_state result");
    assert_eq!(storage_val["isError"], false);
    let storage_text = storage_val["content"][0]["text"].as_str().unwrap();
    let parsed_storage: Value = serde_json::from_str(storage_text).expect("valid JSON export");
    assert!(parsed_storage.get("cookies").is_some());
    assert!(parsed_storage.get("origins").is_some());

    // 6. Cookie tools test
    let set_cookie_res = dispatch(
        "tools/call",
        json!(6),
        &json!({
            "name": "browser_set_cookie",
            "arguments": {
                "name": "mcp_token",
                "value": "secret999",
                "domain": "127.0.0.1",
                "path": "/"
            }
        }),
        &mut state,
    )
    .await;
    let set_cookie_val = set_cookie_res.result.expect("set cookie result");
    assert_eq!(set_cookie_val["isError"], false);

    let get_cookie_res = dispatch(
        "tools/call",
        json!(7),
        &json!({
            "name": "browser_get_cookies",
            "arguments": { "domain": "127.0.0.1" }
        }),
        &mut state,
    )
    .await;
    let get_cookie_val = get_cookie_res.result.expect("get cookies result");
    assert_eq!(get_cookie_val["isError"], false);
    let cookies_text = get_cookie_val["content"][0]["text"].as_str().unwrap();
    assert!(cookies_text.contains("mcp_token"));
    assert!(cookies_text.contains("secret999"));

    let clear_cookie_res = dispatch(
        "tools/call",
        json!(8),
        &json!({
            "name": "browser_clear_cookies",
            "arguments": {}
        }),
        &mut state,
    )
    .await;
    let clear_cookie_val = clear_cookie_res.result.expect("clear cookies result");
    assert_eq!(clear_cookie_val["isError"], false);

    let get_after_clear = dispatch(
        "tools/call",
        json!(9),
        &json!({
            "name": "browser_get_cookies",
            "arguments": { "domain": "127.0.0.1" }
        }),
        &mut state,
    )
    .await;
    let after_clear_text = get_after_clear.result.unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(after_clear_text.contains("No cookies."));

    // 7. Test browser_press_key on active document
    let press_key_res = dispatch(
        "tools/call",
        json!(10),
        &json!({
            "name": "browser_press_key",
            "arguments": { "key": "Enter" }
        }),
        &mut state,
    )
    .await;
    let press_key_val = press_key_res.result.expect("press_key result");
    assert_eq!(press_key_val["isError"], false);

    assert!(server.req_count.load(Ordering::SeqCst) >= 1);
}
