//! The toolbar UI: a small local HTML page rendered in its own webview strip.
//! It only draws and talks to Rust over the IPC channel; all state lives in Rust.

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
  <button id="back" title="Back">&#8592;</button>
  <button id="fwd" title="Forward">&#8594;</button>
  <button id="reload" title="Reload">&#8635;</button>
  <input id="addr" placeholder="Search Google or type a URL" spellcheck="false" autocomplete="off">
</div>
<script>
const send = m => window.ipc && window.ipc.postMessage(m);
const tabsEl = document.getElementById('tabs');
const addr = document.getElementById('addr');
document.getElementById('back').onclick = () => send('back');
document.getElementById('fwd').onclick = () => send('forward');
document.getElementById('reload').onclick = () => send('reload');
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
  const open = url => { try { window.ipc.postMessage('openlink ' + url); } catch (e) {} };
  addEventListener('click', e => {
    const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    if (a.target === '_blank' || e.ctrlKey || e.metaKey || e.shiftKey) {
      e.preventDefault();
      open(a.href);
    }
  }, true);
  window.open = url => { if (url) open(String(url)); return null; };
})();
"#;
