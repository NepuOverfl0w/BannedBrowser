# Testing BannedBrowser

| Layer | Command | Notes |
|---|---|---|
| Unit and integration tests | `cargo test --workspace` (`--no-fail-fast` to run every test binary past a failure) | every crate; the spec suites below run too once fetched |
| Spec suites | `scripts/fetch-spec-tests.sh`, then the URL/HTML/PSL/test262 commands in `AGENTS.md` (`TEST262_FILTER=substring` narrows JS tests) | html5lib tokenizer (HEAD), pinned WPT tree construction, URL and IDNA vectors, PSL vectors, pinned test262 `language`/`built-ins`/`annexB`. All have 100 % floors; test262 failures go to `target/test262-{parse,exec}-failures.txt` |
| Web API tests | `cargo test -p bb-webapi --test wpt -- --nocapture` (after `scripts/fetch-spec-tests.sh` and `pip install -r tests/server/requirements.txt`) | WPT testharness.js tests from `DIRS` in `crates/bb-webapi/tests/wpt.rs`: `dom/` (nodes, collections, events, lists, abort, ranges, traversal), `domparsing/`, `FileAPI/`, `xhr/formdata/`, `workers/`, `html/webappapis/structured-clone/`, `webmessaging/`, `html/canvas/element/`, `html/canvas/offscreen/`, `url/`, `encoding/`, `fetch/api/` (headers, request, basic, response, body, cors), `css/geometry/`, `custom-elements/`, `streams/`, `shadow-dom/`, the details element, form constraints, `import-maps/`, `service-workers/` (`service-worker/`, `cache-storage/`), `html/browsers/` (the-window-object, windows, the-windowproxy-exotic-object, history), `html/user-activation/`, `fullscreen/`, `css/css-grid/` and `urlpattern/`. See [the Web API runner](#the-web-api-wpt-runner) |
| Page scripts | `cargo test -p bb-engine --test scripts` | whole pages with scripts through the engine: DOM changes relayout, events, fetch, storage, workers, canvases painted |
| Frame input/layout and focus | `cargo test -p bb-engine --test frame_focus` | trusted, cancelable frame input; nested realms; focus chains; removal during listeners; same-task resize and geometry; scrolled hit testing; `preventScroll`; autofocus; shadow/slot Tab order; `:focus-visible` |
| Network integration | `cargo test -p bb-net --test http_integration` and `--test h2_integration` | spawn `tests/server/testserver.py` (HTTP + HTTPS with a test-only CA; HTTP/2 via `tests/server/h2server.py`, which needs the Python `h2` package from `tests/server/requirements.txt`). The HTTP cache tests use its `/cache` endpoint |
| Reftests | `scripts/run-reftests.sh` | `tests/reftests/*.html` with `<link rel="match">`; diffs land in `tests/reftests/out/` |
| Snapshots | `cargo test -p bb-engine --test snapshots` | `tests/pages/snapshots/` against approved PNGs, with the bundled fonts only |
| Robustness | part of `cargo test` | proptest / seeded random input for URL, HTML, CSS, HTTP decoding, images, form values |
| Headless screenshots | `bannedbrowser --headless --screenshot out.png --window-size 1024x768 URL` | look at them! |
| GUI | `scripts/gui-smoke.sh` | real OS input: xdotool (Linux, Xvfb + Fluxbox), SendInput (Windows), CGEvent (macOS); asserts on `BB_TEST_STATE` JSON. `tests/gui/frame-focus.sh` covers autofocus, typing into frames, key cancellation and `preventScroll` in the shell |

## The Web API WPT runner

* **Gate.** The test fails on any failed subtest, harness error, panic, missing fixture or
  empty selection, and a file only counts as passing when all its subtests pass and its
  harness reports no error (`AGENTS.md` rule 10). Until milestone E is complete it fails;
  read its per-directory numbers and `target/wpt-failures.txt` (`WPT_FAILURES=path` writes
  elsewhere, for concurrent selections).
* **Regressions.** Beside the gate, every failure must be a known one: each OS has a baseline
  of known failures in `crates/bb-webapi/tests/wpt-baseline/<os>.txt` (one `file<TAB>subtest`
  key per line, `*` for a whole-file problem). A failure outside it fails the test first and
  is listed in `target/wpt-regressions.txt` (CI's "WPT regressions" step checks that file), and
  known failures that now pass are counted. After fixing tests, run the full suite with
  `WPT_UPDATE_BASELINE=1` to shrink the baseline (it rewrites only the current OS's file; take
  the other OSes' from CI's `target/wpt-failure-keys.txt` artifact). Never add a key to hide a
  new failure.
* **Discovery.** `.html`, `.window.js`, `.any.js` and `.worker.js` tests, including secure
  (`.https.`), substituted (`.sub.`), legacy-encoded and stream tests. Each
  `<meta name="variant">` / `// META: variant=` runs as its own test (`X.html?variant`).
  `.any.js` tests run in a window and in the worker scopes their `// META: global=` names
  (`X.any.js#worker`, `#sharedworker`, `#serviceworker`; the service worker variant registers
  the test from a page on the https origin and reads its results through the client). HTML support documents without testharness.js are
  resources, not tests. Reftests, `-expected` files and `non-automated` tests aren't run.
  The pages made for `.window.js` and `.any.js` tests carry `// META: timeout=long` as
  `<meta name=timeout content=long>`, as wptserve's do.
* **Fonts.** Pages load theirs, the tests' Ahem too, with `@font-face`, as in the browser. (Tests that
  want Ahem to be an installed font fail.)
* **Hosts and ports.** The `sub` pipe fills in wptserve's default configuration:
  `{{hosts[][]}}`, `{{hosts[alt][www]}}`, `{{domains[www1]}}` and the other subdomains
  (`web-platform.test`, `not-web-platform.test`), and `{{ports[http][1]}}` and the
  other ports (8000, 8001, 8443, 8444, …). Every host and port is served from the same
  checkout, so they make distinct origins and nothing else.
* **Isolation.** Each test file has its own storage partition (`Embedder::storage_partition`),
  so service worker registrations (process-wide) don't leak between tests that run at the
  same time.
* **HTTP cache.** Fixture requests go through bb-net's HTTP cache (in memory, shared by the
  whole run, as a browser profile's is), with each request's cache mode, so
  `request-cache-*` tests and the server's caching headers work. Requests in Follow mode
  follow redirects there (up to 20), as bb-engine's client does. Its keys carry the logical
  origin.
* **Cookies.** Each test file has its own cookie jar (bb-net's), shared by its frames and
  workers, with each request's site for cookies (the test page by default); the bridge
  passes the runner's `Cookie` header on as `X-BB-WPT-Cookie`.
* **Clock.** Queued tasks and messages run before any time passes; animation frames run every
  16 ms of virtual time; otherwise a virtual clock skips to the next timer, except while
  workers or real fixture requests are in flight, or a WebSocket is connecting, closing,
  or had traffic in the last two seconds (an idle open WebSocket lets time pass); the same
  goes for an EventSource connecting, waiting to reconnect, or streaming. While a
  page (or a worker) waits only on its WebSockets, the real time it waits counts in full on
  its clock, even with `WPT_TIMEOUT_MULTIPLIER`: the multiplier stands for a slow CPU, not a
  slow server. `Date` follows the pages' clock (`Vm::clock`), virtual jumps and the
  multiplier included, so it agrees with `performance.now()`. With a multiplier, a
  fixture's real-time delay takes a third as long on the page's clock, so tests that check a delay shows up in a resource timing entry
  (`resource-timing/interim-response-times.html`, the 250 ms delays of
  `resource-timing/resource-timing-level1.sub.html`, the slow fetch event in
  `service-workers/service-worker/performance-timeline.https.html`) fail on CI only. A page that keeps queueing work (a frame
  reloading itself in a loop) still lets time move: after 100 busy rounds in a row, 1 ms a
  round, so its harness timeout can fire. Before skipping ahead, an idle page gets a
  rendering update (its focus fixup can fire `blur`).
* **Styles.** `getComputedStyle` comes from bb-style's cascade: the UA sheets plus the
  document's `<style>` elements and stylesheet links (with what they import), at an 800×600
  viewport; a frame's is the content box of its container.
* **Layout.** Used sizes, geometry, `elementFromPoint` and how far a document scrolls come
  from bb-layout, which lays the document out when a script asks. Images take the size that
  their attributes and styles give them, and nothing is painted. Unlike the browser window,
  the runner lets a viewport scroll sideways.
* **test_driver.** The runner serves its own `resources/testdriver-vendor.js`
  (`crates/bb-webapi/tests/support/`). It emulates WebDriver input with
  `__bbTestDriver(target, type, init)`, a native that dispatches a trusted UI event or, as
  `:pointer`, moves, presses and releases a pointer; bb-webapi installs it only when
  `Embedder::test_driver` says so, never in the browser.
  * Pointers go through bb-webapi's `pointer` module, as the browser's mouse does: it finds what is
    under them and sends the events. A test's mouse, pen or finger keeps its place and pressed buttons
    between action sequences. Commands run one after the other, each step in a task of its own, with
    user activation.
  * A `click` goes to the element that it names, at its middle, without scrolling it into view and
    whatever covers it. An action whose origin is an element goes to what is there, or to the element
    if that is nothing (outside of the viewport).
  * `send_keys` and key actions send key events; Space on a button, check box or summary (when it is
    let go of) and Enter on a button, link or summary send a click.
  * An uncanceled Tab keydown moves focus along the document's sequential focus navigation
    order (Shift+Tab backwards; bb-dom's `Document::sequential_focus_order`, with open
    popovers after their invokers), and an uncanceled primary-button mousedown focuses the
    nearest focusable flat tree ancestor of what was pressed, or else the viewport: in the
    browser bb-engine does both.
  * Keys don't type into text controls, because editing is bb-engine's.
  * The other commands (cookies, permissions, window management, …) reject as
    unimplemented.
* **Options.** `WPT_FILTER=dom/nodes/Node-` narrows (several filters: `a,b`), `WPT_VERBOSE=1` prints panics,
  console output and each file's start and finish (with its duration), `WPT_THREADS=n` sets parallelism (by default one thread per core but one,
  leaving a core to the fixture server and the tests' helper threads),
  `WPT_TIMEOUT_MULTIPLIER=n` scales the runner's 20-second real-time wait for workers and
  fixture requests, and slows the real-time part of the pages' clock (and workers'
  clocks) by as much, so a CPU-heavy test meets testharness.js's timeouts as on a
  typical machine (like wptrunner's
  `--timeout-multiplier`; CI uses 3), and `PYTHON=`
  picks the interpreter for the fixture server.
* `cargo test -p bb-webapi --test tree_script_on` runs the `#script-on` tree-construction
  cases; `--test wpt_fixture_server` tests the fixture bridge itself.

### WPT fixture server

The runner starts the pinned, unmodified `wptserve` from `third_party/wpt/tools/wptserve/`
through `tests/server/wptserver.py` (it needs `h2` and `pywebsocket3`; see
`tests/server/requirements.txt`; pywebsocket3 needs Python 3.14 or older, as it subclasses
`http.server.CGIHTTPRequestHandler`, which 3.15 removed, so CI pins 3.13), and beside it a
pywebsocket3 server for WPT's WebSocket
handlers (`websockets/handlers/*_wsh.py`, as WPT's own `serve.py` runs them). The runner
connects WebSockets for the logical ports 8888 (ws:) and 8889 (wss:) to that server over
loopback, sending the logical `Host` and the runner's cookies; the handshake and framing
are bb-net's (`bb_net::ws::handshake`). WebSockets over HTTP/2 and HTTP/3 (the
`wpt_flags=h2` and `websocket-h3` variants) aren't served. Python fixtures run for real; static files,
substitutions, response pipes and `.headers` sidecars come from the same upstream server.
Only the generated worker wrappers and the harness-result reporter come from the Rust
runner.

Requests go through `bb-net` over loopback HTTP, carrying each test's logical URL so the
fixture sees the origin, scheme and port it asked for. Test pages load from
`http://web-platform.test:8000/` and `https://web-platform.test:8443/` (alternates 8001 and
8444), as upstream's configuration says (a test with `.https.` in its name, or the
`wpt_flags=https` variant flag, loads over HTTPS); logical default ports 80/443 are restored for
`location[port]` substitutions. This is **not** a TLS transport test, and the bridge keeps no
cookies itself (the runner's jar does). It sends the `Referer` a browser would, computed
with `bb_url::referrer` for the logical URL. Fetch/XHR fixture requests run concurrently, as real requests do, so fixture
delays and completion order are kept (each frame has its own completion queue). Dropping the
runner's server guard shuts down the HTTP server and its stash process.

## Focused integration tests

Besides WPT, each feature has tests that use the real engine paths:

| Area | Tests |
|---|---|
| Fetch | `bb-webapi`: `fetch_cache_modes`, `fetch_credentials`, `fetch_encoding`, `fetch_filtering`, `fetch_integrity`, `fetch_keepalive`, `fetch_metadata`, `fetch_realms`, `fetch_redirect_modes`, `fetch_referrer`, `fetch_security`, `headers`, `promise_rejection_events`, `script_mime`, `request_body_proxy`, `request_init_conversion`, `request_method_body`, `response_initialization`, `worker_fetch_lifetime`. `bb-engine`: `fetch_cache_modes`, `fetch_credentials`, `fetch_integrity`, `fetch_keepalive`, `fetch_network_headers`, `fetch_referrer`, `sheet_integrity` (integrity, `Unencoded-Digest`, and integrity policies with a report sent to its endpoint) (real HTTP, gzip, cache, redirects, uploads, completion after the page is dropped) |
| Content Security Policy | `bb-webapi`: the unit tests of `csp` (parsing, fallbacks, matching sources, nonces, hashes and `strict-dynamic`), `content_security` (inline code, requests, forms, frames, events, reports, report-only and `<meta>` policies). `bb-engine`: `content_security` (images, style sheets, `@import`s, redirects, the icon, frames and `X-Frame-Options` over real HTTP, with scripts on and off). WPT `content-security-policy/` |
| Trusted Types | `bb-webapi`: the unit tests of `trusted_types` and `csp`, `trusted_types` (the sinks, violations, the default policy, changed scripts, which policies may be made, forged objects, parser options, `javascript:` URLs). WPT `trusted-types/` |
| Network | `bb-net`: `bodyless_connections` (unsolicited bytes after HEAD/204/304; bodies that break after the head are incomplete responses), `header_bytes` (field-value octets), `port_blocking`. `bb-crypto`: FIPS known answers, million-byte vectors, padding boundaries |
| Colour | `bb-image`: `color` (ICC profiles in PNGs, conversion for display, malformed profiles). `bb-webapi`: `canvas_color` (context and ImageData colour spaces, float16 contexts' conversions, ImageBitmaps through structured clone and transfer) |
| Font loading | `bb-text`: the unit tests of `woff` (WOFF 1.0 unwrapping, malformed files) and `web` (one font in each format, variable fonts, matching, ranges, which faces text needs, memory, thousands of damaged files). `bb-css`: `font_face` (descriptors and sources). `bb-engine`: `fonts` (pages' fonts over real HTTP, with scripts on and off: relative URLs, fallbacks between sources, CORS and `font-src`, late fonts, frames). The reftest `font-face`. WPT `css/css-font-loading/` and `css/css-fonts/`. `bb-webapi`: `fonts` (FontFace sources and descriptors, document.fonts events and ready, check/load, canvas text with loaded faces, CSS-connected faces from `@font-face` rules, text spacing and the enumerated text styles) |
| Resource Timing | `bb-webapi`: `resource_timing` (entries for fetch() and XHR with phases from the transport's timing, redirects, CORS-protected sizes and status, the timing allow check, no-cors entries, the buffer limit, `resourcetimingbufferfull` and `clearResourceTimings`, stylesheet links' fetches (`load` and `error`, a removed link's fetch firing nothing, a parser script waiting for the style sheet before it, a script-inserted script's integrity check, integrity policies and ReportingObserver, the load event waiting for a script-inserted script, the `blocking` DOMTokenList, preload, prefetch and modulepreload links with `relList` and `as`, a preloaded response consumed once (also by a parser-blocking script), and a sheet's `@import`s loaded before its `load`), and the entries of iframe navigations their containers start, with the fallback entry for a cross-origin iframe without Timing-Allow-Origin) |
| Performance | `bb-webapi`: `performance` (now() and timeOrigin coarsened, mark()/measure() and their argument errors, the entry buffer's getters, PerformanceObserver with entryTypes, buffered types, takeRecords and disconnect, supportedEntryTypes) |
| Event Timing | `bb-webapi`: `event_timing` (a press's entries held to its end and sharing an interaction id, durations from the rendering update, durationThreshold, first-input, eventCounts, interactionCount, targetSelector, untrusted events unmeasured). WPT `event-timing/` |
| Paint Timing | `bb-webapi`: `paint_timing` (first paint and first contentful paint once text appears, not for whitespace, reported once, to observers) and the transparency unit test in `paint.rs`. WPT `paint-timing/` |
| Server Timing | `bb-webapi`: the Server-Timing parser's unit test (`perf.rs`), and `navigation_timing` (a navigation entry's `serverTiming`). WPT `server-timing/` |
| Navigation Timing | `bb-webapi`: `navigation_timing` (the navigation entry's fetch phases from a navigation fetch and its load timing, `performance.timing` and `performance.navigation` with the reload type, hidden cross-origin redirects, observers and supported entry types). WPT `navigation-timing/` |
| IndexedDB | `bb-webapi`: key, key path and key range unit tests (`idb/key.rs`), and `indexeddb` (opening and upgrading, in-line and out-of-line keys, key generators, unique and multiEntry indexes, write rules and their exception order, cursors in each direction with `continuePrimaryKey`/`advance`/`update`, aborts and what they put back, `versionchange` and `blocked` between connections, `cmp()` and IDBKeyRange, opaque origins). WPT `IndexedDB/` |
| EventSource | `bb-net`: `streaming` (HTTP/1.1 streamed responses: chunked, Content-Length and close-delimited bodies piece by piece, a sink that stops the fetch, content codings, redirects, data: URLs) and `h2_integration` (`/drip`: HTTP/2 DATA frames as they come). `bb-webapi`: the event stream parser's unit tests, and `eventsource` (events as the body streams, reconnection with a UTF-8 `Last-Event-ID`, wrong types and CORS failures, close()) |
| WebSocket | `bb-net`: `ws` unit tests (RFC 6455 accept key and frame examples, a loopback server: handshake checks, fragmented messages with pings, clean and server-initiated closes, failing on bad UTF-8, abrupt closes). `bb-crypto`: SHA-1 known answers. `bb-webapi`: `websocket` (constructor errors, events and their order over a scripted connection, binaryType, bufferedAmount, close() while connecting, mixed content and blocked ports, CloseEvent) |
| URLPattern | `bb-webapi`: `urlpattern` (constructor strings and dictionaries, canonical pattern strings, test()/exec() groups and inputs, base URLs, ignoreCase, TypeErrors) |
| Canvas tainting | `bb-webapi`: `canvas_tainting` (CORS-mode images with `crossorigin`, origin-clean flags through drawImage, patterns, ImageBitmaps, OffscreenCanvas and ImageBitmapRenderingContext; SecurityError and DataCloneError on reads and clones) |
| OffscreenCanvas | `bb-webapi`: `offscreen` (construction and context modes, transferToImageBitmap and convertToBlob, transfer and detaching, placeholder canvases across a rendering update, ImageBitmapRenderingContext) |
| Files and forms | `bb-webapi`: `blob_conversion`, `blob_encoding`, `blob_text_stream`, `blob_url_resolution`, `file_reader_sync`, `file_list`, `file_list_clone`, `data_transfer`, `form_body_parsing`, `form_navigation`, `pattern_validation`, `script_blob_urls`, `frame_blob_urls`. `bb-engine`: `file_input` (real multipart bytes over HTTP, through `Document::set_selected_files`; no OS picker), `form_frame_upload`, `forms`, `forms_robustness` |
| DOM | `bb-webapi`: `dialog` (modal dialogs, focus, close and return values, cancel, `closedBy`, `method=dialog`), `popover` (showing, hiding, toggle events and their coalescing, the auto stack, invokers, removal and attribute changes, invoker commands), `tables` (the table API and its clamped spans), `form_values` (progress, meter and output values, labels and label clicks, the options collection, the editing attributes, legacy `-webkit-` style aliases, input valueAsNumber/valueAsDate and stepping, the text selection API, value sanitization on type changes, form named and indexed properties, RadioNodeList, `autocomplete`, `option.selected` and the `Option()` constructor, the non-negative length attributes, the select's `selectedIndex`/`value` setters, `selectedOptions`, `option.form`, `input.list`, enumerated and limited reflection, document named properties), `move_before`, `fragment_custom_elements`, `indexed_iteration`, `legacy_collection_set`, `node_list_access`, `range_attributes`, `focus`, `html_stream` (the streaming HTML insertion methods). `bb-html`: `streaming` (a live fragment parser with open input builds the same tree however its markup is split) |
| Realms, workers, clone | `bb-js`: `realms`, `structured_clone_hosts`, `wasm_memory`. `bb-webapi`: `transferable_streams` (streams over message ports, locked and serialized streams), `detached_realms`, `frame_lifecycle`, `image_data_clone`, `worker_credentials`, `worker_handlers`, `worker_redirect`, `streams_poisoned_then`, `encoding`, `service_worker` (registration and lifecycle, FetchEvent responses, types and referrers, frame navigations, navigation preload, static routes) |

Reftests that go with these include `focus-visible`, `frame-layout-query`,
`cloned-image-data`, `prepared-blob-script`, `prepared-blob-frame` and
`state-preserving-move`.

## CI

Every push runs fmt (Linux), the dependency checks, clippy, a build, `cargo test --workspace
--no-fail-fast`, the WPT regression check, the reftests and the GUI tests on Linux, Windows and
macOS. The later steps run even when the unit/spec step failed (it does until WPT passes in
full), so each layer reports; "WPT regressions" is the step that turns red when something that
used to pass breaks. A failed run
uploads the WPT and test262 failure lists, reftest diffs and GUI output as the platform's
`test-output` artifact.

## Writing a reftest

Create `tests/reftests/my-test.html`:

```html
<!DOCTYPE html><style>body{margin:0}</style>
<link rel="match" href="my-test-ref.html">
...feature under test...
```

and `my-test-ref.html` rendering the same pixels with simpler means. Optional
`<meta name="fuzzy" content="maxDifference=8;totalPixels=20">` loosens the
comparison for anti-aliasing differences (keep it tight).

`REFTESTS=<dir> cargo test -p bb-engine --test reftests` runs the reftests of another directory, such
as copies of a few of WPT's. WPT's own reftests aren't part of any run.

## Cloud VM helpers

`vdisplay-start` (Xvfb `:99` + Fluxbox), `vshot out.png [title]`,
`vwait-window <title> [timeout]`. Export `DISPLAY=:99`.
