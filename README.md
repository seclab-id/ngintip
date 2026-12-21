# Ngintip

Intercepting HTTP(S) proxy in the style of Burp / Caido. Engine in Rust (tokio, hyper, rustls, rcgen), with two front ends over it: a desktop GUI in Tauri 2 with Svelte 5, and a command line binary that needs no desktop at all.

## Run

```bash
./run.sh          # macOS/Linux: install deps if needed, start dev mode
./run.sh build    # bundle .app / .dmg / .deb / .AppImage
.\run.ps1         # Windows (PowerShell)
```

Needs Rust (stable) and Node.js 22.12+. On Linux also `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`.

The command line binary needs none of that, not even Node:

```bash
cargo build --release -p ngintip-cli    # target/release/ngintip
ngintip proxy --port 8080 --project engagement.ngintip
ngintip mcp --stdio --project engagement.ngintip
ngintip project info engagement.ngintip
```

The proxy listens on `127.0.0.1:8080`. Point your client at it and trust the root CA (generated on first run); Settings has copy-paste steps for every platform, or open `http://127.0.0.1:8080/` through the proxy to download it.

## Features

- **Proxy** - HTTP/HTTPS (MITM), HTTP/2 via ALPN, WebSocket (`ws`/`wss`), streaming bodies, upstream HTTP/SOCKS5 proxy, invisible mode for non-proxy-aware clients, optional Basic auth.
- **History** - virtualized table, scope, full-text body search (FTS5), sitemap tree, notes/colours, raw/pretty/preview viewers, export to HAR and Burp XML.
- **Intercept** - hold and edit requests and responses (forward / edit / drop), original-vs-edited compare, safe body rewriting (Content-Length and encoding handled).
- **Repeater** - tabbed, with groups, history, beautify, and request/response capture.
- **Intruder** - Sniper / Battering ram / Pitchfork / Cluster bomb with per-position wordlists.
- **Match & Replace** - regex rules on request/response lines, headers and bodies, with a standalone tester.
- **Passive Scan** - built-in rules flag issues on captured traffic.
- **Decoder** - Base64, URL, HTML entities, hex, JWT, and hashes (MD5, SHA-1/256/512).
- **Comparer** - word/byte diff of two requests or responses.
- **Extensions** - Python hooks that edit requests/responses in flight, with per-extension scope and a venv manager.
- **MCP server** - exposes History to an AI client (local, `127.0.0.1` only); read flows, set notes and highlight colours. Also over stdin/stdout from the CLI, which needs no socket.
- **Projects** - one SQLite `.ngintip` file per project; history, scope, rules and Repeater tabs are saved and remembered.
- **Command line** - `ngintip`: the proxy, the same MCP tools and project create/read/export/delete, with no webview linked in, so it runs on a server or in a container.
- Light/dark themes, an in-app Logs view, a built-in test echo server, and a Guide page documenting every feature and shortcut.

## Test

```bash
cargo test --workspace   # Rust: engine, CLI, and end-to-end (real proxy in front of a local origin)
npm test                 # Vitest: lib units + full-UI smoke test (jsdom, fake backend)
```

CI runs both on Linux, macOS and Windows. The engine and the CLI are also tested in a job with
no desktop toolchain installed, which is what keeps them free of it: anything in `ngintip-core`
or `ngintip-cli` that reaches for Tauri fails there.

## Layout

```
crates/ngintip-core   the engine: proxy, TLS, store, MCP, extensions, project format
crates/ngintip-cli    the `ngintip` binary. No Tauri, no webview, no Node
src-tauri             the desktop app: #[tauri::command] wrappers and the window
src                   the Svelte front end
```
