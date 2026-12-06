//! erbium: a RAM-lean browser shell written in Rust.
//!
//! Hybrid by design: Rust owns the process, window, tabs, toolbar protocol,
//! navigation and history (the shell). Chromium (via WebView2) does one job
//! only: rendering web content. See ENGINE_PORTING.md for what a real
//! engine-side Rust migration would look like, step by step.

mod browser;
mod ui;

use std::cell::RefCell;
use std::env;
use std::rc::Rc;

use tao::dpi::{PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebView, WebViewBuilder};

use browser::{is_web_url, normalize_url, shorten_title, TabSet, HISTORY_CAP, HOME_PAGE};
use ui::{LINK_INIT_SCRIPT, TOOLBAR_HTML};

/// Toolbar strip height in logical pixels.
const TOOLBAR_H: f64 = 72.0;

/// Page content may only ask to open a link, and only a sane-sized one.
const MAX_LINK_URL: usize = 64 * 1024;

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
    let start = flags
        .url
        .as_deref()
        .map(normalize_url)
        .unwrap_or_else(|| HOME_PAGE.to_string());

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Erbium")
        .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 800.0))
        .build(&event_loop)
        .expect("failed to create window");

    let toolbar_h = TOOLBAR_H * window.scale_factor();
    let (w, h) = {
        let s = window.inner_size();
        (s.width as f64, s.height as f64)
    };

    let shell = Rc::new(Shell {
        tabs: RefCell::new(TabSet::new(start.as_str(), HISTORY_CAP)),
        toolbar: RefCell::new(None),
        content: RefCell::new(None),
        last_state: RefCell::new(String::new()),
    });

    let toolbar = {
        let shell = Rc::clone(&shell);
        WebViewBuilder::new()
            .with_html(TOOLBAR_HTML)
            .with_bounds(rect(0.0, 0.0, w, toolbar_h))
            .with_ipc_handler(move |req| handle_ipc(&shell, req.body()))
            .build_as_child(&window)
            .expect("failed to create toolbar webview")
    };
    *shell.toolbar.borrow_mut() = Some(toolbar);

    let content = {
        let shell_for_load = Rc::clone(&shell);
        let shell_for_title = Rc::clone(&shell);
        let shell_for_links = Rc::clone(&shell);
        let mut builder = WebViewBuilder::new()
            .with_url(&start)
            .with_bounds(rect(0.0, toolbar_h, w, h - toolbar_h))
            .with_devtools(flags.devtools)
            // Less memory and fewer surprises: no form autofill, no popups,
            // no zoom state, and page permission requests are denied.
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
        builder
            .build_as_child(&window)
            .expect("failed to create content webview")
    };
    *shell.content.borrow_mut() = Some(content);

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
                if let Some(content) = shell.content.borrow().as_ref() {
                    let _ = content.set_bounds(rect(
                        0.0,
                        toolbar_h,
                        size.width as f64,
                        size.height as f64 - toolbar_h,
                    ));
                }
                if let Some(toolbar) = shell.toolbar.borrow().as_ref() {
                    let _ = toolbar.set_bounds(rect(0.0, 0.0, size.width as f64, toolbar_h));
                }
            }
            _ => {}
        }
    });
}
