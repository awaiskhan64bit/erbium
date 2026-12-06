//! Pure browser logic, no UI and no engine: URL handling and bounded history.
//! Everything here is unit-testable without a window.

pub const HOME_PAGE: &str = "https://duckduckgo.com";

/// Turn whatever the user typed into something a webview can load.
/// Bare domains get `https://`, anything with a space (or no dot) becomes a search.
pub fn normalize_url(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return HOME_PAGE.to_string();
    }
    let lower = s.to_ascii_lowercase();
    const SCHEMES: [&str; 5] = ["http://", "https://", "file://", "about:", "data:"];
    if SCHEMES.iter().any(|p| lower.starts_with(p)) {
        return s.to_string();
    }
    let local = lower.starts_with("localhost") || lower.starts_with("127.0.0.1");
    if !s.contains(' ') && (s.contains('.') || local) {
        return format!("https://{s}");
    }
    format!("https://duckduckgo.com/?q={}", percent_encode(s))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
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

// Used by the unit tests today and by the toolbar/history UI next.
#[allow(dead_code)]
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
    pub fn visit(&mut self, url: impl Into<String>) {
        let url = url.into();
        if self.entries.get(self.cursor) == Some(&url) {
            return;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(url);
        if self.entries.len() > self.cap {
            let overflow = self.entries.len() - self.cap;
            self.entries.drain(0..overflow);
        }
        self.cursor = self.entries.len() - 1;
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
    fn spaces_become_a_search() {
        assert_eq!(
            normalize_url("rust browser"),
            "https://duckduckgo.com/?q=rust+browser"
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
}
