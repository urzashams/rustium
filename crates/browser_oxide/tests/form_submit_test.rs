use browser_oxide::Page;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct TestServer {
    pub base_url: String,
    pub post_received_body: Arc<tokio::sync::Mutex<String>>,
    #[allow(dead_code, reason = "Tracks total requests served by test server")]
    pub req_count: Arc<AtomicUsize>,
    pub css_requests: Arc<AtomicUsize>,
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
        let css_requests = Arc::new(AtomicUsize::new(0));
        let css_requests_clone = css_requests.clone();

        let handle = tokio::spawn(async move {
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let body_store = post_body_clone.clone();
                let counter = req_count_clone.clone();
                let css_counter = css_requests_clone.clone();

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
                            r#"<!DOCTYPE html><html><body>
                                <form id="login_form" action="/login" method="POST">
                                    <input name="username" value="admin">
                                    <input name="role" value="engineer">
                                    <button id="sub" type="submit">Go</button>
                                </form>
                                <form id="get_form" action="/search" method="GET">
                                    <input name="q" value="browser_oxide">
                                    <button id="search_btn" type="submit">Search</button>
                                </form>
                                <a id="about_link" href="/about">About Us</a>
                                <form id="prevented_form" action="/secret" method="POST" onsubmit="event.preventDefault()">
                                    <input name="secret" value="hidden">
                                    <button id="prevented_btn" type="submit">Send</button>
                                </form>
                            </body></html>"#
                                .to_string(),
                        )
                    } else if req_str.starts_with("POST /login") {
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
                                "<!DOCTYPE html><html><body><h1>Login Success: {}</h1></body></html>",
                                body_part
                            ),
                        )
                    } else if req_str.starts_with("GET /search") {
                        let path = req_str
                            .lines()
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("");
                        (
                            "200 OK",
                            format!(
                                "<!DOCTYPE html><html><body><h1>Search Result: {}</h1></body></html>",
                                path
                            ),
                        )
                    } else if req_str.starts_with("GET /styled") {
                        ("200 OK", "<html><head><link rel='stylesheet' href='/page.css'></head><body><div class='target'>Hello</div></body></html>".to_string())
                    } else if req_str.starts_with("GET /page.css") {
                        css_counter.fetch_add(1, Ordering::SeqCst);
                        ("200 OK", ".target { color: rgb(255, 0, 0); }".to_string())
                    } else if req_str.starts_with("GET /about") {
                        (
                            "200 OK",
                            "<!DOCTYPE html><html><body><h1>About Page Reached</h1></body></html>"
                                .to_string(),
                        )
                    } else {
                        ("404 Not Found", "Not Found".to_string())
                    };

                    let response = format!(
                        "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        resp_body.len(),
                        resp_body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });

        Self {
            base_url,
            post_received_body,
            req_count,
            css_requests,
            _handle: handle,
        }
    }
}

#[tokio::test]
async fn navigation_does_not_fetch_stylesheets() {
    let _deferred = browser_oxide::stylesheet_collector::defer_stylesheets_for_thread();
    let server = TestServer::start().await;
    let url = format!("{}/styled", server.base_url);
    let profile = browser_oxide::stealth::chrome_148_linux();
    let mut page = Page::navigate_pure(&url, profile, 1).await.unwrap();
    assert_eq!(server.css_requests.load(Ordering::SeqCst), 0);
    page.navigate_warm(&url).await.unwrap();
    assert_eq!(server.css_requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn iframe_navigation_does_not_fetch_stylesheets() {
    let _deferred = browser_oxide::stylesheet_collector::defer_stylesheets_for_thread();
    let server = TestServer::start().await;
    let url = format!("{}/styled", server.base_url);
    let profile = browser_oxide::stealth::chrome_148_linux();
    let client = browser_oxide::net::HttpClient::shared(&profile).unwrap();
    let _iframe = browser_oxide::iframe::ChildIframe::from_url(
        browser_oxide::dom::NodeId::from_raw(1),
        &url,
        &client,
        Some(&profile),
    )
    .await
    .unwrap();
    assert_eq!(server.css_requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stylesheets_load_only_when_requested_for_screenshot() {
    let _deferred = browser_oxide::stylesheet_collector::defer_stylesheets_for_thread();
    let server = TestServer::start().await;
    let url = format!("{}/index.html", server.base_url);
    let profile = browser_oxide::stealth::chrome_148_linux();
    let client = browser_oxide::net::HttpClient::shared(&profile).unwrap();
    let mut page = Page::from_html("<html><body></body></html>", None)
        .await
        .unwrap();
    page.reload_html_async(
        "<html><head><style>.target { color: blue }</style><link rel='stylesheet' href='/page.css'></head><body><div class='target'></div></body></html>",
        &url,
        Some(&client),
    ).await;
    assert_eq!(server.req_count.load(Ordering::SeqCst), 0);
    let stylesheets = page.load_screenshot_stylesheets(&client).await.unwrap();
    assert_eq!(server.req_count.load(Ordering::SeqCst), 1);
    assert!(stylesheets[0].contains("color: blue"));
    assert!(stylesheets[1].contains("rgb(255, 0, 0)"));
    let preview = page
        .render_screenshot_preview(&client, 320, 240)
        .await
        .unwrap();
    assert_eq!(server.css_requests.load(Ordering::SeqCst), 2);
    let image = image::load_from_memory(&preview).unwrap();
    assert_eq!((image.width(), image.height()), (320, 240));
}

#[tokio::test]
async fn deferred_navigation_does_not_compute_inline_styles() {
    let _deferred = browser_oxide::stylesheet_collector::defer_stylesheets_for_thread();
    let mut page = Page::from_html(
        "<div id='target' style='width: 37px; color: red'>test</div>",
        None,
    )
    .await
    .unwrap();
    assert_ne!(
        page.evaluate("getComputedStyle(document.getElementById('target')).color")
            .unwrap(),
        "red"
    );
    assert_ne!(
        page.evaluate("document.getElementById('target').getBoundingClientRect().width")
            .unwrap(),
        "37"
    );
}

#[tokio::test]
async fn test_form_post_submit() {
    let server = TestServer::start().await;
    let index_url = format!("{}/index.html", server.base_url);

    // Initial page load
    let mut page = Page::from_html_with_url(
        r#"<!DOCTYPE html><html><body>
            <form id="login_form" action="/login" method="POST">
                <input name="username" value="admin">
                <input name="role" value="engineer">
                <button id="sub" type="submit">Go</button>
            </form>
        </body></html>"#,
        &index_url,
        None,
    )
    .await
    .unwrap();

    // Click submit button via JS
    page.evaluate("document.getElementById('sub').click()")
        .unwrap();

    // Settle synthetic navigation
    let navigated = page.settle_synthetic_navigation().await.unwrap();
    assert!(navigated, "settle_synthetic_navigation should return true");

    // Verify page content updated with POST response
    let content = page.content();
    assert!(
        content.contains("Login Success: username=admin") && content.contains("role=engineer"),
        "Expected login response in page content, got: {}",
        content
    );

    // Verify server received correct POST body
    let server_body = server.post_received_body.lock().await.clone();
    assert_eq!(server_body, "username=admin&role=engineer");
}

#[tokio::test]
async fn test_form_get_submit() {
    let server = TestServer::start().await;
    let index_url = format!("{}/index.html", server.base_url);

    let mut page = Page::from_html_with_url(
        r#"<!DOCTYPE html><html><body>
            <form id="get_form" action="/search" method="GET">
                <input name="q" value="browser_oxide">
                <button id="search_btn" type="submit">Search</button>
            </form>
        </body></html>"#,
        &index_url,
        None,
    )
    .await
    .unwrap();

    page.evaluate("document.getElementById('search_btn').click()")
        .unwrap();

    let navigated = page.settle_synthetic_navigation().await.unwrap();
    assert!(navigated);

    let content = page.content();
    assert!(
        content.contains("Search Result: /search?q=browser_oxide"),
        "Expected search result in content, got: {}",
        content
    );
}

#[tokio::test]
async fn test_anchor_link_click() {
    let server = TestServer::start().await;
    let index_url = format!("{}/index.html", server.base_url);

    let mut page = Page::from_html_with_url(
        r#"<!DOCTYPE html><html><body>
            <a id="about_link" href="/about">About Us</a>
        </body></html>"#,
        &index_url,
        None,
    )
    .await
    .unwrap();

    page.evaluate("document.getElementById('about_link').click()")
        .unwrap();

    let navigated = page.settle_synthetic_navigation().await.unwrap();
    assert!(navigated);

    let content = page.content();
    assert!(
        content.contains("About Page Reached"),
        "Expected about page content, got: {}",
        content
    );
}

#[tokio::test]
async fn test_form_request_submit_prevent_default() {
    let server = TestServer::start().await;
    let index_url = format!("{}/index.html", server.base_url);

    let mut page = Page::from_html_with_url(
        r#"<!DOCTYPE html><html><body>
            <form id="prevented_form" action="/secret" method="POST" onsubmit="event.preventDefault()">
                <input name="secret" value="hidden">
                <button id="prevented_btn" type="submit">Send</button>
            </form>
        </body></html>"#,
        &index_url,
        None,
    )
    .await
    .unwrap();

    page.evaluate("document.getElementById('prevented_btn').click()")
        .unwrap();

    let navigated = page.settle_synthetic_navigation().await.unwrap();
    assert!(
        !navigated,
        "Navigation should not occur when submit event is preventDefault'd"
    );
}
