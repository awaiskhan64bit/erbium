# Porting the engine to Rust, one step at a time

This document is honest about what Erbium is and what a real engine-side Rust migration would look like. It is also the map for where the RAM actually goes.

## Ground truth

- The engine is Chromium (WebView2). This repo cannot modify it: it is a prebuilt runtime that arrives with Windows.
- Chromium is enormous, and its memory cost is architectural: renderer processes each hold a Blink DOM and a V8 heap, plus a GPU process, a network process, and utility processes.
- Rust fixes a class of bugs (memory safety), not the architecture. A Rust rewrite of one component does not shrink the engine's footprint by itself.
- Servo, a from-scratch Rust engine, ran for years and never reached parity with real sites. That is the realistic scale of "rewrite the engine".

## What the shell already does in Rust (this repo)

Every policy decision that bounds memory is ours, not Chromium's:

| Lever | Where | Effect |
| --- | --- | --- |
| One shared engine view for all tabs | `src/main.rs` | N tabs cost Rust kilobytes, not N renderer processes |
| Bounded history per tab (256) | `src/browser.rs` | History cannot grow without limit |
| Popups denied | `with_new_window_req_handler` | No hidden webviews spawning webviews |
| Autofill off | `with_general_autofill_enabled(false)` | Less retained state |
| Opt-in incognito | `--private` | Nothing accumulates on disk |
| Toolbar is local HTML, state in Rust | `src/ui.rs` + IPC | UI has no framework, no bundle, no extra engine view |

## The realistic engine-side ladder

If someone actually wanted to move engine work to Rust, this is the order that has evidence behind it, cheapest first:

1. **Shell and policy (done here).** Browser chrome, tabs, history, session management in Rust around an unmodified engine. This is what Brave-style products do.
2. **Parsing.** HTML/CSS parsing in Rust (`html5ever` is the Rust parser Servo uses). Self-contained, testable against the spec, low risk.
3. **Text and style.** Firefox already ships Rust here: Stylo is a Rust CSS engine inside Gecko. This is the strongest proof that engine components can be ported incrementally.
4. **Rendering.** WebRender is a Rust GPU renderer that shipped in Firefox. A renderer swap is measurable and contained.
5. **Layout.** Harder, deeply coupled to the DOM, no production precedent outside Servo.
6. **JavaScript.** V8-class engines are decade-scale projects. Do not start here.

Each step is verified by behavior, not by "it compiles": run the same pages or workloads through the old and new path and diff the output. That is exactly the record/replay method rust-anything automates, and it is how you would keep a port honest.

## Where the memory goes, and what can actually be done

| Consumer | Rough share | Controllable from the shell? |
| --- | --- | --- |
| Renderer (DOM + JS heap) | Largest | Partly: tab discarding, fewer live views |
| GPU process | Medium | No, engine-owned |
| Network / utility processes | Small | No, engine-owned |
| Browser process | Small | Yes, and it is the part we write |

So the next real RAM wins in this repo are shell-enforced policies: discarding the engine view of hidden tabs, blocking heavy third-party requests at the navigation hook, and exposing a visible memory readout so the effect of each step is measurable.

## The rule

One step at a time, each step verified against the original behavior, each step measured against a RAM budget. Anything that cannot be verified that way does not ship.
