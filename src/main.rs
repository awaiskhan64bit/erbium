//! erbium: a RAM-lean browser shell written in Rust.
//!
//! Hybrid by design: Rust owns the process, window, tabs, toolbar protocol,
//! navigation and history (the shell). Chromium (via WebView2) does one job
//! only: rendering web content. See ENGINE_PORTING.md for what a real
//! engine-side Rust migration would look like, step by step.

mod browser;
mod reader;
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
use ui::{js_str, reader_error_script, reader_overlay_script, LINK_INIT_SCRIPT, TOOLBAR_HTML};

/// Toolbar strip height in logical pixels.
const TOOLBAR_H: f64 = 72.0;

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
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        position: PhysicalPosition::new(x.round() as i32, y.round() as i32).into(),
        size: PhysicalSize::new(w.max(1.0).round() as u32, h.max(1.0).round() as u32).into(),
    }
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
    shell.tabs.borrow_mut().active_tab_mut().visit(url.clone());
    push_state(shell);
    load(shell, &url);
}

fn load_active(shell: &Rc<Shell>) {
    let url = shell.tabs.borrow().active_tab().url().to_string();
    load(shell, &url);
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

fn handle_ipc(shell: &Rc<Shell>, msg: String) {
    let (cmd, arg) = msg.split_once(' ').unwrap_or((msg.as_str(), ""));
    match cmd {
        "ready" => push_state(shell),
        "navigate" => navigate(shell, normalize_url(arg)),
        "openlink" => {
            if is_web_url(arg) {
                let url = arg.to_string();
                shell.tabs.borrow_mut().open(url.clone());
                push_state(shell);
                load(shell, &url);
            }
        }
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
            let url = shell
                .tabs
                .borrow_mut()
                .active_tab_mut()
                .back()
                .map(str::to_string);
            if let Some(url) = url {
                push_state(shell);
                load(shell, &url);
            }
        }
        "forward" => {
            let url = shell
                .tabs
                .borrow_mut()
                .active_tab_mut()
                .forward()
                .map(str::to_string);
            if let Some(url) = url {
                push_state(shell);
                load(shell, &url);
            }
        }
        "reload" => {
            if let Some(content) = shell.content.borrow().as_ref() {
                let _ = content.reload();
            }
        }
        "reader" => request_reader(shell),
        "readerhtml" => show_reader(shell, arg),
        "readererror" => show_reader_error(shell, arg),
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
        tabs: RefCell::new(TabSet::new(start.clone(), HISTORY_CAP)),
        toolbar: RefCell::new(None),
        content: RefCell::new(None),
    });

    let toolbar = {
        let shell = Rc::clone(&shell);
        WebViewBuilder::new()
            .with_html(TOOLBAR_HTML)
            .with_bounds(rect(0.0, 0.0, w, toolbar_h))
            .with_ipc_handler(move |req| handle_ipc(&shell, req.body().to_string()))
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
            .with_ipc_handler(move |req| handle_ipc(&shell_for_links, req.body().to_string()))
            .with_on_page_load_handler(move |event, url| {
                if matches!(event, PageLoadEvent::Finished) {
                    shell_for_load
                        .tabs
                        .borrow_mut()
                        .active_tab_mut()
                        .visit(url);
                    push_state(&shell_for_load);
                }
            })
            .with_document_title_changed_handler(move |title| {
                shell_for_title.tabs.borrow_mut().active_tab_mut().title = shorten_title(&title);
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
