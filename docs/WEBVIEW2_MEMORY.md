# WebView2 memory tuning for the erbium shell

Research notes for the `erbium` Rust shell (wry 0.58.2, tao 0.38.0, prebuilt Chromium
runtime WebView2). The WebView2 engine source is not available and cannot be modified;
everything below is host-side control only.

Date: 2026-12-06.

## Bottom line

- The host controls **how many WebView2 process groups and controls exist**, **whether
  hidden ones are suspended**, and **which features/media/JS run**. It does not control
  Chromium's process model, V8 heap policy, GPU memory, or the browser process baseline.
- WebView2 has exactly two documented memory-management APIs: **MemoryUsageTargetLevel**
  (`Low`/`Normal`) and **TrySuspend/Resume**. Use one of them, not both.
- Microsoft explicitly says browser flags are for development/diagnostics, not production.
  Prefer the supported APIs.
- wry 0.58.2 exposes both the memory-level API and the raw WebView2 COM interfaces, so
  everything WebView2 offers is reachable from Rust.

## 1. wry 0.58.2 `WebViewBuilder` options that touch memory or CPU

Source: <https://docs.rs/wry/0.58.2/wry/struct.WebViewBuilder.html> (verified against the
local source at `wry-0.58.2/src/webview2/mod.rs`).

| wry API (exact) | What it does on WebView2 | Memory/CPU effect | Verdict |
| --- | --- | --- | --- |
| `with_incognito(bool)` | `ICoreWebView2ControllerOptions::SetIsInPrivateModeEnabled` | Isolates profile data; no documented RSS reduction | Data isolation, not a memory lever |
| `with_background_throttling(BackgroundThrottlingPolicy)` | **Nothing on Windows** (wry docs: "Linux / Windows / Android: Unsupported") | None | Ignore; use suspend instead |
| `with_javascript_disabled()` | `ICoreWebView2Settings::put_IsScriptEnabled(false)` | Removes JS heap and JIT work | Real, but breaks normal pages; trusted static content only |
| `with_general_autofill_enabled(bool)` | `SetIsGeneralAutofillEnabled` (default `true`) | Autofill form data/predictions | Small win when `false` |
| `with_devtools(bool)` | `SetAreDevToolsEnabled` (release default `false`, debug default `true`) | Opening DevTools adds processes; wry's `close_devtools()` is a no-op on Windows | Keep off in production |
| `with_hotkeys_zoom(bool)` | `SetIsZoomControlEnabled` + `SetIsPinchZoomEnabled` (default `false`) | Negligible memory | Not a lever |
| `with_autoplay(bool)` | Only toggles wry's `--autoplay-policy=no-user-gesture-required` argument (default `true`) | Autoplaying media costs decoders, GPU surfaces, CPU | Real CPU/GPU/memory win when `false` |
| `with_browser_accelerator_keys(bool)` | `SetAreBrowserAcceleratorKeysEnabled` | Tiny | Not a lever |
| `with_default_context_menus(bool)` | `SetAreDefaultContextMenusEnabled` | Tiny | Not a lever |
| `with_clipboard(bool)` | Grants `CLIPBOARD_READ` permission | None | Not a lever |
| `with_visible(bool)` | `ICoreWebView2Controller::SetIsVisible` at creation | Hidden view does not render | Useful as the precondition for suspend |
| `with_bounds(Rect)` | Child surface size | Surface/compositor memory scales with pixels | Keep hidden views small |
| `with_initialization_script(...)` | Script injected into every frame | On Windows wry injects into subframes too; each script costs per frame | Keep scripts minimal |
| `with_new_window_req_handler(...)` | Decides popup handling | Allowing popups creates more WebViews/processes | Deny or reuse where possible |
| `with_transparent(bool)`, `with_background_color(...)` | Background/composition settings | No documented memory effect | Not a lever |
| `with_proxy_config(...)` | Adds `--proxy-server=...` | None | Not a lever |
| `with_environment(...)`, `with_additional_browser_args(...)` | See section 2 | Full switch control | The flags lever |

Not exposed by wry's builder: renderer process limits, JS heap limits, GPU preference,
or a memory target level at creation time (the level is set after creation; see section 5).

## 2. Environment options and additional browser arguments

wry 0.58.2 does **not** expose `CoreWebView2EnvironmentOptions` directly. It exposes two
Windows extension methods (`WebViewBuilderExtWindows`, from
<https://docs.rs/wry/0.58.2/x86_64-pc-windows-msvc/wry/trait.WebViewBuilderExtWindows.html>):

```rust
use wry::WebViewBuilderExtWindows;

builder
    // Arbitrary AdditionalBrowserArguments:
    .with_additional_browser_args("--disable-features=FeatureA,FeatureB")
    // Or supply a fully custom ICoreWebView2Environment:
    .with_environment(env);
```

Exact signatures:

```rust
fn with_additional_browser_args<S: Into<String>>(self, additional_args: S) -> Self;
fn with_environment(self, environment: ICoreWebView2Environment) -> Self;
fn with_profile_name<S: Into<String>>(self, name: S) -> Self;
fn with_browser_extensions_enabled(self, enabled: bool) -> Self;
fn with_scroll_bar_style(self, style: ScrollBarStyle) -> Self;
```

### Important wry behaviour

- `with_additional_browser_args` **replaces** wry's defaults, it does not append. wry's
  source uses `additional_browser_args.unwrap_or_else(...)`. The defaults are:
  - `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection`
  - `--autoplay-policy=no-user-gesture-required` when autoplay is enabled (default)
  - `--proxy-server=...` when a proxy is configured
  Re-add any of these you still want.
- WebViews with different browser arguments **must use different data directories**
  (wry's own warning). So you cannot vary arguments per tab inside one user data folder
  or one shared environment.
- `--disable-features` / `--enable-features` are the only switches Microsoft documents
  as merged: "The features specified by `--enable-features` and `--disable-features`
  will be merged with simple logic -- the features are the union of the specified
  features and built-in features." Other switches are last-one-wins or ignored.

### Building a custom environment in Rust

`with_environment` accepts the `ICoreWebView2Environment` from webview2-com-sys 0.39.1,
so the host can create it with any `ICoreWebView2EnvironmentOptions`:

```rust
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Environment,
        ICoreWebView2EnvironmentOptions,
    },
};

let options = CoreWebView2EnvironmentOptions::default();
unsafe {
    options.set_additional_browser_arguments(
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection".into(),
    );
    options.set_are_browser_extensions_enabled(false);
    options.set_enable_tracking_prevention(true);
    options.set_exclusive_user_data_folder_access(false); // keep sharing possible
}

// CreateCoreWebView2EnvironmentWithOptions(
//     PCWSTR::null(),
//     &user_data_folder,
//     &ICoreWebView2EnvironmentOptions::from(options),
//     &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|hr, env| { ... })),
// )
```

Available options in webview2-com 0.39.1 include: `additional_browser_arguments`,
`language`, `target_compatible_browser_version`,
`allow_single_sign_on_using_os_primary_account`, `exclusive_user_data_folder_access`,
`is_custom_crash_reporting_enabled`, `enable_tracking_prevention`,
`are_browser_extensions_enabled`, `channel_search_kind`, `release_channels`,
`scroll_bar_style`.

## 3. Which switches actually help, and which are unsupported or placebo

Microsoft's positions:

- Browser flags are dev/diagnostic only: "Apps in production shouldn't use WebView2
  browser flags, because these flags might be removed or altered at any time, and aren't
  necessarily supported long-term." (<https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags>)
- Chromium flags are not owned by Microsoft Edge.
- `AdditionalBrowserArguments` remarks: switches "important to WebView functionality"
  are ignored, and "Specific features are disabled internally and blocked from being
  enabled." (<https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2environmentoptions.additionalbrowserarguments>)

| Switch | Documented for WebView2? | Real effect | Use? |
| --- | --- | --- | --- |
| `--disable-site-isolation-trials` | Yes (flags list) | Fewer renderer processes when several origins are rendered; **disables site isolation** | Only if all content is trusted; security regression |
| `--disable-gpu` | Yes (flags list) | GPU process may not launch; Microsoft's performance doc says don't do it except troubleshooting (it costs CPU) | Troubleshooting only |
| `--disable-features=...` | Yes (merged) | Feature-specific. wry's three defaults are UI/SmartScreen, not memory. `SpareRendererForSitePerProcess` is a documented flag name for keeping a warm spare renderer; disabling it is plausible but must be measured | Measure per feature |
| `--js-flags=...` | **No** | Empirically reaches V8 in WebView2 (community reports: `--no-maglev`, `--scavenger_max_new_space_capacity_mb`), but unsupported. `--max-old-space-size` caps JS heap at the cost of GC CPU and OOM risk | Do not ship |
| `--renderer-process-limit` | **No** | No evidence WebView2 honours it. Treat as placebo until you count processes | Do not rely on |
| `--process-per-site` | **No** | Unverified; may conflict with site isolation. No documented support | Do not rely on |
| `--incognito` | Yes (flags list) | Forces InPrivate; data isolation, not memory reduction | Not a memory lever |
| `--disable-background-timer-throttling` | Yes | Prevents throttling of hidden views: **raises** CPU when hidden | Anti-lever |
| `--force-renderer-accessibility` | Yes | Keeps accessibility tree on: more memory | Anti-lever |
| `--msWebView2SimulateMemoryPressureWhenInactive` | Yes | Simulates memory pressure for an inactive WebView; test flag, plausible cache trimming | Experiment only |
| `--msWebView2TreatAppSuspendAsDeviceSuspend` | Yes | When all views are suspended, pauses delayed tasks/timers; power/CPU, not RSS | Complementary |
| `--disk-cache-size` | Yes | Disk cache, not RAM | Not a RAM lever |
| `--no-sandbox`, `--single-process`, `--in-process-gpu`, `--disable-gpu-compositing` | No | Security/stability risks; not supported | Don't |

## 4. The WebView2 process model: what the host can and cannot influence

From <https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model>:
a process group is one browser process plus renderer processes plus helpers (GPU, audio,
utility). There is exactly one browser process per group, and a group is tied to one
user data folder. Renderer count varies with site isolation and the number of distinct
origins rendered. The docs say the logic controlling extra processes "depends on the
Chromium architecture, and is beyond the scope of the WebView2 Runtime."

The host **can** influence:

- Number of user data folders / `CoreWebView2Environment` objects (one process group each).
  Sharing one UDF and identical environment options lets even separate app processes share
  a browser process.
- Number of WebView2 controls and whether they are alive, hidden, or suspended.
- Number of distinct origins loaded (renderer count under site isolation).
- Whether extensions are enabled, DevTools is open, media plays, or a PDF viewer runs.
- GPU on/off and site isolation on/off via the documented (but unsupported-for-production)
  switches.
- Profiles under one UDF: they share the runtime but isolate storage.

The host **cannot** influence:

- The browser process baseline or the existence of the process group.
- Chromium's renderer creation logic, or set renderer limits through a supported API.
- V8 heap/GC policy (officially).
- GPU/compositor/shared-memory allocations.
- Whether the OS reclaims a suspended renderer; that is best effort.

Observability (no control): `ICoreWebView2Environment8::GetProcessInfos()`,
`CoreWebView2::BrowserProcessId`, `ProcessFailed`, `OpenTaskManagerWindow()`.

## 5. Ranked top 5 realistic memory levers

### 1. Suspend hidden/discarded WebViews (`TrySuspend` / `Resume`)

The "sleeping tab" mechanism: pauses script timers and animations and lets the OS reuse
renderer memory. Requires the controller to be invisible, otherwise it returns
`ERROR_INVALID_STATE`. Auto-resumes when the view becomes visible.
Docs: <https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2.trysuspendasync>

```rust
use wry::WebViewExtWindows;
use webview2_com::{
    Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler,
};

// hide first: wry -> ICoreWebView2Controller::SetIsVisible(false)
webview.set_visible(false)?;

let core = webview.webview(); // ICoreWebView2
unsafe {
    core.cast::<ICoreWebView2_3>()?.TrySuspend(
        &TrySuspendCompletedHandler::create(Box::new(|result, _suspended| {
            result?; // HRESULT
            Ok(())
        })),
    )?;
}

// on show:
webview.set_visible(true)?; // WebView2 auto-resumes when visible
// explicit, if needed:
// unsafe { core.cast::<ICoreWebView2_3>()?.Resume()?; }
```

### 2. Lower the memory target level for inactive-but-running views

The right API when scripts must keep running (downloads, music, long-lived sockets) and
you cannot fully suspend. Best effort; scripts keep running; some pages may be swapped to
disk. Runtime 114.0.1823.32+. Do not mix with suspend.
Docs: <https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2.memoryusagetargetlevel>

```rust
use wry::{MemoryUsageLevel, WebViewExtWindows};

// on hide / minimize / lose focus:
webview.set_memory_usage_level(MemoryUsageLevel::Low)?;

// on show:
webview.set_memory_usage_level(MemoryUsageLevel::Normal)?;
```

wry wraps `ICoreWebView2_19::SetMemoryUsageTargetLevel`; the level does not reset
automatically.

### 3. Use one shared environment and one user data folder

Every distinct UDF/environment starts another browser process group. Share one
`WebContext` (or one `ICoreWebView2Environment`) across all windows and tabs.

```rust
use wry::{WebContext, WebViewBuilder};

let mut context = WebContext::new(Some(data_dir));
let webview = WebViewBuilder::new_with_web_context(&mut context)
    .with_url("https://example.com")
    .build(&window)?;
```

Or, when you already built the environment yourself:

```rust
use wry::WebViewBuilderExtWindows;

let webview = WebViewBuilder::new()
    .with_environment(env) // one ICoreWebView2Environment for the whole app
    .with_url("https://example.com")
    .build(&window)?;
```

Keep all instances' environment options identical, otherwise WebView2 refuses to reuse the
UDF. Multiple profiles under one UDF are cheaper than multiple UDFs.

### 4. Bound the number of live WebViews; reuse and refresh

Avoid one WebView per tab kept alive forever. Dropping a wry `WebView` calls
`ICoreWebView2Controller::Close()` (verified in wry source), and a single WebView can be
renavigated instead of destroyed/recreated.

```rust
// Reuse one view for navigation instead of recreating:
webview.load_url("https://example.com/next")?;

// Refresh a long-lived page to return the renderer to a clean baseline:
webview.reload()?;

// Discard a background tab (drop closes the controller):
drop(webview);
```

`webview.clear_all_browsing_data()` clears disk/profile data; it is not an RSS lever.

### 5. Trim features at build time, then measure flags

Cheap, safe content/feature trims:

```rust
use wry::{WebViewBuilder, WebViewBuilderExtWindows};

let webview = WebViewBuilder::new()
    .with_autoplay(false)                 // no autoplaying media decoders
    .with_general_autofill_enabled(false)
    .with_devtools(false)
    .with_hotkeys_zoom(false)
    .with_default_context_menus(false)    // Windows ext
    .with_browser_accelerator_keys(false) // Windows ext
    .with_url("https://example.com")
    .build(&window)?;

// Only for trusted, static content:
let webview = WebViewBuilder::new()
    .with_javascript_disabled()
    .with_url("https://trusted.local")
    .build(&window)?;
```

Last resort, only after measuring with Browser Task Manager / `GetProcessInfos`:

```rust
use wry::{WebViewBuilder, WebViewBuilderExtWindows};

let webview = WebViewBuilder::new()
    .with_additional_browser_args(
        // wry defaults must be re-added; this replaces them.
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=document-user-activation-required",
    )
    .with_url("https://example.com")
    .build(&window)?;
```

Do not ship `--js-flags`, `--renderer-process-limit`, or `--process-per-site` as a memory
strategy. `--disable-site-isolation-trials` and `--disable-gpu` are documented but trade
security/rendering performance for memory.

## Measurement notes

- Use Browser Task Manager or `ICoreWebView2Environment8::GetProcessInfos()` and measure
  private bytes per process, not only working set (WebView2 shares memory between processes).
- Change one thing at a time; suspend and memory-level are not meant to be combined.
- Check the runtime version with `wry::webview_version()`; `MemoryUsageTargetLevel` needs
  114.0.1823.32+, and wry's `set_memory_usage_level` silently does nothing on older runtimes.
- Disk cache and profile growth are not RSS; clearing them helps disk, not process memory.

## Sources

- wry 0.58.2 crate docs: <https://docs.rs/wry/0.58.2/wry/>
- wry 0.58.2 `WebViewBuilder`: <https://docs.rs/wry/0.58.2/wry/struct.WebViewBuilder.html>
- wry 0.58.2 Windows builder ext: <https://docs.rs/wry/0.58.2/x86_64-pc-windows-msvc/wry/trait.WebViewBuilderExtWindows.html>
- WebView2 performance best practices: <https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/performance>
- WebView2 browser flags: <https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/webview-features-flags>
- `AdditionalBrowserArguments`: <https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2environmentoptions.additionalbrowserarguments>
- WebView2 process model: <https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model>
- MemoryUsageTargetLevel: <https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2.memoryusagetargetlevel>
- TrySuspendAsync: <https://learn.microsoft.com/en-us/dotnet/api/microsoft.web.webview2.core.corewebview2.trysuspendasync>
- User data folders: <https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/user-data-folder>
