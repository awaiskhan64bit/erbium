# Rendering in Erbium: WebView2 pipeline, switches, and host knobs

Scope: Erbium on Windows, wry 0.58.2, tao 0.38.0, WebView2 (Chromium/Edge) runtime. This is a documentation and source review only; nothing was built or installed.

Sources are listed at the end. Short forms used below:

- **MS process model**: Microsoft Learn, *Process model for WebView2 apps*.
- **MS performance**: Microsoft Learn, *Performance best practices for WebView2 apps*.
- **MS flags**: Microsoft Learn, *WebView2 browser flags*.
- **MS hosting**: Microsoft Learn, *Windowed vs. Visual hosting of WebView2*.
- **MS controller**: Microsoft Learn, *ICoreWebView2Controller* (Win32).
- **MS controller2**: Microsoft Learn, *ICoreWebView2Controller2* (Win32).
- **MS env options**: Microsoft Learn, *ICoreWebView2EnvironmentOptions* (Win32).
- **wry source**: local crate source for wry 0.58.2, `src/lib.rs` and `src/webview2/mod.rs`.
- **Chromium switches**: Chromium `content_switches.cc`, `gpu_switches.cc`, `ui/gl/gl_switches.cc`.

## 1. The rendering pipeline at a high level

### Hosting mode: windowed HWND, not DirectComposition

Erbium calls `WebViewBuilder::build_as_child(&window)`. In wry 0.58.2 that reaches `new_as_child` -> `new_in_hwnd(..., is_child = true)`, which:

1. Creates a child container HWND with `WS_CHILD | WS_CLIPCHILDREN` (plus `WS_VISIBLE` when visible). See wry `src/webview2/mod.rs:273-314`.
2. Calls `CreateCoreWebView2Controller(hwnd, ...)` (or `CreateCoreWebView2ControllerWithOptions` on newer runtimes). See `src/webview2/mod.rs:439-470`.

That is **Windowed hosting** in Microsoft's terms: "WebView2 content is hosted directly in a window; that is, an HWND." The OS delivers input to the WebView2.

DirectComposition and `Windows.UI.Composition` are documented for **Window to Visual hosting** and **Visual hosting**, where the app owns a `IDCompositionVisual` or a `Windows.UI.Composition.Visual` tree. wry 0.58.2 has no `CoreWebView2CompositionController` path at all (no matches in its source), so Erbium is not in that mode. The Windows desktop compositor (DWM) still composites the final top-level window, as it does for every window on modern Windows. Whether Chromium uses DirectComposition internally for its own presentation surface is an implementation detail that WebView2 does not document as part of the host contract.

### Processes involved

Microsoft's process model doc says WebView2 uses the same model as Edge. A WebView2 process group contains:

- one **browser process**,
- one or more **renderer processes**,
- helper processes such as the **GPU process** and the audio service.

Erbium creates two WebView2 controls (toolbar and content). If they use the same user data folder and the same environment options, they share the browser process and the GPU process; renderer processes can still be separate per site/origin because of Site Isolation. Microsoft's doc describes exactly this sharing behavior.

The Chrome architecture article that Microsoft links to summarizes the roles: the browser process coordinates, the renderer process handles "anything inside of the tab", and the GPU process "handles GPU tasks in isolation from other processes".

### Where a frame is produced and composited

At a high level, and mixing WebView2 documentation with Chromium's general architecture:

```
HTML/CSS/JS
  -> renderer process: Blink parse, style, layout, paint
  -> renderer compositor thread: layer tree, property trees, compositor frames
  -> raster: CPU raster workers, or GPU raster via the GPU process
  -> GPU process: Viz display compositor aggregates quads and draws the frame
  -> WebView2 presentation surface inside the child HWND
  -> DWM composites the top-level window
```

Chromium's own docs put the compositor and raster threads in the renderer process and the GPU work in the GPU process. The exact split changes across Chromium versions. What matters for a host is that the renderer does layout and paint, the GPU process owns the accelerated compositing and presentation path, and the final window is composited by DWM.

### What happens by default

WebView2 is **GPU accelerated by default**. Microsoft's performance doc is explicit:

> Don't disable the use of the GPU by WebView2, for rendering (via the `disable-gpu` flag), except when you're troubleshooting. By default, WebView2 uses the GPU for rendering. The use of the GPU by WebView2 is critical for performance.

So the default is the fast path. Every switch below is a deviation from it.

## 2. GPU and software-rendering switches

Only two of these are in Microsoft's WebView2 flag list: `disable-gpu` and `disable-gpu-driver-bug-workarounds`. The others are Chromium switches that may be passed through `AdditionalBrowserArguments`, but they are not part of the WebView2 contract. Microsoft's flags page warns that flags can be removed or changed at any time and should not be used in production.

| Switch | Exists for WebView2? | What it changes | Trade | Impact on a text-heavy browser |
| --- | --- | --- | --- | --- |
| `--disable-gpu` | Yes, documented in MS flags. | Disables GPU hardware acceleration. "If a software renderer isn't in place, the GPU process doesn't launch." | Frees GPU buffers and driver memory; moves compositing and raster work to the CPU. | Bad default. Long text pages scroll and repaint on the CPU, which raises CPU load and reduces smoothness. Use only to diagnose a GPU/driver problem. |
| `--disable-gpu-compositing` | Not in MS flags. Not found in current Chromium `content`, `viz`, `cc`, `gpu`, or `ui/gfx` switch definitions. | Historically forced software compositing while leaving GPU raster possible. | Would copy every composited frame through the CPU; lower GPU memory, much higher CPU and latency. | Treat as unsupported/no-op on current runtimes. Do not use. |
| `--disable-software-rasterizer` | Chromium switch exists (`content_switches.cc`), not in MS flags. | Removes the software (SwiftShader) fallback rasterizer. | No RAM saving in the normal GPU case; if the GPU is unavailable or blocklisted, content may not paint at all. | Dangerous. It can turn a slow page into a blank page. Do not use. |
| `--use-angle=swiftshader` | Chromium switch exists (`ui/gl/gl_switches.cc`), not in MS flags. | Forces the SwiftShader software GL implementation. | Much lower GPU use; much higher CPU; software rasterization and shading. | Bad for text-heavy pages. Scrolling and large repaints become CPU-bound. |
| `--disable-gpu-driver-bug-workarounds` | Yes, documented in MS flags. | Keeps the GPU but bypasses Chromium's driver bug workarounds. | Can fix a specific driver bug or visual artifact; risks crashes, hangs, or corruption on other drivers. | Not a general optimization. Use only after identifying a specific buggy driver, and revert if unstable. |
| `--disable-gpu-rasterization` | Chromium switch (`gpu_switches.cc`), not in MS flags. | Rasterizes on the CPU while keeping GPU compositing. | Lower GPU memory for raster tiles; higher CPU. | Mixed. Text glyph raster may be fine on CPU, but full-page scroll raster becomes CPU-bound. Do not change without measurements. |
| `--enable-gpu-rasterization` | Chromium switch (`gpu_switches.cc`), not in MS flags. | Requests GPU rasterization. | Uses GPU memory for tiles; can be faster for large repaints. | Usually already the default where supported. Passing it is unlikely to help. |
| `--in-process-gpu` | Chromium switch (`content_switches.cc`), not in MS flags. | Runs GPU work inside the browser process. | One fewer process, slightly lower overhead; loses GPU process isolation. | Bad for responsiveness: GPU or driver stalls can block the browser process. Do not use. |

### Forced software rendering: which route is which

- **Documented, simplest:** `--disable-gpu`. This is the route Microsoft acknowledges, and it is explicitly a troubleshooting route.
- **Forced software GL:** `--use-angle=swiftshader`. This is a Chromium-level knob, not a WebView2 one.
- **Not software rendering:** `--disable-software-rasterizer`. It removes the software fallback. Combining it with `--disable-gpu` can leave nothing able to paint.
- **Obsolete/unsupported:** `--disable-gpu-compositing`. Do not build a strategy around it.

For a text-heavy browser, none of these is a good production trade. The only defensible reason to touch the GPU path is a reproducible driver bug, and then the narrowest switch is `--disable-gpu-driver-bug-workarounds`, not `--disable-gpu`.

## 3. Host-side knobs that affect rendering cost

### Transparency and background color

wry maps `with_transparent(true)` to `DefaultBackgroundColor = (0, 0, 0, 0)` on Windows (except Windows 7). `with_background_color` is ignored when transparent is set. See wry `src/lib.rs:952-976` and `src/webview2/mod.rs:139-143, 500-510`.

Microsoft's `ICoreWebView2Controller2` reference says `DefaultBackgroundColor` is the color "WebView renders underneath all web content". With a transparent value, "WebView will render hosting app content as the background." Only alpha 0 or 255 is accepted; semi-transparent values fail with `E_INVALIDARG`.

Is transparent more expensive? Microsoft does not publish a quantified cost. The documented behavior is that the host's content must show through, which means alpha blending instead of an opaque surface. That is extra work and it loses the opaque presentation fast path. For a text-heavy browser, keep the WebView opaque. Use an opaque background color that matches the page theme instead, to avoid a white flash between navigations.

### Visibility

`ICoreWebView2Controller::put_IsVisible(FALSE)` makes the WebView "transparent and is not rendered". Microsoft's reference adds:

- For performance, set it to `FALSE` when the app window is minimized and back to `TRUE` when restored.
- "There are CPU and memory benefits when the page is hidden." Chromium throttles animations and timers, and WebView2 purges some caches.

wry exposes this as `WebView::set_visible(bool)`, which calls both `ShowWindow` and `controller.SetIsVisible` (`src/webview2/mod.rs:1703-1717`). wry also exposes `set_memory_usage_level(MemoryUsageLevel)` on Windows (`src/lib.rs:2399-2434`), which maps to `CoreWebView2.MemoryUsageTargetLevel`.

### Bounds and resize

`ICoreWebView2Controller::put_Bounds` sets the WebView rectangle relative to the parent HWND. wry's `set_bounds` does two things on every call (`src/webview2/mod.rs:1662-1687`):

1. `controller.SetBounds(...)`
2. `SetWindowPos(...)` on the container HWND

Any size change changes the viewport, so Blink reflows and the compositor re-rasters damaged tiles. That is inherent. What is avoidable is calling it with the same bounds repeatedly, calling it while the window is minimized (Erbium currently computes a negative content height when `size.height == 0`), or calling it for a hidden WebView.

If bounds and zoom change together, `ICoreWebView2Controller::SetBoundsAndZoomFactor` is atomic and avoids intermediate renderings, per the controller reference. wry does not expose that directly, but `controller()` does.

### Window styles and composition

- wry's container uses `WS_CHILD | WS_CLIPCHILDREN`. Keeping `WS_CLIPCHILDREN` on the parent avoids the parent painting over child content.
- Avoid `WS_EX_COMPOSITED` on the host window. Win32 documents it as double-buffering all descendants, which can eliminate flicker but costs performance.
- Avoid layered/transparent host windows for an opaque WebView. tao's `with_transparent(true)` sets up a layered/DWM blur path; that is not the windowed WebView2 fast path.
- `WS_EX_NOREDIRECTIONBITMAP` belongs with composition-based hosting, not the windowed WebView2 used here.
- Do not toggle the WebView's visibility or bounds on every unrelated event. Each call crosses into the WebView2 runtime.

### Two WebViews, DPI, and process count

Erbium has two WebView2 controls. Each is a full browser control with its own renderer even when the browser and GPU processes are shared. A native toolbar, or a toolbar rendered inside the content page, would remove one surface and one renderer. That is an architecture change, not a flag.

DPI is another host-side detail: `toolbar_h` is computed once in physical pixels. On a `ScaleFactorChanged` event it should be recomputed, otherwise the toolbar and content bounds are wrong after moving to a monitor with a different scale factor.

## 4. What wry 0.58.2 exposes

The Windows builder extension trait is `wry::WebViewBuilderExtWindows` (`src/lib.rs:1791`). The two relevant methods are:

```rust
fn with_additional_browser_args<S: Into<String>>(self, additional_args: S) -> Self;
fn with_environment(self, environment: ICoreWebView2Environment) -> Self;
```

- `with_additional_browser_args` is the zero-extra-dependency path. It sets `additionalBrowserArguments` on the `CoreWebView2EnvironmentOptions` that wry creates (`src/webview2/mod.rs:374-395`).
- `with_environment` lets the host supply a pre-created `ICoreWebView2Environment`. wry does not re-export `webview2_com`, so using it requires adding `webview2-com` and `windows` as direct dependencies and creating the environment yourself with `CreateCoreWebView2EnvironmentWithOptions`.

**Important:** wry's default arguments are replaced, not merged, when you call `with_additional_browser_args`. wry normally passes:

```text
--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection
--autoplay-policy=no-user-gesture-required   (when autoplay is enabled)
--proxy-server=...                         (when a proxy is configured)
```

If you override, include whatever defaults you still want. Microsoft's env-options reference notes that `--enable-features` and `--disable-features` are merged with WebView2's built-in features, while most other switches are last-one-wins.

Other wry APIs relevant to rendering:

```rust
// Builder
pub fn with_transparent(self, transparent: bool) -> Self;
pub fn with_background_color(self, background_color: RGBA) -> Self; // RGBA = (u8, u8, u8, u8)
pub fn with_visible(self, visible: bool) -> Self;
pub fn with_bounds(self, bounds: Rect) -> Self;

// WebView
pub fn set_bounds(&self, bounds: Rect) -> Result<()>;
pub fn set_visible(&self, visible: bool) -> Result<()>;
pub fn set_background_color(&self, background_color: RGBA) -> Result<()>;

// Windows-only extension
fn controller(&self) -> ICoreWebView2Controller;
fn webview(&self) -> ICoreWebView2;
fn set_memory_usage_level(&self, level: MemoryUsageLevel) -> Result<()>;
```

## 5. Verdict: top 3 rendering-related changes

### 1. Hide and lower the WebViews when the window is minimized

**Why:** Microsoft explicitly recommends this, and it is the largest documented CPU/memory win that Erbium is currently missing. The current `Resized` handler runs on minimize with `size == (0, 0)` and computes a negative content height.

**API:** `WebView::set_visible`, `wry::WebViewExtWindows::set_memory_usage_level`.

**Expected effect:** stops painting, lets Chromium throttle animations/timers, and lowers the memory target while minimized. No visual change when restored.

```rust
use wry::{MemoryUsageLevel, WebViewExtWindows};

Event::WindowEvent { event: WindowEvent::Resized(size), .. } => {
    if size.width == 0 || size.height == 0 {
        if let Some(w) = shell.content.borrow().as_ref() {
            let _ = w.set_visible(false);
            let _ = w.set_memory_usage_level(MemoryUsageLevel::Low);
        }
        if let Some(w) = shell.toolbar.borrow().as_ref() {
            let _ = w.set_visible(false);
        }
    } else {
        // resize path below
    }
}
```

If you prefer an explicit check, tao 0.38 has `Window::is_minimized()`. The zero-size check is enough because tao maps `WM_SIZE`/`SIZE_MINIMIZED` to `Resized(PhysicalSize::new(0, 0))`.

### 2. Resize only when the bounds actually change, and never while hidden

**Why:** every `set_bounds` call is a COM call plus `SetWindowPos`, and a size change forces reflow and re-raster. Duplicate `Resized` events and hidden-window events are pure waste.

**API:** `WebView::set_bounds`.

**Expected effect:** removes redundant layout/raster work and the negative-height case. It does not remove the unavoidable reflow during a live window drag.

```rust
let mut last_size = (0u32, 0u32);

Event::WindowEvent { event: WindowEvent::Resized(size), .. } => {
    if size.width == 0 || size.height == 0 {
        // hide path from item 1
    } else if (size.width, size.height) != last_size {
        last_size = (size.width, size.height);
        if let Some(w) = shell.content.borrow().as_ref() {
            let _ = w.set_visible(true);
            let _ = w.set_memory_usage_level(MemoryUsageLevel::Normal);
            let _ = w.set_bounds(rect(
                0.0,
                toolbar_h,
                size.width as f64,
                size.height as f64 - toolbar_h,
            ));
        }
        if let Some(w) = shell.toolbar.borrow().as_ref() {
            let _ = w.set_visible(true);
            let _ = w.set_bounds(rect(0.0, 0.0, size.width as f64, toolbar_h));
        }
    }
}
```

Also recompute `toolbar_h` on `ScaleFactorChanged`; the current code computes it once.

### 3. Keep the GPU path and keep the WebView opaque

**Why:** these are the two biggest rendering levers, and the correct action is not to break them. Erbium currently passes no GPU flags and does not enable transparency, which is right.

**API:** none for GPU; if you set a background color, `WebViewBuilder::with_background_color(RGBA)` or `WebView::set_background_color`.

**Expected effect:** keeps text rasterization, scrolling, and compositing on the GPU, and keeps an opaque presentation surface. `--disable-gpu` would trade GPU memory for CPU load and worse smoothness on long text pages.

```rust
// Keep this opaque (alpha 255). On Windows, wry forces any nonzero alpha to 255.
let builder = WebViewBuilder::new()
    .with_background_color((250, 250, 250, 255));

// If you ever add browser arguments, preserve wry's defaults and never add --disable-gpu.
// use wry::WebViewBuilderExtWindows;
let builder = builder.with_additional_browser_args(
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
     --autoplay-policy=no-user-gesture-required",
);
```

Do not add `--disable-gpu`, `--disable-gpu-compositing`, `--disable-software-rasterizer`, `--use-angle=swiftshader`, or `--in-process-gpu` to a production browser. They are either unsupported, counterproductive, or both.

### Honorable mention, not top 3

The toolbar is a second WebView2. Consolidating it into the content page or a native toolbar would remove one renderer and one composited surface. That is a real resource win for a "RAM-lean" browser, but it is an architecture change rather than a small rendering tweak.

## Sources

- Microsoft Learn, *Process model for WebView2 apps*: https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model
- Microsoft Learn, *Performance best practices for WebView2 apps*: https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/performance
- Microsoft Learn, *WebView2 browser flags*: https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags
- Microsoft Learn, *Windowed vs. Visual hosting of WebView2*: https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/windowed-vs-visual-hosting
- Microsoft Learn, *ICoreWebView2Controller* (Win32): https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller
- Microsoft Learn, *ICoreWebView2Controller2* (Win32): https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller2
- Microsoft Learn, *ICoreWebView2EnvironmentOptions* (Win32): https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2environmentoptions
- Chrome, *Inside look at modern web browser*, parts 1 and 3: https://developer.chrome.com/blog/inside-browser-part1 and https://developer.chrome.com/blog/inside-browser-part3
- wry 0.58.2 source: `C:\Users\awais\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\wry-0.58.2\src\lib.rs` and `...\src\webview2\mod.rs`
- webview2-com 0.39.1 source: `...\webview2-com-0.39.1\src\options.rs`
- tao 0.38.0 source: `...\tao-0.38.0\src\platform_impl\windows\event_loop.rs` and `window_state.rs`
- Chromium switch definitions: https://raw.githubusercontent.com/chromium/chromium/main/content/public/common/content_switches.cc, `gpu/config/gpu_switches.cc`, `ui/gl/gl_switches.cc`
