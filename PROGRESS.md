# BannedBrowser — progress log

_Last updated: 2026-12-01. Milestones A–D are done; E remains in progress._

v0.2 development is shared; every contributor follows `AGENTS.md`. This file is the current
status. Older detail is archived: [docs/PROGRESS-2026-11-26.md](docs/PROGRESS-2026-11-26.md)
(the v0.1 release checklist, site checks, maintainer decisions and measurements through
2026-11-26) and [docs/PROGRESS-2026-11-30.md](docs/PROGRESS-2026-11-30.md) (the per-change
notes written between `e98db80` and `53317d4`, with the measurements taken at each step).

## Status

| Milestone | Status |
|---|---|
| v0.1.0 “Hello, Old Web” | Released 2026-11-21 |
| A: test bar | Done: URL/tokenizer/tree-construction floors at 100%; bundled snapshot fonts; cross-platform GUI tests |
| B: maintainer requests | Done: certificate error page, About window, frame session history |
| C: network and storage | Done: cookies/PSL, interactive forms, SQLite profile, HTTP cache, HTTP/2 |
| D: JavaScript core | Done against the agreed test262 scope; optimization/JIT work remains |
| E: Web APIs | In progress: broad API coverage, **not** full WPT conformance (see below) |
| E2–M | Planned in the order below |

**CI is red, by design of the test bar.** Since `766fd77` (2026-11-29) the Web API WPT test
fails unless every discovered subtest passes (`AGENTS.md` rule 10), and about 5,300 still
don't. Every push since then has failed that one test on all three OSes; all other test
binaries pass. CI runs every test layer (`--no-fail-fast`; the later steps run even when the
WPT gate fails), and its "WPT regressions" step fails when a test fails that isn't in the
known-failure baseline (`crates/bb-webapi/tests/wpt-baseline/`, 5,319 entries on Linux), so a
regression still turns a step red.

## Milestone E: what works

Implementation breadth, not a conformance claim; the failing subtests are under
[Conformance](#conformance).

* **DOM and events:** Node/Document/Element/CharacterData/Attr, live and static collections
  (with indexed iteration and legacy named setters), innerHTML/outerHTML, reflected HTML
  attributes, capture/bubbling/handlers, trusted input, timers, animation frames and
  microtasks. MutationObserver, live Range/StaticRange (Attr boundaries keep their identity),
  traversal and the script side of Selection. `moveBefore` moves nodes atomically, keeping
  their state (focus, frames, custom element state); custom elements in disconnected
  fragments upgrade.
* **Page scripting:** parser-blocking and inserted scripts (prepared scripts keep their
  source, type and base URL, Blob URL bytes included), `document.write`,
  `document.open`/`close`, script-inserted images, DOM-triggered restyle/layout, module scripts
  and module workers, import maps (`imports`, `scopes`, merging, `import.meta.resolve`), and
  custom elements constructed by the parser as it reads their start tags.
* **Networking:** fetch and XHR over the page's client, with request modes (`same-origin`,
  `no-cors` and opaque/opaque-redirect filtering), credentials modes applied across redirects,
  redirect modes, cache modes that reach the real HTTP cache (`no-store`, `reload`,
  `no-cache`, `force-cache`, `only-if-cached`), referrer policy recomputed on every hop,
  restricted ports, request-header guards, Subresource Integrity on fetch responses (our own
  SHA-2 in `bb-crypto`), keepalive with its 64 KiB quota, Headers with byte-preserving
  values, ordered RequestInit conversion, ReadableStream request bodies (also across realms),
  and UTF-8 body decoding. HTTP field values are octets end to end (HTTP/1.1 and HPACK).
* **Encoding and URLs:** TextEncoder/TextDecoder (streaming state across chunks, including
  ISO-2022-JP), encoding streams, `document.characterSet` from the byte stream, the legacy
  query encoding for special URLs in HTML (hyperlinks and reflected URLs), URL setters,
  URLSearchParams and URLPattern (constructor strings, canonicalized components, groups).
* **Files and forms:** Blob/File/FileReader (also synchronous reads in workers, incremental
  UTF-8 text streams), FormData and multipart parsing, blob URLs that stay resolved across
  revocation (for scripts and frame documents too), FileList over real selected file bytes,
  script-created DataTransfer stores, scripted form submissions that navigate frames with
  real GET/POST transport, constraint validation (exact decimal step checks, large years).
* **Storage and workers:** per-origin localStorage, sessionStorage by tab, `storage` events in a page, document.cookie, dedicated
  and shared workers (SharedWorker: one per constructor origin, URL and name in the process),
  service workers (registration jobs, install/activate with `waitUntil`, updates,
  `skipWaiting`, Clients and `claim()`, messages both ways, FetchEvent for a controlled
  page's `fetch()`/XHR and for frame navigations in scope, which start controlled), the
  Cache API (per storage key, for the session),
  worker script credentials and redirect restrictions, structured clone and transfer
  (ImageData pixels and FileList graphs included), postMessage, MessageChannel/MessagePort,
  BroadcastChannel.
* **Images:** img elements load and decode their `src`/`srcset` through the Fetch layer,
  with `load`/`error`, `complete`, natural size, `decode()` and the load event delay.
* **Canvas, geometry and streams:** software Canvas 2D/Path2D/ImageData/ImageBitmap, PNG
  export, OffscreenCanvas (windows and workers, placeholder canvases) and
  ImageBitmapRenderingContext, the CSS Font Loading API (FontFace, `document.fonts` and
  `self.fonts`; canvas text uses their loaded faces), Geometry Interfaces/DOMMatrix; readable (byte streams and BYOB too), writable and
  transform streams. `WebAssembly.Memory` (32-bit, fixed-length growth, shared memory) exists;
  WebAssembly modules don't run yet.
* **Components:** custom elements with reactions, `:defined`, ElementInternals and
  form-associated custom elements; Shadow DOM with open/closed and declarative roots,
  named/manual slots, slotchange, retargeted events, flat-tree layout and scoped
  `:host`/`::slotted()` styles; details toggle events and exclusive groups.
* **Animations:** `element.animate()`, Animation, KeyframeEffect and DocumentTimeline, with
  playback control, events, promises, additive and accumulating effects, removal of replaced
  animations, `getAnimations()` and `commitStyles()`; their values take part in the cascade. CSS
  animations and transitions run on them: `@keyframes`, `@starting-style`, discrete transitions
  (`display` among them), events and their composite order.
* **Frames:** each frame has its own realm and host state in the page's VM, same-origin access
  and cross-origin wrappers, postMessage, navigation and removal. Clicks, keys and text input
  reach the innermost frame's scripts as trusted, cancelable events; frames answer
  `getComputedStyle`, geometry and `elementFromPoint` from their own layout and viewport.
  Detached frames' realms stay usable while referenced and are collected once unreachable.
* **Windows:** `window.open`/`close`/`opener` with auxiliary windows in the page's VM, name
  targeting, `noopener`/`noreferrer`, size and position features, BarProp; WindowProxy
  objects that keep their identity across navigations and turn into cross-origin wrappers
  when the shown window's origin changes; user activation and `navigator.userActivation`.
* **Focus:** `focus()`/`blur()`, `activeElement`, focus events, focus through frame chains,
  `focus({preventScroll})`, `autofocus` (initial and inserted, shadow trees, frames),
  sequential navigation through shadow-host and slot scopes in tabindex order, and
  `:focus-visible` distinct from `:focus` (keyboard vs pointer modality, the native focus ring
  follows it).

## Conformance

Measured 2026-12-30 (the ImageBitmap files' harness stops at the first media element that can't play, which comes at a different point each run) with cascade layers, `all` and the keywords that roll the cascade back (and `css/css-cascade/` in the run; most of what fails there is about `@scope`), CSS nesting (and `css/css-nesting/` in the run), the alignment in flex containers, `aspect-ratio` and flexible lengths (and `css/css-sizing/` and `css/css-flexbox/` in the run; most of what fails there is about the `stretch` size and `contain-intrinsic-size`, and makes the share that passes smaller than before), pages laid out with their images in the runner, the used values of insets, sticky positioning (and `css/css-position/` in the run), web fonts (and `css/css-font-loading/` and `css/css-fonts/` in the run; most of what fails there is about font properties that don't work yet, and makes the share that passes smaller), CSS grid (and `css/css-grid/` in the run; most of what fails there is about vertical text or `grid-lanes`, and makes the share that passes smaller than before), Trusted Types (and `trusted-types/` in the run), clicks by keys and forwarded by labels, `:scope` in selector queries, Content Security Policy (and all of `content-security-policy/` in the run), what is in buttons (and `html/rendering/widgets/` in the run), what pointing devices do (and `pointerevents/` and `uievents/` in the run), `:hover` and `:active`, CSS transforms (and `css/css-transforms/` in the run), CSS animations and transitions (and `css/css-animations/` and `css/css-transitions/` in the run), the Web Animations API (and `web-animations/` in the run), wheel events, elements that scroll, `position: fixed`, scrolling and fragments (`html/browsers/browsing-the-web/scroll-to-fragid/` in the run) and layout in the runner, the Navigation API (and `navigation-api/` in the run), the Origin interface (and `html/browsers/origin/api/` and `content-security-policy/nonce-hiding/` in the run), worker globals' members on their prototypes, enumerated ARIA attributes, nonce hiding, CSS Color 4 and 5 in colour inputs, integrity policies, the Reporting API, signature-based integrity, Subresource Integrity (and `subresource-integrity/` in the run), the page's scripts fetched in the background, a parser that waits in the event loop, render blocking, `webstorage/` and refreshes added to the run, sessionStorage kept by the tab, `<meta http-equiv=refresh>`, `document.referrer` in frames and popups, `document.write()` stopping at the insertion point, WindowClient's `navigate()`, frames as service worker clients from the start, WheelEvent, listeners skipped for targets that aren't fully active, `matchMedia()` (and `css/cssom-view/` in the run), cross-window event dispatch, srcless iframes' `onload`, `document.location` as an own unforgeable property, immutable prototypes on Window's chain, close watchers and CloseWatcher (and `close-watcher/` in the run), autocapitalize, autocorrect and writing suggestions (and `html/editing/editing-0/` in the run), `initMessageEvent()` and frozen MessageEvent ports, `getSVGDocument()`, BarProp, lenient event handlers, `videoWidth`/`videoHeight`, brand-checked Window and 2D context members, Navigator as an interface (plugins, mime types, `external`), Document's `lastModified`, visibility, `designMode` and `execCommand()` family, brand-checked Location members, text tracks and WebVTT, media elements' DOM interface (no playback), encoding-parsed API URLs, document base URLs (`baseURI`, clones), pseudo-elements' computed styles and `getComputedStyle()` pseudo-element argument checks, `<style>` load events, `@import` layers and conditions in the CSSOM, namespace prefixes in selectors, `@page` rules, `adoptedStyleSheets`, the CSSOM's style sheets and rules (with `@keyframes`), AnimationEvent and TransitionEvent, `CSS.escape()` and `CSS.supports()`, a live `getComputedStyle()`, protocol handler validation, camel-cased legacy handlers, `document.all`, `:heading()` and heading offsets, `:read-write`, attribute selector case-sensitivity, WebIDL argument count checks, `:dir()` and directionality, enumerated and limited reflection, the obsolete reflected attributes, Document named properties, select `selectedOptions`, `showPicker()` and its setters, form named properties, RadioNodeList, `getElementsByName`, the autofill IDL value, `formdata` in script submission, input `showPicker()`, Tab and mousedown focus in the runner, custom element reactions for selectedcontent clones, input type change steps, the text control selection API, input valueAsNumber/valueAsDate and stepping, the dialog element, invoker commands, popovers, activating `test_driver` clicks in the runner, legacy `-webkit-` style aliases, progress, meter and output values, labels, the options collection, preloads consumed by parser-blocking scripts, the table API, transferable streams, `@import`s through Fetch, the preload cache, preload, prefetch and modulepreload links, integrity on FetchEvent requests, script-inserted scripts delaying the load event, `blocking` token lists, CORS and integrity for script-inserted scripts, minimized resource `contentType`, stylesheet links through Fetch in the runner, frame Resource Timing, Event Timing, Paint Timing, `window.stop()`, Server Timing, script resource entries, img loads through Fetch in the runner, Navigation Timing, IndexedDB, Resource Timing, the Performance Timeline and User Timing, EventSource, WebSocket, OffscreenCanvas, the CSS Font Loading API, `@font-face` faces, navigation preload, Fetch Metadata headers, canvas tainting, URLPattern and static routes, with the runner's HTTP cache and cookie jar (Linux). The run now includes `html/semantics/embedded-content/media-elements/` (900 subtests in 389 files, with WPT's `/media/` files), `css/cssom/` (4,434 subtests in 271 files, with `css/support/`'s helpers, which also lets 4 files elsewhere run their subtests), all of `html/webappapis/` (3,642 subtests in 363 files), `html/semantics/` document-metadata, grouping-content, text-level-semantics, sections, links, selectors, disabled-elements and all of interactive-elements, and `html/infrastructure/` (3,655 subtests in 451 files, with the dialog and details tests counted before), `html/dom/` (72,238 subtests in 248 files), all of `html/semantics/forms/` (5,434 subtests in 541 files), `html/semantics/interactive-elements/the-dialog-element/` (431 subtests in 87 files), `html/semantics/the-button-element/` (812 subtests in 31 files), `html/semantics/popovers/` (3,919 subtests in 93 files), `html/semantics/tabular-data/` (163 subtests in 32 files), `preload/` (654 subtests in 99 files), `event-timing/` (184 subtests in 77 files), `paint-timing/` (77 subtests in 59 files), `server-timing/` (214 subtests in 10 files, counting variants), `navigation-timing/` (459 subtests in 60 files), `IndexedDB/` (5,840 subtests in 815 files, counting variants), `resource-timing/` (808 subtests in 172 files), `hr-time/`, `performance-timeline/` and `user-timing/` (1,313 subtests in 157 files), `eventsource/` (135 subtests in 93 files), `websockets/` (2,390 subtests in 800 files, counting variants) and `urlpattern/` (3,266 subtests in 30 files) and `html/canvas/offscreen/`
(2,559 subtests in 2,115 files), and the runner keeps running animation frames while it
waits for workers, as a browser renders while workers work. The run also includes `html/browsers/`
(the-window-object, windows, the-windowproxy-exotic-object, history) and
`html/user-activation/`. With `window.open` and WindowProxy, the encoding total grew by
about 550,000 subtests: the legacy multi-byte form tests submit into frames and keep
`contentWindow` across the navigation, so 583 whole-file failures there now run (and pass)
in full. No directory's pass count went down, except the select element's (by 4) when the runner got
a layout: those and about 110 others in directories that gained had passed only because every
box was empty. Four subtests in `css/css-flexbox/alignment/flex-align-baseline-overflow-002.html` and
`-003.html` had passed only because flex containers with vertical text were laid out as if it were
horizontal; they need the baselines of vertical text.

**Web API WPT: 1,433,152 / 1,459,412 subtests (98.2 %), 13,843 / 18,439 files fully passing**
(26,755 known failures on Linux). The runner answers `getComputedStyle` from
bb-style's cascade and lays documents out with bb-layout (it doesn't paint them). Nodes now move between frames' documents, so
`Range-insertNode` and `Range-surroundContents` pass in full and tests that build their trees in frames run further
(and count more subtests). `fullscreen/` joined the run earlier. The runner now fills in
wptserve's hosts and ports in substituted tests, so their cross-origin frames load (and
subtest names that contain URLs changed). Since the runner
emulates `test_driver` input, tests that click or press keys run in full, so some
directories count more subtests than before. The failures are in
`target/wpt-failures.txt` after a run (CI uploads it).

| Area | Passing | Not passing |
|---|---|---|
| `dom/` | 61,230 / 61,647 | 417 (ranges/tentative 189, nodes 105, events (mostly touch input), scrolling events 25 (panning by touch, scrolling the focused box with keys), `moveBefore` 17, ranges 19) |
| `html/` (canvas, details, constraints) | 3,729 / 4,910 | 1,181 (drawElementImage 275, ImageBitmap 172 (video and SVG sources), canvas text 209 (tentative TextMetrics/ShapedText APIs, kerning, small caps, `font` parsing), wide-gamut canvas 211 (video, SVG images, CMYK JPEGs, `color()`, HDR encoding)) |
| `html/canvas/offscreen/` | 1,969 / 2,559 | 590 (text 273, fill and stroke styles 55, shadows 50, layers 42, path objects 32, filters 22; as for canvas elements, plus WebGL contexts, JPEG/WebP blobs and placeholder sizing) |
| `domparsing/` | 3,601 / 3,695 | 94 (writes into a stream while it parses, parser-blocking external scripts in streams) |
| `custom-elements/` | 4,626 / 4,807 | 181 (ElementInternals roles 68, scoped registries in template contents 22, reactions 1 (`execCommand`), form-associated 14) |
| `service-workers/` | 1,808 / 2,290 | 482 (service-worker timing in resource entries, static routes 26 (racing the network, resource timing, stylesheets, `innerText`), HTTP authentication in the runner (`fetch-response-taint` 34), navigation redirects into the worker's client, blob workers' requests, `WindowClient.navigate`, video elements) |
| `fetch/` | 5,808 / 5,954 | 146 (HTTP/2 uploads and statuses in the runner, request destinations of element loads (preload links, media elements, EventSource, CSS)) |
| `shadow-dom/` | 14,780 / 15,177 | 397 (reference-target 120, CSS `reading-flow` focus order 80 , scrolling of elements) |
| `workers/` | 1,469 / 1,540 | 71 (error event locations, data: workers' opaque origin) |
| `IndexedDB/` | 5,786 / 5,842 | 56 (methods called from a detached frame's realm 18, Storage Buckets 8, an index deleted after a request was placed 4, cross-origin isolation for SharedArrayBuffer keys 4, CPU-heavy worker variants that run out of time (interleaved cursors, large nested clones, writer starvation), File values, `RTCCertificate` values, sandboxed frames' opaque origins, storage partitioning, back/forward cache) |
| `user-timing/` | 862 / 862 | 0 |
| `navigation-timing/` | 429 / 463 | 34 (redirect and fetch times a test expects after the time origin, which comes too close to the fetch here to tell apart at 1/8 ms; `<object>` documents; prefetch; COOP browsing context group switches; TLS phases in the runner; the test document's own content encoding; the tentative `confidence`; a popup's nested unload timing) |
| `html/semantics/tabular-data/` | 159 / 163 | 4 (column widths and heights) |
| `preload/` | 654 / 747 | 93 (`Link` header preloads; `imagesrcset`; preconnect) |
| `html/dom/` | 71,442 / 72,426 | 984 (idlharness about 129 (interfaces not implemented yet), `innerText`/`outerText` (needs layout, which bb-webapi doesn't ask about text yet) 631, the tentative ARIA test's defaults for missing attributes, which another test contradicts, `lang` in shadow trees, tentative partial updates) |
| `html/semantics/forms/` | 5,118 / 5,630 | 512 (customizable select (`appearance: base-select`, its picker, listbox and combobox forms) 243, select popup UI and layout, layout-dependent input image sizes and pointer selection, the checkbox `switch` attribute, form targets with `rel` and `_blank` user activation 34, tentative controls inside links 35, textarea hard wrapping, e-mail IDN domains, keyboard caret movement) |
| `event-timing/` | 175 / 184 | 9 (typing into text controls in the runner, fling and selection autoscroll, a modal `alert()` as the end of an event's duration) |
| `paint-timing/` | 50 / 77 | 27 (positions, transforms and scale, pseudo-elements, border and mask images, SVG images, video frames, frames' own paints, Largest Contentful Paint) |
| `performance-timeline/` | 313 / 352 | 39 (back/forward cache entries, the tentative navigation IDs, resource entries of element loads) |
| `resource-timing/` | 645 / 915 | 270 (entries for `<object>`, media, CSS images and fonts and other element loads that don't go through the Fetch layer, and the tests that wait on them; the tentative `initiatorUrl` 76; service-worker timing; on CI also a frame's load time, as the runner's clock runs at a third of real time there) |
| `server-timing/` | 196 / 214 | 18 (the Static Routing API's worker attributes on PerformanceResourceTiming, in `idlharness`) |
| `hr-time/` | 149 / 162 | 13 (AudioWorklet, cross-origin isolation) |
| `eventsource/` | 135 / 135 | 0 |
| `websockets/` | 1,561 / 2,390 | 829 (WebSockets over HTTP/2 368 and HTTP/3, WebSocketStream (tentative) 428, `targetAddressSpace` 20, back/forward cache 9 (three passed only while sessionStorage was lost on navigation), a cross-site Set-Cookie without SameSite (Lax by default here), navigations that discard the document, the blocked-port test's PAC proxy) |
| `html/browsers/history/` | 463 / 533 | 70 (rate limits, `<object>` documents) |
| `html/browsers/` (others) | 1,405 / 1,556 | 151 (popup window features, named access, window reuse, `matchMedia`, frames fetched while their page's script goes on, `beforeunload`) |
| `encoding/` | 1,152,383 / 1,152,410 | 27 (stream realms, CPU-bound `encodeInto` tests, a JSON document test) |
| `streams/` | 5,669 / 5,756 | 87 (readable streams 64 (the tentative `owning` type, async iteration in workers, realm checks), transform streams 12, transferable streams 7 (`WebAssembly.Module` chunks, AudioWorklet, the pull count before a cancel), piping 4) |
| `html/user-activation/` | 75 / 114 | 39 (activation carried over a navigation, back/forward cache, touch and pen) |
| `fullscreen/` | 231 / 248 | 17 (`::backdrop`, SVG interfaces) |
| `html/semantics/popovers/` | 3,824 / 3,919 | 95 (anchor positioning, `:modal` and dialogs, showing another popover while a stack is hiding) |
| `html/semantics/the-button-element/` | 746 / 812 | 66 (tentative media, scroll, details, number and fullscreen commands 51, named access to SVG elements 13, anchor positioning) |
| `html/semantics/interactive-elements/` | 457 / 559 | 102 (an image button that closes a dialog with a fraction of a pixel in its coordinates, `::backdrop`, `closedby` with nested popovers, focus into shadow trees with `delegatesFocus`, dialog initial focus choosing only keyboard-focusable areas, the CSS `overlay` property, summary interactive content) |
| `html/semantics/` metadata, grouping, text, sections, links, selectors, disabled elements | 1,318 / 1,669 | 351 (tentative link and style element features 144, stylesheet Content-Type checks and `@import` errors, the CSSOM (`document.styleSheets`, `cssRules`), `color-scheme`, `<base>` with data:/javascript: URLs, tentative disabled-element event dispatch, `noopener` links and user activation, referrer headers of downloads) |
| `html/semantics/embedded-content/the-iframe-element/` | 123 / 180 | 57 (`loading=lazy`, the `csp` and `allow` attributes, SVG documents in `<embed>`) |
| `html/semantics/embedded-content/media-elements/` | 599 / 921 | 322 (playback: no media format is supported yet (milestone I), so tests that wait for `canplay`, `playing` or `timeupdate` time out, and `play()` rejects with NotSupportedError (with them the cue timing and `cuechange` tests); the permission-policy tests 152, CORS `<track>` loads in the runner, MediaSource, in-band tracks) |
| `html/editing/editing-0/` | 136 / 142 | 6 (editing itself: designMode and slotted contenteditable editing through user input) |
| `close-watcher/` | 100 / 100 | 0 |
| `css/cssom/` | 4,006 / 4,458 | 452 (`getComputedStyle()` values in vertical text (static positions 36) and others that need layout, value and shorthand serialization, `@page` descriptors, namespace prefixes in attribute selectors, pseudo-elements' used values and `::highlight()` and `::picker()` styles, `CSS.supports()` value checks) |
| `css/cssom-view/` | 1,642 / 2,293 | 651 (vertical writing modes, `scrollParent()`, inline and range geometry, the tentative GeometryUtils (`getBoxQuads()`, `convertPointFromNode()`) 140, `scroll-behavior`, `scroll-margin` and `scroll-padding`, zoom) |
| `webstorage/` | 1,279 / 1,291 | 12 (lone surrogates in items: areas hold UTF-8) |
| `html/browsers/browsing-the-web/` `refresh/` | 9 / 10 | 1 (an SVG image response with a `Refresh` header) |
| `html/browsers/browsing-the-web/navigating-across-documents/` (others) | 241 / 276 | 35 (blocking top-level navigations and data: URLs without user activation, COEP checks, `<object>`, `beforeunload`; popups' requests block their opener in the runner, which some tests lose a race to) |
| `html/browsers/origin/inheritance/` | 78 / 78 | 0 |
| `html/browsers/browsing-the-web/scroll-to-fragid/` | 36 / 41 | 5 (vertical writing modes, fragments in SVG documents, `:target` after a round trip through another document) |
| `css/css-animations/` | 1,057 / 1,438 | 381 (`animation-range` and scroll timelines 220, `text-decoration-inset` 89, `filter`, colours in oklab, container units) |
| `css/css-transforms/` | 5,398 / 5,531 | 133 (typed OM values (`computedStyleMap()`) 82, the last decimals of a few interpolated values 18, function names that two tests want in lower case and others don't 10, SVG elements 8, flattening by `filter`, `clip-path` and others 6, container units, numbers without units in `-webkit-perspective`; three hit tests: two at points less than a pixel outside of the shape, one that wants the hidden back of a box) |
| `css/css-transitions/` | 2,592 / 3,446 | 854 (transitions of inherited values, where two older files expect other than the standard and a newer test do, 344, `text-shadow` 228, properties that bb-style doesn't have 100, `vertical-align` with percentages 64, container queries) |
| `web-animations/` | 2,724 / 3,232 | 508 (properties that bb-style doesn't have or doesn't mix yet (filters, shapes, clipping, text shadows and others) about 320, scroll timelines, ranges, triggers, group effects and typed OM values; one test wants to reach a cross-origin frame's window by name, which the HTML standard and another test forbid) |
| `pointerevents/` | 2,421 / 2,757 | 336 (the optional `fromElement` and `toElement` 140, `touch-action` and panning by touch about 130, tentative events after targets were removed or appended, pointer lock 15, dragging a range input) |
| `uievents/` | 445 / 489 | 44 (typing and `textInput` in the runner 18, access keys, `layerX` and `layerY`, a pseudo-element as the target, dragging and selecting with the mouse, tentative boundary events) |
| `html/rendering/widgets/` | 314 / 508 | 194 (baselines of ranges, colours, files and others 36, `field-sizing` 58, `appearance` in `getComputedStyle()` 45, `display: ruby` 34 and `overflow-clip-margin` on buttons, the shadow trees of controls, switches; its reftests aren't run) |
| `navigation-api/` | 551 / 613 | 62 (back/forward cache, `beforeunload`, the tentative `deferPageSwap()` 9, error positions, frame documents that load while scripts go on, `<a download>`, and an ordering of `popstate` that the standard and another test contradict) |
| `html/semantics/embedded-content/the-frame-element/` | 3 / 3 | 0 |
| `html/webappapis/` | 3,457 / 3,656 | 199 (`document.open()` edge cases (unload, refreshes, the plaintext type) 68, `document.write()` with module scripts, tentative window controls overlay and `userAgentData`, the JavaScript job queue across realms, unhandled rejections from other realms) |
| `html/infrastructure/` | 1,354 / 1,579 | 225 (URL query encoding of images in CSS (which the runner doesn't load), SVG and XML stylesheet URLs, structured clone error stacks, a srcdoc frame restored from history keeping its base URL) |
| `url/` | 11,096 / 11,109 | 13 |
| `urlpattern/` | 3,030 / 3,266 | 236 (the tentative `compareComponent()` 200 and `generate()` 36 proposals) |
| `FileAPI/` | 1,623 / 1,645 | 22 (blob URL storage partitioning) |
| `webmessaging/`, `import-maps/`, `css/geometry/`, `xhr/formdata/` | 2,336 / 2,382 | 46 |
| `content-security-policy/` | 3,488 / 4,519 | 1,031 (worklets 480 and 16 redirected module imports in `gen/`, a frame's `csp` attribute 163, WebAssembly 129, hashes of scripts in reports 45, the tentative hashes of URLs and of `eval()` code 44, line and column numbers of violations about 40, media playback, `<object>` and `<embed>`, WebTransport, `navigator.sendBeacon()`, WebRTC, XSLT, `sourceURL` comments 17) |
| `css/css-fonts/` | 3,769 / 8,577 | 4,808 (`font-variation-settings`, `font-size-adjust`, `font-stretch`, `font-palette`, `font-synthesis`, the `font-variant` properties and what the `font` shorthand makes of them, their animations, `@font-feature-values` and `@font-palette-values`, invalid `font` and `font-family` values, which scripts can set (608 in one file), angles of `font-style` (129 where they are animated), quoted names of generic families, `calc()` in descriptors, an installed Ahem) |
| `css/css-font-loading/` | 196 / 246 | 50 (the interfaces for a font's features, variations and palettes, and `variant`) |
| `css/css-position/` | 1,336 / 1,606 | 270 (the `overlay` property 106, invalid insets and shorthands set by scripts 32, vertical text, positioned images with least and greatest sizes 21, `::backdrop`; its reftests aren't run) |
| `css/css-sizing/` | 4,536 / 6,738 | 2,202 (the `stretch` size 739, `contain-intrinsic-size` 686, transitions of `min-height` and `max-height` 314, invalid values set by scripts and others in `parsing/` 217, heights such as `min-content` about 170, `responsive-iframe/` 54, SVG images; its reftests aren't run) |
| `css/css-cascade/` | 873 / 1,165 | 292 (`@scope` 244, `@position-try` 17, `getComputedStyle()` for elements of another window 8, `@property` 6, `::part()` 6, `@counter-style` overrides 4, imported sheets of a wrong type 4, two tentative tests where `revert-rule` and `revert-layer` lead to each other, COLRv1 fonts 1; 36 of its 50 reftests come out as their references, the others are about `@scope`, `@property`, `unicode-bidi` and `:visited`) |
| `css/css-nesting/` | 123 / 126 | 3 (`@container` and `@scope`; its reftests aren't run) |
| `css/css-flexbox/` | 4,272 / 4,933 | 661 (the `flex` shorthand and its parts for scripts and others in `parsing/` 267, baselines and flow-relative margins in vertical or right-to-left text and others in `alignment/` 214, `flex-wrap: balance` 50, keyword sizes, `contain`; its reftests aren't run) |
| `css/css-grid/` | 11,262 / 16,018 | 4,756 (files with vertical text 2,969, `grid-lanes` 1,392, subgrids 199, `repeat()` of content-sized tracks 130, two tentative files that want used tracks without the implicit ones 72, flex items on baselines, `::first-line`) |
| `trusted-types/` | 3,572 / 3,699 | 127 (SVG `<script>` elements, which don't run, about 75, the tentative `fromLiteral()` 21, `document.write()` into documents without a window, the line break at the end of `innerText`, service workers in workers, WebCrypto, line numbers of violations) |
| `subresource-integrity/` | 587 / 599 | 12 (the `signature` attribute of inline scripts, WebCrypto's Ed25519, and `blob:` style sheets under an integrity policy) |

The other suites are at 100 % and must stay there: WPT URL 904/904, IDNA 2675/2675 +
87/87, html5lib tokenizer 7046/7046, WPT tree construction 1959/1959 (+ 14/14 script-on),
Public Suffix List vectors 78/78, test262 parse and execution 48803/48803 each.

### E is not complete

Under `AGENTS.md` rules 9–10, milestone E is unfinished until the Web API WPT runs pass in
full. The main gaps behind the failures above:

* **Service workers:** FetchEvent and static routes cover a controlled page's
  `fetch()`/XHR, images, scripts and frame navigations (with navigation preload), not
  top-level navigations, module imports, styles or workers' requests. The
  `race-network-and-fetch-handler` router source doesn't race (the fetch handler answers).
  No `WindowClient.focus()`, or persistence of registrations and caches; `navigate()` on a
  browser tab's own document navigates but its promise rejects. Frame navigations block the
  page while the service worker answers, so a response that waits for the page fails. A CORS preflight carries no `Sec-Fetch-*`
  headers, navigations send `Origin` only for form POSTs, and
  `isHistoryNavigation`/`isReloadNavigation` are always false.
* **Cross-origin security:** CORS covers fetch(), XHR and images with `crossorigin`
  (which taint canvases unless CORS allows them), script elements and style sheet links; a
  module's imports don't make CORS requests yet. Content Security Policy leaves out a frame's
  `csp` attribute, line and column numbers in violations, and reports with scripts off; a module
  script's or a worker's request that is redirected to a refused URL is made before it is refused.
  Trusted Types don't cover SVG `<script>` elements, which don't run at all.
  Integrity policies for
  workers' scripts and integrity signatures of inline scripts are missing. Sandboxing covers
  frames, popups and CSP's `sandbox` directive, but a frame's `allow` attribute does nothing.
* **DOM:** DOM strings are UTF-8, so lone surrogates are lost when inserted into the DOM;
  range geometry (`getClientRects`); the rest of the streaming HTML insertion methods
  (below); scoped registries in template contents (which share their
  document's arena here rather than having an inert document of their own); adopted style sheets
  that move with a node to another document, `@page` descriptors (CSSPageDescriptors), and namespace prefixes in attribute selectors.
* **Frames:** a page can navigate its tab to another site without user activation. Image requests and canvas contexts stay with
  the window whose script made them when their element moves to another frame's document.
* **History:** a traversal to another top-level document goes to the browser, which
  reloads it (no bfcache); Back and Forward in the browser don't yet visit the steps a
  frame's own navigation made. `ancestorOrigins` doesn't count `<object>` documents, which
  don't load yet. Frames' scroll positions aren't restored when their page is loaded again. A tab's top-level documents aren't in each other's
  `navigation.entries()`. `<a download>` fires `navigate`, but the link is then followed.
* **Windows:** in the browser window, popups open as ordinary tabs that their opener can't
  script (`window.open` returns null there), so sign-in flows that talk to their popup
  don't work yet. A window's initial about:blank Window isn't literally reused: its
  expandos, handlers and listeners carry over to the first same-origin document, but its
  built-ins (`w.Object`, …) are new.
* **Fullscreen:** the API works for scripts, but the browser window doesn't go fullscreen
  yet (`Embedder::fullscreen` is false there, so requests fail) and the top layer isn't
  painted above other content. Popovers and modal dialogs work for scripts, but there's no `::backdrop`; no
  SVG element interfaces (`SVGSVGElement`, …). Three tests expect every iframe to need
  `allowfullscreen`, against the standard's `'self'` default. The runner lays pages out but
  doesn't paint them (rendering tests), and runs the rendering update only when no
  task is queued, so a test that waits for events through a chain of messages times out.
* **Planned larger pieces of work** (scoped 2026-11-30):
  * *The streaming HTML insertion methods, rest:* parser-blocking external scripts don't
    block a stream's parser yet (they run like script-inserted ones), SVG scripts in
    streams don't run, an abort requested from a custom element reaction mid-token
    doesn't stop that token's insertions, and the adoption agency's clones of a
    formatting element aren't sanitized.
* **Scrolling and layout queries:** the browser window scrolls only up and down (elements scroll
  both ways). Scrollbars of elements only show the position: they can't be dragged. No
  `overscroll-behavior`, and no touch events (`TouchEvent`); a touchpad's inertia isn't told from
  its use. `scrollIntoView()`'s `inline` is from left to right in right-to-left boxes, too.
  No `scroll-behavior`, `scroll-margin`,
  `scroll-padding`, scroll snapping or anchoring. `:target` is lost when its element moves to
  another document and back. No inline `getClientRects`. Dialog/popover autofocus scopes and CSS reading-flow order.
* **Images:** SVG images don't decode yet (bb-image has no SVG rasterizer; milestone G), so
  an SVG img is broken; ICC profiles are applied only in their matrix/TRC form (lookup-table
  profiles, such as CMYK JPEGs', aren't); no mixed-content blocking or upgrading of
  http images on https pages; `<picture>`, `sizes` and lazy loading.
* **CSS colours:** computed styles hold 8-bit sRGB, so `getComputedStyle()` doesn't give
  `oklch()` and the like back in their own space, and gradients interpolate in sRGB
  whatever `in <space>` says.
* **Links and scripts in SVG:** SVG `<script>` elements in HTML don't run; relative `url()`s
  in computed styles aren't made absolute.
* **Web fonts:** a new page isn't shown until its fonts have come or `font-display`'s block period is
  over, instead of being shown with hidden text (text that scripts bring later is in another font
  meanwhile); `@font-face` rules in shadow trees are left out (as in other browsers), workers know
  the faces their scripts add, and these do nothing yet: `font-feature-settings` and
  `font-variation-settings` (as descriptors and as properties), the `font-stretch` property (a
  face's width counts only against normal text), `font-palette`, `font-size-adjust`, the `font-variant`
  properties, the `opsz` axis, `calc()` in descriptors, fonts of a collection by fragment, and
  colour fonts other than bitmap ones.
* **Canvas:** colours outside sRGB (they are clipped to it when parsed), HDR (`toneMapping`,
  `globalHDRHeadroom`), float16 ImageData (`pixelFormat`), the tentative TextMetrics/ShapedText
  APIs, kerning, small caps and stretch in rendering (the attributes are kept), parts of the
  `font` shorthand, filters, layers, blob URLs in images and frames (so `convertToBlob()` results can't be shown in
  an img), JPEG/WebP encoding (`toBlob`/`convertToBlob` write PNG). A placeholder canvas
  takes its OffscreenCanvas's frames only while both are in the same agent (not once the
  OffscreenCanvas moves to a worker), and its layout size still comes from its attributes.
  WebGL/WebGPU belong to G.
* **Fetch and streams:** streaming network bodies (responses arrive whole; a body that
  breaks after the head errors the fetch() body stream once what arrived is read), `priority`, transferable streams, some RequestInit members.
  fetch()/XHR redirects, and those of frame and popup documents that scripts load, are
  followed by the Fetch layer; navigations the browser starts itself (links, history)
  still have the embedder follow them.
* **Script speed:** CPU-heavy tests such as `NodeList-static-length-getter-tampered-*` take
  about 20 s here (their limit is 60 s); on CI's slower runners, `WPT_TIMEOUT_MULTIPLIER`
  slows the real-time part of the pages' clock (as wptrunner's multiplier lengthens the
  harness's timeouts), so they pass there too. Inline caches or a JIT (milestone D's
  remaining work) are the real fix.
* **Workers:** module worker failures, data: workers'
  opaque origin, a shared worker's `performance` time origin.
* **Encoding:** the remaining legacy multi-byte decoder differences.
* **IndexedDB:** databases live in memory for the process (no persistence across runs yet);
  requests placed before an index's deletion don't see it; no Storage Buckets.
* **Missing APIs:** Largest Contentful Paint; the `::backdrop` pseudo-element and the top layer's rendering; `Link` header preloads; WebSocketStream (only an explainer so far, not in the WebSockets Standard; its WPT tests are tentative); Resource Timing entries for media and for CSS-initiated images and fonts (they need layout to know which are used; `@import`s load); the browser's stylesheet links still load in bb-engine (only the runner's go through bb-webapi's Fetch); WebSockets over HTTP/2 (RFC 8441) and HTTP/3.
* **URLPattern:** the tentative `URLPattern.compareComponent()` and `generate()` proposals
  (no standard text yet).
* **WebAssembly:** only `WebAssembly.Memory`; no module compilation or execution, memory64
  or resizable buffers.
* **Forms:** some `pattern` regular expressions still exceed the matcher's budget; file
  pickers, native drag-and-drop and the storage event are unfinished.
* **Test runner:** the fixture bridge (`tests/server/wptserver.py`) carries logical URLs over
  loopback HTTP; it doesn't test TLS or network timing; its cookie jar and HTTP cache are in memory per run (cookies per test file). Its
  `test_driver` uses the browser's own code for pointers, but keys don't edit text, which lives
  in bb-engine; tests that need that still fail (docs/TESTING.md).

## Verification

2026-11-30, `main` at `53317d4` (Linux, this file's measurements):

* `cargo test --workspace --no-fail-fast`: 717 tests pass; 1 fails, the Web API WPT gate
  (above). With all spec suites fetched and the Python test-server packages installed.
* Reftests 59/59; GUI tests (Xvfb + Fluxbox, real input) 12/12.
* `cargo fmt --check`, workspace clippy, Windows clippy for `bannedbrowser`, and
  `scripts/check-deps.sh` (with its self-test) pass. No third-party crates were added
  since `e98db80`; `bb-crypto` is ours.
* Headless smoke run against live sites (example.com, info.cern.ch, news.ycombinator.com,
  whatismybrowser.com, en.wikipedia.org, theoldnet.com): all load and render.
  whatismybrowser.com reports JavaScript enabled, says the browser looks like "Firefox on
  Linux" and warns that it announces itself as "Netscape Navigator 5 on Linux" (our
  User-Agent has no Gecko/Firefox token). The full v0.2 acceptance check against it is
  still to be done.
* CI: red since `766fd77` on the WPT gate only (Ubuntu, Windows and macOS give
  696,618 / 696,609 / 696,416 passing subtests).

## Other known gaps

* **JS:** no hidden classes or JIT; weak collections retain entries strongly and
  FinalizationRegistry never calls back. Temporal is ISO-calendar-only; time-zone
  data is embedded IANA tzdata 2026e, and local-zone changes need a restart.
* **Layout/style/text:** complete flex/table/inline behavior,
  full bidi (a line's words are put in order, so punctuation after a right-to-left word goes with
  it), counters, `@container`, `@scope`, `@property`, `unicode-bidi`, cursors other than the hand and
  modern color functions remain for F. Textareas do not wrap yet. Inline boxes that are positioned or translucent are painted with the text around them
  instead of above it. Pages of type `application/xhtml+xml` go through the HTML parser, so a `CDATA`
  section in their styles takes the first rule along.
* **Transforms:** planes that go through each other in a 3D rendering context aren't taken apart
  (each is painted whole, by its depth), `will-change` does nothing, `perspective()` and
  `-webkit-perspective` don't take numbers without units, and `clip-path`, `filter`, `mask` and
  `isolation` don't flatten what is in them, as they don't work themselves.
* **Mouse and interaction styles:** there are no touch or pen events (winit's touches aren't passed
  on), pointer lock, drag and drop or selecting text with the mouse; `pointer-events: none` and
  `touch-action` do nothing. A hover that a rule is about
  computes all of the page's styles.
* **Grid:** no subgrids, vertical text (`writing-mode`), `grid-lanes` (masonry),
  `repeat(auto-fill, auto)`. `min-height` and `max-height` take
  `min-content` and the like for `auto` and `none`.
* **Flexbox:** containers go by `writing-mode`, but the text in their items stays horizontal, so items
  with vertical text have no baselines, and flow-relative margins and the like (`margin-inline-start`)
  are always those of horizontal text from left to right. No `flex-wrap: balance`.
* **Aspect ratios:** `contain-intrinsic-size` and the `stretch` size don't work, and SVG images have none.
* **Buttons:** a text decoration around an
  inline button isn't drawn in it, and `overflow-clip-margin` does nothing.
* **Activation:** when a script's `requestSubmit()` or `reportValidity()` finds an invalid control,
  the browser neither shows its message nor focuses it. A key that types text sends its `keyup` right
  away. Without scripts, only links, form controls, labels and summaries are activated: buttons with
  `popovertarget` or `commandfor` and `method=dialog` do nothing.
* **Animations:** scroll timelines, animation ranges and
  triggers, and group effects don't work yet. CSS animations and transitions need scripting to be
  on. A frame that changes more than colors and the like lays out the whole page, and a change of the document computes all its styles.
* **Paint:** SVG, filters and GPU rendering remain for G.
* **Forms:** file and specialized input pickers, select list boxes, long popup
  scrolling, drag selection, IME preedit, caret blinking, resend/insecure-form
  warnings and saved passwords are unfinished.
* **Frames/find:** frame scroll restoration, border resizing, transparent iframe
  canvases and object HTML documents; find-in-page is top-level only.
* **Network:** several Vary variants, stale-while-revalidate/stale-if-error, Range,
  cache/cookie management UI, cookie partitioning, navigation initiator context,
  HTTP/2 origin coalescing/h2c/keep-alive and HTTP/3 remain.
* **Browser/profile:** bookmarks/history/download/settings/session UI, profile
  manager, handing URLs to an existing process, permanent certificate exceptions
  and an exception-specific secure indicator remain. About/menu placement on
  macOS and native submenu support are unfinished.
* **Release/platform:** unsigned packages, no Windows executable icon resource;
  archived-site network access and macOS SDK limitations depend on the environment.

## v0.2 scope and milestone order

v0.2 covers M3–M11 in full and is verified against whatismybrowser.com, plus
HTTP/2 and HTTP/3, video playback, GPU acceleration, WebGPU and WebGL 1+2, and
WebExtensions parity for uBlock Origin, Privacy Badger, SponsorBlock on YouTube
and SteamDB on the Steam store. No borrowed browser engines/web-spec crates.

| Next | Contents |
|---|---|
| E | Finish Web API breadth and conformance gaps above |
| E2 | Our JIT in bb-js-jit; suites pass with and without it |
| F | CSS/layout/text gaps, fonts/full bidi, ≥150 reftests |
| G | SVG/filters and wgpu rendering; full WebGPU and WebGL 1+2 |
| H | Our QUIC, HTTP/3/QPACK and Alt-Svc; no quinn/quiche/h3 |
| I | Our MP4/WebM demuxing/codecs, cpal output, video/audio/MSE and OS hardware decode |
| J | Bookmarks/history/downloads/settings/Reader/passwords/session/browser features |
| K | MV2/MV3 WebExtensions and the acceptance extensions above |
| L | DevTools, incremental layout, accessibility and platform finishing |
| M | Resolve remaining A–L gaps, acceptance checks, 100% everywhere, release |

Maintainer decisions remain in force:

* No excluded cases within an agreed suite and no loosened/skipped tests.
* test262 scope is language/built-ins/annexB; intl402/staging are outside v0.2.
* wgpu/naga are the explicit GPU/WebGPU exception; painting and WebGL are ours.
  cpal is device output only; bb-media-os holds OS media FFI; VP9 fallback is ours.
* Unsafe is allowed where needed, behind small safe APIs with SAFETY comments and
  workspace lints. OS-specific code has cfg gates and portable fallbacks.
* No DRM. Protected playback must report that it is unsupported.
* Every milestone ends with honest docs and CI green on Linux, Windows and macOS.
