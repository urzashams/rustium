use browser_oxide::protocol::{CdpRequest, CdpSession};
use browser_oxide::Page;

#[tokio::test]
async fn call_function_waits_for_promise_and_returns_value() {
    let mut page = Page::from_html("<html><body></body></html>", None)
        .await
        .unwrap();
    let mut session = CdpSession::new();
    let request: CdpRequest = serde_json::from_value(serde_json::json!({
        "id": 1,
        "method": "Runtime.callFunctionOn",
        "params": {
            "functionDeclaration": "async (value) => ({ answer: await Promise.resolve(value) })",
            "arguments": [{"value": 42}],
            "returnByValue": true,
            "awaitPromise": true
        }
    }))
    .unwrap();
    let (response, _) = session.handle_request(&mut page, &request, None).await;
    let response: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["result"]["result"]["value"]["answer"], 42);
}
