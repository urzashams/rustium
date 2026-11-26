//! Entry point for browser-oxide-mcp binary.

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to create Tokio runtime");
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async {
        if let Err(e) = browser_oxide_mcp::run().await {
            eprintln!("MCP server exited with error: {e}");
        }
    });
}
