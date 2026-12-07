//! Pure browser logic, no UI and no engine: URL handling, bounded history, tabs.
//! Everything here is unit-testable without a window.

use std::collections::VecDeque;

pub const HOME_PAGE: &str = "https://www.google.com";
pub const SEARCH_PREFIX: &str = "https://www.google.com/search?q=";

/// RAM policy: remember a few hundred URLs per tab at most, never unbounded.
pub const HISTORY_CAP: usize = 256;

/// RAM policy: page titles can be arbitrarily long; keep a display-sized prefix.
pub const TITLE_CAP: usize = 120;

/// RAM policy: a URL longer than this is not remembered in history. The
/// count cap alone still lets 256 multi-megabyte URLs per tab pile up.
pub const URL_CAP: usize = 8 * 1024;

/// RAM/CPU policy: every tab keeps its own bounded history and is re-serialized
/// into the toolbar on each event, so the tab count is bounded too.
pub const TAB_CAP: usize = 32;

/// Turn whatever the user typed into something a webview can load.
/// Bare domains get `https://`, anything with a space (or no dot) becomes a Google search.
pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return HOME_PAGE.to_string();
    }
    const SCHEMES: [&str; 5] = ["http://", "https://", "file://", "about:", "data:"];
    if SCHEMES.iter().any(|p| starts_with_ignore_ascii_case(s, p)) {
        return s.to_string();
    }
    let local = starts_with_ignore_ascii_case(s, "localhost")
        || starts_with_ignore_ascii_case(s, "127.0.0.1");
    if !s.contains(' ') && (s.contains('.') || local) {
        return format!("https://{s}");
    }
    search(s)
}

/// ASCII-case-insensitive prefix check without allocating a lowercased copy.
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

pub fn search(query: &str) -> String {
    format!("{SEARCH_PREFIX}{}", percent_encode(query))
}

/// Keep only a display-sized prefix of a page title (char-safe), trimmed.
pub fn shorten_title(title: &str) -> String {
    let end = title
        .char_indices()
        .nth(TITLE_CAP)
        .map_or(title.len(), |(index, _)| index);
    title[..end].trim().to_string()
}

/// Only real web URLs are allowed to be opened from page content.
/// Blocks javascript:, file:, data: and anything with whitespace.
pub fn is_web_url(url: &str) -> bool {
    let u = url.trim();
    (starts_with_ignore_ascii_case(u, "https://") || starts_with_ignore_ascii_case(u, "http://"))
        && !u.chars().any(char::is_whitespace)
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Bounded back/forward history. The cap is the RAM policy: a browser can
/// remember millions of URLs, we deliberately remember few.
#[derive(Debug)]
pub struct History {
    entries: Vec<String>,
    cursor: usize,
    cap: usize,
}

#[allow(dead_code)] // len/is_empty are used by tests today and the toolbar next
impl History {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
            cap: cap.max(1),
        }
    }

    /// Record a navigation. Re-visiting the current entry is a no-op, and
    /// navigating after going back drops the forward tail, like a real browser.
    /// Returns false when nothing changed. The URL is compared before it is
    /// copied, so a no-op visit does not allocate.
    pub fn visit(&mut self, url: impl AsRef<str>) -> bool {
        let url = url.as_ref();
        if self.entries.get(self.cursor).map(String::as_str) == Some(url) {
            return false;
        }
        // shortcut: oversized URLs are dropped, never truncated, so back()
        // can never navigate to a fabricated URL. Widen URL_CAP if real pages
        // need to round-trip longer ones.
        if url.len() > URL_CAP {
            return false;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(url.to_string());
        if self.entries.len() > self.cap {
            let overflow = self.entries.len() - self.cap;
            self.entries.drain(0..overflow);
        }
        self.cursor = self.entries.len() - 1;
        true
    }

    pub fn back(&mut self) -> Option<&str> {
        self.cursor = self.cursor.saturating_sub(1);
        self.current()
    }

    pub fn forward(&mut self) -> Option<&str> {
        if self.cursor + 1 < self.entries.len() {
            self.cursor += 1;
        }
        self.current()
    }

    pub fn current(&self) -> Option<&str> {
        self.entries.get(self.cursor).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One logical tab. It owns its own bounded history, not its own engine view:
/// all tabs share a single webview, so opening tabs costs kilobytes, not megabytes.
#[derive(Debug)]
pub struct Tab {
    pub title: String,
    history: History,
}

impl Tab {
    pub fn new(url: impl AsRef<str>, cap: usize) -> Self {
        let mut history = History::new(cap);
        history.visit(url);
        Self {
            title: String::new(),
            history,
        }
    }

    pub fn url(&self) -> &str {
        self.history.current().unwrap_or(HOME_PAGE)
    }

    pub fn visit(&mut self, url: impl AsRef<str>) -> bool {
        self.history.visit(url)
    }

    pub fn back(&mut self) -> Option<&str> {
        self.history.back()
    }

    pub fn forward(&mut self) -> Option<&str> {
        self.history.forward()
    }
}

/// The tab set: always at least one tab, active index always valid.
#[derive(Debug)]
pub struct TabSet {
    tabs: Vec<Tab>,
    active: usize,
    cap: usize,
}

#[allow(dead_code)]
impl TabSet {
    pub fn new(start: impl AsRef<str>, cap: usize) -> Self {
        Self {
            tabs: vec![Tab::new(start, cap)],
            active: 0,
            cap,
        }
    }

    /// Open a tab and make it active. Returns its id.
    /// At TAB_CAP the set does not grow and the active id is returned.
    pub fn open(&mut self, url: impl AsRef<str>) -> usize {
        if self.tabs.len() < TAB_CAP {
            self.tabs.push(Tab::new(url, self.cap));
            self.active = self.tabs.len() - 1;
        }
        self.active
    }

    /// Close a tab. The last remaining tab is never closed.
    /// Returns true if the closed tab was the active one.
    pub fn close(&mut self, id: usize) -> bool {
        if self.tabs.len() <= 1 || id >= self.tabs.len() {
            return false;
        }
        let was_active = id == self.active;
        self.tabs.remove(id);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if id < self.active {
            self.active -= 1;
        }
        was_active
    }

    pub fn activate(&mut self, id: usize) {
        if id < self.tabs.len() {
            self.active = id;
        }
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Record a URL in a specific tab's history without changing the active
    /// tab. This is how a late page-load event lands on the right tab.
    pub fn visit_in(&mut self, id: usize, url: impl AsRef<str>) -> bool {
        match self.tabs.get_mut(id) {
            Some(tab) => tab.visit(url),
            None => false,
        }
    }

    /// Current URL of a tab, without touching the active tab.
    pub fn url_of(&self, id: usize) -> Option<&str> {
        self.tabs.get(id).map(Tab::url)
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }
}

/// Bounded FIFO of navigations the shell requested, so a late page-load event
/// lands on the tab that requested it, not on whichever tab is active when it
/// arrives (the "my tab just closed" bug).
#[derive(Debug)]
pub struct PendingLoads {
    queue: VecDeque<(usize, String)>,
    cap: usize,
}

impl PendingLoads {
    pub fn new(cap: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    pub fn push(&mut self, tab: usize, url: impl Into<String>) {
        if self.queue.len() >= self.cap {
            self.queue.pop_front();
        }
        self.queue.push_back((tab, url.into()));
    }

    /// Which tab a finished load belongs to. Exact URL matches win (redirect
    /// chains leave several entries); otherwise the oldest request is used.
    pub fn finish(&mut self, url: &str) -> Option<usize> {
        if let Some(pos) = self.queue.iter().position(|(_, u)| u == url) {
            return self.queue.remove(pos).map(|(tab, _)| tab);
        }
        self.queue.pop_front().map(|(tab, _)| tab)
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_domain_gets_https() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
    }

    #[test]
    fn existing_scheme_is_kept() {
        assert_eq!(normalize_url("http://example.com"), "http://example.com");
        assert_eq!(normalize_url("about:blank"), "about:blank");
    }

    #[test]
    fn spaces_become_a_google_search() {
        assert_eq!(
            normalize_url("rust browser"),
            "https://www.google.com/search?q=rust+browser"
        );
    }

    #[test]
    fn localhost_gets_https_without_a_dot() {
        assert_eq!(normalize_url("localhost:3000"), "https://localhost:3000");
    }

    #[test]
    fn empty_input_goes_home() {
        assert_eq!(normalize_url("   "), HOME_PAGE);
    }

    #[test]
    fn history_back_and_forward() {
        let mut h = History::new(8);
        h.visit("https://a.com");
        h.visit("https://b.com");
        assert_eq!(h.back(), Some("https://a.com"));
        assert_eq!(h.back(), Some("https://a.com"));
        assert_eq!(h.forward(), Some("https://b.com"));
        assert_eq!(h.forward(), Some("https://b.com"));
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::new(3);
        for i in 0..10 {
            h.visit(format!("https://e{i}.com"));
        }
        assert_eq!(h.len(), 3);
        assert_eq!(h.current(), Some("https://e9.com"));
    }

    #[test]
    fn navigating_after_back_drops_the_forward_tail() {
        let mut h = History::new(8);
        h.visit("https://a.com");
        h.visit("https://b.com");
        h.visit("https://c.com");
        h.back();
        h.back();
        h.visit("https://d.com");
        assert_eq!(h.len(), 2);
        assert_eq!(h.current(), Some("https://d.com"));
        assert_eq!(h.forward(), Some("https://d.com"));
    }

    #[test]
    fn revisiting_the_current_page_is_a_noop() {
        let mut h = History::new(8);
        h.visit("https://a.com");
        h.visit("https://a.com");
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn oversized_urls_are_not_retained() {
        let mut h = History::new(8);
        h.visit("https://a.com");
        let huge = format!("https://e.com/{}", "x".repeat(URL_CAP));
        assert!(!h.visit(&huge));
        assert_eq!(h.len(), 1);
        assert_eq!(h.current(), Some("https://a.com"));
        assert!(h.visit("https://b.com"));
        assert_eq!(h.current(), Some("https://b.com"));
    }

    #[test]
    fn a_url_exactly_at_the_cap_is_kept() {
        let mut h = History::new(8);
        let prefix = "https://e.com/";
        let url = format!("{prefix}{}", "x".repeat(URL_CAP - prefix.len()));
        assert_eq!(url.len(), URL_CAP);
        assert!(h.visit(&url));
        assert_eq!(h.current(), Some(url.as_str()));
    }

    #[test]
    fn opening_tabs_activates_the_new_one() {
        let mut t = TabSet::new("https://a.com", 8);
        assert_eq!(t.open("https://b.com"), 1);
        assert_eq!(t.active(), 1);
        assert_eq!(t.active_tab().url(), "https://b.com");
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn closing_the_active_tab_falls_back() {
        let mut t = TabSet::new("https://a.com", 8);
        t.open("https://b.com");
        t.open("https://c.com");
        assert!(t.close(2));
        assert_eq!(t.active(), 1);
        assert_eq!(t.active_tab().url(), "https://b.com");
    }

    #[test]
    fn closing_a_tab_before_the_active_one_keeps_the_same_tab_active() {
        let mut t = TabSet::new("https://a.com", 8);
        t.open("https://b.com");
        t.open("https://c.com");
        assert!(!t.close(0));
        assert_eq!(t.active(), 1);
        assert_eq!(t.active_tab().url(), "https://c.com");
    }

    #[test]
    fn the_last_tab_cannot_be_closed() {
        let mut t = TabSet::new("https://a.com", 8);
        assert!(!t.close(0));
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn each_tab_keeps_its_own_history() {
        let mut t = TabSet::new("https://a.com", 8);
        t.open("https://b.com");
        t.active_tab_mut().visit("https://b2.com");
        t.activate(0);
        assert_eq!(t.active_tab().url(), "https://a.com");
        t.activate(1);
        assert_eq!(t.active_tab_mut().back(), Some("https://b.com"));
    }

    #[test]
    fn titles_are_capped() {
        let long = "a".repeat(500);
        assert_eq!(shorten_title(&long).chars().count(), TITLE_CAP);
        assert_eq!(shorten_title("  hello  "), "hello");
    }

    #[test]
    fn only_web_urls_open_from_links() {
        assert!(is_web_url("https://example.com"));
        assert!(is_web_url("http://localhost:3000"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("file:///C:/secret"));
        assert!(!is_web_url("https://example.com/a b"));
    }

    #[test]
    fn scheme_matching_is_case_insensitive() {
        assert_eq!(normalize_url("HTTP://example.com"), "HTTP://example.com");
    }

    #[test]
    fn search_encodes_reserved_characters() {
        assert_eq!(search("a&b"), "https://www.google.com/search?q=a%26b");
    }

    #[test]
    fn visit_reports_whether_history_changed() {
        let mut h = History::new(8);
        assert!(h.visit("https://a.com"));
        assert!(!h.visit("https://a.com"));
        assert!(h.visit("https://b.com"));
    }

    #[test]
    fn tab_count_is_bounded() {
        let mut t = TabSet::new("https://a.com", 8);
        for i in 0..TAB_CAP + 10 {
            t.open(format!("https://e{i}.com"));
        }
        assert_eq!(t.len(), TAB_CAP);
        assert_eq!(t.active(), TAB_CAP - 1);
        assert_eq!(t.open("https://overflow.com"), TAB_CAP - 1);
        assert_eq!(t.len(), TAB_CAP);
    }

    #[test]
    fn pending_loads_are_matched_in_order() {
        let mut p = PendingLoads::new(8);
        p.push(0, "https://a.com");
        p.push(1, "https://b.com");
        assert_eq!(p.finish("https://a.com"), Some(0));
        assert_eq!(p.finish("https://b.com"), Some(1));
        assert_eq!(p.finish("https://nothing.com"), None);
    }

    #[test]
    fn pending_loads_exact_match_beats_fifo() {
        let mut p = PendingLoads::new(8);
        p.push(0, "https://a.com");
        p.push(1, "https://b.com");
        // b finishes first (tab switch does not corrupt the old tab's entry)
        assert_eq!(p.finish("https://b.com"), Some(1));
        assert_eq!(p.finish("https://a.com"), Some(0));
    }

    #[test]
    fn pending_loads_are_bounded() {
        let mut p = PendingLoads::new(2);
        p.push(0, "https://a.com");
        p.push(1, "https://b.com");
        p.push(2, "https://c.com");
        assert_eq!(p.len(), 2);
        assert_eq!(p.finish("https://a.com"), Some(1)); // oldest dropped, fifo fallback
    }
}
