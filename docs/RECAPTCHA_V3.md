# reCAPTCHA v3 — measurement harness, engine fixes, and the multi-document model

Reproducible way to measure the score the engine receives from reCAPTCHA v3,
the engine work that made it pass, and how frames own a real document.

## Result

| Page | Chromium 156 (same machine / IP) | browser_oxide |
|---|---|---|
| `recaptcha-demo.appspot.com` (Google's own v3 score demo) | token 2361, **score 0.9** | token ~2320, **score 0.9** |
| `cleantalk.org/recaptcha-v3-score-test` | 403 from CleanTalk's own Bot Detector | token ~2320, **score 0.5** |

Three consecutive runs on the Google demo return 0.9.

## Cost: browser_oxide vs Chromium

Same machine, same IP, cold start to a verified token on Google's v3 demo page
(`/home/paseo/bo-test/bench.py`: 3 runs each, peak RSS sampled every 25 ms over
the whole process tree).

| | browser_oxide | Chromium 156 | ratio |
|---|---:|---:|---|
| **peak RSS (whole tree)** | **180 MB** | **1222 MB** | **6.8x lighter** |
| wall time, cold start -> token | 9.0 s | 4.2 s | 2.2x slower |
| — navigation | 4.2 s | 1.9 s | |
| — token + server verify | 4.8 s | 1.5 s | 3.2x |

Progress on this page, same harness: 14.2 s -> 9.0 s total, navigation 15.5 s -> 4.2 s.

The reCAPTCHA work itself is the same in both: the widget runs, the anchor frame
handshakes, the token verifies, and both get score 0.9.

### What the navigation time was, and what changed

`BROWSER_OXIDE_BUILD_PROFILE=1` showed the build itself is ~2.5 s; the rest was
two separate waits, both since removed:

1. **A second drain after the build** used `max(remaining_budget, 8 s)` and a
   single `run_until_idle`. That only returns when the loop has *nothing* left
   to do — and a page carrying an invisible reCAPTCHA badge never gets there,
   because the widget polls forever. Every such navigation burned the whole
   budget (~12 s). It now drains in 200 ms slices and leaves once
   `readyState === 'complete'` with no pending navigation, after a short
   stabilisation window (a challenge page keeps the full budget).
2. **The fast-exit gate** required `body_len > 50 KB`, so every small, clean
   page spun out the budget. The size gate was there to stop an *unrecognised*
   challenge stub from being returned before its JS redirect; that is now
   expressed directly — refuse to fast-exit while a navigation is pending.
   Size is no longer part of the condition.

### The remaining token-step gap

The widget's own async chain takes ~4.8 s here versus ~1.5 s in Chromium. It is
**not** network (measured: 42-323 ms per request, keep-alive working), **not**
`MessagePort` delivery (20 round trips = 30 ms) and **not** image loading
(patching `<img>` to fire `load` changes nothing).

The trace narrows it to a single stall: no port message is exchanged between
t≈0.05 s and t≈3.56 s, after which the whole handshake (86 messages) completes
in ~0.7 s. So the widget sits on an internal `await` for ~3.5 s and then
finishes normally.

Instrumentation note: `Date.now()` inside a busy page under-reports badly in
this engine (it reported 0.69 s for 4.5 s of wall time), so all timings above
come from the harness's own clock, via `window.__stage` markers polled every
50 ms. Do not trust in-page timings here yet.

The widget's fallback is triggered by a failure we cannot yet see: deno_core
dispatches `unhandledrejection` on the **main realm only**, so a rejected
promise inside a frame is completely silent (verified: injecting
`Promise.reject()` into the frame produces no event). Wrapping
`Promise.prototype.then` to observe them segfaults V8, and wrapping timer
callbacks shows no throw. The correct fix is a `set_promise_reject_callback`
that records per-context and dispatches into the frame's realm —
`deno_core::bindings::promise_reject_callback` is `pub(crate)`, so it has to be
reimplemented rather than chained. That is the last step to full time parity.

Two more engine bugs found while chasing it, both fixed:

* **`Worker` script fetch deadlocked.** `op_worker_sync_fetch` reused the shared
  HTTP client, whose pooled connections belong to the main runtime — and the op
  blocks that runtime while it waits. So the fetch could never complete and the
  caller sat on the 30 s timeout. Measured: spawning a worker from a remote
  script URL took **30 001 ms**, now **121 ms**. `op_net_fetch_sync` already
  documents and avoids exactly this hazard; the worker path now builds a fresh
  client with shared state too.
* **The widget's fallback timer.** With the trace on, reCAPTCHA's anchor frame
  completes its whole port handshake in ~10 ms, then waits on its own 5 s
  fallback timer before continuing (our engine fires that timer early, at
  ~3.6 s, which is why the token step is bimodal: ~0.6 s when the widget is
  already warm, ~4.8 s when it takes the fallback). That is what is left of the
  gap, and it is the widget reacting to something our frame does differently,
  not a network or scheduling cost.

Also worth knowing: `op_set_child_realm_prop` costs a V8 `ContextScope` switch.
Copying ~500 globals into a frame one property at a time was a large part of
the frame's start-up; it is now a single bundled op + one in-realm copy, which
took a warm token from 4.3 s to 0.26 s.

## Measuring

```bash
# Google's official v3 score demo (score comes back from Google's backend)
RECAPTCHA_PAGE="https://recaptcha-demo.appspot.com/recaptcha-v3-request-scores.php" \
  ./target/release/examples/recaptcha_v3_score

# CleanTalk's score test
./target/release/examples/recaptcha_v3_score
```

One summary line plus the raw JSON:

```
[STATUS: OK] token=2318 chars | score=0.9 | probe=1759ms
```

The harness exits as soon as the probe reports, instead of draining a fixed
budget.

## Iterating without rebuilding

| Variable | Effect |
|---|---|
| `BROWSER_OXIDE_JS_DIR=crates/browser_oxide/src/js_runtime/js` | engine's internal JS read from disk instead of the compiled-in copy |
| `BROWSER_OXIDE_DEBUG_IFRAME=1` | iframe trace in `globalThis.__iflog` (+ port/handler/subtle tracing) |
| `BROWSER_OXIDE_CROSS_ORIGIN_IFRAMES=0` | opt OUT of cross-origin frame materialization (on by default) |
| `BROWSER_OXIDE_DEBUG_CHILD_REALM=1` | surface child-realm eval errors (otherwise swallowed) |

The probe lives in `examples/recaptcha_probe.js` and is read at runtime
(`RECAPTCHA_JS=…` to override), so probe changes cost no rebuild either.

## Multi-document model (the core change)

The engine keeps **one `Dom` arena per isolate** and represents a framed
document as an additional `Document` root inside it (`Dom::create_document`,
`op_dom_parse_document`). That is what makes node ids globally unique across
documents, which in turn means:

* every node op (`op_dom_get_parent`, `op_dom_append_child`, …) keeps its
  signature and resolves ids in the same arena — no realm routing;
* `_nodeCache`, `_scrollState` and the event listener registry cannot collide
  between documents;
* the only ops that need to be told which document they act on are the ones
  that take no node id (`op_dom_document_node`, `op_dom_get_element_by_id`,
  `op_dom_create_element`, `op_dom_create_text_node`,
  `op_dom_create_document_fragment`, `op_dom_get_base_url`) — JS always knows,
  because it holds the `Document` wrapper.

Rejected alternatives, and why: a `HashMap<doc_id, Dom>` needs a per-realm
lookup, which cannot work because child-realm callbacks re-enter V8 from timers,
microtasks and `MessagePort.onmessage` without passing through
`op_eval_in_child_realm`; a thread-local "active document" has the same problem
and cannot rebind the `_document` closures in `dom_bootstrap.js`.

Per-document state lives in `DomState::doc_meta` (base URL, stylesheets, cached
rules), keyed by the document node's id.

## Engine bugs this found and fixed

1. **`window.postMessage(msg, [port])`** — the second argument is a WebIDL
   *dictionary*, not an origin. The engine put the raw `Array` into
   `MessageEvent.origin`, and reCAPTCHA threw `TypeError: k.match is not a
   function`, aborting widget setup.
2. **`MessageEvent.origin`** — was the requested `targetOrigin` instead of the
   *sender's* origin. A framed widget validates `event.origin` before trusting a
   port, so every cross-frame message was dropped.
3. **`MessagePort.postMessage(data, transfer)`** — the transfer list was
   ignored, so `MessageEvent.ports` was always empty and a widget could never
   hand its control channel to the other side.
4. **Port delivery used the unref'd `__bgSetTimeout`** — once the page went
   otherwise idle, a pending `MessagePort` message was never dispatched. This
   is what made reCAPTCHA's anchor handshake stop mid-conversation.
5. **`crypto.subtle` had only `digest`** — `importKey`/`sign`/`verify` rejected
   with `NotSupportedError`; reCAPTCHA imports a raw HMAC key. HMAC-SHA1/256/384/512
   is implemented on top of the existing digest op (verified against Python's
   `hmac`).
6. **`fetch` always stamped the *top* document's origin** — code in a frame
   inherits the parent's `fetch` closure; a caller-supplied
   `x-browser-oxide-origin` is now honoured.
7. **`Document.prototype.location` setter navigates** — assigning a `Location`
   to a frame's `Document` stringified it (its `toString()` is the frame URL)
   and sent the TOP document to the frame URL. Frame properties are now defined
   as own data properties.
8. **`api2/anchor` was an interactive-captcha co-signal** — the invisible v3
   badge ships one on every page, so benign v3 pages were classified
   `edge-block` and burned the 90 s challenge poll on every navigation. Only
   `api2/bframe` / `size=normal` / `size=compact` count now. The Google demo
   went from 97 s to 2.7 s to navigate.

## Memory

`/proc/<pid>/status` splits the engine's 199 MB peak into 160 MB anonymous and
39 MB file-backed (the binary itself), and `v8_heap_used_bytes()` reports only
~37 MB of live heap. The anonymous side is dominated by V8's *initial heap
reservation*, which V8 commits pages against eagerly:

| `BROWSER_OXIDE_HEAP_INITIAL_MB` | peak RSS | navigation |
|---|---:|---:|
| 1024 (old default) | 204 MB | 4.05 s |
| 512 | 197 MB | 4.13 s |
| **320 (new default)** | **180 MB** | **4.05 s** |
| 256 | 177 MB | 4.06 s |
| 192 | 180 MB | 4.09 s |
| 96 | 178 MB | 5.27 s |

Below ~256 MB there is nothing left to win, and at 96 MB the early-growth GC
pauses the old comment warned about show up. 320 MB sits on the cheap part of
the curve with margin over the ~40 MB a page actually reaches; the 4 GB ceiling
is unchanged, so a heavy page still grows into it — it just does not pay for the
reservation up front.

Three unbounded buffers were capped in the same pass:

* **`console_output`** — kept every message forever, and 19 engine diagnostics
  (`[DOM] sync executing script…`, `[XHR] send …`) were being written into the
  *page's* console. That is both a growth path and a stealth tell: any script
  reading or overriding `console` saw engine internals. Those call sites now go
  through a no-op `_boDiag`, and the buffer keeps the last 1000 messages with
  each argument truncated to 8 KB.
* **`resource_timings`** — kept every entry forever; capped at 250, Chrome's
  default resource-timing buffer size.

## Frame materialization

`src/js_runtime/js/iframe_bootstrap.js` fetches a script-injected cross-origin
frame, parses its markup into the shared arena as a new `Document`, runs its
scripts in the frame's child realm, gives it its own
`fetch`/`XMLHttpRequest`/`Headers`/`Request`/`Response` bound to the frame's URL
and origin, exposes a Chrome-faithful `contentWindow` (`postMessage` allowed,
`document` throws `SecurityError`), and fires the frame's `DOMContentLoaded` /
`load` plus the element's `load`.

Frames are queued on insertion and started from a separate step
(`__bo_materializeFrames`, called from `Page::navigate` after the parent's
drain), because starting one inside the parent's own script execution consumes
the navigation deadline — real browsers run a frame in its own task.

## Known residuals

- `page.rs` still runs `ChildIframe::from_url` for DOM iframes at the end of the
  build phase, duplicating the anchor fetch.
- Frame documents get a default viewport (element size) and inline `<style>`
  only — external stylesheets and per-frame layout are not wired.
- `crypto.subtle` still has no AES/ECDH; only HMAC + digest.
- The Google demo page is classified `thin-shell` (9.7 KB), which is honest for
  that page but not a challenge verdict.
