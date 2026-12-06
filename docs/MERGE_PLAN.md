# Merge Plan

Judge snapshot: 2026-12-06, main at `b654caf`. This doc is meant to be re-run, not hand-kept: the table below is the state at the snapshot, and the command block at the bottom regenerates the facts.

Method: branch inventory and conflict detection with `git log`, `git diff main...<branch>` and `git merge-tree --write-tree` (in-memory merge, working tree and refs untouched). No builds or tests were run on any branch, so "compiles" is not claimed anywhere below.

## Branch inventory

| Branch | Tip | Ahead/behind main | Files touched vs main | State | Risk |
| --- | --- | --- | --- | --- | --- |
| agent/engine | 7e432b0 | 1 / 11 | Cargo.lock, Cargo.toml, src/main.rs, src/reader.rs (new), src/ui.rs | ready, needs rebase | Medium |
| agent/review | 0299d33 | 1 / 11 | src/browser.rs, src/main.rs, src/ui.rs | ready, needs rebase + rework | High |
| agent/memory | 5377531 | 0 / 0 | none | merged (f7140fb); autoplay part later reverted in b654caf | done |
| agent/rendering | f6986cf | 0 / 0 | none | merged (dc042e2) | done |
| agent/loader | e1ee4a5 | 0 / 0 | none | merged (c0ee5b4) | done |
| agent/optimizer | e08ad1e | 0 / 0 | none | merged (e6415ce, 5db7131) | done |
| agent/chromium-a | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/chromium-b | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/engine-b | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/shell-ram | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/single-view | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/webview2-a | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |
| agent/webview2-b | b654caf | 0 / 0 | none | no commits yet (may still be running) | re-judge |

Every agent branch is based on `e6415ce`, 11 commits behind main. Even the clean ones need a rebase before merging.

## Overlap and conflict matrix

Detected with `git merge-tree --write-tree` pairwise:

| Pair | Overlapping files | Result |
| --- | --- | --- |
| main + agent/engine | src/main.rs, src/ui.rs (Cargo.* only on the branch) | **CONFLICT in src/main.rs** |
| main + agent/review | src/main.rs, src/ui.rs | **CONFLICT in src/main.rs** |
| agent/engine + agent/review | src/main.rs, src/ui.rs | **CONFLICT in src/main.rs and src/ui.rs** |

Conflict pair (flagged as required): **agent/engine and agent/review both touch `src/main.rs`** (and `src/ui.rs`). They cannot both merge cleanly in any order; the second one always needs a manual rebase.

What each one changes in the hot file:

- agent/engine: adds `mod reader`, moves `js_str` from main.rs into ui.rs, adds reader IPC arms (`reader`, `readerhtml`, `readererror`) and a new `src/reader.rs` (html5ever extraction). Conflicts are mostly insertion/import level.
- agent/review: rewrites `handle_ipc` (origin gate), `load()` (pending-load tracking), the page-load handler (redirect vs page-initiated), adds `Pending`/`LoadOutcome` in browser.rs, plus a ScaleFactorChanged arm. Deep control-flow rewrite of code main has already changed.

## Merge order

1. **agent/engine** (rebase onto main, merge first)
2. **agent/review** (rebase onto the result, merge second)

Why: engine is the more independent branch (new module, additive), and its main.rs conflicts are mechanical. Review is the most entangled with work main already absorbed (page-load handling, IPC narrowing, resize/DPI), so it goes last, when the tree is otherwise settled. It also owns the trust boundary that engine's reader IPC has to respect, which makes the reconciliation a single decision in one place.

If security priority outweighs merge cost, flip the order, but the reconciliation below is still required either way.

## Reject / redo

Nothing is rejected outright. Redo items before merging:

- **agent/review**: drop the `ScaleFactorChanged` arm that sets `toolbar_h`. Main already has DPI-aware relayout (src/main.rs around line 420) from the rendering merge; the branch hunk is stale duplication.
- **agent/review + agent/engine integration**: review's origin gate allows content pages to send only `openlink`. Engine's reader collector posts `readerhtml` and `readererror` from the page over the same IPC, so reader mode silently breaks after both merge. Decide once: either allow those two commands from content (they are bounded: HTML cap re-checked in Rust, error text truncated to 160 chars and escaped), or move collection to a Rust-side script return. Whichever branch merges second must carry this fix.
- **Branches with no commits** are not rejected, just not ready. Re-judge when the swarm lands work.

Lesson from the already-merged set: agent/memory merged with `with_autoplay(false)`, which broke webview creation and was reverted in `b654caf`. Rebase-and-retest, don't trust a clean merge.

## Re-judge commands

Run from anywhere; regenerates the inventory and conflict data:

```powershell
$repo = 'C:\Users\awais\projects\erbium'
git -C $repo for-each-ref --format="%(refname:short) %(objectname:short) %(subject)" refs/heads/main refs/heads/agent
foreach ($b in (git -C $repo branch --list 'agent/*' | ForEach-Object { $_.Trim().TrimStart('+ ') })) {
  Write-Output "== $b =="
  git -C $repo log --oneline main..$b
  git -C $repo diff --name-only main...$b
  git -C $repo merge-tree --write-tree --name-only main $b 2>&1 |
    Select-String -Pattern 'CONFLICT|^src/|^Cargo'
  Write-Output ''
}
```

A `merge-tree` exit code of 1 with `CONFLICT` lines means a real conflict; an empty file list for `main...$b` means the branch has nothing to merge yet (or is already merged).
