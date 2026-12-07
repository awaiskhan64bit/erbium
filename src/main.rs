//! erbium: a RAM-lean browser shell written in Rust.
//!
//! Hybrid by design: Rust owns the process, window, tabs, toolbar protocol,
//! navigation and history (the shell). Chromium (via WebView2) does one job
//! only: rendering web content. See ENGINE_PORTING.md for what a real
//! engine-side Rust migration would look like, step by step.

mod browser;
mod mem;
mod miniengine;
mod reader;
mod ui;
mod webview2;

// Prototype style resolver, compiled for tests only: it must not change the
// shipped binary. See ENGINE_PORTING.md ("text and style" rung).
#[cfg(test)]
mod minicss;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use browser::{
    is_web_url, normalize_url, shorten_title, LoadOutcome, Pending, TabSet, HISTORY_CAP, HOME_PAGE,
};
use ui::{reader_error_script, reader_overlay_script, LINK_INIT_SCRIPT, TOOLBAR_HTML};

/// Toolbar strip height in logical pixels.
const TOOLBAR_H: f64 = 72.0;

/// Toolbar chrome color, matching the HTML body background.
const TOOLBAR_BG: (u8, u8, u8, u8) = (27, 27, 29, 255);

/// Web content background before a page paints. Opaque on purpose.
const CONTENT_BG: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// Page content may only ask to open a link, and only a sane-sized one.
const MAX_LINK_URL: usize = 64 * 1024;

/// Chromium runtime switches that trim RAM and background work. Both WebViews
/// share one WebView2 environment, so both pass this identical string: wry
/// replaces its defaults with it, hence the three ms* defaults are re-added.
#[cfg(target_os = "windows")]
const BROWSER_ARGS: &str = concat!(
    // BackForwardCache is dead weight: history lives in Rust and back/forward
    // are plain load_url calls, so a cached page is never restored.
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,BackForwardCache",
    // V8 old-space cap: normal pages stay well below 1 GiB, runaway ones GC early.
    " --js-flags=--max-old-space-size=1024",
    // Media starts only after a click, so no autoplay decoders or buffers.
    " --autoplay-policy=user-gesture-required",
    // No background update pings, metrics or component downloads.
    " --disable-background-networking",
    " --disable-component-update",
);

/// Apply the engine switches on Windows, where the WebView2 backend lives.
fn with_browser_args(builder: WebViewBuilder) -> WebViewBuilder {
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
    mem: bool,
    /// Debug flag: render an HTML file with the mini engine instead of
    /// starting the WebView shell.
    miniengine: Option<String>,
}

fn parse_flags() -> Flags {
    parse_args(env::args().skip(1))
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Flags {
    let mut flags = Flags {
        url: None,
        private: false,
        devtools: false,
        mem: false,
        miniengine: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--private" | "-p" => flags.private = true,
            "--devtools" => flags.devtools = true,
            "--mem" => flags.mem = true,
            "--miniengine" => flags.miniengine = args.next(),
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
    /// Scratch buffer for the next toolbar state; reused, never kept.
    state: RefCell<String>,
    /// Last JS sent to the toolbar; identical states are not re-sent.
    last_state: RefCell<String>,
    /// Loads Rust requested from the engine, matched against page-load events.
    pending: RefCell<Pending>,
}

/// Which webview sent an IPC message. Content pages are untrusted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Toolbar,
    Content,
}

/// The toolbar drives the whole shell; a content page may only open a link.
fn allowed_from(origin: Origin, cmd: &str) -> bool {
    origin == Origin::Toolbar || cmd == "openlink"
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

/// Show or hide both WebViews. Hiding suspends them (WebView2's sleeping-tab
/// mechanism) so the OS can reclaim renderer memory; showing auto-resumes.
fn set_webviews_visible(shell: &Shell, visible: bool) {
    if let Some(webview) = shell.content.borrow().as_ref() {
        set_webview_visible(webview, visible);
    }
    if let Some(webview) = shell.toolbar.borrow().as_ref() {
        set_webview_visible(webview, visible);
    }
}

/// Set the low memory target on both WebViews. WebView2 trims caches and
/// background work while the app is hidden or inactive; Normal restores it.
fn set_webviews_memory_low(shell: &Shell, low: bool) {
    if let Some(webview) = shell.content.borrow().as_ref() {
        set_memory_level(webview, low);
    }
    if let Some(webview) = shell.toolbar.borrow().as_ref() {
        set_memory_level(webview, low);
    }
}

fn set_webview_visible(webview: &WebView, visible: bool) {
    let _ = webview.set_visible(visible);
    if visible {
        // A visible WebView resumes on its own and restores Normal.
        set_memory_level(webview, false);
    } else {
        try_suspend(webview);
        // Ignored while suspended: this only applies if suspension was refused.
        set_memory_level(webview, true);
    }
}

/// WebView2's sleeping-tab mechanism: with the view invisible, `TrySuspend`
/// pauses timers and animations and lets the OS reclaim renderer memory. wry
/// 0.58 does not wrap it, but hands out the raw `ICoreWebView2`, and the
/// `ICoreWebView2_3` interface has it.
#[cfg(target_os = "windows")]
fn try_suspend(webview: &WebView) {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler,
    };
    use windows_core::Interface;
    use wry::WebViewExtWindows;

    let Ok(core) = webview.webview().cast::<ICoreWebView2_3>() else {
        return;
    };
    // Suspension is best effort; a refused one leaves the low memory target.
    let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        let _ = core.TrySuspend(&handler);
    }
}

#[cfg(not(target_os = "windows"))]
fn try_suspend(_webview: &WebView) {}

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

fn write_js_str(out: &mut String, s: &str) {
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
}

/// Serialize the Rust-owned tab state as the toolbar `render(...)` call.
/// Written into one reused buffer, so a push allocates nothing after warmup.
fn write_state(out: &mut String, tabs: &TabSet) {
    use std::fmt::Write;
    out.clear();
    out.push_str("window.render({tabs:[");
    for (i, tab) in tabs.tabs().iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, r#"{{"id":{i},"title":"#);
        write_js_str(out, &tab.title);
        out.push_str(",\"url\":");
        write_js_str(out, tab.url());
        out.push('}');
    }
    let _ = write!(out, "],active:{},address:", tabs.active());
    write_js_str(out, tabs.active_tab().url());
    out.push_str("});");
}

/// Push the Rust-owned tab state into the toolbar webview.
fn push_state(shell: &Rc<Shell>) {
    let changed = {
        let mut state = shell.state.borrow_mut();
        write_state(&mut state, &shell.tabs.borrow());
        let mut last = shell.last_state.borrow_mut();
        if state.as_str() == last.as_str() {
            false
        } else {
            std::mem::swap(&mut *state, &mut *last);
            true
        }
    };
    if !changed {
        return;
    }
    if let Some(toolbar) = shell.toolbar.borrow().as_ref() {
        let _ = toolbar.evaluate_script(&shell.last_state.borrow());
    }
}

fn load(shell: &Rc<Shell>, url: &str) {
    let tab = shell.tabs.borrow().active();
    shell.pending.borrow_mut().push(tab, url);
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
    let opened = shell.tabs.borrow_mut().open(url).is_some();
    if opened {
        push_state(shell);
        load(shell, url);
    } else {
        // Tab cap: reuse the active tab instead of dropping the link.
        navigate(shell, url.to_string());
    }
}

/// Ask the page for its HTML. The injected collector enforces the same cap
/// before posting, so an oversized document is rejected before it crosses IPC.
fn request_reader(shell: &Rc<Shell>) {
    if let Some(content) = shell.content.borrow().as_ref() {
        let _ = content.evaluate_script(&format!(
            "window.__erbiumReader && window.__erbiumReader({});",
            reader::READER_HTML_CAP
        ));
    }
}

fn show_reader(shell: &Rc<Shell>, html: &str) {
    let article = if html.len() > reader::READER_HTML_CAP {
        None
    } else {
        reader::extract_article(html)
    };
    let script = match article {
        Some(article) => reader_overlay_script(&article),
        None => reader_error_script("Reader mode could not find an article on this page."),
    };
    if let Some(content) = shell.content.borrow().as_ref() {
        let _ = content.evaluate_script(&script);
    }
}

fn show_reader_error(shell: &Rc<Shell>, message: &str) {
    // The page can send this message, so bound what gets embedded in a script.
    let message = message.chars().take(160).collect::<String>();
    if let Some(content) = shell.content.borrow().as_ref() {
        let _ = content.evaluate_script(&reader_error_script(&message));
    }
}

fn handle_ipc(shell: &Rc<Shell>, origin: Origin, msg: &str) {
    let (cmd, arg) = msg.split_once(' ').unwrap_or((msg, ""));
    if !allowed_from(origin, cmd) {
        return;
    }
    match cmd {
        "ready" => {
            // The toolbar just (re)loaded: its DOM may be empty, force a push.
            shell.last_state.borrow_mut().clear();
            push_state(shell);
        }
        "navigate" => navigate(shell, normalize_url(arg)),
        "openlink" => {
            // Page content can send this: bound what crosses into the shell.
            if arg.len() <= MAX_LINK_URL {
                open_link(shell, arg);
            }
        }
        "newtab" => {
            if shell.tabs.borrow_mut().open(HOME_PAGE).is_some() {
                push_state(shell);
                load(shell, HOME_PAGE);
            }
        }
        "switch" => {
            if let Ok(id) = arg.parse::<usize>() {
                let switched = shell.tabs.borrow_mut().activate(id);
                if switched {
                    push_state(shell);
                    load_active(shell);
                }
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
        "home" => navigate(shell, HOME_PAGE.to_string()),
        "reader" => request_reader(shell),
        "readerhtml" => show_reader(shell, arg),
        "readererror" => show_reader_error(shell, arg),
        _ => {}
    }
}

fn main() {
    let flags = parse_flags();
    // Debug path: the mini engine is a self-contained prototype and must not
    // touch the window or WebView2 at all.
    if let Some(path) = flags.miniengine.as_deref() {
        match miniengine::render_file(std::path::Path::new(path)) {
            Ok(output) => println!("miniengine: wrote {}", output.display()),
            Err(err) => {
                eprintln!("miniengine: {path}: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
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

    // The content webview starts loading `start` in the builder, so treat it
    // as a load Rust already requested.
    let mut pending = Pending::default();
    pending.push(0, start.clone());
    let shell = Rc::new(Shell {
        tabs: RefCell::new(TabSet::new(start.as_str(), HISTORY_CAP)),
        toolbar: RefCell::new(None),
        content: RefCell::new(None),
        state: RefCell::new(String::new()),
        last_state: RefCell::new(String::new()),
        pending: RefCell::new(pending),
    });

    let toolbar = {
        let shell = Rc::clone(&shell);
        with_browser_args(WebViewBuilder::new_with_web_context(&mut web_context))
            .with_html(TOOLBAR_HTML)
            .with_background_color(TOOLBAR_BG)
            .with_bounds(rect(0.0, 0.0, w, toolbar_h))
            .with_ipc_handler(move |req| handle_ipc(&shell, Origin::Toolbar, req.body()))
            .build_as_child(&window)
            .expect("failed to create toolbar webview")
    };
    *shell.toolbar.borrow_mut() = Some(toolbar);

    let content = {
        let shell_for_load = Rc::clone(&shell);
        let shell_for_title = Rc::clone(&shell);
        let shell_for_links = Rc::clone(&shell);
        let mut builder =
            with_browser_args(WebViewBuilder::new_with_web_context(&mut web_context))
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
                handle_ipc(&shell_for_links, Origin::Content, req.body())
            })
            .with_on_page_load_handler(move |event, url| {
                if !matches!(event, PageLoadEvent::Finished) {
                    return;
                }
                let active = shell_for_load.tabs.borrow().active();
                let outcome = shell_for_load.pending.borrow_mut().resolve(&url, active);
                match outcome {
                    LoadOutcome::Recorded | LoadOutcome::Stale => return,
                    LoadOutcome::Redirect { tab, requested } => {
                        let mut tabs = shell_for_load.tabs.borrow_mut();
                        // Only rewrite if the requested entry is still the
                        // visible one; otherwise this event is out of date.
                        if tab != tabs.active() || tabs.active_tab().url() != requested {
                            return;
                        }
                        tabs.active_tab_mut().replace(&url);
                    }
                    LoadOutcome::PageInitiated => {
                        shell_for_load
                            .tabs
                            .borrow_mut()
                            .active_tab_mut()
                            .visit(&url);
                    }
                }
                push_state(&shell_for_load);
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
        builder
            .build_as_child(&window)
            .expect("failed to create content webview")
    };
    *shell.content.borrow_mut() = Some(content);

    let mut last_size = Some((w as u32, h as u32));
    let mut hidden = false;
    // `--mem`: print the shell and its WebView2 tree every few seconds.
    let interval = Duration::from_secs(mem::REPORT_INTERVAL_SECS);
    let mut next_mem = flags.mem.then(|| Instant::now() + interval);
    if flags.mem {
        mem::report();
    }
    let mut focused = true;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = match next_mem {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        };
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) if next_mem.is_some() => {
                mem::report();
                next_mem = Some(Instant::now() + interval);
                *control_flow = ControlFlow::WaitUntil(next_mem.unwrap());
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            Event::WindowEvent {
                event: WindowEvent::Focused(is_focused),
                ..
            } => {
                focused = is_focused;
                // WebView2's Low target is meant for inactive apps: trim caches
                // while another window has focus, restore Normal on focus.
                set_webviews_memory_low(&shell, hidden || !focused);
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if size.width == 0 || size.height == 0 {
                    // Minimized: stop painting and drop the WebViews to the low
                    // memory target until the window comes back.
                    if !hidden {
                        set_webviews_visible(&shell, false);
                        set_webviews_memory_low(&shell, true);
                        hidden = true;
                    }
                    last_size = None;
                } else if hidden || last_size != Some((size.width, size.height)) {
                    if let Some((toolbar, content)) = layout(size, toolbar_h) {
                        apply_bounds(&shell, toolbar, content);
                        if hidden {
                            set_webviews_visible(&shell, true);
                            set_webviews_memory_low(&shell, !focused);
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

    #[test]
    fn toolbar_state_is_the_expected_protocol() {
        let mut tabs = TabSet::new("https://a.com", 8);
        tabs.active_tab_mut().title = "A".into();
        tabs.open("https://b.com").unwrap();
        tabs.active_tab_mut().title = "B".into();
        let mut out = String::new();
        write_state(&mut out, &tabs);
        assert_eq!(
            out,
            r#"window.render({tabs:[{"id":0,"title":"A","url":"https://a.com"},{"id":1,"title":"B","url":"https://b.com"}],active:1,address:"https://b.com"});"#
        );
    }

    #[test]
    fn toolbar_state_escapes_quotes_backslashes_and_newlines() {
        let mut tabs = TabSet::new("https://a.com", 8);
        tabs.active_tab_mut().title = "a \"b\" \\ c\n".into();
        let mut out = String::new();
        write_state(&mut out, &tabs);
        assert!(out.contains(r#""title":"a \"b\" \\ c ""#));
    }

    #[test]
    fn toolbar_state_reuses_the_buffer() {
        let tabs = TabSet::new("https://a.com", 8);
        let mut out = String::from("stale state, must be replaced");
        write_state(&mut out, &tabs);
        assert!(out.starts_with("window.render({tabs:["));
        assert!(!out.contains("stale"));
    }

    #[test]
    fn flags_parse_mem_without_stealing_the_url() {
        let flags = parse_args(["--mem".to_string(), "example.com".to_string()]);
        assert!(flags.mem);
        assert_eq!(flags.url.as_deref(), Some("example.com"));
    }

    #[test]
    fn flags_default_to_home_with_nothing_enabled() {
        let flags = parse_args(Vec::<String>::new());
        assert!(flags.url.is_none());
        assert!(!flags.mem && !flags.private && !flags.devtools);
    }

    #[test]
    fn content_pages_can_only_open_links() {
        assert!(allowed_from(Origin::Content, "openlink"));
        for cmd in [
            "navigate", "newtab", "switch", "close", "back", "forward", "reload", "ready",
        ] {
            assert!(!allowed_from(Origin::Content, cmd), "{cmd} is toolbar-only");
        }
        assert!(allowed_from(Origin::Toolbar, "navigate"));
    }
}
