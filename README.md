# Rustium

Rustium is a headless browser for Linux built on the [BrowserOxide](https://github.com/yfedoseev/browser_oxide) Rust engine. It serves a subset of the Chrome DevTools Protocol (CDP) so automation clients can control it over WebSocket.

Rustium supports page navigation, JavaScript evaluation, DOM interaction, PNG screenshots, persistent cookies, and concurrent CDP connections. CDP method coverage varies, so check the commands your client uses.

## Download

The [GitHub Releases](https://github.com/urzashams/rustium/releases) page provides a Linux x86-64 archive and a SHA-256 checksum. Extract the archive and run the `rustium` executable.

## Build from source on Ubuntu

Install a current stable Rust toolchain from [rustup](https://rustup.rs/) and the native build dependencies.

```sh
sudo apt-get update
sudo apt-get install -y build-essential clang cmake libclang-dev libfontconfig1-dev libfreetype6-dev ninja-build pkg-config
git clone https://github.com/urzashams/rustium.git
cd rustium
cargo build --locked --release -p browser_oxide --bin rustium
```

The executable is at `target/release/rustium`. The first build downloads Rust dependencies and native engine libraries.

## Run

```sh
./target/release/rustium --port 9222 --profile-dir ./rustium-profile
```

For a downloaded release, replace `./target/release/rustium` with `./rustium`. The CDP server listens on localhost. To discover the browser WebSocket endpoint, query it from another terminal.

```sh
curl -fsS http://127.0.0.1:9222/json/version
```

Use the returned `webSocketDebuggerUrl` with your CDP client. The profile stores cookies across restarts. Keep the CDP endpoint local to trusted clients and keep the profile directory private.

## Releases

Tags named `rustium-vX.Y.Z` trigger the Rustium release workflow. The workflow builds and starts the binary on Ubuntu 22.04, checks CDP discovery, and publishes the archive and its checksum. The older `v*` tags track BrowserOxide releases.

## License

Rustium builds on BrowserOxide by Yury Fedoseev and contributors. The project is licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
