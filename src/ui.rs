//! The toolbar UI: a small local HTML page rendered in its own webview strip.
//! It only draws and talks to Rust over the IPC channel; all state lives in Rust.

use crate::reader::{Article, Block};

/// JS/JSON string literal for embedding text in an evaluated script.
pub fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub const TOOLBAR_HTML: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><style>
:root { color-scheme: dark; }
* { box-sizing: border-box; margin: 0; }
body { font: 12px system-ui, sans-serif; background: #1b1b1d; color: #e6e6e6; overflow: hidden; user-select: none; }
#tabs { display: flex; align-items: flex-end; gap: 2px; padding: 6px 8px 0; }
.tab { display: flex; align-items: center; gap: 6px; max-width: 220px; padding: 5px 10px; border-radius: 7px 7px 0 0; background: #26262a; color: #b9b9b9; }
.tab.active { background: #3a3a3f; color: #fff; }
.tab .t { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 170px; }
.tab .x { border: 0; background: none; color: inherit; font-size: 12px; padding: 0 2px; cursor: pointer; }
#new { border: 0; background: none; color: #b9b9b9; font-size: 16px; padding: 0 8px 2px; cursor: pointer; }
#bar { display: flex; align-items: center; gap: 6px; padding: 6px 8px; }
#bar button { border: 0; background: #26262a; color: #d0d0d0; border-radius: 6px; width: 28px; height: 28px; cursor: pointer; font-size: 13px; }
#bar button:hover { background: #333338; }
#addr { flex: 1; height: 30px; border: 1px solid #3a3a3f; border-radius: 15px; background: #26262a; color: #e6e6e6; padding: 0 14px; outline: none; font: inherit; }
#addr:focus { border-color: #6b6b72; }
</style></head><body>
<div id="tabs"></div>
<div id="bar">
  <button id="home" title="Home">&#8962;</button>
  <button id="back" title="Back">&#8592;</button>
  <button id="fwd" title="Forward">&#8594;</button>
  <button id="reload" title="Reload">&#8635;</button>
  <button id="reader" title="Reader mode">Aa</button>
  <input id="addr" placeholder="Search Google or type a URL" spellcheck="false" autocomplete="off">
</div>
<script>
const send = m => window.ipc && window.ipc.postMessage(m);
const tabsEl = document.getElementById('tabs');
const addr = document.getElementById('addr');
document.getElementById('home').onclick = () => send('home');
document.getElementById('back').onclick = () => send('back');
document.getElementById('fwd').onclick = () => send('forward');
document.getElementById('reload').onclick = () => send('reload');
document.getElementById('reader').onclick = () => send('reader');
addr.addEventListener('keydown', e => {
  if (e.key === 'Enter') { send('navigate ' + addr.value); addr.blur(); }
});
const plus = document.createElement('button');
plus.id = 'new';
plus.textContent = '+';
plus.onclick = () => send('newtab');
tabsEl.append(plus);

const tabEls = [];
window.render = state => {
  while (tabEls.length < state.tabs.length) {
    const el = document.createElement('div');
    const label = document.createElement('span');
    label.className = 't';
    const x = document.createElement('button');
    x.className = 'x';
    x.textContent = '\u00d7';
    el.append(label, x);
    el.onclick = () => send('switch ' + el.dataset.id);
    x.onclick = ev => { ev.stopPropagation(); send('close ' + el.dataset.id); };
    tabsEl.insertBefore(el, plus);
    tabEls.push(el);
  }
  while (tabEls.length > state.tabs.length) tabEls.pop().remove();
  state.tabs.forEach((t, i) => {
    const el = tabEls[i];
    el.dataset.id = t.id;
    el.className = 'tab' + (t.id === state.active ? ' active' : '');
    el.firstChild.textContent = t.title || t.url;
  });
  if (document.activeElement !== addr) addr.value = state.address;
};
send('ready');
</script></body></html>
"#;

/// Injected into every page. Rust owns the policy: links that want a new window
/// become IPC messages, and Rust decides whether to open them as tabs.
pub const LINK_INIT_SCRIPT: &str = r#"
(() => {
  const schedule = window.setTimeout.bind(window);
  let gesture = false; // true while a click the user made is dispatched
  const open = url => {
    try { window.ipc.postMessage('openlink ' + url); return true; } catch (e) { return false; }
  };
  addEventListener('click', e => {
    gesture = e.isTrusted;
    schedule(() => { gesture = false; }, 0);
    if (!e.isTrusted) return; // scripted clicks must not open tabs
    const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    if (a.target === '_blank' || e.ctrlKey || e.metaKey || e.shiftKey) {
      if (!/^https?:/i.test(a.href)) return; // let the engine handle mailto:, javascript:, ...
      if (open(a.href)) e.preventDefault(); // only swallow the click if Rust can act on it
    }
  }, true);
  // Popups stay blocked, and a page that calls window.open on load must not
  // open tabs forever: forward it only from a click the user made.
  window.open = url => {
    if (url && gesture) open(String(url));
    return null;
  };
  if (window.top === window) {
    window.__erbiumReader = cap => {
      try {
        const html = document.documentElement.outerHTML;
        if (html.length > cap) { window.ipc.postMessage('readererror Page is too large for reader mode'); return; }
        window.ipc.postMessage('readerhtml ' + html);
      } catch (e) {
        window.ipc.postMessage('readererror Reader mode is unavailable on this page');
      }
    };
  }
})();
"#;

/// Overlay the extracted article on top of the page. All text goes in through
/// textContent, never innerHTML, so article markup cannot become live markup.
pub fn reader_overlay_script(article: &Article) -> String {
    let mut js = String::with_capacity(
        2048 + article.blocks.iter().map(|block| block.text().len()).sum::<usize>(),
    );
    js.push_str(
        r#"(() => {
  const old = document.getElementById('__erbium_reader');
  if (old) old.remove();
  const prevOverflow = document.documentElement.style.overflow;
  const root = document.createElement('div');
  root.id = '__erbium_reader';
  const rs = root.style;
  rs.position = 'fixed'; rs.inset = '0'; rs.zIndex = '2147483647';
  rs.overflow = 'auto'; rs.background = '#faf9f6'; rs.color = '#1c1c1c';
  rs.font = '18px/1.7 Georgia, "Times New Roman", serif';
  rs.padding = '48px 24px 96px';
  const page = document.createElement('div');
  page.style.maxWidth = '720px'; page.style.margin = '0 auto';
  const bar = document.createElement('div');
  bar.style.display = 'flex'; bar.style.alignItems = 'center';
  bar.style.marginBottom = '28px';
  const label = document.createElement('span');
  label.textContent = 'Reader mode';
  label.style.font = '600 11px system-ui, sans-serif';
  label.style.letterSpacing = '0.06em';
  label.style.textTransform = 'uppercase';
  label.style.color = '#6b675f';
  const close = document.createElement('button');
  close.textContent = 'Close';
  close.style.marginLeft = 'auto';
  close.style.border = '1px solid #c9c5bc';
  close.style.background = '#fff';
  close.style.color = '#1c1c1c';
  close.style.borderRadius = '999px';
  close.style.padding = '6px 14px';
  close.style.cursor = 'pointer';
  close.style.font = '13px system-ui, sans-serif';
  close.onclick = () => {
    root.remove();
    document.documentElement.style.overflow = prevOverflow;
  };
  bar.append(label, close);
  const title = document.createElement('h1');
  title.style.font = '600 30px/1.25 Georgia, serif';
  title.style.margin = '0 0 24px';
  title.textContent = "#,
    );
    js.push_str(&js_str(&article.title));
    js.push_str(";\n  const blocks = [");
    for block in &article.blocks {
        let tag = match block {
            Block::Heading(_) => "h2",
            Block::Paragraph(_) => "p",
        };
        js.push_str(&format!("[{:?}, {}],", tag, js_str(block.text())));
    }
    js.push_str(
        r#"];
  for (const [tag, text] of blocks) {
    const el = document.createElement(tag);
    el.textContent = text;
    if (tag === 'h2') {
      el.style.font = '600 21px/1.35 Georgia, serif';
      el.style.margin = '28px 0 10px';
    } else {
      el.style.margin = '0 0 16px';
    }
    page.appendChild(el);
  }
  page.prepend(title);
  page.prepend(bar);
  root.appendChild(page);
  document.body.appendChild(root);
  document.documentElement.style.overflow = 'hidden';
  root.scrollTop = 0;
})();"#,
    );
    js
}

/// Small toast for reader failures; same textContent rule as the overlay.
pub fn reader_error_script(message: &str) -> String {
    let mut js = String::from(
        r#"(() => {
  const old = document.getElementById('__erbium_reader_error');
  if (old) old.remove();
  const el = document.createElement('div');
  el.id = '__erbium_reader_error';
  el.textContent = "#,
    );
    js.push_str(&js_str(message));
    js.push_str(
        r#";
  el.style.position = 'fixed';
  el.style.left = '50%';
  el.style.bottom = '24px';
  el.style.transform = 'translateX(-50%)';
  el.style.zIndex = '2147483647';
  el.style.maxWidth = '520px';
  el.style.padding = '10px 16px';
  el.style.borderRadius = '8px';
  el.style.background = '#1c1c1c';
  el.style.color = '#faf9f6';
  el.style.font = '13px system-ui, sans-serif';
  el.style.boxShadow = '0 6px 24px rgba(0,0,0,0.25)';
  document.body.appendChild(el);
  setTimeout(() => el.remove(), 4000);
})();"#,
    );
    js
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_strings_escape_quotes_backslashes_and_newlines() {
        assert_eq!(js_str("a\"b\\c\nd"), "\"a\\\"b\\\\c d\"");
    }

    #[test]
    fn overlay_text_is_a_string_literal_not_markup() {
        let article = Article {
            title: "A \"title\"\nwith lines".to_string(),
            blocks: vec![
                Block::Heading("Heading".to_string()),
                Block::Paragraph("</script><img src=x>".to_string()),
            ],
        };
        let js = reader_overlay_script(&article);
        assert!(js.contains(r#""A \"title\" with lines""#));
        // The markup stays inside a JS string literal; it is assigned with
        // textContent at runtime, so it cannot become live markup.
        assert!(js.contains(r#"["p", "</script><img src=x>"]"#));
        assert!(js.contains(r#"["h2", "Heading"]"#));
    }
}

