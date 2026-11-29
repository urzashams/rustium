//! Rustium headless browser with Chrome DevTools Protocol (CDP) server.

use std::env;
use std::path::PathBuf;

/// Persistent profile directory used for the cookie jar when the caller does
/// not provide one. Keeping cookies on disk means a login (and 2FA) survives
/// a browser restart, which the eMAG playbook relies on.
fn default_profile_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("RUSTIUM_PROFILE_DIR") {
        return Some(PathBuf::from(dir));
    }
    if let Some(base) = env::var_os("XDG_DATA_HOME") {
        return Some(PathBuf::from(base).join("rustium").join("profile"));
    }
    env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("rustium")
            .join("profile")
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut port = 9222u16;
    let args: Vec<String> = env::args().collect();
    let mut profile_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if let Some(val) = arg.strip_prefix("--remote-debugging-port=") {
            if let Ok(p) = val.parse::<u16>() {
                port = p;
            }
        } else if let Some(val) = arg.strip_prefix("--port=") {
            if let Ok(p) = val.parse::<u16>() {
                port = p;
            }
        } else if let Some(val) = arg.strip_prefix("--profile-dir=") {
            profile_dir = Some(PathBuf::from(val));
        } else if arg == "--profile-dir" && i + 1 < args.len() {
            i += 1;
            profile_dir = Some(PathBuf::from(&args[i]));
        } else if (arg == "--port" || arg == "-p") && i + 1 < args.len() {
            i += 1;
            if let Ok(p) = args[i].parse::<u16>() {
                port = p;
            }
        }
        i += 1;
    }

    // Persist the cookie jar across runs unless the caller chose a path.
    if env::var_os("BROWSER_OXIDE_COOKIE_JAR").is_none() {
        if let Some(dir) = profile_dir.or_else(default_profile_dir) {
            if std::fs::create_dir_all(&dir).is_ok() {
                env::set_var("BROWSER_OXIDE_COOKIE_JAR", dir.join("cookies.json"));
            }
        }
    }

    let server = browser_oxide::protocol::CdpServer::start_navigable(port)?;
    let actual_port = server.port();

    // Chrome outputs to stderr for Puppeteer's launcher regex
    eprintln!("DevTools listening on ws://127.0.0.1:{actual_port}/devtools/browser");
    println!("Rustium CDP server running on ws://127.0.0.1:{actual_port}");

    // Wait for termination signal (SIGINT or SIGTERM)
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
    }
    println!("Rustium shutting down...");

    drop(server);
    Ok(())
}
