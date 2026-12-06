//! WebView2 runtime detection.
//!
//! erbium renders with Chromium through WebView2. The `WebView2Loader.dll`
//! that `webview2-com-sys` links against is only a shim: it locates the
//! installed runtime, loads `EmbeddedBrowserWebView.dll` and forwards the
//! five exported `CreateCoreWebView2*` / `CompareBrowserVersions` calls. The
//! runtime itself is closed source, so the one thing Rust can own here is the
//! health check: say what is missing in plain words instead of letting wry
//! panic inside the loader. Binary analysis is in `docs/WEBVIEW2_LOADER_RE.md`.

use std::env;

/// EdgeUpdate client key of the Evergreen WebView2 Runtime. Verified against
/// a live install: the key is named "Microsoft Edge WebView2 Runtime" and
/// carries the runtime version in `pv`.
const CLIENT_KEY: &str =
    r"Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const VERSION_VALUE: &str = "pv";

/// A registered version looks like `158.0.4370.61`: dotted, numeric, non-empty.
/// An empty `pv` (EdgeUpdate leaves those behind) is not a version.
pub fn is_version(value: &str) -> bool {
    let v = value.trim();
    !v.is_empty()
        && v.split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Version of the installed Evergreen runtime, if EdgeUpdate registered one.
///
/// `None` does not prove the runtime is absent: the loader also honours
/// `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`, AppX packages and Microsoft Edge
/// installs. It is only the case worth telling the user about.
pub fn installed_version() -> Option<String> {
    registry_pv().filter(|v| is_version(v))
}

/// Print an actionable message when no runtime is registered. Never exits:
/// the loader may still find a runtime this check does not see.
pub fn warn_if_missing() {
    if env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_some() {
        return; // The loader will use this folder; nothing to warn about.
    }
    if installed_version().is_some() {
        return;
    }
    eprintln!("erbium: Microsoft Edge WebView2 Runtime not found in the registry.");
    eprintln!("  Install it: https://developer.microsoft.com/microsoft-edge/webview2/");
    eprintln!("  Or set WEBVIEW2_BROWSER_EXECUTABLE_FOLDER to an existing runtime folder.");
}

#[cfg(windows)]
fn registry_pv() -> Option<String> {
    registry::pv()
}

#[cfg(not(windows))]
fn registry_pv() -> Option<String> {
    None
}

#[cfg(windows)]
mod registry {
    use std::ffi::c_void;

    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const HKEY_LOCAL_MACHINE: usize = 0x8000_0002;
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const RRF_SUBKEY_WOW6432KEY: u32 = 0x0002_0000;
    const ERROR_SUCCESS: i32 = 0;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: usize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            data_size: *mut u32,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read(hkey: usize, extra_flags: u32) -> Option<String> {
        let sub_key = wide(super::CLIENT_KEY);
        let value = wide(super::VERSION_VALUE);
        let mut kind = 0u32;
        let mut buf = [0u16; 64];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: both strings are NUL-terminated UTF-16, buf is writable for
        // `size` bytes and size says how many bytes it can hold.
        let status = unsafe {
            RegGetValueW(
                hkey,
                sub_key.as_ptr(),
                value.as_ptr(),
                extra_flags | RRF_RT_REG_SZ,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = ((size as usize) / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        Some(s.trim_end_matches('\0').trim().to_string())
    }

    /// Per-user first, then machine-wide. On a 64-bit OS the Evergreen
    /// runtime registers in the 32-bit registry view (WOW6432Node), so that
    /// view is tried first and the native view kept as a fallback.
    pub fn pv() -> Option<String> {
        read(HKEY_CURRENT_USER, 0)
            .or_else(|| read(HKEY_LOCAL_MACHINE, RRF_SUBKEY_WOW6432KEY))
            .or_else(|| read(HKEY_LOCAL_MACHINE, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotted_numeric_versions_are_accepted() {
        assert!(is_version("158.0.4370.61"));
        assert!(is_version("1.2.3"));
        assert!(is_version(" 120.0.2210.91 "));
    }

    #[test]
    fn empty_or_malformed_values_are_rejected() {
        assert!(!is_version(""));
        assert!(!is_version("   "));
        assert!(!is_version("158.0.4370."));
        assert!(!is_version("1..2"));
        assert!(!is_version("hello"));
        assert!(!is_version("158.0.4370.61-beta"));
    }
}
