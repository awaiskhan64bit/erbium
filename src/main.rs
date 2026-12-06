//! oxidebrowser: a RAM-lean browser shell written in Rust.
//!
//! Rust owns the process, window, navigation history and resource policy.
//! Chromium (via WebView2) does one job only: rendering web content.

mod browser;

use std::cell::RefCell;
use std::env;
use std::rc::Rc;

use tao::application::ApplicationHandler;
use tao::event::WindowEvent;
use tao::event_loop::{ActiveEventLoop, EventLoop};
use tao::window::{Window, WindowId};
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

struct App {
    window: Option<Window>,
    webview: Option<wry::WebView>,
    history: Rc<RefCell<History>>,
    flags: Flags,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let start = self
            .flags
            .url
            .as_deref()
            .map(normalize_url)
            .unwrap_or_else(|| HOME_PAGE.to_string());
        self.history.borrow_mut().visit(start.clone());

        let window = event_loop
            .create_window(
                Window::default_attributes()
                    .with_title("oxidebrowser")
                    .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 800.0)),
            )
            .expect("failed to create window");

        let history = Rc::clone(&self.history);
        let mut builder = WebViewBuilder::new()
            .with_url(&start)
            .with_devtools(self.flags.devtools)
            // Less memory and fewer surprises: no form autofill, no popups.
            .with_general_autofill_enabled(false)
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny)
            .with_on_page_load_handler(move |event, url| {
                if matches!(event, PageLoadEvent::Finished) {
                    history.borrow_mut().visit(url);
                }
            });

        if self.flags.private {
            builder = builder.with_incognito(true);
        }

        self.webview = Some(builder.build(&window).expect("failed to create webview"));
        self.window = Some(window);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }
}

fn main() {
    let event_loop = EventLoop::new().expect("failed to create event loop");
    let mut app = App {
        window: None,
        webview: None,
        history: Rc::new(RefCell::new(History::new(HISTORY_CAP))),
        flags: parse_flags(),
    };
    event_loop.run_app(&mut app).expect("event loop failed");
}
