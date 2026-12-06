# WebView2Loader.dll: reverse-engineering report

Interoperability analysis, read-only. No binaries were patched, no licensing or
activation was touched.

## Target

| | |
| --- | --- |
| Path | `C:\Users\awais\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\webview2-com-sys-0.39.1\x64\WebView2Loader.dll` |
| SHA-256 | `86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5` |
| Size | 160,880 bytes |
| Format | PE32+ (x86-64), image base `0x180000000` |
| Version | 1.0.3800.47 (FileVersion and ProductVersion) |
| Product | Microsoft Edge Embedded Browser WebView Loader, Microsoft Corporation |
| Sections | `.text` 88,064 bytes, `.rdata` 47,616, `.data`, `.pdata`, `.fptable`, `.tls`, `_RDATA`, `.rsrc`, `.reloc` |
| Procedures | 639 (REA / Ghidra) |

Toolchain: REA (`open_binary`, `binary_overview`, `list_names`, `list_strings`,
`analyze_function`, `xrefs`), cross-checked with `objdump -p` for the export
table and a live registry read for the runtime keys.

## What this DLL is

A loader shim, not the engine. It locates an installed WebView2 runtime (or a
Microsoft Edge installation as fallback), loads
`EmbeddedBrowserWebView.dll` from it, and forwards five C entry points into
that runtime. All of the actual Chromium work lives in the closed-source
runtime, which this DLL does not contain.

## Exports (authoritative, from the PE export table)

Exactly five, ordinals 1 to 5, no other exports:

| Ordinal | Name | VA |
| --- | --- | --- |
| 1 | `CompareBrowserVersions` | `0x1800028c0` |
| 2 | `CreateCoreWebView2Environment` | `0x180002a40` |
| 3 | `CreateCoreWebView2EnvironmentWithOptions` | `0x180002250` |
| 4 | `GetAvailableCoreWebView2BrowserVersionString` | `0x180002760` |
| 5 | `GetAvailableCoreWebView2BrowserVersionStringWithOptions` | `0x180002770` |

Observed behavior of the exports:

- `CompareBrowserVersions` (decompiled): validates the output pointer
  (`E_POINTER`), parses both version strings into four `u32` components, then
  compares component by component and writes -1, 0 or 1. No runtime needed.
- `GetAvailableCoreWebView2BrowserVersionString` just calls the
  `...WithOptions` variant with a null options pointer (decompiled).
- `CreateCoreWebView2EnvironmentWithOptions` (decompiled, 626 bytes): validates
  the completion handler (`E_POINTER`), wraps the browser folder, user data
  folder and options into a small COM-style object with a vtable, calls the
  locate-and-forward routine, retries once on failure, then releases the
  wrapper. The environment itself is created inside the runtime DLL.

## Imports (165 functions)

| DLL | What is used |
| --- | --- |
| `KERNEL32.DLL` | `LoadLibraryExW` / `LoadLibraryW` / `GetProcAddress` / `FreeLibrary`, `FindFirstFileExW` / `FindNextFileW`, `CreateFileW`, `GetFileAttributesW`, `GetModuleFileNameW`, `GetEnvironmentVariableW`, `CreateProcessW`-family search helpers, `GetLastError`, locks and heap |
| `ADVAPI32.DLL` | `RegOpenKeyExW`, `RegQueryValueExW`, `RegGetValueW`, `RegCloseKey`, plus ETW (`EventRegister`, `EventWriteTransfer`) |
| `OLE32.DLL` | only `CoTaskMemAlloc` / `CoTaskMemFree` |

Notably there is no `CoCreateInstance` / `CoInitialize`: the loader does not
create the WebView2 COM objects itself, the runtime DLL does.

The rest of the imports and the thousands of internal symbols are a statically
linked MSVC C++ runtime and UCRT (`__scrt_*`, `__acrt_*`, `__vcrt_*`,
`std::exception`, `operator new`, `__CxxFrameHandler3/4`,
`__FrameHandler3/4`).

## Runtime discovery, from strings and xrefs

Strings present in `.rdata` (REA `list_strings`), each with a code xref:

- `EBWebView\x64\EmbeddedBrowserWebView.dll` (the DLL that is loaded and
  forwarded to), xref in `FUN_1800012a5`.
- `Software\Microsoft\EdgeUpdate\Clients\{56EB18F8-B008-4CBD-B6D2-8C97FE7E9062}`
  and `Software\Microsoft\EdgeUpdate\ClientState\`. That GUID is Microsoft Edge
  itself (confirmed on this machine), so the loader can fall back to an Edge
  install.
- `Microsoft.WebView2Runtime.Stable_8wekyb3d8bbwe` and the `Beta`, `Dev`,
  `Canary`, `Internal` package families (AppX installs).
- Environment overrides: `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`,
  `WEBVIEW2_USER_DATA_FOLDER`, `WEBVIEW2_RELEASE_CHANNELS`,
  `WEBVIEW2_CHANNEL_SEARCH_KIND`, `WEBVIEW2_RELEASE_CHANNEL_PREFERENCE`,
  `WEBVIEW2_USE_EDGE_VIEW`.
- Policy key `Software\Policies\Microsoft\Edge\WebView2\` with
  `ReleaseChannels`, `ChannelSearchKind`, `ReleaseChannelPreference`.
- Version reading through `version.dll` /
  `api-ms-win-core-version-l1-1-0.dll`: `GetFileVersionInfoSizeW`,
  `GetFileVersionInfoW`, `\StringFileInfo\040904B0\ProductVersion`.

Error strings confirm the failure modes: "Failed to find an installed WebView2
runtime or non-stable Microsoft Edge installation", "skipped an incompatible
version", "skipped inaccessible", "CoreWebView2Environment failed when trying
to LoadLibrary: hr=0x...", "failed when trying to call into
EmbeddedBrowserWebView.dll. hr=0x...", and the `0x8007007E` hint about missing
binaries or an architecture mismatch.

The exact precedence order (explicit folder argument, env var, registry,
AppX, Edge channels) is not fully proven by this analysis. The set of sources
is observed, the ordering is the documented loader behavior and is marked as
inferred here.

## Is it Rust today? No

- Searching all 395 strings for `rust` (case-insensitive) returns nothing there
  is no `rust_eh_personality`, no panic message, no `.rustc` marker.
- The binary carries MSVC C++ exception handling and a statically linked MSVC
  STL and UCRT (`__CxxFrameHandler3/4`, `std::exception`, `operator new`,
  `__acrt_*`, `__vcrt_*`).
- It is C++ compiled with MSVC, statically linked, which is where the 160 KB
  comes from.

## The Rust part that already exists

`webview2-com-sys` 0.39.1 (`src/lib.rs`, `src/bindings.rs`, `build.rs`):

- `bindings.rs` declares the same five functions as `windows_core::link!`
  externs, for example
  `CreateCoreWebView2EnvironmentWithOptions(browserexecutablefolder, userdatafolder, environmentoptions, environmentcreatedhandler)`.
- On MSVC it links `WebView2LoaderStatic.lib` (the loader statically);
  on non-MSVC targets such as the GNU toolchain it links `WebView2Loader.dll`.
- `build.rs` copies the x86/x64/arm64 loader binaries into `OUT_DIR` and adds
  the matching link search path, and adds `advapi32`.

`webview2-com` 0.39.1 adds the safe COM ergonomics on top (environment options,
`CreateCoreWebView2EnvironmentCompletedHandler`, callbacks).

So Rust owns the bindings, the COM interfaces and the application logic. Rust
does not reimplement any part of the runtime discovery: every erbium run still
executes Microsoft's loader code, statically linked on MSVC or as this DLL on
the GNU toolchain.

## Could a pure-Rust loader replace it?

Technically yes, the ABI surface is small (five `extern "system"` functions).
It would need:

1. The five exports with the exact signatures and HRESULT behavior.
2. Runtime discovery: `RegGetValueW` on the EdgeUpdate client keys for both
   the WebView2 runtime and Edge, the policy keys, environment variables, AppX
   package enumeration, per-user vs machine-wide precedence, and 32-bit vs
   64-bit registry views.
3. A version check: `GetFileVersionInfoW` / `VerQueryValueW` (or parsing the
   `VS_VERSIONINFO` resource) against a minimum version, skipping incompatible
   installs.
4. `LoadLibraryExW` of `EmbeddedBrowserWebView.dll`, `GetProcAddress` of the
   runtime's environment exports, and correct forwarding.
5. Parity with undocumented quirks: exact HRESULTs, retry logic, channel
   preference parsing, error text. These are learned by black-box testing.

Value: low. It replaces 160 KB of glue, not the engine:
`EmbeddedBrowserWebView.dll` and `msedgewebview2.exe` remain Microsoft's
closed runtime, and the search rules change with runtime updates, so a
reimplementation is a permanent compatibility liability.

## Verdict

- "Can WebView2Loader be Rust?" Yes, it can be a Rust shim, and the Rust
  crates already bind its whole API.
- "Is WebView2 Rust?" No. The loader is C++ today, and the runtime it loads is
  closed source.
- For erbium: keep shipping Microsoft's loader (`WebView2Loader.dll` next to
  the exe on GNU, static lib on MSVC) and own what Rust can own, such as the
  startup runtime health check added in `src/webview2.rs`.

## Local registry evidence

Read live on this machine (Windows, EdgeUpdate):

```
HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}
  pv=158.0.4370.61  name=Microsoft Edge WebView2 Runtime
HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{56EB18F8-B008-4CBD-B6D2-8C97FE7E9062}
  pv=158.0.4370.61  name=Microsoft Edge
HKCU\Software\Microsoft\EdgeUpdate\Clients\{56EB18F8-...}
  pv=  (key exists, value empty)
```

The empty per-user `pv` is why a health check must ignore empty values and
fall through to the machine-wide key.
