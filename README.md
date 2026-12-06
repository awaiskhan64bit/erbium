# Erbium Browser

A RAM-lean browser shell written in Rust. Chromium renders the web; Rust runs everything else.

Not a Chromium rewrite. Chromium is ~35M lines of C++ and the engine itself stays where it is (WebView2 on Windows). What Erbium owns in Rust is the whole shell around it: process, window, tabs, toolbar, navigation, history, and the resource policy that keeps memory small.

Named after erbium, a lanthanide: heavy chemistry, small footprint.

## Features (v0.2)

- Toolbar with address/search bar and back/forward/reload, drawn by a local HTML page whose state lives in Rust (IPC, no framework).
- Multi-tab management in Rust: every tab has its own bounded history, but all tabs share one engine view, so opening tabs costs kilobytes, not renderer processes.
- Google as the search engine: anything that is not a URL becomes a Google search.
- Shortcuts: none yet, the toolbar buttons do the work.

## Architecture

```
+----------------------------------------------+
| erbium.exe (Rust)                            |
|  - CLI flags, URL normalization              |
|  - bounded navigation history               |
|  - tabs, toolbar protocol, IPC              |
|  - window + webview lifecycle               |
|  - popup / autofill / devtools policy       |
+--------------------+-------------------------+
                     | wry (Rust binding)
+--------------------v-------------------------+
| Chromium engine (WebView2)                   |
|  - HTML/CSS/JS, rendering, networking        |
+----------------------------------------------+
```

Rust crates used: [`tao`](https://crates.io/crates/tao) for the window and event loop, [`wry`](https://crates.io/crates/wry) for the webview surface.

## RAM strategy

The peer of a browser like this is Electron or a full Chromium build. The levers Erbium pulls:

- **One webview, one window.** No per-tab renderer sprawl, no extension processes.
- **Bounded history.** `HISTORY_CAP = 256` URLs per tab, oldest dropped first. A browser can remember forever; this one deliberately does not.
- **No popups.** `window.open` is denied instead of spawning more webviews.
- **Autofill off.** Less retained state, less memory.
- **Shared engine runtime.** WebView2 is a shared Chromium runtime, not a bundled browser.
- **Private mode on demand.** `--private` runs incognito, so nothing accumulates on disk.

Target: a lightweight 200MB-class working set for normal browsing, versus the multi-process blowup of a full browser. It is a webview, so Chromium's own footprint is the floor.

## Build

Requires Rust, plus a C++ linker on Windows:

- MSVC toolchain: Visual Studio Build Tools with the "Desktop development with C++" workload, or
- GNU toolchain: `rustup default stable-x86_64-pc-windows-gnu` with mingw-w64.

```
cargo build --release
cargo test
```

### Windows without MSVC

No Visual Studio Build Tools? The GNU toolchain works with the linker bundled in Rust:

```
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal
rustup default stable-x86_64-pc-windows-gnu
```

`.cargo/config.toml` pins `linker = "rust-lld"` for that target. No system-wide install needed.

## Usage

```
erbium                    # opens the home page
erbium example.com        # bare domains get https://
erbium "rust browser"     # anything else becomes a search
erbium --private site.com # incognito
erbium --devtools site.com
erbium --mem site.com    # print shell + WebView2 tree working set every 5 s
```

## Roadmap

- Keyboard shortcuts (Ctrl+L, Alt+Left/Right)
- Tabs that suspend when hidden, instead of staying resident
- Request blocking at the wry navigation hook
- Session restore with a hard cap

## License

MIT
