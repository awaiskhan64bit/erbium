//! erbium: a RAM-lean browser shell written in Rust.
//!
//! Hybrid by design: Rust owns the process, window, tabs, toolbar protocol,
//! navigation and history (the shell). Chromium (via WebView2) does one job
//! only: rendering web content. See ENGINE_PORTING.md for what a real
//! engine-side Rust migration would look like, step by step.

mod browser;
mod ui;
mod webview2;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;

use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use browser::{
    is_web_url, normalize_url, shorten_title, TabSet, HISTORY_CAP, HOME_PAGE,
};
use ui::{LINK_INIT_SCRIPT, TOOLBAR_HTML};

/// Toolbar strip height in logical pixels.
const TOOLBAR_H: f64 = 72.0;

/// Toolbar chrome color, matching the HTML body background.
const TOOLBAR_BG: (u8, u8, u8, u8) = (27, 27, 29, 255);

/// Web content background before a page paints. Opaque on purpose.
const CONTENT_BG: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// Page content may only ask to open a link, and only a sane-sized one.
const MAX_LINK_URL: usize = 64 * 1024;

/// Chromium switches shared by both WebViews.
///
/// wry's `with_additional_browser_args` replaces its defaults instead of
/// appending, so wry's own switches are repeated here. WebView2 ignores
/// switches it does not support, so this stays conservative.
#[cfg(target_os = "windows")]
const BROWSER_ARGS: &str = concat!(
    // wry defaults: Edge mini menu, PDF overflow UI, SmartScreen.
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,",
    // No warm spare renderer kept alive for the next navigation (one process less).
    "SpareRendererForSitePerProcess,",
    // Cast discovery and the translate UI are unused by this shell.
    "MediaRouter,Translate",
    // Chromium's low-memory profile: smaller caches, raster and V8 budgets.
    " --enable-low-end-device-mode",
    // wry default, kept: autoplay allowed. (with_autoplay(false) breaks webview
    // creation on this stack, so the policy switch is left exactly as it was.)
    " --autoplay-policy=no-user-gesture-required",
);

/// Apply erbium's Chromium switches to a builder.
fn with_browser_args(builder: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    #[cfg(target_os = "windows")]
    {
        use wry::WebViewBuilderExtWindows;
        builder.with_additional_browser_args(BROWSER_ARGS)
    }
    #[cfg(not(target_os = "windows"))]
    {
        builder
    }
}

struct Flags {
    url: Option<String>,
    private: bool,
    devtools: bool,
}

fn parse_flags() -> Flags {
    let mut flags = Flags {
        url: None,
        private: false,
        devtools: false,
    };
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--private" | "-p" => flags.private = true,
            "--devtools" => flags.devtools = true,
            _ => flags.url = Some(arg),
        }
    }
    flags
}

/// Everything the shell owns. The two webviews are slots so the IPC handlers
/// can talk to each other without circular construction.
struct Shell {
    tabs: RefCell<TabSet>,
    toolbar: RefCell<Option<WebView>>,
    content: RefCell<Option<WebView>>,
    /// Last JS sent to the toolbar; identical states are not re-sent.
    last_state: RefCell<String>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        position: PhysicalPosition::new(x.round() as i32, y.round() as i32).into(),
        size: PhysicalSize::new(w.max(1.0).round() as u32, h.max(1.0).round() as u32).into(),
    }
}

/// Erbium's own WebView2 profile, so it never fights another app over the
/// shared one (the "Class not registered" failure mode).
fn webview2_data_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join("erbium")
        .join("webview2")
}

/// Physical bounds for (toolbar, content), or `None` when the window has no
/// drawable area (minimized or zero-sized).
fn layout(size: PhysicalSize<u32>, toolbar_h: f64) -> Option<(Rect, Rect)> {
    if size.width == 0 || size.height == 0 {
        return None;
    }
    let toolbar_h = (toolbar_h.round() as u32).min(size.height);
    Some((
        rect(0.0, 0.0, size.width as f64, toolbar_h as f64),
        rect(
            0.0,
            toolbar_h as f64,
            size.width as f64,
            (size.height - toolbar_h) as f64,
        ),
    ))
}

fn apply_bounds(shell: &Shell, toolbar: Rect, content: Rect) {
    if let Some(webview) = shell.toolbar.borrow().as_ref() {
        let _ = webview.set_bounds(toolbar);
    }
    if let Some(webview) = shell.content.borrow().as_ref() {
        let _ = webview.set_bounds(content);
    }
}

/// Show or hide both WebViews. Hidden WebViews also get the low memory target,
/// which is a WebView2-only knob.
fn set_webviews_visible(shell: &Shell, visible: bool) {
    if let Some(webview) = shell.content.borrow().as_ref() {
        let _ = webview.set_visible(visible);
        set_memory_level(webview, !visible);
    }
    if let Some(webview) = shell.toolbar.borrow().as_ref() {
        let _ = webview.set_visible(visible);
        set_memory_level(webview, !visible);
    }
}

fn set_memory_level(webview: &WebView, low: bool) {
    #[cfg(target_os = "windows")]
    {
        use wry::{MemoryUsageLevel, WebViewExtWindows};
        let level = if low {
            MemoryUsageLevel::Low
        } else {
            MemoryUsageLevel::Normal
        };
        let _ = webview.set_memory_usage_level(level);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (webview, low);
    }
}

fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Push the Rust-owned tab state into the toolbar webview.
fn push_state(shell: &Rc<Shell>) {
    let (tabs_json, active, address) = {
        let tabs = shell.tabs.borrow();
        let list = tabs
            .tabs()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                format!(
                    r#"{{"id":{i},"title":{},"url":{}}}"#,
                    js_str(&t.title),
                    js_str(t.url())
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        (list, tabs.active(), tabs.active_tab().url().to_string())
    };
    let js = format!(
        "window.render({{tabs:[{tabs_json}],active:{active},address:{}}});",
        js_str(&address)
    );
    {
        let mut last = shell.last_state.borrow_mut();
        if last.as_str() == js.as_str() {
            return;
        }
        last.clear();
        last.push_str(&js);
    }
    if let Some(toolbar) = shell.toolbar.borrow().as_ref() {
        let _ = toolbar.evaluate_script(&js);
    }
}

fn load(shell: &Rc<Shell>, url: &str) {
    if let Some(content) = shell.content.borrow().as_ref() {
        let _ = content.load_url(url);
    }
}

fn navigate(shell: &Rc<Shell>, url: String) {
    shell.tabs.borrow_mut().active_tab_mut().visit(url.as_str());
    push_state(shell);
    load(shell, &url);
}

fn load_active(shell: &Rc<Shell>) {
    let tabs = shell.tabs.borrow();
    if let Some(content) = shell.content.borrow().as_ref() {
        let _ = content.load_url(tabs.active_tab().url());
    }
}

/// Open a link coming from page content as a tab.
fn open_link(shell: &Rc<Shell>, url: &str) {
    if !is_web_url(url) {
        return;
    }
    shell.tabs.borrow_mut().open(url);
    push_state(shell);
    load(shell, url);
}

fn handle_ipc(shell: &Rc<Shell>, msg: &str) {
    let (cmd, arg) = msg.split_once(' ').unwrap_or((msg, ""));
    match cmd {
        "ready" => {
            // The toolbar just (re)loaded: its DOM may be empty, force a push.
            shell.last_state.borrow_mut().clear();
            push_state(shell);
        }
        "navigate" => navigate(shell, normalize_url(arg)),
        "openlink" => open_link(shell, arg),
        "newtab" => {
            shell.tabs.borrow_mut().open(HOME_PAGE);
            push_state(shell);
            load(shell, HOME_PAGE);
        }
        "switch" => {
            if let Ok(id) = arg.parse::<usize>() {
                shell.tabs.borrow_mut().activate(id);
                push_state(shell);
                load_active(shell);
            }
        }
        "close" => {
            if let Ok(id) = arg.parse::<usize>() {
                let was_active = shell.tabs.borrow_mut().close(id);
                if was_active {
                    load_active(shell);
                }
                push_state(shell);
            }
        }
        "back" => {
            let moved = shell.tabs.borrow_mut().active_tab_mut().back().is_some();
            if moved {
                push_state(shell);
                load_active(shell);
            }
        }
        "forward" => {
            let moved = shell.tabs.borrow_mut().active_tab_mut().forward().is_some();
            if moved {
                push_state(shell);
                load_active(shell);
            }
        }
        "reload" => {
            if let Some(content) = shell.content.borrow().as_ref() {
                let _ = content.reload();
            }
        }
        _ => {}
    }
}

fn main() {
    let flags = parse_flags();
    // The engine is the one thing erbium cannot run without; check it before
    // any window work so a missing runtime is a clear message, not a panic.
    webview2::warn_if_missing();
    let start = flags
        .url
        .as_deref()
        .map(normalize_url)
        .unwrap_or_else(|| HOME_PAGE.to_string());

    let event_loop = EventLoop::new();
    // Keep the host window opaque and non-layered: that is the fast path for
    // windowed WebView2. Transparency forces a DWM blur/layered path.
    let window = WindowBuilder::new()
        .with_title("Erbium")
        .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 800.0))
        .build(&event_loop)
        .expect("failed to create window");

    let mut toolbar_h = TOOLBAR_H * window.scale_factor();
    let (w, h) = {
        let s = window.inner_size();
        (s.width as f64, s.height as f64)
    };

    // Both webviews share one environment: one Chromium runtime, one profile.
    let mut web_context = WebContext::new(Some(webview2_data_dir()));

    let shell = Rc::new(Shell {
        tabs: RefCell::new(TabSet::new(start.as_str(), HISTORY_CAP)),
        toolbar: RefCell::new(None),
        content: RefCell::new(None),
        last_state: RefCell::new(String::new()),
    });

    let toolbar = {
        let shell = Rc::clone(&shell);
        let builder = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_html(TOOLBAR_HTML)
            .with_background_color(TOOLBAR_BG)
            .with_bounds(rect(0.0, 0.0, w, toolbar_h))
            .with_ipc_handler(move |req| handle_ipc(&shell, req.body()));
        with_browser_args(builder)
            .build_as_child(&window)
            .expect("failed to create toolbar webview")
    };
    *shell.toolbar.borrow_mut() = Some(toolbar);

    let content = {
        let shell_for_load = Rc::clone(&shell);
        let shell_for_title = Rc::clone(&shell);
        let shell_for_links = Rc::clone(&shell);
        let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_url(&start)
            .with_background_color(CONTENT_BG)
            .with_bounds(rect(0.0, toolbar_h, w, h - toolbar_h))
            .with_devtools(flags.devtools)
            // Less memory and fewer surprises: no form autofill, no popups,
            // no zoom state, and page permission requests are denied.
            // (with_autoplay(false) breaks webview creation on wry 0.58.2 + WebView2, left out.)
            .with_general_autofill_enabled(false)
            .with_hotkeys_zoom(false)
            .with_permission_handler(|_kind| wry::PermissionResponse::Deny)
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny)
            .with_initialization_script(LINK_INIT_SCRIPT)
            .with_ipc_handler(move |req| {
                // Page content is untrusted: it may only ask to open a link.
                if let Some(url) = req.body().strip_prefix("openlink ") {
                    if url.len() <= MAX_LINK_URL {
                        open_link(&shell_for_links, url);
                    }
                }
            })
            .with_on_page_load_handler(move |event, url| {
                if !matches!(event, PageLoadEvent::Finished) {
                    return;
                }
                let changed = shell_for_load
                    .tabs
                    .borrow_mut()
                    .active_tab_mut()
                    .visit(url);
                if changed {
                    push_state(&shell_for_load);
                }
            })
            .with_document_title_changed_handler(move |title| {
                let short = shorten_title(&title);
                let mut tabs = shell_for_title.tabs.borrow_mut();
                if tabs.active_tab().title == short {
                    return;
                }
                tabs.active_tab_mut().title = short;
                drop(tabs);
                push_state(&shell_for_title);
            });
        if flags.private {
            builder = builder.with_incognito(true);
        }
        with_browser_args(builder)
            .build_as_child(&window)
            .expect("failed to create content webview")
    };
    *shell.content.borrow_mut() = Some(content);

    let mut last_size = Some((w as u32, h as u32));
    let mut hidden = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if size.width == 0 || size.height == 0 {
                    // Minimized: stop painting and drop the WebViews to the low
                    // memory target until the window comes back.
                    if !hidden {
                        set_webviews_visible(&shell, false);
                        hidden = true;
                    }
                    last_size = None;
                } else if hidden || last_size != Some((size.width, size.height)) {
                    if let Some((toolbar, content)) = layout(size, toolbar_h) {
                        apply_bounds(&shell, toolbar, content);
                        if hidden {
                            set_webviews_visible(&shell, true);
                            hidden = false;
                        }
                        last_size = Some((size.width, size.height));
                    }
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::ScaleFactorChanged {
                        scale_factor,
                        new_inner_size,
                    },
                ..
            } => {
                // The toolbar height is physical, so a DPI change needs a fresh
                // layout even when the pixel size looks unchanged.
                toolbar_h = TOOLBAR_H * scale_factor;
                last_size = None;
                if !hidden {
                    let size = *new_inner_size;
                    if let Some((toolbar, content)) = layout(size, toolbar_h) {
                        apply_bounds(&shell, toolbar, content);
                        last_size = Some((size.width, size.height));
                    }
                }
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(rect: Rect) -> (i32, i32, u32, u32) {
        let p = rect.position.to_physical::<i32>(1.0);
        let s = rect.size.to_physical::<u32>(1.0);
        (p.x, p.y, s.width, s.height)
    }

    #[test]
    fn no_layout_when_the_window_has_no_drawable_area() {
        assert!(layout(PhysicalSize::new(0, 800), 72.0).is_none());
        assert!(layout(PhysicalSize::new(1280, 0), 72.0).is_none());
    }

    #[test]
    fn layout_splits_the_toolbar_from_content() {
        let (toolbar, content) = layout(PhysicalSize::new(1280, 800), 72.0).unwrap();
        assert_eq!(px(toolbar), (0, 0, 1280, 72));
        assert_eq!(px(content), (0, 72, 1280, 728));
    }

    #[test]
    fn layout_clamps_the_toolbar_to_a_short_window() {
        let (toolbar, content) = layout(PhysicalSize::new(640, 40), 72.0).unwrap();
        assert_eq!(px(toolbar), (0, 0, 640, 40));
        assert_eq!(px(content).1, 40);
    }

    #[test]
    fn toolbar_height_rounds_to_physical_pixels() {
        let (toolbar, _) = layout(PhysicalSize::new(800, 600), 72.4).unwrap();
        assert_eq!(px(toolbar).3, 72);
    }

    /// wry drops its defaults when browser args are set, and a few Chromium
    /// switches would quietly trade security or stability for RAM.
    #[cfg(target_os = "windows")]
    #[test]
    fn browser_args_keep_wry_defaults_and_avoid_dangerous_switches() {
        for keep in [
            "msWebOOUI",
            "msPdfOOUI",
            "msSmartScreenProtection",
            "--autoplay-policy=no-user-gesture-required",
        ] {
            assert!(BROWSER_ARGS.contains(keep), "missing wry default: {keep}");
        }
        for banned in [
            "--single-process",
            "--no-sandbox",
            "--disable-gpu ",
            "--disable-site-isolation-trials",
            "--renderer-process-limit",
            "--process-per-site",
        ] {
            assert!(!BROWSER_ARGS.contains(banned), "banned switch: {banned}");
        }
    }
}
