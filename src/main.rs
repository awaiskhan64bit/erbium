//! oxidebrowser: a RAM-lean browser shell written in Rust.
//!
//! Rust owns the process, window, navigation history and resource policy.
//! Chromium (via WebView2) does one job only: rendering web content.

mod browser;

use std::cell::RefCell;
use std::env;
use std::rc::Rc;

use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, PageLoadEvent, WebViewBuilder};

use browser::{normalize_url, History, HOME_PAGE};

/// RAM policy: remember a few hundred URLs at most, never unbounded.
const HISTORY_CAP: usize = 256;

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

fn main() {
    let flags = parse_flags();
    let start = flags
        .url
        .as_deref()
        .map(normalize_url)
        .unwrap_or_else(|| HOME_PAGE.to_string());

    let history = Rc::new(RefCell::new(History::new(HISTORY_CAP)));
    history.borrow_mut().visit(start.clone());

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("oxidebrowser")
        .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 800.0))
        .build(&event_loop)
        .expect("failed to create window");

    let history_for_pages = Rc::clone(&history);
    let mut builder = WebViewBuilder::new()
        .with_url(&start)
        .with_devtools(flags.devtools)
        // Less memory and fewer surprises: no form autofill, no popups.
        .with_general_autofill_enabled(false)
        .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny)
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) {
                history_for_pages.borrow_mut().visit(url);
            }
        });

    if flags.private {
        builder = builder.with_incognito(true);
    }

    // Kept alive for the lifetime of the loop: `run` never returns.
    let _webview = builder.build(&window).expect("failed to create webview");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}
