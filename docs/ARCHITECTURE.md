# BannedBrowser architecture

BannedBrowser is a Cargo workspace. Data flows one way through pure-ish stages,
each with a debug dump:

```
bytes ─▶ bb-net ─▶ encoding sniff ─▶ bb-html tokenizer ─▶ tree builder ─▶ bb-dom Document   (--dump-dom)
                                                                              │
     bb-css (stylesheets, selectors, media) ─▶ bb-style cascade ─▶ StyleMap   (--dump-style)
                                                                              │
                          bb-layout box tree ─▶ layout ─▶ fragments/lines   (--dump-layout)
                                                                              │
                         bb-layout paint ─▶ bb-paint DisplayList ─▶ Canvas (SoftwareCanvas) ─▶ PNG / window
```

Scripts sit beside the pipeline: `bb-webapi` gives each page a Window on a `bb-js` VM; the HTML
parser pauses at each `</script>` to run it (and before each defined custom element's start tag,
to run its constructor). It doesn't block on the network: at a script or style sheet that is
still on its way it returns to the event loop, and a `Task::Parser` resumes it. DOM changes made by scripts mark the page dirty,
so the next frame restyles and relays it out.

## Crates

| Crate | Responsibility |
|---|---|
| `bb-str` | WTF-8 strings (`Wtf8Buf`): UTF-8 that can also hold lone surrogates, for web strings; UTF-16 conversion |
| `bb-crypto` | First-party SHA-1 and SHA-256/384/512 digest primitives from FIPS 180-4 and Ed25519 verification from RFC 8032, without dependencies; used for Fetch integrity verification (SHA-2, Ed25519) and the WebSocket handshake's `Sec-WebSocket-Accept` (SHA-1) |
| `bb-url` | WHATWG URL parser/serializer, hosts (IPv4/IPv6/IDNA), percent-encoding, form encoding |
| `bb-net` | HTTP/1.1 client with keep-alive pool, HTTP/2 (`h2/`: framing, HPACK, flow control, one multiplexed connection per origin), TLS (rustls), CONNECT proxies, content codings, redirects, `data:`/`file:`/`about:`, encoding sniffing, each response's phase timings (`Response::timing`, for Resource Timing), the HTTP cache (`cache.rs`, RFC 9111), cookies (`cookies.rs`, RFC 6265bis), streamed responses (`Request::stream`: the final response's head, then its body as it arrives, over HTTP/1.1 and HTTP/2), a WebSocket client (`ws.rs`, RFC 6455: the opening handshake over a tunnelled HTTP/1.1 connection, framing, the closing handshake; `Socket::run` drives a connection on its caller's thread) and the Public Suffix List (`psl.rs`; embedded by `build.rs`, refreshed daily by the shell) |
| `bb-dom` | Arena DOM (`NodeId` indices), dirty flags, html5lib dump, serializer; select/option state (`select.rs`), form control values, checkedness, form owners (`forms.rs`; colour inputs parse their value with bb-css), the focused element and focusable areas (`focus.rs`), the autofill processing model's IDL-exposed value (`autofill.rs`), directionality for `:dir()` (`dir.rs`), constraint validation (`validity.rs`; `pattern` and URL checks are hooks the host installs, as bb-dom has no JS or URL parser), and shadow trees (`shadow.rs`: a shadow root is a parentless DocumentFragment the document maps to its host; slot assignment is computed from the tree; `flat_children` gives the flat tree style and layout walk) |
| `bb-html` | HTML tokenizer (full state machine + entity table) and tree builder (all insertion modes; declarative shadow roots from `<template shadowrootmode>` where the document allows them). `TreeBuilder::pump` returns a `Pause`: after a `</script>`, before a start tag that one of the host's custom element definitions names (the token is held while the host runs the constructor and appends the attributes, then the parser uses the host's element), and after that element is inserted; with open input (`TreeBuilder::init_live_fragment`, for the streaming methods) it also pauses when the tokenizer runs out of input, and a live fragment parser inserts into its own document's target through the insertion target redirection map, sanitizing as it inserts through an `InsertFilter` |
| `bb-xml` | XML 1.0 + Namespaces parser into bb-dom (internal DTD subset: entities, attribute defaults and types; no external entities; depth and expansion limits), the XML fragment parsing algorithm, and the DOM Parsing XML serializer |
| `bb-css` | CSS Syntax 3 tokenizer/parser, Selectors 4 matching (with CSS Scoping's `:host`, `:host()`, `:host-context()` and `::slotted()`; namespace prefixes resolve through the `Namespaces` a sheet's leading `@namespace` rules declare), media queries, `@supports`, `@font-face` descriptors (`font_face.rs`), colors (`color.rs`: CSS Color 4 and 5's spaces, conversions, interpolation, relative colors and `color-mix()`), `calc()`; the CSSOM's view of rules (`cssom.rs`: parsing a sheet or one rule, and serializing rules, selectors, identifiers, strings and media queries) |
| `bb-style` | Cascade, custom properties, computed values, UA stylesheet, HTML presentational hints; styles the flat tree, with each sheet scoped to its tree (a shadow tree's sheets style that tree, its host through `:host` and its slotted elements through `::slotted()`, ordered by encapsulation context) |
| `bb-text` | Font discovery (fontdb), CSS font matching + aliases, web fonts (`web.rs`: files looked over once, faces matched in `FontScope`s, one per document or worker, variable fonts' instances; `woff.rs` and `woff2.rs` unwrap WOFF 1.0 and 2.0; a file's memory goes with the last page that has it), per-character fallback (each face's `cmap` is read once and kept), shaping (rustybuzz), outlines, UAX #14/#9 helpers, the text editing model shared by the chrome and page form controls (`edit.rs`) |
| `bb-image` | PNG/JPEG/GIF/WebP via allowed codecs; own BMP/ICO decoders; premultiplied RGBA. `color.rs`: colour management (ICC matrix/TRC profiles, the canvas's predefined colour spaces, conversions through XYZ D50); `decode` converts to sRGB, `decode_tagged` keeps an image's profile |
| `bb-paint` | Paths, exact-area anti-aliased rasterizer (nonzero and even-odd), gradients, clips, layers, blur shadows, glyph cache, display list renderer; `canvas2d.rs`: the canvas 2D context's drawing model (state stack, stroker, gradients, patterns, compositing and blending, shadows, images, text, SVG path data; a bitmap in the context's colour space, with an extended-range float layer for float16 contexts) |
| `bb-layout` | Box tree, block/inline/float/table/flex/grid/positioned layout, list markers, replaced elements, scroll containers, display-list generation, hit testing |
| `bb-engine` | Page pipeline (fetch → … → display list), parallel subresources, internal `about:` pages, error pages, frames (`frames.rs`; a scripted page's frames render their frame windows' documents, lent back to the windows while scripts run), focus and interaction with page content (`interact.rs`), form submission (`forms.rs`), the page's script host (`script.rs`: the `bb-webapi` Embedder that fetches scripts, answers style and layout queries, loads script-inserted images and scripts, and turns input into DOM events), canvas bitmaps handed to layout as replaced content |
| `bb-profile` | The profile directory's SQLite database (schema version 2; version 1 files are migrated on open): persistent cookies (keyed with their CHIPS partition) and `localStorage` (saved by a background thread shortly after changes and at exit), prefs (window size); an exclusive lock per session, damaged files moved aside, newer schemas left alone |
| `bb-ui` | Chrome toolkit: theme, original vector icons, text helpers, text-field model |
| `bb-js` | JavaScript engine: lexer, parser with early errors, RegExp syntax; `vm/`: values, GC heap of objects and environments, AST → stack bytecode compiler, interpreter loop, realm and built-ins. Names live in environment records (needed for `with` and sloppy `eval`), but the compiler mirrors each scope's bindings in order (`ScopeInfo`) and resolves identifiers to (hops, slot) pairs where no dynamic scope is in the way; the VM checks the name at that slot and falls back to lookup by name. Property access has per-site inline caches, objects keep integer keys from 0 densely, and strings are ropes flattened on first read; the collector runs between instructions of the outermost run only, so native code never holds unrooted references. Several realms can share one heap (each function records its [[Realm]]; calls switch the current one). A few async built-ins are written in JavaScript (`builtins/selfhost.js`), compiled once per thread and handed native helpers so they never touch patchable prototypes; `using` scopes keep their DisposeCapability on the operand stack, and disposal is emitted inline on every exit like `finally`. Modules are evaluated with the spec's cyclic-module algorithm (DFS indices, cycle roots, async parent lists); the host's `loader` hook (given the VM, so it can find the current realm's host) resolves and fetches, its `resolver` hook backs `import.meta.resolve` and `import()`'s up-front resolution, and `host_enqueue_task` lets `import()` load in a host task; a module record keeps its map key and its base URL apart (inline modules get unique keys); the host loader returns bytes, and `with { type }` imports become synthetic modules with a `default` export. Strict tail calls (`Op::TailCall`, marked by a pass over the finished bytecode) replace the caller's frame. Source text is Rust `char`s; eval of a string with lone surrogates maps them to an unused private-use block that the lexer maps back in literals (`lexer::encode_source`). Unicode normalization (`vm/normalize.rs`) uses tables generated by `scripts/gen-unicode-norm.py`; time zones (`vm/tz.rs`) use `tzdata.txt`, made by `scripts/gen-tzdata.py` from an IANA tzdata release compiled with `zic` (each zone's offsets, transitions and its POSIX TZ rule for later instants). Temporal reads it through native helpers in whole seconds; Date's LocalTime and UTC use the system zone (`tz::system_zone`: `TZ`, `/etc/localtime`, or Windows' `icu.dll`), which a host can override with `Vm::set_time_zone`; the host can give `Date` its clock (`Vm::clock`) |
| `bb-webapi` | Web APIs over bb-js and bb-dom (milestone E): platform objects are `Kind::Host` objects (an interface id from `class.rs` plus a payload such as a (document, node) pair) whose prototypes follow WebIDL; one wrapper per node, made in its document's realm and cached in the node store (below), traced through `Vm::host_trace`. Live collections, NamedNodeMap and DOMStringMap are WebIDL legacy platform objects through bb-js's `HostExotic` hooks. Nodes live in their document's bb-dom arena, so adopting a node into another document copies it there and repoints its wrapper. The windows of a page share one node store (`host::Nodes`, which `Host` derefs to): the documents and everything kept per node or per document (wrappers, collections, attribute nodes, listeners, mutation observers, ranges, custom element and ElementInternals state), so a node moves between frames' documents like any adoption; each `Host` knows its own document's index (`Host::main`) and its `customElements` registry's id. bb-js's `Vm::host_shares` lets a realm unwrap another realm's nodes (and the objects whose state is in the store) when their windows share it, and `frames::as_owner` runs a mutation's per-window steps (scripts, frames, focus, fullscreen) as the document's own window. `loader.rs` drives the HTML parser with the scripting flag on: `TreeBuilder::pump` stops after each `</script>` and around each defined custom element's start tag, the script or constructor runs with the document lent back to the host, and `document.write` inserts at the tokenizer's insertion point. Every DOM mutation goes through the spec's algorithms in `tree.rs` (insert, remove, replace, replace all, adopt) and `mutation.rs` (attribute changes, replace data), which queue mutation records for MutationObserver and keep live Ranges (`range.rs`) and NodeIterators (`traversal.rs`) valid; nodes the parser inserted get their records after each pump. Dedicated workers (`worker.rs`) each get a thread with their own bb-js VM and Host (a `Window` built with the worker scope: only worker-exposed interfaces, a DedicatedWorkerGlobalScope global); messages cross threads as bb-js `Serialized` structured clones over channels, a shared counter tells the parent's `has_tasks`, and the embedder's waker (`Embedder::waker`, a thread-local the tab sets) wakes the tab loop; workers fetch through `Embedder::worker_net` (the page's `Send` client). The Window's named properties (elements by id) come from a WindowProperties exotic object between Window.prototype and EventTarget.prototype. MessageChannel ports and BroadcastChannel (`port.rs`) deliver through the same task queues. Shared workers (`shared_worker.rs`): a process-wide manager (a static list under a mutex) finds a running SharedWorkerGlobalScope by constructor origin, URL and name, or starts one; connections arrive on its thread as port ends to receive, and each connecting window holds a token whose last drop lets the worker close. Service workers (`service_worker.rs`): a process-wide manager holds registrations by storage key (the client's origin plus `Embedder::storage_partition`, so private windows and profiles don't share them) and scope, runs each scope's jobs (Register, Update, Unregister) one at a time, and starts each service worker on a thread of its own with a ServiceWorkerGlobalScope; that thread fetches the script, runs Install and Activate (waiting for `waitUntil` promises) and sends state changes and messages to the client windows over a channel each, so their ServiceWorker and ServiceWorkerRegistration objects change in a task; each message carries a sequence number, and the windows of a page (one event loop) take them in that order. An idle service worker stops and later restarts from its stored scripts. Handle Fetch: `net.rs` offers a controlled window's requests to `service_worker::intercept`, which first evaluates the active worker's router rules (from `InstallEvent.addRoutes()`, kept on the worker's record in the manager with their URLPatterns compiled; a rule may send the request to the network or answer it from the Cache API store) and otherwise sends it to the controller's thread as a FetchEvent; the answer (a response, the network, or a network error) comes back over the client's channel. Frame navigations in a registration's scope wait for the active worker's answer (`frames.rs`, `service_worker::handle_navigation`), and the new window starts as its client. Images (`image.rs`): each img element of a window's document has a current request (HTML "update the image data"); a queued task fetches it through `net.rs` (`Pending::Image`), decodes it with bb-image, fires `load`/`error`, and pending images hold back the load event; canvas `drawImage()` reads the decoded pixels from there. A `crossorigin` image makes a CORS request, and one from an opaque response is CORS-cross-origin: `canvas.rs` keeps the origin-clean flags that are false (canvases by key, ImageBitmaps and patterns by id) in `CanvasState`, and reading a tainted canvas's pixels throws a SecurityError. The Cache API (`cache.rs`) keeps request response lists in a process-wide store by storage key and cache name; Cache objects refer to a list by id, and `put()`/`addAll()` read whole responses and commit them as one batch. Frames (`frames.rs`): each iframe or frame of a page gets a window of its own, a Host in a realm of the page's VM (bb-js keeps a host per realm, tags platform objects with their realm, refuses to unwrap another realm's, and runs a dropped realm's code no more); the top Window's event loop runs every window's tasks in its realm. Script reaches a window only through its navigable's WindowProxy, a bb-js proxy without traps whose target the host picks at each access (`Vm::window_proxy_target`): the window's global when same origin, else the accessing realm's cross-origin wrapper; so a proxy keeps its identity across navigations. `history.rs` keeps each top-level traversable's joint session history on its navigable: each navigable's entries carry the step that made them, so a traversal compares the entries shown before and after; entries of the same document get popstate, frames reload their earlier documents, and `Embedder::url_changed` tells the browser about changes so its Back and Forward can ask the page to traverse. `auxiliary.rs` adds window.open's top-level windows to the same family (the embedder may place them elsewhere or block them: `Embedder::open_auxiliary`) and tracks user activation. `fullscreen.rs` (the Fullscreen API) keeps each window's document top layer and pending fullscreen events; the standard's in-parallel steps run in a queued task and the events fire in `Window::run_animation_frames`, the rendering update's script steps. An element's fullscreen flag is bb-dom's `NodeFlags::FULLSCREEN`, which `:fullscreen` matches, and `Embedder::fullscreen` says whether the browser supports it. IndexedDB (`idb/`): `world.rs` holds every database in a process-wide `World` under a mutex: databases by storage key and name, with their object stores (records in a `BTreeMap` by key, indexes as ordered (index key, primary key) sets), their connections and unfinished transactions (each read/write or upgrade transaction snapshots what it may change, so an abort puts it back), the open/delete queues, and each agent's channel and waker. `mod.rs` is a window's or worker's agent (`Host::idb`): its connections, transactions, requests and the store, index and cursor handles, indexed by the host objects' payloads; `idb::poll`, called by the event loop, answers version-change messages, advances open requests, starts transactions the world lets start, runs one request at a time and commits or aborts. A transaction becomes inactive at the microtask checkpoint after the task that made it (`idb::cleanup`), and each request event is fired with it active. `key.rs` converts keys, key ranges and key paths. Other modules: `perf.rs` (the Performance interface, the Performance Timeline, User Timing, Navigation Timing and Resource Timing: each window's clock is its embedder's shifted by `Host::time_offset`, so its time origin is its navigation's start (`Host::now`, `Host::time_origin`); a frame navigation records its start and fetch on the parent (`perf::begin_navigation`, `net::fetch_now_navigate`) and the new window takes them (`perf::adopt_navigation`), while a top-level document's comes from the embedder (`Window::set_navigation`); `loader.rs` records the document's load timing marks, and the navigation entry is made on first use and queued to observers after the load event; `paint.rs` marks Paint Timing in each rendering update until a document's first contentful paint, deciding what painted from the document and the embedder's computed styles (and looking again only when the document, its class and style attributes, text control values, images or canvases changed); `event_timing.rs` (Event Timing) wraps `events::dispatch`: a trusted input event in a window gets its interaction id when dispatch starts and a PerformanceEventTiming entry when it ends, and the rendering update gives the waiting entries their durations and queues them, holding each pointerdown's until its press ends; Server Timing metrics are parsed from each response's `Server-Timing` headers into the entry's frozen `serverTiming` array; scripts the loader fetches through `Embedder::fetch_script_response` get entries as well, marked render-blocking when their element is; a navigation a frame's container starts gets a resource entry in the parent from `net::fetch_now_navigate` (`perf::begin_frame_navigation`, `end_frame_navigation`), or the iframe's fallback entry at its load event; `net.rs` reports each request's start, redirects and end, and the response's `HttpResponse::timing` (offsets the embedder takes from bb-net's `Response::timing`) gives the phases between; entries are host objects whose slots hold their attributes; each Host's `PerfState` keeps the performance entry buffer and the registered PerformanceObservers, and queuing an entry fills interested observers' buffers and queues one task that calls them), `ce.rs`'s `selectedcontent_updates` gives the clones bb-dom's selectedcontent updates make (logged by `Document::take_selectedcontent_log`) their custom element reactions; `dialog.rs` (the dialog element: each window keeps its document's open dialogs with their close watcher numbers (shared with popovers, so Escape goes to the newest), its modal dialogs (bb-dom's `NodeFlags::MODAL`; the topmost is the document's blocking modal dialog, which makes `Document::is_inert` true outside it), return values and coalesced toggle tasks), `command.rs` (invoker commands: a button's activation fires a CommandEvent at its `commandfor` element, then runs the popover commands through `popover.rs`), `popover.rs` (the popover attribute: each window keeps its document's showing auto and hint popover lists, each popover's opened mode, invoker, previously focused element and coalesced toggle task; showing is bb-dom's `NodeFlags::POPOVER_OPEN`, which `:popover-open` matches; light dismiss runs before a trusted pointerdown or pointerup is dispatched, and an uncanceled Escape keydown hides the topmost popover), `html.rs` reflects content attributes (HTML §2.6.1) by kind: strings, booleans, numbers with their limits, URLs, and enumerated attributes from a table of keywords with missing and invalid value defaults (`ENUMS`). `collections.rs` gives documents their named properties (HTML §3.1.6, from a per-document map of named elements rebuilt when the document's generation changes, since every property access on a document consults it) and HTMLFormElement its indexed and named properties (HTML §4.10.3: the named getter looks up just the requested name, returns a RadioNodeList for several matches, records single matches in the form's past names map (`Host::past_names`), and, as [LegacyOverrideBuiltIns], only own properties hide it), `tables.rs` (the table API: live `rows`, `tBodies` and `cells` collections as `CollKind::Table`, and the create, insert and delete methods over `tree.rs`'s algorithms), `form_values.rs` (progress, meter and output values: computed from their content attributes with the rules for parsing floating-point numbers; an output's default value override lives in bb-dom's form state, which a form reset clears after the output's children are replaced), `preload.rs` (preload, prefetch and modulepreload links: their fetches go through `net.rs` as `Pending::Preload`, with `load` or `error`; a preload's response goes into the map of preloaded resources, which `net::start` consults before sending a request: a matching request takes the response, now or when it arrives; the page's external scripts are fetched in the background (`Embedder::background_scripts`), and `Loading` keeps what the document's load waits for: the parsing-blocking script, the deferred ones, the in-order list and the frames; `render_blocking.rs` keeps the elements that hold rendering updates back (HTML §4.2.6) and `run_animation_frames` skips such windows; without background scripts, a parser-blocking classic script first takes a matching preload's response through `preload::take_now`, running the network until it arrives), `stylesheet.rs` (`<link rel=stylesheet>` fetches through `net.rs` as `Pending::Style` when the embedder doesn't load style sheets itself: the load event waits for them and for their `@import` trees (fetched as `Pending::Style` imports, initiator type "css"), `load` or `error` fires at the link, and the parser's links block its scripts: `Links::blocking` holds the parser until they are in), `close_watcher.rs` (each window's close watcher manager: groups of close watchers for dialogs, popovers and CloseWatcher objects, which Escape processes after fullscreen), `text_track.rs` (text tracks and cues in an arena in the node store; a `<track>` element's track loads its file through `net.rs` as `Pending::Track` once it's hidden or showing) with `webvtt.rs` (the WebVTT parser and cue text parser, using bb-html's `consume_char_ref` for character references), `media.rs` (media elements without playback: each element's network and ready states, pending play promises and track lists live in the node store (`Nodes::media`); the load algorithm bumps a generation that stale tasks check, "await a stable state" is a microtask, and with no supported format every candidate fails as the resource selection algorithm says), `cssom.rs` (the CSSOM's style sheets and rules: a store in the node store keeps sheets, rules (grouping rules list their children by id), and the list objects' payloads; a `<style>` or `<link>` element's sheet is made when script first asks for it and made again once its source (the text or href) changes, a link's resource fetched with `Embedder::fetch_sync`; an edit through `insertRule`, `selectorText`, a rule's `style` or `disabled` serializes the sheet into the document's `Document::sheet_override` for the owner element (kept with the source it was made from, so a later change to the element's text wins), which both embedders' style sheet collection use in place of the element's own text; `adoptedStyleSheets` is a JavaScript Proxy over its backing list (WebIDL's ObservableArray), made per root, whose traps call back into the store, which hands each tree's enabled adopted sheets to bb-dom's `Document::set_adopted_sheets` for the embedders to append; after each task in which a window's document changed, `cssom::note_style_blocks` compares each connected `<style>`'s source with the one its last `load` was for and queues `load` for the changed ones, and the window's load step fires any still due first), `eventsource.rs` (EventSource: each one's connection runs on a thread that fetches through `WorkerNet::fetch_streaming` (bb-engine maps it onto bb-net's `Request::stream`), takes each hop through `cors::RequestState` itself, parses the event stream as it arrives and sends events, reconnections and failures over a channel that `eventsource::poll` turns into tasks), `websocket.rs` (WebSocket and CloseEvent: each WebSocket's connection runs on a thread of its own, established through `WorkerNet::websocket` (the embedder adapts bb-net's `ws::Socket` to the `websocket::Connection` contract, so bb-webapi doesn't depend on bb-net) and driven by commands over a channel; what happens comes back over another channel and `websocket::poll`, called by the event loop, turns it into tasks; a process-wide list keeps one connection per host and port in the CONNECTING state), `urlpattern.rs` (URLPattern: the tokenizer, pattern parser and constructor string parser of the URL Pattern Standard over code points; each component compiles to a bb-js regular expression with the `v` flag, and bb-url's `pattern` module canonicalizes components through the URL parser's state overrides), `net.rs` (fetch, XHR, Headers, AbortController; requests run on background threads through the page's client; each request carries its client's site for cookies (the top-level window's URL; a worker's creator's), which the transport uses for SameSite and partitioned cookies; each request's mode, destination and client origin are kept under its id, so every hop it sends carries `Sec-Fetch-*` headers whose site is the least related URL of its redirect chain, judged by `Embedder::same_site`), `storage.rs` (Web Storage, `document.cookie`), `xml.rs` (DOMParser, XMLSerializer over `bb-xml`), `blob.rs` (Blob, File, FileReader, FormData, blob URLs, crypto), `canvas.rs` (the `<canvas>` element and CanvasRenderingContext2D over `bb-paint::canvas2d`; each change bumps a generation counter so the engine repaints only changed canvases), `fonts.rs` (CSS Font Loading: FontFace and FontFaceSet; a face's font data goes into bb-text's font system, and each set's loaded faces make the `bb_text::FontScope` its canvases' text resolves families in; a document's `<style>` `@font-face` rules become CSS-connected faces, synced when `document.fonts` or canvas text is used and loaded once text uses their family), `offscreen.rs` (OffscreenCanvas, whose 2D context shares canvas.rs's members under a key with the top bit set, ImageBitmapRenderingContext, placeholder canvases that take a frame in each rendering update, and OffscreenCanvas transfer), `selection.rs`, `range.rs`, `traversal.rs`, `ce.rs` (custom elements: registries (the window's and scoped ones; each element, shadow root and document maps to one, with entries only where it isn't its document's default), upgrades and reactions, entered around the mutation algorithms), `streams.rs` with `streams.js` (the Streams Standard in JavaScript, installed per realm on first use; transferring a stream pipes it through the script's cross-realm transform over a MessageChannel, and `port.rs`'s transfer hooks move that port inside a `StreamTransfer`), `details.rs` (the details toggle event and name groups), `focus.rs` (focus()/blur(), activeElement, the focus events; the embedder syncs its own focus with the document's), `internals.rs` (ElementInternals, form-associated custom elements and their callbacks, CustomStateSet), `shadow.rs` (attachShadow, ShadowRoot, HTMLSlotElement's assignment API, slotchange signals from each slot's last-seen assigned nodes, getHTML), `html_insert.rs` (the HTML insertion methods: setHTML/appendHTML/… and their Unsafe forms, Document.parseHTML/parseHTMLUnsafe), `html_stream.rs` (the streaming methods: a WritableStream from `streams.js` over a live fragment parser that, like the document's parser, is lent the target's document for each run; the host then does the run's mutation records, handlers, images, custom elements and scripts) with `sanitizer.rs` (the Sanitizer interface, configurations and their algorithms, the built-in default and baseline, and sanitizing a parsed tree on the parser's own document before its nodes are imported, which gives the tree the standard's in-parser sanitizing builds), `importmap.rs` (import map parsing, merging and module specifier resolution, with each window's resolved module set; `loader.rs` registers `<script type=importmap>` and prefetches parser-inserted module graphs at prepare time), `integrity.rs` (Subresource Integrity checks over `bb-crypto` digests), `multipart.rs` (multipart/form-data parsing), `file_list.rs` (FileList over the document's native file selections), `data_transfer.rs` (script-created DataTransfer stores), `form_submission.rs` (requests for native and script form submissions). Events dispatch with DOM §2.9's event path (shadow-adjusted targets, retargeted `target` and `relatedTarget`, `composedPath()` hiding closed trees) and capture, target and bubble passes, with a microtask checkpoint after each listener called from a task; event handler attributes compile on first use. The embedder supplies script fetching and the clock (`Embedder`) and drives the event loop (`Window::run_tasks`) |
| `bannedbrowser` | Binary: CLI, headless mode, winit/softbuffer shell, tab worker threads (each tab's loop waits on its command channel and a wake channel that timers, network replies and workers use) |

## Script networking

Script HTTP requests carry a credentials policy separately from their URL.
The engine passes the initiating origin to bb-net for same-origin credentials,
and bb-net computes Cookie sending/Set-Cookie storage for each request. fetch()
and XHR redirects are followed by bb-webapi's Fetch layer (`cors.rs`), not the
transport: each hop is its own transport request (sent with redirect mode
"manual"), checked for CORS and its request's mode, with the method rewrite,
`Authorization` removal, the referrer reduced per hop (Referrer Policy, shared
with bb-net from `bb_url::referrer`) and a new preflight when one is due.
Cross-origin cors-mode requests carry an `Origin` header and are preflighted
unless simple or in the CORS-preflight cache; their responses are exposed only
after the CORS check, as CORS-filtered responses.
Explicit same-origin Fetch also supplies an allowed origin, checked before each
network hop. HTTP redirects are restricted to HTTP(S), independently of that
origin policy, so a web response cannot redirect the client into local files.
Worker entry requests use the creator's origin for that transport restriction.
Module workers retain their chosen credentials through static/dynamic imports;
classic worker entry/importScripts requests retain same-origin credentials
independently of WorkerOptions.credentials.
Fetch also carries its cache mode separately from headers. The engine selects
the bb-net cache policy; cache-only misses stop before any network fallback,
including on redirect hops. HEAD can read a stored GET's metadata without
returning its representation bytes.
Script requests also carry a referrer URL and policy, not an author-controlled
Referer header. bb-net sanitizes/reduces the referrer before every hop and applies
redirect policy headers without restoring information stripped at prior hops.
Fetch retains integrity metadata in Requests and pending completions, including
clones, live cross-realm copies and streamed uploads. Before exposing a response,
it verifies the fully read decoded internal bytes against the strongest supported
algorithm; nonempty integrity requirements reject opaque/opaque-redirect responses.
Scripts, modules, preloads and style sheet links go through the same check
(`integrity::allows`): a request's metadata is fixed when its fetch starts
(`net::request_integrity`), and a mismatch is a network error. The browser's own style
sheet collection (bb-engine's `collect_stylesheets`) decides with
`integrity::sheet_allowed`, which also makes the CORS check of links with `crossorigin`.
What a response asserts about itself (`Unencoded-Digest`, and HTTP message signatures by the
keys that metadata can name) is checked by `integrity::signed` over `message_signatures.rs`,
before CORS filtering removes the headers.
Integrity-Policy (`integrity_policy.rs`, over the structured field parser in
`structured.rs`) is checked where fetches start (`net::start`, `loader::fetch_with_timing`);
bb-engine asks `Policies::blocks` for the sheets it loads, and bb-webapi reports those too.
The Content Security Policies are in the same `Policies` (see below); `nonce.rs` empties `nonce`
attributes as elements are inserted if one came with the response.
A worker's global members are set up on WorkerGlobalScope's prototype and its subclasses'
by the functions that give Window its own (`window::setup_global_scope`), and
`origin.rs` finds the origins `Origin.from()` gives (a posted MessageEvent keeps its
sender's in a field scripts can't read).
`reporting.rs` hands reports to ReportingObservers and posts them to their endpoints.
Keepalive body bytes reserve a rolling 64 KiB budget per host fetch group before
transport starts. Completion releases exactly that reservation; rejecting a
promise on abort does not release bytes while transport still runs. Worker
asynchronous requests use a network thread and a per-embedder completion queue,
so a keepalive transport owns its client after the worker VM is gone, as the
engine's page-request threads already do. Ordinary-request teardown cancellation,
unload/pagehide dispatch and streaming network bodies remain unfinished.

Request body copies use private stream-reader capabilities between live realms,
then pipe through an identity transform in the constructor's realm. The source
stays the same object but becomes locked/disturbed. Host stream helpers locate
the realm owning the stream's actual private slots rather than trusting its
prototype or using the caller's slot map.

## Frames: input, layout and focus

The engine temporarily retargets the page's shared Window/VM to the interacting
child realm. While a native child default action runs, parent and sibling
documents stay with their hosts; that child reclaims its document for native
editing and lends it back for listeners. Afterwards the engine restores the
parent realm and synchronizes dirty documents, frame navigations and focus
requests. Input never needs another VM or cross-origin script access.

Every rendered frame has a PageEmbedder and a shared LayoutCtx of its own.
Computed-style, geometry and hit-test queries restyle/lay out that document,
including same-task DOM changes. A weak parent-host reference lets a child
query flush its container's layout after a synchronous parent resize. Viewport
and scroll updates invalidate/update the correct context; srcdoc/about:blank
inherit the parent's base URL and cookie/storage origin context.

A window's scroll position lives in bb-webapi's `scroll` module, which clamps it to what
`Embedder::scroll_size` says, runs the scroll steps of a rendering update (smooth scrolling, `scroll`
and `scrollend` events, promises) and scrolls to fragments. The shell scrolls too, so the two
have to agree: `Page::set_scroll_offset` tells the page what the user did, and
`Page::take_scroll` returns where the page went by itself, which the tab's thread sends to the UI
as a numbered `TabEvent::ScrollTo`. `TabCmd::Render` carries the last number that the UI has
seen; a position from before the page's latest one is ignored. The UI keeps the position in the
session history entry it leaves; `NavRequest::landing` says where a loaded page starts.

Elements scroll the same way, but only the page knows their positions. Scripts set them in the
document; `Page::follow_element_scrolls` repaints afterwards.

The shell scrolls the page with the wheel by itself, at once, when it can. `TabEvent::HearsWheel`
tells it who listens in the page: nobody; passive listeners, which only have to be told
(`TabCmd::Wheel` without `scrolls`); or listeners that may cancel the event, which have to be asked
first. The tab is asked over the rects in `Frame::scrollers`, too. `Page::wheel` dispatches the
event (bb-webapi's `wheel` module) and moves the innermost frame or element that can go that way;
what is left over comes back for the page itself (`TabEvent::WheelUnconsumed`). While the wheel
keeps turning at one place, `Document::wheel_target` keeps it at the element where it began, and
the shell does the same for the page. Keys scroll without an event (`Page::scroll_at`).

What a click does (DOM's *activation behavior*) is in bb-webapi's `activation` module, for the
user's clicks and for scripts' `click()` alike: it follows links, checks boxes, opens popovers, runs
commands, submits forms and passes a label's click on. Some of it only the browser can do for the
user: follow a link where the held keys say, send the tab to a form's action, open a drop-down's
list, show what is wrong with a form. While a click of the user is dispatched
(`activation::for_browser`), those are noted as a `UserAct` instead and returned to bb-engine, whose
`interact` module makes them the `Outcome` that the tab acts on. A page without scripts has no
window, so there bb-engine's own, smaller activation is used. The shell sends a key's press and
release separately (`TabCmd::Key`, `TabCmd::KeyUp`); what Space is held on is
`Document::set_held`, which `:active` matches and the release clicks.

Web Animations go through four crates. bb-webapi's `animation` module has the objects and their
timing; `Window::run_animation_frames` updates them once a frame ("update animations and send
events"), and any change a script makes counts at once. What the animations do to an element at the
moment is its *effect stack* in the document (`Document::set_effect_stack`: keyframes and a
progress). bb-style's `animate` module applies the stacks in the cascade, between normal and
important declarations: it computes both keyframes' values in the element's context and mixes them,
so relative units, `var()` and `inherit` follow the element. Easing functions are bb-css's. An
animation that plays asks for frames (`animation::has_work`); a changed stack dirties the document
as any mutation does, so each frame lays out the whole page, unless only what is painted differs (below).

CSS animations and transitions are Web Animations too, made by bb-webapi's `animation::css`.
Whenever styles are looked at (a frame, `getComputedStyle()`, `getAnimations()`, an animation's
members) and the document or its sheets have changed since, `flush` compares the styles without
animations (the *before-change* and *after-change* styles of CSS Transitions §3) and starts,
changes or cancels transitions, then makes the element's animations follow `animation-*`. It needs
the page's sheets: the embedder lends its `Stylist` (`Embedder::style_source`) and the styles
without animations (`Embedder::base_styles`). The grammar and the serialization of the
`animation-*` and `transition-*` properties are in bb-css's `motion`, used by the cascade and the
CSSOM alike.

`Stylist` computes styles in two steps: `compute_base` without what is animated (but for
`display`, which decides which elements have styles), kept until the document itself changes, and
`compute_over`, which each frame computes only the animated elements and what inherits from them.
Colours that are `currentcolor` are marked (`ComputedStyle::current_colors`), since they follow an
animated `color` and don't transition by themselves. A small Bloom filter of the ids and classes
above an element (`NameSet`) rules out most descendant selectors without walking up the tree.

Rules nested in style rules (CSS Nesting) stay nested in bb-css's rule tree. `parser::block_contents` tells
declarations from rules in any block by their form alone. Each `&` holds the outer rule's selectors
(`selectors::Parent`, shared, so that nesting doesn't multiply them), and matches as `:is()` of those does;
a rule whose selector would come to more than 65,536 simple ones that way is dropped, and so are rules more
than 32 deep. `cascade::flatten_rules` puts the rules in order, and looks each up by what its `&` stands for
(`bucket_keys`, `NameSet::need`). The CSSOM's rules keep `&` as it is written, so that a new `selectorText`
of an outer rule is what the inner ones go by. Blocks and functions deeper than 256 are read as empty.

Each origin and tree has its own order of cascade layers (`layers::Layers`), taken from all its sheets
together, with those that `@import` brings (`Sheet::imports`) in the place of their rule. A rule's place in
it is part of the key that declarations are sorted by (`cascade::Key`). Declarations are then applied from
the weakest to the strongest, so that the last one wins. A `revert`, `revert-layer` or `revert-rule` can't
be applied that way: it opens a `rollback::Search` for each property that it sets, which a stronger
declaration closes. What is still open in the end is looked up from the strongest declaration down, for all
open properties in one pass, without what was rolled back. The properties that others depend on (the color
scheme, the font, the color) settle before the rest, and custom properties before those.

Focus is DOM state, including a separate focus-visible flag, mirrored by native
editor state. Script focus requests carry preventScroll; reveal requests pass
through frame viewports to the shell. Sequential focus expands tabindex-ordered
shadow-host and slot scopes instead of globally sorting the flat tree. bb-dom's
`Document::sequential_focus_order` gives the same order for a document alone (the WPT
runner's Tab), with an open popover's scope placed right after its invoker; which areas are
rendered and not inert is the caller's to say.

Layout knows nothing of transforms: each box keeps the coordinates that it was laid out with. What
is transformed is worked out afterwards. bb-css's `transform` module parses the properties (and
gives their specified values, for the cascade, the CSSOM and `CSS.supports()` alike) and its `matrix`
module calculates; bb-style's `transform` holds the computed values and mixes them in animations;
`LayoutTree::find_transforms` makes a matrix for each transformed box from its size. bb-layout's
`place` module then says where a box is: a `Place` is how far the box was moved (by relative
positions, scrolling and translations, which need no more than that) and, inside of anything turned,
scaled or in perspective, the *space* that this is in: its matrix in the 3D rendering context, and
the `Plane` on which it is seen in the page. Painting, hit testing, find in page, focus rings and the
geometry that scripts ask for all go through it. `Place::local` is the way back, from a point of the
page to one of the box.

Sticky boxes (`sticky` module) work like that, too. Layout leaves them where they are in the flow, and
`LayoutTree::find_sticky` notes what each is in and which scroll containers it keeps in view of, one
for each axis. How far it is moved hangs on the scroll positions only and is kept in `rel_offset`, like
a relative position: `sync_scroll` (elements) and `stick` (the document) work it out again when
something was scrolled, without a new layout. Those that keep in view of the viewport move on the page
when that is scrolled, so the display list is made again then (`Page::place_fixed`), and the shell
doesn't shift an older picture of such a page (`Page::has_fixed`). What there is to scroll to doesn't
hang on where they are.

What insets are relative to is in the `insets` module: `area_around` for absolutely positioned boxes (also
in inline boxes, whose area goes from their first fragment to their last one) and `size_around` for
relatively positioned ones, where `LBox::inner_h` is the height that percentages are of, if it is known.
`used_insets` gives their used values, from the finished layout, for `getComputedStyle()`.

A `<button>` is a block container like others (`LBox::button`), with three differences (HTML
§15.5.14): its width is what its contents need, they stand in the middle of its height
(`Layout::shift_contents`, with what they need in `LBox::natural_h`), and it is a formatting context
of its own. One that is a flex container is laid out as that. The label of an `<input>` button is an
anonymous text box in it.

`ratio` has what `aspect-ratio` does (CSS Sizing 4 §5): `Layout::ratio` is the ratio of a box, its own
or that of what is in it (`natural_ratio`), `auto_width` the width that comes of a definite height, and
`layout_contents` finds the height that comes of the width. `LBox::content_min` keeps the width that the
contents need whatever the ratio says, for automatic minimum sizes.

Flex containers find each item's base size and automatic minimum, share the room out (`flex_line`, §9.7),
and lay the items out with what came of it. In a column the base size often takes layout as well, so
`Layout::flexed`, `contents` and `grown` remember how an item was laid out last and how high its contents
were: as with grids below, nested containers would take exponentially long otherwise.
`ratio::tests::random_trees` nests all kinds of them 30 deep, and compares layouts with and without that
memory.

`flex::lay_out` works from the left and the top along a main and a cross axis (`Axes`, which go by
`writing-mode` too), and mirrors the result where an axis goes the other way (`flips`; scroll containers
ask that as well). Lines are as big across as `LineSize` says: the largest item, or what is above and
below the baseline that items share. Then come `align-content` (`spread`, which `justify-content` shares),
auto margins, and each item's own alignment. Absolutely positioned children are placed later, by
`static_offset`. How wide a container wants to be (`flex_intrinsic`, §9.9) goes by how much each part of
the room has to be for every item to get what it wants; a column that wraps for its height is laid out to
see its lines, but not for more than three such columns in each other.

Grids (CSS Grid Layout 2) go through three modules. `bb_css::grid` parses the properties into a
`Grid<L>`, where `L` is how lengths are kept: as text for what style sheets and scripts see, as
computed values (`bb_style::grid::Grid`) for layout and animation; `bb_css::align` does the same for
the alignment properties, which flex containers and positioned boxes share. bb-layout's `grid::place`
finds the lines and cells of each item, `grid::tracks` runs the track sizing algorithm (§12) on one
axis and asks a `Contributions` how big the items want to be, and `grid::layout_grid` does columns,
rows, alignment and baselines. An item can be measured several times, so `Layout::laid` and
`heights` remember what came out for which width and area: else nested grids would take
exponentially long. `LBox::grid` keeps the tracks for `getComputedStyle()` and for the
positioned boxes in the grid's areas.

The document keeps the innermost element that the mouse is over (`Document::set_hovered`) and the one
that it presses (`set_pressed`); whether an element is `:hover` or `:active` follows from that, along
the flat tree and from labels to their controls. `Stylist::minds_pointer` says whether any rule could
care, so that most mouse movements style nothing. After a layout or a scroll the place of the mouse is
stale, and the worker looks again (`Page::refresh_pointer`).

What scripts hear of the mouse is bb-webapi's `pointer` module's business. The top window's host keeps
the pointers that scripts know of, with what captured them (Pointer Events §4.1.3), what is pressed and
the last click; each document keeps what scripts were told that a pointer is over
(`Document::told_over`), less what is removed. For each input the module finds the way from the page's
window through frames to what is hit, tells every window on the old and the new way of the difference
(over, out, enter, leave), and then sends the event itself. All windows' documents are lent for that, so
`Page::mouse_moved`, `press` and `release` pass on nothing but a point of the viewport, the button and
the keys. bb-engine does what comes of the events: `:hover` and `:active`, the focus at an uncanceled
press, and what a click activates at the release. The UI thread asks before it shows a context menu
only if the page listens (`TabEvent::HearsMenu`), so that it is never kept waiting by one that doesn't.

When a page is styled again and nothing else in it has changed, `LayoutTree::restyle` compares the
styles: if they differ only in what is painted (`ComputedStyle::same_layout`), the boxes take on the
new ones where they are, and there is no layout. A property that is added to `ComputedStyle` counts
as one that moves boxes unless `take_paint` copies it.

In a display list, `Item::PushTransform` says on which plane (3×3 matrix) of the page what follows is
until `PopTransform`. bb-paint's `Tilted` canvas draws on such a plane by mapping the outlines of
shapes, and sampling images and gradients backwards, so that it all stays sharp; planes that are only
scaled and moved go the usual way. A frame's page is painted with its own list on the plane it is on.
The parts of a 3D rendering context are painted the farthest first (`Painter::paint_in_depth`), and
hits go to the nearest.

## Realms, scripts and Blob URLs

Discarding a frame stops its event loop but detaches, rather than forcibly drops,
its realm. Reachable functions, platform objects, suspended computations and
global objects conditionally retain the realm and its native host. The collector
then traces the realm's intrinsics/environment and host caches. Detached hosts
are not unconditional family roots; isolated cycles are reclaimed. The shared node
store traces by realm (`host::Live`): a document's entries count for its realm,
listeners for their target's, observers and custom element definitions for their
own unless a live document's nodes use them. When the collector frees a detached
realm (`Vm::host_realm_freed`), the store empties that realm's documents and forgets
their entries (`Nodes::release`). Saved objects
can still be called from surviving documents. Detached-document network tasks
and module-map lifetime remain unfinished.

Script elements retain native preparation snapshots (type, text, URL and base).
Blob source bytes are resolved/decoded during preparation, so revocation before
the queued execution does not replace a completed fetch with a lookup failure.
Normal network sources retain their original URL but fetch in the later task.
Frame Blob navigations retain native bytes/type/creator-origin before queuing;
the active document retains the same immutable entry for reload, not a newly
registered public URL. Same-origin windows of a page family can resolve/revoke
each other's entries, including the identity check for opaque origins. This is
not a process-wide/worker/credentialless storage-key implementation. Top-level
Blob navigation and the full asynchronous script fetch/security pipeline remain
unfinished.

## DOM, legacy platform objects and forms

State-preserving `moveBefore` has a separate atomic link-change primitive in
bb-dom. HTML moving steps see the final tree, never a detached intermediate
state; bb-webapi updates ranges, iterators, slots, observers and custom-element
move reactions without running frame teardown or script insertion steps.

The VM's host-exotic descriptor hook distinguishes ordinary reads from legacy
platform-object assignment. WebIDL's assignment path ignores virtual named
properties but retains indexed and stored own descriptors. Hooks run in the
platform object's owning realm, including when that object is a prototype of
an ordinary receiver in another realm.

File inputs keep selected bytes/metadata in a native shared selection in bb-dom.
Their FileList wrappers are cached by selection identity/revision and GC-traced
by the host; lists own their immutable File references in traced slots. Indexed reads are
readonly WebIDL exotic properties, not a public Array. The files setter retains
the supplied FileList identity while updating native DOM selection state.
Entry-list construction retains source input/index provenance, so script
FormData reuses the selected File objects instead of recreating lookalikes.
Native submission uses the same selected bytes. Script-created DataTransfer
stores publish their item mutations to the same live native selection and
FileList, touching bound inputs' style state. Native document snapshots deep-copy
selection data; the shared native cells contain no managed references. Store,
item and list script references are traced slots, including queued callbacks.
FileList structured cloning uses the VM's shared object-memory map, including its
File children. Deserialization registers an empty destination list before
restoring its child references and independent native selection. Aliases survive
across surrounding JS containers, realms and worker messages. OS picker UI and
native drag lifecycle/protected modes/drag images are still separate gaps.

Native and script form submissions share request construction in bb-webapi's
`form_submission.rs`, over bb-dom's entry list and encodings. Script submission
captures the request before returning to author code. Existing frame targets load
the genuine GET/POST response in a task; weak navigable references prevent a
destroyed target from being kept alive. Top-level request snapshots go to the
shell. Auxiliary windows (`auxiliary.rs`) are targets too.

## Sandboxing

`bb-webapi/src/sandbox.rs` holds the sandboxing flags (HTML §7.1.5) and who may navigate
what. A document's flags are fixed when it is made: those of its frame's `sandbox` attribute
when the navigation was asked for, its parent's (or, for a popup, its opener's), and those of
its Content-Security-Policy header. They live in the window's `FrameState::sandbox`; the
features they restrict (scripts, origin, storage, forms, popups, navigation, dialogs,
downloads) each ask `sandbox::has`.

What the user does goes through bb-engine rather than a page's script, so links, form
submission and `<noscript>` check the same flags there (`Page::sandbox`), with scripts on or
off. A tab that a sandboxed page opens carries the flags in `NavRequest::sandbox`, and the
tab keeps them in its history entries; an address the user types starts without any.

This is the web platform's sandboxing of documents. It isn't process isolation: every page
runs in the browser's own process.

## Content Security Policy

`bb-webapi/src/csp.rs` is the policy language (CSP Level 3): it parses headers and `<meta>`
contents into a `List` of policies and decides, without a VM or a window, whether a `Request`,
a piece of inline code or a URL is refused. `violation.rs` asks it for a window's policies and
tells the page: a `securitypolicyviolation` event at the element or document, and reports to
`report-uri` or, through `reporting.rs`, `report-to`. Report-only policies are only told about.

A window's policies are in its `Policies` (`integrity_policy.rs`), which is replaced when a
`<meta>` adds one. `blob:`, `data:`, `srcdoc` and blank documents get those of what made them; a
blob URL's entry and a history entry's snapshot keep them.

Each thing is asked about where it starts:
- requests in `net::start`, `fetch_now_cors` (each redirect again), `loader.rs` (scripts and
  modules), `websocket.rs`, `eventsource.rs`, `media.rs` and `fonts.rs`;
- inline scripts in `loader::prepare_script`, handlers when their code is compiled, `eval` through
  bb-js's `host_refuses_code` (`trusted_types.rs` is asked first);
- frames, forms and `javascript:` URLs in `frames.rs` and `script_url.rs`, and a response's
  `frame-ancestors` and `X-Frame-Options` in `frames::framing`;
- a worker's script and its imports by its creator's policies on the worker's thread
  (`worker::Creator`), which sends each `Refusal` back to the creator's window.

A refused style sheet, style attribute or `<base>` stays in the document: bb-dom marks it
(`refuse_sheet`, `set_style_attribute_refused`, `refuse_base`), and the cascade and the base URL
pass over it.

What bb-engine loads itself (images, `@import`s, the icon) goes through its `policy::Guard`, which
has the same `Policies` and queues what is violated as a task of the page's window, once. Its
`RedirectFilter` lets bb-net ask about each redirect. With scripts off there is no window:
`violation::hold` goes over the parsed document, and nothing is reported.

### Trusted Types

`trusted_types.rs` has the interfaces and the one question that every injection sink asks. A sink
converts its argument to an `Input` (a string, or a trusted one of any realm), and `compliant` gives
the string to use: the trusted one's own, what the default policy makes of a plain one, or a
TypeError when a policy with `require-trusted-types-for 'script'` is enforced. Markup sinks use
`compliant_markup` or `compliant_input`, which may also change the parser's options. A node's sinks
follow the window of its document (`global_of`), not the one whose function was called.

A script element's trusted text is a hash in `internals::State::script_texts`, set by the parser and
by the element's setters; `loader::prepare_script` compares it with the element's text, so what was
put there with other DOM methods goes through the default policy. bb-js passes `eval` and `Function`
what they were called with (`Compiling`), and `host_code_for_eval` tells it a TrustedScript's string.

## Which navigations replace a history entry

`bb-webapi/src/history.rs` decides it when a navigation starts, by who asks for it:

- `location`, a document's own form and a frame's `src` replace the entry until the document is
  "completely loaded" (`Loading::completed`, set after `load` and `pageshow`). For `location`,
  recent user input makes it a new entry all the same.
- Links, `window.open()` and `pushState()` add an entry.
- Everything replaces a frame's or window's initial about:blank document, and a navigation to
  the document's own URL replaces it (but for a POST).

The answer goes along with the navigation: in its task for frames and opened windows, and to
the tab in `Host::pending_navigation` or `FormSubmission::replace` for the page.

While a navigation of a frame or opened window waits, its document has no load event: the standard
aborts that document. Here `loader::fire_load` holds the event back, and it fires after
all if no other document comes (a download, a 204 response, `window.stop()`).

## The Navigation API

`history.rs` keeps each navigable's session history entries as `Rc<Entry>`, whose identity is
the entry's: a reload or a traversal shows another document in the same entry, a replacing
navigation makes a new one at the same step. `navigation.rs` holds a window's view of them
(`Host::navigation`): the entries around the current one with documents of its origin. The
Navigation object and the NavigationHistoryEntry objects are made when script first asks for
them; a page that never does pays only for the lists.

Whatever navigates a window asks `navigation::fire_navigate` or `fire_traverse` first:

- `frames::start_navigation`, `submit_now` and `reload` for scripts, frames and refreshes;
- `history::update` and `fragment_navigate`, which stay in the document;
- `history::traverse_now`, whose event at the top window can stop the traversal of all frames;
- `Window::user_navigates` for a link or form of the user's, which bb-engine asks before it
  hands the navigation to the tab (`Page::follow_link`).

If a listener called `intercept()`, the navigation ends there. `navigation::commit` changes the
entry (a traversal's is queued again as `Jump::Resume`), `entry_changed` runs the handlers, and
`settled` finishes when their promises have. Those steps run as if a script were running
(`Vm::with_script_running`), so that events, handlers and promise reactions come in the same
order whoever navigates.

`Jump::To` finds a traversal's step only when its task runs: the nearest one that shows the
entry with that key.

## `javascript:` URLs

`bb-webapi/src/script_url.rs` runs them (HTML §7.4.2.3.2). A navigation to one becomes a
`NavTarget::Script` task whoever asks for it: `src`, `location`, `window.open()`, a form or a
link. The task keeps the origin that asked, and runs the script in the window it navigates only
if the two are same origin-domain and scripting is on there. If the script completes with a
string, that is the HTML of a new document in place of the old one, which passes on its URL,
origin, base URL, sandbox, policies, referrer and service worker; there is no new session
history entry. A navigation that the script started itself wins over its string.

The page's own window belongs to the embedder, so its string waits in
`Host::pending_document`, and the tab shows the `Page` that `Page::take_script_document` makes
of it. A link the user clicks runs through `Page::follow_link`. New tabs are pages of their
own, without an opener, so a `javascript:` link or `window.open()` to one does nothing.

## Structured clone

ImageData's implemented RGBA8 pixel view is a managed child field in structured
clone, so image/data/buffer aliases survive and transferred buffers are restored
once. ImageData remains non-transferable; its cloned pixels are independent when
not transferred. Canvas-origin taint delivery and ImageBitmap serialization/
transfer remain unfinished.

## Threads

```
UI thread (winit event loop) ──── chrome painting (bb-ui → bb-paint), input, URL bar
   │  ▲  crossbeam channels + EventLoopProxy user events
   ▼  │
Tab worker thread × N ──── owns its Page (DOM/styles/layout are !Send) and its script Window, loads, runs
   │                          scripts and their event loop, restyles, renders viewport frames
   ├── Scoped fetch workers (≤ 6 per page) ──── stylesheets, @imports, images in parallel
   ├── Script request threads ──── fetch() / XHR / script and image loads started by scripts
   └── Web worker threads (≤ 64 per process) ──── dedicated and shared workers, one bb-js VM each;
                                                   messages as structured clones
```

The UI thread never blocks on network, parsing or layout: it sends `Navigate`,
`Render`, `Hover`, `Press`, `Release` messages and receives `Loaded`, `Frame`, `Hover`,
`Clicked` events. Render requests are coalesced. Panics in a page pipeline are
caught and replaced with the "BannedBrowser hit a snag" page.

## Key decisions

* **One paint path.** Chrome and content both paint through `bb-paint`; the
  `SoftwareCanvas` is the reference renderer used by all tests. GPU compositing
  (`wgpu`, in a planned `bb-gpu` crate) comes in milestone G, with the software
  renderer kept as the reference.
* **Coordinates.** Layout runs in absolute CSS px; relative offsets are applied
  at paint/hit-test time; the renderer applies scroll and device scale.
* **Fixed boxes** are laid out for an unscrolled page and flagged (`LBox::fixed`), so scrolling
  needs no relayout. Page coordinates come from `LayoutTree::offset_in`/`offset`, which put a
  fixed box at `LayoutTree::scroll` instead of adding its ancestors' offsets. In the display list
  they are between `PushFixed` and `PopFixed`, which `render_with` replays without the scroll
  offset.
* **Clipping** follows containing blocks (`LayoutTree::clipped_by`), so each stacking context
  pushes the clips that apply to it, and none are open around it.
* **Scroll containers** are laid out as if they weren't scrolled, too. The positions of elements
  are DOM state (`Document::element_scroll`), since boxes don't outlive a layout and pages without
  scripts scroll as well. `LayoutTree::sync_scroll` takes them on, clamped to each box's
  `ScrollRange`, without a relayout; `offset`/`offset_in` follow the containing blocks and
  subtract what each is scrolled by. After that the display list is rebuilt.
* **Spec fidelity.** Algorithms cite their spec sections in comments. Partial
  implementations carry `TODO(spec §x)` comments and are listed in `PROGRESS.md`.
* **Incremental later.** DOM nodes carry style/layout dirty flags; today every
  change restyles and relayouts the whole page (fast enough for v0.1).
