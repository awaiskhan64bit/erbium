# Rust Engine Inventory

**Date:** 2026-12-06
**Scope:** Chromium's major subsystems against the Rust ecosystem, and what it means for Erbium.
**Verdict in one line:** Rust has already won the parser, style, and networking-library layers; it has credible pieces for graphics, media, and IPC; it has no answer to V8, Blink layout, or a browser-grade GPU and sandbox stack.

## What this is (and is not)

This is a research map, not a rewrite of the WebView2 engine Erbium uses. Erbium's engine is Microsoft's Chromium-based [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/) runtime, and nothing here proposes replacing it: the inventory exists to show which Rust components are mature enough to own around the edges of a WebView2 app, and which "port Chromium to Rust" ideas are really decade-scale engine projects. The only actionable output is the ranked Erbium list at the end.

## Reading the scores

| Score | Meaning |
| --- | --- |
| 5 | A Rust implementation is already production-grade; a port is mostly integration |
| 4 | Strong Rust coverage; the remaining gaps are tractable |
| 3 | Real Rust components exist, but a complete port is multi-year work |
| 2 | Partial or experimental; a complete port is decade-scale research |
| 1 | No credible Rust path; it would mean reimplementing a state-of-the-art system |

## At a glance

| # | Chromium subsystem | Best Rust today | Maturity | Score |
| --- | --- | --- | --- | --- |
| 1 | HTML parser (Blink) | html5ever, lol_html | Production library | 5 |
| 2 | CSS parser (Blink) | cssparser, selectors, lightningcss | Production library | 5 |
| 3 | Style resolution (Blink) | Stylo (Firefox) | Shipping in Firefox | 5 |
| 4 | Layout (Blink) | Servo layout, Taffy | Experimental / partial | 2 |
| 5 | Painting (Blink) | Vello, tiny-skia, resvg, lyon | Usable, not browser-grade | 3 |
| 6 | Compositing (cc/viz) | WebRender (Firefox), wgpu | Shipping in Firefox | 3 |
| 7 | JavaScript (V8) | Boa, rquickjs, oxc, swc | Hobby engine, production tooling | 1 |
| 8 | Graphics (Skia) | skia-safe, tiny-skia, Vello, resvg | Bindings plus partial renderers | 3 |
| 9 | Networking | hyper, rustls, quinn, neqo, hickory-dns | Production libraries | 4 |
| 10 | Media | symphonia, mp4parse, rav1e, webrtc-rs, str0m | Mixed | 3 |
| 11 | GPU process | wgpu, ash, windows-rs | Usable | 3 |
| 12 | Sandboxing and IPC | ipc-channel, postcard, libseccomp, windows-rs | Pieces | 3 |

## 1. HTML parser

Blink has a streaming tokenizer and a tree builder implementing the full WHATWG error-recovery algorithm, plus speculative preload scanning and `document.write`.

- **[html5ever](https://github.com/servo/html5ever)** (Servo) is a complete WHATWG parser, mature and used by Servo, Blitz, `scraper`, and many tools.
- **[lol_html](https://github.com/cloudflare/lol-html)** (Cloudflare) is a streaming HTML rewriter used in production; excellent for rewriting, not a DOM.
- **[scraper](https://github.com/causal-agent/scraper)** pairs html5ever with CSS selectors and a small read-only DOM; ideal for extraction, not for a browser DOM.

Maturity: production library. The remaining work is DOM integration, scripting hooks, and performance at Chromium scale, not the parsing algorithm.

**Score: 5.**

## 2. CSS parser

Blink parses the full CSS syntax, error recovery, at-rules, and value grammars.

- **[cssparser](https://github.com/servo/rust-cssparser)** (Servo) is the parser used by Stylo and Servo.
- **[selectors](https://github.com/servo/servo/tree/main/components/selectors)** (Servo) handles selector parsing and matching.
- **[lightningcss](https://github.com/parcel-bundler/lightningcss)** (Parcel) is a production CSS parser, transformer, and minifier.

Maturity: production.

**Score: 5.**

## 3. Style resolution

The cascade, computed values, inheritance, and invalidation.

- **Stylo** is Servo's style system, shipped in Firefox since 2017 (Quantum CSS). It is the strongest existence proof that a core browser subsystem can be Rust.
- It is not a standalone drop-in library: it expects a DOM trait implementation and a lot of glue. [Blitz](https://github.com/DioxusLabs/blitz) shows it can be embedded outside Gecko, but that is a project in itself.

Maturity: shipping in Firefox.

**Score: 5.**

## 4. Layout

LayoutNG handles block and inline flow, flex, grid, tables, floats, fragmentation, writing modes, and line breaking.

- **Servo layout** is experimental and incomplete; it does not ship.
- **[Taffy](https://github.com/DioxusLabs/taffy)** implements flexbox, grid, and block layout for UI, and is used by Blitz and Bevy UI. It is not a web layout engine: no tables, no full inline formatting.
- **[parley](https://github.com/linebender/parley)**, **[rustybuzz](https://github.com/harfbuzz/rustybuzz)**, and **[cosmic-text](https://github.com/pop-os/cosmic-text)** cover text layout, shaping, and line breaking well.

Maturity: no shipping full web layout engine in Rust. This is the hardest subsystem to port because the specification is enormous and its edge cases are visual and combinatorial.

**Score: 2.**

## 5. Painting

Blink builds display lists; Skia rasterizes them on CPU or GPU.

- **[Vello](https://github.com/linebender/vello)** (Linebender) is a GPU compute 2D renderer used by Xilem and Blitz.
- **[tiny-skia](https://github.com/RazrFalcon/tiny-skia)** is a production-quality CPU 2D rasterizer, used by resvg.
- **[resvg](https://github.com/linebender/resvg)** is a widely used SVG renderer built on tiny-skia.
- **[lyon](https://github.com/nical/lyon)** tessellates paths; [kurbo](https://github.com/linebender/kurbo) and [peniko](https://github.com/linebender/peniko) cover curves, colors, and gradients.

Maturity: usable for UI and SVG; not a browser paint pipeline (no full CSS paint semantics, filters, and blending at scale).

**Score: 3.**

## 6. Compositing

Chromium's `cc` and `viz` build and composite layers on the GPU.

- **[WebRender](https://github.com/servo/webrender)** shipped in Firefox, originally for Servo; it is a production GPU compositor and renderer. The repository now lives inside mozilla-central.
- **[wgpu](https://github.com/gfx-rs/wgpu)** is the GPU abstraction underneath much of the Rust graphics stack.
- Caveat: WebRender is deeply integrated with Gecko and Servo. It is not a library you drop into a WebView2 app.

Maturity: shipping in Firefox. Great component, poor extraction story.

**Score: 3.**

## 7. JavaScript (V8)

V8 is a parser, an interpreter, two JIT tiers, a generational GC, and a WebAssembly engine.

- **[oxc](https://github.com/oxc-project/oxc)** and **[swc](https://github.com/swc-project/swc)** are production-grade JS/TS parsers and transforms. Rust is already excellent at JS tooling.
- **[Boa](https://github.com/boa-dev/boa)** is a JS engine in Rust. It passes a substantial part of test262 but is interpreter-class in performance and not web-compatible at the edges.
- **[rquickjs](https://github.com/DelSkayn/rquickjs)** binds [QuickJS](https://bellard.org/quickjs/), a small embeddable engine, not V8.
- [Deno](https://github.com/denoland/deno) embeds V8 and [Bun](https://github.com/oven-sh/bun) embeds JavaScriptCore. The Rust runtime layer is real; the engine is not Rust.

Maturity: tooling production, engine hobby. Sub-scores: parser 4, interpreter 2, JIT 1.

**Score: 1.**

## 8. Graphics (Skia)

Skia is the C++ 2D renderer used by Chrome, Android, and Flutter.

- **[skia-safe](https://github.com/rust-skia/rust-skia)** is a binding to Skia, not a port.
- **tiny-skia** is a pure-Rust CPU subset; **Vello** is a GPU renderer with a different architecture.
- The font and text stack is genuinely strong in Rust: [rustybuzz](https://github.com/harfbuzz/rustybuzz) is a HarfBuzz port, with [cosmic-text](https://github.com/pop-os/cosmic-text), [swash](https://github.com/dfrg/swash), and [fontdue](https://github.com/mooman219/fontdue).

Maturity: partial.

**Score: 3.**

## 9. Networking

Chromium's network stack covers URL loading, HTTP/1.1, HTTP/2, HTTP/3 and QUIC, TLS, cookies, cache, proxy, DNS, and certificate verification.

- **[hyper](https://github.com/hyperium/hyper)** (HTTP/1 and HTTP/2), **[h2](https://github.com/hyperium/h2)**, **[quinn](https://github.com/quinn-rs/quinn)** (QUIC), and **[neqo](https://github.com/mozilla/neqo)** (Mozilla's QUIC and HTTP/3, shipping in Firefox).
- **[rustls](https://github.com/rustls/rustls)** (TLS), **[hickory-dns](https://github.com/hickory-dns/hickory-dns)** (DNS), **[url](https://github.com/servo/rust-url)**, and **[reqwest](https://github.com/seanmonstar/reqwest)**.
- Missing browser-specific policy: proxy configuration, OS certificate stores, cache semantics, captive portals, Safe Browsing, and integration with a browser process model.

Maturity: production libraries.

**Score: 4.**

## 10. Media

Chromium's media stack has demuxers, software and hardware decoders, an audio pipeline, capture, and WebRTC.

- **[symphonia](https://github.com/pdeljanov/Symphonia)** does pure-Rust audio demux and decode.
- **[mp4parse-rust](https://github.com/mozilla/mp4parse-rust)** is Firefox's MP4 demuxer.
- **[rav1e](https://github.com/xiph/rav1e)** is an AV1 encoder; video decoding still belongs to C decoders (dav1d) or platform hardware.
- **[webrtc-rs](https://github.com/webrtc-rs/webrtc)** is a pure-Rust WebRTC stack; **[str0m](https://github.com/str0m/str0m)** is a smaller implementation used in Matrix's Element Call.
- **[cpal](https://github.com/RustAudio/cpal)** covers audio I/O.

Maturity: mixed.

**Score: 3.**

## 11. GPU process

Chromium's GPU process hosts the driver, command buffers, Viz, ANGLE, and Dawn, and is sandboxed.

- **[wgpu](https://github.com/gfx-rs/wgpu)** is a WebGPU implementation used by Firefox's WebGPU, Deno, and Bevy, with Vulkan, Metal, and DX12 backends.
- **[ash](https://github.com/ash-rs/ash)** (Vulkan), **[metal-rs](https://github.com/gfx-rs/metal-rs)**, and **[windows-rs](https://github.com/microsoft/windows-rs)** (D3D12) cover the native APIs.
- What Rust does not replace: the vendor driver and the OS sandbox around it.

Maturity: usable.

**Score: 3.**

## 12. Sandboxing and IPC

Chromium uses [Mojo](https://chromium.googlesource.com/chromium/src/+/main/mojo/) for IPC and a multi-process sandbox: seccomp-bpf on Linux, AppContainer and Job objects on Windows, Seatbelt on macOS.

- **[ipc-channel](https://github.com/servo/ipc-channel)** (Servo), **[postcard](https://github.com/jamesmunns/postcard)** or **[rkyv](https://github.com/rkyv/rkyv)** for serialization, and **[tokio](https://github.com/tokio-rs/tokio)** for async plumbing.
- **[libseccomp](https://github.com/libseccomp-rs/libseccomp-rs)** bindings and **[windows-rs](https://github.com/microsoft/windows-rs)** for the OS primitives.
- Rust improves memory safety inside the sandboxed process; it does not replace the OS sandbox mechanism or Mojo's IDL and tooling.

Maturity: pieces.

**Score: 3.**

## Production reality

- Firefox is the proof: Stylo (style), WebRender (compositing), mp4parse (MP4), neqo (HTTP/3), wgpu (WebGPU), and smaller components ship in a real browser. After roughly a decade, Gecko's layout and JS engine are still C++.
- Chromium now permits and builds some Rust (GN and CXX interop, for example the QR code generator), but Blink, V8, Skia, and the network stack remain C++.
- [Servo](https://servo.org), [Blitz](https://github.com/DioxusLabs/blitz), and [Verso](https://github.com/versotile-org/verso) are the serious Rust engine efforts. None is a shipping general-purpose browser.

## The honest ranking

- **Basically done in Rust (5):** HTML parsing, CSS parsing, style resolution.
- **Strong libraries, not a browser (4):** networking.
- **Real components, years of integration (3):** painting, compositing, the Skia subset, media, the GPU layer, sandbox and IPC.
- **Decade-plus (2):** layout.
- **No credible path (1):** a V8-class JavaScript engine.

## If you were serious

### For a real engine

1. Build on Servo, Blitz, Stylo, WebRender, Taffy, Vello, and wgpu. Do not start by porting Chromium; the result would be a new browser, not a port.
2. Fund layout work in Servo and Blitz. It is the bottleneck.
3. Embed V8 or JavaScriptCore behind a Rust host (the Deno model) instead of writing an engine.
4. Use rustls, hyper, and neqo for networking.
5. Use platform media decoders and WebRTC only where a Rust stack already ships.

### For Erbium, ranked

1. **Reader mode with html5ever and scraper.** Highest value, lowest risk: it is pure Rust parsing over HTML the WebView already rendered, and it never touches the engine. Inject the result as an overlay with `textContent`, not markup.
2. **Erbium-owned network fetches with reqwest and rustls.** For update checks, reader-mode fetches, or a download helper. Leave WebView2's network stack alone.
3. **SVG and icon rendering with resvg and tiny-skia.** Useful if Erbium draws any of its own chrome or illustrations.
4. **A text stack with cosmic-text, rustybuzz, and swash.** Only if Erbium grows a custom overlay or native toolbar that must measure and draw text.
5. **CSS tooling with cssparser or lightningcss.** For validating and normalizing user stylesheets before injection.
6. **A wgpu overlay.** Only after a concrete product need (annotations, GPU effects, video overlay). It is a large dependency and a large maintenance surface.

### Never attempt

| Attempt | Why not |
| --- | --- |
| Replace WebView2 with Servo or Blitz | Not a drop-in engine; years of compatibility work, and a worse product today |
| Write a JavaScript engine | V8 is decades of JIT and GC work; Boa is not close |
| Write a full CSS layout engine | The hardest subsystem, with no shipping Rust precedent |
| Port Skia | Huge surface; tiny-skia and Vello cover subsets, not parity |
| Rewrite Mojo or the sandbox | OS-specific, enormous, and invisible to a WebView2 app |
| Rebuild media playback | Platform codecs and hardware decode are C, and that is fine |

**Bottom line:** the honest "port Chromium to Rust" is a new browser built from Servo-era parts, and the honest Erbium move is to embed Rust only where it already wins: parsing, text, and small isolated services.
