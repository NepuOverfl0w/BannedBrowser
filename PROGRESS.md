# BannedBrowser — progress log

_Last updated: 2026-11-30. Milestones A–D are done; E remains in progress._

v0.2 development is shared; every contributor follows `AGENTS.md`.
Status below distinguishes the recorded baselines through `e98db80`, the frame
input/layout follow-up and the ongoing encoding/conformance work.
The previous detailed log is preserved in
[docs/PROGRESS-2026-11-26.md](docs/PROGRESS-2026-11-26.md), including the v0.1
release checklist, site checks, historical measurements and maintainer decisions.

## Status

| Milestone | Status |
|---|---|
| v0.1.0 “Hello, Old Web” | Released 2026-11-21 |
| A: test bar | Done: URL/tokenizer/tree-construction floors at 100%; bundled snapshot fonts; cross-platform GUI tests |
| B: maintainer requests | Done: certificate error page, About window, frame session history |
| C: network and storage | Done: cookies/PSL, interactive forms, SQLite profile, HTTP cache, HTTP/2 |
| D: JavaScript core | Done against the agreed test262 scope; optimization/JIT work remains |
| E: Web APIs | In progress; implementation breadth is not full WPT conformance |
| E2–M | Planned in the order below |

## Milestone E: current implementation (partial)

* **DOM and events:** Node/Document/Element/CharacterData/Attr, collections,
  innerHTML/outerHTML, reflected HTML attributes, capture/bubbling/handlers,
  trusted input, timers, animation frames and microtasks. MutationObserver, live
  Range/StaticRange, traversal and the script side of Selection are implemented.
* **Page scripting:** parser-blocking and inserted scripts, `document.write`,
  `document.open`/`close`, script-inserted images, DOM-triggered restyle/layout,
  module imports and module workers. Import maps merge imports/scopes, resolve
  prefixes and blocked entries, and back `import.meta.resolve`.
* **Networking and data:** fetch/XHR, AbortController/Signal, URL setters and
  URLSearchParams, TextEncoder/Decoder, Blob/File/FileReader/FormData, blob URLs,
  OS-backed crypto randomness, DOMParser/XMLSerializer and XHR XML documents.
* **Storage and workers:** persistent per-origin localStorage, sessionStorage,
  document.cookie, dedicated workers, structured clone/transfer, postMessage,
  MessageChannel/MessagePort and BroadcastChannel. SharedWorker landed in
  `e98db80`: process-wide sharing by origin, URL and name, connection ports,
  classic/module scripts, lifetime tied to connected windows or `close()`.
* **Canvas and streams:** software Canvas 2D/Path2D/ImageData/ImageBitmap,
  PNG export, Geometry Interfaces/DOMMatrix; readable/writable/transform streams,
  readable byte streams/BYOB, encoding streams and streamed request bodies.
* **Components and forms:** custom elements, parser-time construction
  (`2ac6377`), reactions, `:defined`, ElementInternals and form-associated custom
  elements; constraint validation, input/change/reset/submit events; details
  toggle events and exclusive name groups.
* **Shadow DOM:** open/closed and declarative roots, named/manual slots,
  slotchange, shadow-including connectedness, event retargeting/composed paths,
  flat-tree layout and scoped `:host`/`::slotted()` styles.
* **Frames:** separate realms and host state in the page's shared VM,
  same-origin window/document access and cross-origin wrappers, postMessage,
  frame navigation and removal. The engine lends parent/sibling/child documents
  to their hosts while scripts run.

### Frame input, frame layout and focus follow-up (2026-11-29)

The targeted regressions pass, but this follow-up is not a claim of complete
frame/focus conformance. The remaining gaps and failed subtests below still
have to be resolved to meet the repository's completion bar.

* Click, keyboard and text events reach the innermost frame's realm as trusted
  events. Cancellation suppresses the native default action. Native focus,
  editing, checkbox/select changes and form reset/submission use that same VM.
* Each frame has an engine embedder and its own layout context, viewport,
  resources, cookie/storage context and inherited base URL for srcdoc/about:blank.
  Computed styles, geometry and elementFromPoint use the child document.
  Queries also flush parent layout when the iframe was resized in the same task.
* Scrolled-frame client rectangles, mouse coordinates, hit testing and
  scrollY/pageYOffset reflect the actual child viewport.
* Scripted focus updates the ancestor frame-container focus chain; leaving a
  frame blurs its focused descendants. The native editor follows script focus.
* `focus({preventScroll})` controls focus-reveal requests. Without it, focus is
  revealed through enclosing frame viewports and the shell; with it, those
  viewports do not move.
* Autofocus handles initial and dynamically inserted candidates, shadow trees
  and frames, skipping disabled/non-rendered/inert candidates and not stealing
  existing focus or overriding a fragment navigation.
* Tab/Shift+Tab flatten tabindex-ordered shadow-host and slot scopes, including
  closed roots, assigned/fallback slot content and child frames. Positive
  tabindex values sort within their scope; negative host scopes are skipped.
* `:focus-visible` is distinct from `:focus`: keyboard input, pointer input,
  text controls, script-inherited indication and the `focusVisible` option drive
  both selector matching and the native focus ring.
* Regressions: `crates/bb-engine/tests/frame_focus.rs`, plus the
  `focus-visible` and `frame-layout-query` reftest pairs. No dependencies added.

### E is not complete

The remaining conformance and API gaps include:

* DOM strings still use UTF-8; lone surrogates are lost when inserted into the DOM.
* WindowProxy identity across navigation, document.domain, iframe sandboxing,
  javascript: frame URLs and cross-frame node adoption are unfinished.
* Range geometry, streaming HTML insertion, Sanitizer,
  adoptedStyleSheets/CSSOM stylesheet APIs and scoped custom-element registries.
* Element overflow scrolling/scrollIntoView, exact offsetParent/inline
  getClientRects and range geometry are still incomplete. Focus reveal currently
  handles document/frame viewports, not arbitrary overflow-scroll containers.
  Dialog/popover autofocus scopes and CSS reading-flow focus ordering remain.
* Transferable streams, OffscreenCanvas, canvas filters/layers and blob URLs in
  images/frames; WebGL/WebGPU belong to G.
* Storage events, file pickers, module integrity/CSP, general cross-origin request
  enforcement and script-submission target handling are incomplete.
* SharedWorker extendedLifetime, data: worker opaque origins and its performance
  time origin remain. Some WPT server/test-driver facilities are not emulated.

No API list or successful Rust test-runner exit should be read as a claim that
all of WPT passes. The actual subtest totals and remaining failures matter.
The previous discovery's full run had **21,137 subtests that did not pass**.
Discovery has since expanded, so that old denominator is not a current total.
Under `AGENTS.md` hard rules 9–10, milestone E is
**unfinished**; a successful runner exit is not an exception to the 100% bar.

### Encoding and strict-conformance follow-up (2026-11-29, in progress)

* TextDecoder retains native decoder state across streamed chunks, including
  split BOMs and ISO-2022-JP shift state, and resets after fatal errors. Native
  state is owned by the platform object and destroyed with its GC lifetime.
* Encoding labels strip only ASCII whitespace; TextEncoder.encodeInto checks the
  actual Uint8Array brand, accepts shared memory and treats detached output as
  zero capacity. WebIDL BufferSource copies from detached/out-of-bounds views
  are empty. TextDecoderStream rejects undefined chunks.
* Document.characterSet/charset/inputEncoding expose the original byte-stream
  encoding. Both top-level and frame scripts see it before parsing executes
  them; frame decoding delegates transport/BOM/meta sniffing to the embedder.
* The URL parser accepts a legacy encoding override for special-URL queries,
  including stateful encoders and percent-escaped numeric references for
  unmappable scalars. HTML hyperlink/reflected URL parsing uses document encoding;
  the JavaScript URL API, paths/fragments and ws/wss queries remain UTF-8.
* WebAssembly.Memory implements 32-bit fixed-length allocation/growth, shared
  backing bytes, old-buffer length snapshots and detach/transfer protection.
  Its backing bytes and buffer are real, not a WPT helper replacement.
  **Still missing:** module compilation/execution, memory64, resizable-memory
  buffers and structured cloning of shared Memory objects.
* Focus fixup records the old shadow-host chain so removal/movement clears every
  old focus flag. Delegating-host focus/blur distinguishes shadow descendants
  from assigned light children.
* WPT now fails on any failed subtest/harness/panic, missing fixtures or empty
  selection. Discovery includes secure/substituted/legacy/stream cases and the
  requested worker scopes; support documents are loaded by their owning tests.
  ServiceWorker is missing and its selected variants fail rather than disappear.
  Separate `WPT_FAILURES` paths keep concurrent diagnostic reports intact.
* Targeted Rust regressions pass: encoding Web APIs **10/10**, engine document
  encoding **2/2**, query encoding **4/4**, Memory **8/8**, focus **2/2** and native
  state GC lifetime. URL vectors/setters still pass. Selected EUC-JP decode and
  hyperlink slices each pass **1000/1000** subtests; encodeInto passes **333/334**
  across four scopes, with the remaining harness failure in ServiceWorker.
  Fatal streaming WPT passes **16/16**; UTF-8 decoder streams pass **36/37**
  (the ServiceWorker harness is still missing). Focus-filtered WPT is **80/200**,
  including **77/113** in shadow-dom/focus, up from 72/113.
* The expanded encoding run, started **before** the legacy-query override and
  response-header changes, finished at **384698/602639 subtests**, **490/1343
  files**. This much larger denominator includes the legacy tables and worker
  scopes; it is not comparable to the old encoding total or a current-state
  conformance pass. The full workspace rerun below includes the later changes.
* Range-insertNode remains **0/1840**: initial frame setup/cross-realm node
  handling still prevents the reference document from being constructed.
  Settling initial frames alone did not resolve it; no tests were altered.
* Reftests pass **52/52**; the headless focus-visible PNG was inspected (green).
  Formatting, workspace clippy and dependency guard/self-test pass. The initial
  full workspace attempt timed out after 15 minutes in WPT. The longer rerun
  completed and **failed** the strict WPT gate at **692656/709355 subtests**,
  **2918/5310 files**, leaving **16699 non-passing subtests**. No earlier Rust
  test binary failed, but Cargo stopped at WPT: this is not a workspace pass and
  later tests/doctests were not reached. Full macOS cross-check still fails in ring's C
  build without an Apple cross toolchain/SDK. Windows clippy and the changed
  portable crates' macOS checks (bb-dom/bb-js/bb-url/bb-webapi) pass.
  `cargo test -p bb-js` passes, including the full agreed test262 parse/execution
  runners and all eight Memory regressions.

### Fixture execution and request-security follow-up (2026-11-29, in progress)

* CI was checked before this follow-up. On code `766fd77`, dependency checks,
  clippy and builds passed on Linux/Windows/macOS. Linux and macOS then failed
  the strict WPT gate (**692656/709355**, **692658/709355** respectively;
  **2912/5310 files** each). GUI steps were not reached. Windows tests were still
  running at that check. These are failures, not accepted conformance baselines.
* The runner now executes the unmodified pinned WPT server for fixture requests,
  including Python handlers, static files, substitutions, header sidecars and
  response pipes. A loopback bridge preserves logical test URLs; this does not
  establish TLS/CORS conformance. Python dependencies are documented separately
  from browser dependencies. CI failure artifacts now include WPT and test262
  reports alongside reftest/GUI output. The temporary workflow patch was removed
  and the workflow change retried after the maintainer updated permissions.
* Frame decoding inherits an ASCII-compatible same-origin parent's encoding
  after explicit declarations; cross-origin documents do not inherit it, and
  srcdoc is UTF-8. Replacement windows no longer double-count an existing
  navigable against the cap; the cap is now 1,024. A 170-sibling navigation/load
  regression and origin-sensitive decoding regression pass.
* Invalid hyperlink protocol is `:`, not the empty string. Selected WPT results:
  anchor URLs **1338/1338**, document charset normalization **654/654**,
  single-byte iframe encoding **168/168**, unsupported labels **158/158**.
* Restricted ports are rejected before networking in Fetch/XHR and bb-net,
  including redirected requests. Override headers reject forbidden method list
  values without splitting commas inside quoted strings. Header values enforce
  ByteString conversion. New security tests cover these paths and prove blocked
  requests do not contact the embedder. Synchronous XHR network failures throw
  NetworkError without dispatching asynchronous completion events. The header
  list scanner has randomized Unicode/unbalanced-quote robustness coverage.
* Selected request/header WPT remains partial: forbidden overrides **270/271**
  and header-value normalization **124/125** (ServiceWorker harness failures);
  bad ports **249/252** (the remaining assertions require no-CORS opaque-response
  filtering, not port blocking). No variants are excluded to make these pass.
* Range-insertNode was rechecked with console diagnostics: a foreign-frame node
  is rejected with `TypeError: parameter 1 is not a Node`, before reference DOM
  construction. Cross-frame adoption needs shared ownership/identity handling,
  not a test-specific copy. This remains **0/1840** and is still a release gap.
* Formatting, workspace clippy, dependency checks, Windows clippy and the changed
  portable crates' macOS checks pass. Full macOS cross-build remains blocked by
  ring's C toolchain. Reftests **52/52** and workspace doctests pass; the fresh
  frame-layout-query headless PNG was inspected (green). Linux GUI smoke passes
  **12/12**. The first workspace attempt found that the old connection-refused
  test used restricted port 9; it now releases an ephemeral port and retains its
  transport-error assertion. HTTP integration **27/27** and port-security **2/2**
  pass. Those full workspace/final fixture-server reruns were stopped after a
  launcher defect was found (below); they have no final conformance totals.

### Fixture configuration correction (2026-11-29)

* The upstream fixture server requires its `Config` object, including attribute
  access. Passing a plain dictionary broke domain substitutions and error
  reporting, causing silent request timeouts. The launcher now preserves that
  object and supplies the HTTPS-public logical port used by common fixtures.
  Upstream sources and WPT expectations are unchanged.
* `wpt_fixture_server` passes **1/1**, exercising actual domain/port
  substitutions, Python redirects, response pipes, missing resources and error
  responses. It runs as a normal workspace integration test.
* The two full runs started with the faulty launcher were terminated rather
  than reported as passes. Corrected-server measurements are recorded below.
  CI for `27cb85e` was still in progress at this follow-up's check.

### State-preserving DOM moves (2026-11-29, partial conformance)

* ParentNode.moveBefore uses an atomic tree primitive, not remove/insert
  emulation. Iframe documents/globals, focus indication, control values and
  already-started scripts survive moves. Ranges, NodeIterators, mutation records,
  transient observers and slot assignment update. Shadow-host focus flags follow
  the new chain; asynchronous focus fixup checks the moved area.
* Custom elements capture/trace connectedMoveCallback and use it instead of the
  disconnected/connected fallback pair. Reactions run per element in tree order.
  ParentNode/ChildNode unscopable members have WebIDL descriptors.
* Option moving steps observe the final tree, preserving a selected option
  during same-select reordering. Inserting an already-selected option into a
  single-select deselects its siblings. Form ID lookup is tree-scoped, and moves
  reset parser-created form associations.
* Rust move regressions pass **9/9**; core move WPT **32/32**, custom-element move
  reactions **7/7**. The broader move WPT remains **111/187 subtests**, **24/65
  files**: style/layout/animation, dialog/popover, testdriver, disconnected
  fragment upgrades and other failures still block full conformance.
* Reftests pass **53/53**. The new focus-chain reftest rendered red with the
  pre-change binary and green with the changed binary; both PNGs were inspected.
  Formatting, workspace clippy, dependency checks, Windows clippy and portable
  macOS checks pass. The corrected-server full workspace run later failed WPT
  (see the completed measurements below); no full workspace pass is claimed.
  The full macOS cross-build still needs
  the Apple SDK/toolchain for ring.

### Fragment custom-element upgrades (2026-11-29)

* HTML fragment parsing now enqueues upgrades for defined custom elements in
  disconnected destinations too. innerHTML/outerHTML/insertAdjacentHTML,
  ShadowRoot.innerHTML, setHTMLUnsafe and Range.createContextualFragment keep
  those upgrades in an API reaction scope until DOM replacement is complete.
  Insertion does not enqueue an already-pending upgrade in an inner scope.
  Nested template contents remain inert.
* Fragment regressions pass **7/7**, including final parent/attribute/sibling
  visibility, customized built-ins, internals attachment, single construction,
  callback order and continued upgrades after a constructor throws. Four of the
  initial five regressions failed before the implementation change.
* Form-associated custom-element move WPT now passes **4/4**. Broader move WPT
  improves to **115/187 subtests**, **25/65 files**, but still fails. The complete
  selected custom-element group is **3562/4679**, **83/201 files**; DOM parsing is
  **359/2539**, **28/91 files**. Scoped registries, cross-frame ownership,
  stylesheet/streaming APIs and other reported failures remain unfinished.
* Formatting, workspace clippy, dependency checks, Windows clippy and changed
  portable macOS checks pass. Reftests **53/53**, engine scripts **31/31**, frame
  focus **18/18** and workspace doctests pass. The full workspace run started
  before these fragment changes and a complete fragment-state WPT run both
  later failed (measurements below); these selected results are not a workspace pass.

### Fetch modes and filtered responses (2026-11-29, partial)

* Request.mode is stored, validated and preserved by construction/cloning instead
  of returning a constant. no-cors restricts methods and stream bodies, and its
  Headers guard checks safelisted names/values, combined append lengths and
  privileged Range removal. same-origin rejects an initially foreign URL before
  transport and a foreign final response before exposure.
* Direct cross-origin no-cors responses are genuinely opaque: status 0, empty
  status text/URL/header list, null body, false redirected/bodyUsed; clones and
  body readers preserve that filtering. Basic responses hide Set-Cookie and
  Set-Cookie2, normalize header names and omit URL fragments. HEAD and null-body
  status responses have null bodies.
* **Still incomplete:** redirect processing is in the embedder and reports only
  the final URL. Intermediate redirect taint, pre-redirect origin enforcement,
  CORS checks/preflight, credential transport and request cache/redirect options
  need further implementation. This is not a general CORS security pass.
* New Fetch regressions pass **7/7**, previous request-security regressions **4/4**.
  Restricted-port WPT now passes **252/252**; no-cors Headers WPT is **81/82**
  (ServiceWorker is missing). Broader request/header/response selections still
  fail at **1172/1396**, **749/804**, **687/753** respectively.
* Formatting, workspace/Windows clippy, dependency checks and changed portable
  macOS checks pass. Engine scripts **31/31**, frame focus **18/18** and the DOM
  move/fragment regressions pass. The completed earlier full runs below do not
  include this Fetch change.

### Live Headers iteration and conversion (2026-11-29)

* Headers iterators and forEach recompute the sorted-and-combined header pairs
  after mutations, including separate Set-Cookie entries. Iterators have their
  own WebIDL prototype/brand and remain exhausted after completion; retained
  Headers objects are traced through their internal slots.
* HeadersInit honors a custom iterator on a Headers object, accepts iterable
  pairs, converts ByteString keys before reading record values, visits
  non-enumerable symbols without converting them, and rejects enumerable symbol
  keys. Conversion completes before Fetch's header syntax checks; conversion
  failures close the inner and outer iterators.
* New regressions pass **6/6**. The full selected header group improves from
  **749/804** to **788/804**, **36/52 files**. Remaining failures are **13**
  missing-ServiceWorker harnesses and **3** non-ASCII wire-header encoding
  assertions. Headers-basic is **69/70**, with its ServiceWorker harness missing.
* Formatting, workspace/Windows clippy, dependency checks and changed portable
  macOS checks pass; Fetch filtering/security regressions still pass. Full
  conformance and workspace success remain unestablished.

### HTTP field octets and completed full-run measurements (2026-11-29)

* HTTP/1 request serialization, HTTP/1 response parsing and HTTP/2 request/
  response/trailer handling preserve isomorphic field-value bytes instead of
  implicitly UTF-8 encoding or lossily decoding them. HPACK has an explicit
  byte-sequence encoder. Non-byte/injected request fields fail before opening a
  socket. Location field bytes are separately UTF-8 decoded before URL parsing.
* Byte-level regressions pass **4/4**, HTTP integration **27/27**, HTTP/2
  integration **9/9**, including independent-server request/response/trailer
  octet checks. The selected Headers WPT group now reaches **791/804**, **39/52
  files**; all **13** remaining failures are missing ServiceWorker harnesses.
  No variants were excluded.
* The full workspace run started at the atomic-move snapshot finished and
  **failed** WPT at **694976/709425 subtests**, **2986/5310 files**, leaving
  **14449 non-passing subtests**. No preceding Rust test binary failed; Cargo
  stopped at WPT and did not finish later tests/doctests.
* The separate full fragment-state WPT run also **failed** at **694927/709344**,
  **2986/5310 files** (**14417 non-passing**). It predates the Fetch/Headers and
  wire-byte follow-ups. Differing executed subtest totals are not evidence of a
  directly comparable improvement; neither run meets the release gate.
* Formatting, workspace/Windows clippy and dependency checks pass; portable
  macOS checks pass. The full macOS check was retried and still fails in ring
  without the Apple C toolchain/SDK. Reftests **53/53** and workspace doctests
  pass. Linux GUI smoke passes **12/12**; the freshly rendered move focus-chain
  PNG was inspected (green). The full workspace run through the wire-byte fix
  later failed at **695143/709425 subtests**, **3013/5310 files**, leaving
  **14282 non-passing subtests**. Cargo again stopped at WPT; this is not a
  workspace pass or a release-acceptance result.
* Next release blockers remain cross-frame DOM ownership/adoption and Range
  setup, ServiceWorker, CORS/credentials/redirect-chain enforcement, the other
  reported Web API failures, then the unfinished E2–M milestones. CI for the
  wire-byte commit `bb9f1cc` is running:
  https://github.com/NepuOverfl0w/BannedBrowser/actions/runs/46291872759.

### Attr-rooted live Ranges (2026-11-29)

* Live Ranges retain actual Attr identity as a separate zero-length root, not
  the owning element or an arena copy. Setters, root/offset checks, comparisons,
  cloning, stringification and empty content operations work with those roots.
  StaticRange still rejects Attr containers as required by DOM §5.4.
* Child-tree mutations do not rewrite Attr boundaries. Attribute attachment,
  value changes and same-host adoption preserve identity; newly returned
  fragments use the attribute's current owner document. Insertion errors and
  surroundContents extraction/replacement side effects follow algorithm order.
  Selection getters/extension/collapse handle a range changed to an Attr root.
* Targeted WPT passes **26/26** and Rust regressions **6/6**. The broader Range
  selection remains **40323/44214 subtests**, **41/69 files**, including
  **0/189** tentative geometry tests. Cross-frame adoption/Range-insertNode setup
  remains unresolved; no foreign nodes were copied to bypass that blocker.
* Formatting, workspace/Windows clippy, dependency checks and portable macOS
  checks pass. Engine scripts **31/31**, frame focus **18/18**, reftests **53/53**
  and move/fragment regressions pass. The full workspace run with the Attr
  changes later failed WPT at **695164/709425 subtests**, **3014/5310 files**,
  leaving **14261 non-passing subtests**; Cargo stopped at WPT.

### Slot-backed Fetch objects across realms (2026-11-29, partial)

* Headers, Request and Response brand checks accept genuine objects of another
  realm in the same VM. Their traced slots are read directly; realm-local DOM
  payload lookup is unchanged. Prototype impostors and Proxy wrappers still
  fail interface branding.
* Borrowed Body arrayBuffer/bytes methods allocate results in the receiver's
  relevant realm. Request/Response clones use that realm too. Stream bodies
  owned by the receiver are read/teed through its helpers, without silently
  treating an unreadable body as empty; consume promises keep the method realm.
* New realm regressions pass **6/6**, including iframe object methods, byte
  allocations, stream consumption/cloning and branding rejection. The two
  pinned response ArrayBuffer/bytes realm WPT files each pass **1/1**. The broader
  response selection is still failing at **689/753**, **62/100 files**.
* This does not resolve foreign DOM arenas/adoption, detached-realm lifetime,
  cross-realm AbortSignal listeners, or arbitrary third-realm stream ownership.
  Those remain gaps rather than being hidden by a global host-data relaxation.
* Formatting, workspace/Windows clippy and portable macOS checks pass. Engine
  scripts **31/31**, Headers and Fetch filtering regressions pass. No new full
  workspace pass is claimed.

### UTF-8-only Fetch body decoding (2026-11-29)

* Body.text/json and XHR's JSON response use UTF-8 decoding without UTF-16 BOM
  sniffing. Exactly one leading UTF-8 BOM is stripped; interior BOMs are kept
  and MIME charset labels do not change Fetch Body decoding.
* XHR text retains its separate BOM behavior. Its final MIME/override charset
  selection is still incomplete and explicitly tracked in the implementation.
* New decoding regressions pass **4/4**, including streamed bodies and XHR JSON;
  previous encoding regressions **11/11** and Fetch realm regressions **6/6**
  pass. Pinned response JSON WPT passes **4/4**. The broader response group
  improves to **691/753**, **64/100 files**, but still fails.
* Formatting, workspace/Windows clippy, dependency checks, portable macOS checks,
  reftests **53/53** and workspace doctests pass. The full workspace rerun with
  the realm/UTF-8 changes failed WPT at **695169/709425**, **3018/5310 files**,
  leaving **14256 non-passing subtests**; no overall pass is claimed.
  CI for the preceding Fetch-realm commit was still running at the last check.

### Shared Response initialization (2026-11-29)

* Response construction and Response.json share Fetch's initialization algorithm:
  status range/reason-phrase checks, response header guards, null-body status
  checks (including streams), and a default Content-Type only when absent.
  Response.json preserves supplied statusText and Content-Type.
* ResponseInit members convert in WebIDL dictionary order before initialization
  and JSON serialization. HeadersInit conversion is separate from header syntax
  validation, so observable getters/errors run in the proper phase.
* New regressions pass **6/6**, including invalid reason phrases/non-byte status
  text, null-body statuses and dictionary/serialization ordering. The broader
  response WPT group improves to **712/753**, **70/100 files**, but still fails.
  ServiceWorker, multipart parsing and poisoned-then stream reading remain gaps.
* Formatting, workspace clippy, Headers, Fetch filtering and realm regressions
  pass. No full workspace/conformance pass is claimed for this change.

### Internal stream byte completion (2026-11-29)

* Fetch's internal fully-read byte completion uses ECMA-262 FulfillPromise
  directly, not a JavaScript resolving function which reads `then` from the
  internal Uint8Array. The capability stays in the streams implementation's
  closure, never on the public global. Ordinary JavaScript promise resolution
  and thenable assimilation are unchanged.
* New regressions pass **3/3**: poisoned prototype getters are not read for
  internal byte results (including a foreign receiver), while author promises
  still assimilate inherited thenables. Pinned poisoned-then response WPT is
  **18/19**; only its ServiceWorker harness is missing.
* Broader response WPT reaches **724/753**, **73/100 files**, and still fails.
  The `streams/` filter (also selecting encoding streams) is **4530/4784**,
  **223/341 files**, still failing. Multipart and ServiceWorker gaps remain;
  neither selected run is a conformance pass.
* Formatting, workspace/Windows clippy, dependency checks and portable macOS
  checks pass. Engine scripts **31/31**, frame focus **18/18**, reftests **53/53**
  and workspace doctests pass. The full workspace run including response
  initialization/internal stream completion failed WPT at **695201/709425**,
  **3027/5310 files**, leaving **14224 non-passing subtests**.

### Multipart framing and form byte decoding (2026-11-29)

* Multipart parsing recognizes complete delimiter lines, transport padding,
  preambles and epilogues; rejects malformed closing suffixes and incomplete
  parts; and keeps delimiter-prefix bytes in field/file content. Quoted
  parameters handle embedded semicolons and quoted-pair escapes.
* Multipart field values retain UTF-8 BOMs. URL-encoded form parsing now splits
  and percent-decodes bytes before UTF-8 decoding, retaining BOMs and allowing
  percent escapes and raw bytes to form the same multibyte sequence.
* New integration regressions pass **4/4**, multipart unit/robustness tests
  **3/3**, and URL byte-decoding regression passes. Pinned multipart response
  WPT passes **14/14**; broader response WPT is **728/753**, **75/100 files**.
  The remaining response failures are ServiceWorker harnesses and three
  empty-FormData text expectations conflicting with the pinned multipart
  serialization test. Both upstream tests remain unmodified; valid closing
  delimiter serialization is retained, not special-cased.
* XHR FormData WPT remains **118/121**, **24/27 files**. Formatting, workspace/
  Windows clippy, dependency checks, portable macOS checks, URL suites and
  reftests **53/53** pass. The preceding full workspace run failed as recorded
  above; there is no full conformance pass or release.

### Blob/File conversion and UTF-8 decoding (2026-11-29)

* Blob.text uses UTF-8-only decoding, ignoring UTF-16 BOMs and charset labels;
  FileReader retains its distinct BOM/legacy encoding behavior.
* Blob/File sequence conversion converts each string before pulling the next
  item, closes iterators on element-conversion errors, and runs before later
  arguments. Buffer bytes copy after option conversion and do not remain shared.
  Foreign Blob bytes are read from object-owned traced slots, not host-local IDs.
* Blob.slice applies [Clamp] ties-to-even rounding; File.lastModified uses signed
  64-bit modulo conversion, not a saturating cast. File requires a sequence even
  when its first argument is explicitly undefined.
* New encoding regressions pass **3/3**, conversion regressions **7/7**. Pinned
  Blob text WPT passes **32/32**. Broader File API WPT improves from **1326/1586**,
  **67/113 files**, to **1350/1586**, **73/113 files**, and still fails.
  FileReaderSync, Blob.textStream, DataTransfer, detached-realm lifetime and
  blob-URL navigation/partitioning remain gaps.
* Formatting, workspace/Windows clippy, dependency checks, portable macOS checks,
  previous Fetch/Headers/form regressions and workspace doctests pass. The full
  workspace measurement above predates multipart/Blob changes; no current full
  pass or release is claimed.

### Synchronous worker file reads (2026-11-29)

* FileReaderSync is exposed only in dedicated/shared workers, not Window. Its
  four synchronous read operations use actual Blob bytes and FileReader's
  shared package-data algorithm (binary strings, ArrayBuffers, data URLs and
  BOM/label/MIME-aware text).
* Receiver/argument branding rejects proxies and prototype impostors; encoding
  conversion occurs only after validating the Blob. Result buffers are distinct
  copies and methods have WebIDL descriptors.
* New regressions pass **4/4**, pinned worker WPT **10/10**. Formatting,
  workspace/Windows clippy, portable macOS checks, dependency checks, reftests
  **53/53** and workspace doctests pass. The full workspace run with multipart,
  Blob conversion and synchronous reader changes failed WPT at **695275/709434**,
  **3038/5310 files**, leaving **14159 non-passing subtests**.
  File API as a whole and milestone E remain unfinished.

### Incremental Blob text streams (2026-11-29)

* Blob.textStream returns a fresh default ReadableStream of UTF-8 strings.
  Decoding runs on pull, retains partial multibyte sequences, strips only the
  leading UTF-8 BOM, flushes trailing malformed input and respects cancellation
  and backpressure. It ignores MIME charset labels.
* Private stream operations/native decoder state avoid calling author-replaced
  Blob.stream, stream/decoder constructors or pipeThrough methods. Managed
  callback/state references are GC-traced; native state owns no managed values.
* New regressions pass **4/4**. Pinned textStream WPT is **24/25**, **3/4 files**;
  only the missing ServiceWorker harness fails. Broader File API WPT is
  **1422/1595**, **77/113 files**, still failing. The denominator grew because
  the formerly missing FileReaderSync harness now executes its ten tests.
* Formatting, workspace/Windows clippy, portable macOS checks and dependency
  checks pass; engine scripts **31/31**, frame focus **18/18**, reftests **53/53**
  and prior poisoned-then/encoding regressions pass. The completed full workspace
  snapshot predates textStream; no full pass is claimed.

### Resolved Blob URL lifetimes (2026-11-29)

* Request construction and XHR.open retain the parsed URL's Blob in traced
  object slots. Request copies/clones retain it too, including foreign-realm
  copies. Fetch captures its scheme response before returning, then completes
  asynchronously; later revocation does not invalidate an already-resolved URL.
* Fragment-bearing fetches resolve the registered entry, but fragment/query/path
  variations cannot revoke it. New parses after revocation still fail.
* New regressions pass **6/6**, with explicit GC between request setup and task
  completion. Pinned Blob URL Fetch/XHR WPT passes **60/60**, **4/4 files**.
  Broader File API WPT improves to **1434/1595**, **81/113 files**, still failing.
* The URL store is still host-local: same-origin cross-global lookup/revocation,
  worker/frame lifetime and partitioning/navigation gaps remain. This fixes
  resolved entries, not the entire Blob URL storage/lifecycle model.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  Fetch/realm/file regressions, engine scripts **31/31**, frame focus **18/18**,
  reftests **53/53** and workspace doctests pass. The completed full workspace
  snapshot predates textStream and this change; no release is ready.

### Multipart filename preservation (2026-11-29)

* Multipart serialization normalizes entry names/string values to CRLF, but
  escapes File.name's original CR and LF without expanding them. File payload
  bytes are unchanged; both native forms and Fetch FormData share this encoder.
* A new DOM regression passes; DOM unit tests **15/15**, prior form/Blob URL
  regressions, formatting, workspace/Windows clippy, portable macOS checks,
  dependency checks and reftests **53/53** pass. File API file WPT improves to
  **250/314**, **15/22 files**, still failing primarily on DataTransfer-dependent
  upload cases. No tests or expected results were changed.

### Indexed DOM iteration and select properties (2026-11-29)

* NamedNodeMap and HTMLSelectElement have WebIDL's implicit Array values
  iterator. Select indexed/named properties read actual live options; indexed
  assignment/definition replaces, pads or removes options through DOM algorithms.
  Indexed keys/descriptors follow the live list. Cycles are checked before padding.
* Generating over 100,000 padding options in one assignment is bounded by a
  QuotaExceededError resource ceiling. Select.length's setter and a distinct
  HTMLOptionsCollection remain incomplete; this is not complete select conformance.
* New regressions pass **7/7**. Pinned Blob DOM-constructor WPT passes **4/4**.
  Broader File API WPT reaches **1442/1595**, **84/113 files**, still failing;
  the Blob subgroup is **628/630**, with both remaining ServiceWorker harnesses
  missing. Constraint WPT is **914/921**, **24/29 files**, still failing.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  engine scripts **31/31**, frame focus **18/18**, reftests **53/53** and
  workspace doctests pass. The full snapshot above predates the later file,
  URL-lifetime, filename and indexed-property changes; release remains blocked.

### Step precision and unnamed radios (2026-11-29)

* Step mismatch tests decimal divisibility at a shared scale, using finite
  numbers' shortest decimal representations rather than a huge rounded quotient.
  Tiny steps no longer hide mismatches; decimal bases such as 0.1 avoid binary
  subtraction noise. Non-finite step attributes use the default step.
* Required radio-group validation applies only to non-empty names; unnamed
  radios do not accidentally become singleton required groups.
* New numeric/DOM regressions and randomized finite-number robustness tests pass;
  DOM units **19/19**. Constraint WPT improves to **916/921**, **26/29 files**,
  still failing on input-driver facilities and expensive pattern matching.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks
  and reftests **53/53** pass. The preceding indexed/file snapshot passed Linux
  GUI smoke **12/12**. Its full workspace run failed WPT at **695329/709434**,
  **3041/5310 files**, leaving **14105 non-passing subtests**, and predates this
  change.

### Regular-pattern acceptance and visual validation regression (2026-11-29)

* Boolean regex matching memoizes equivalent instruction/input/register/flag
  states when captures cannot affect acceptance. Nested regular repetitions
  no longer enumerate exponentially many equivalent partitions. Capture-producing
  matching is unchanged; lookarounds/backreferences retain the ordinary matcher.
* Cache memory and the existing work budget stay bounded. Hitting a limit never
  fabricates acceptance/rejection. Patterns using the ordinary fallback can
  still exceed the budget; that remaining HTML pattern-validation gap is explicit.
* Regex tests pass **5/5**, including randomized agreement with capture matching
  and the unchanged catastrophic-backtracking termination test. A new Web API
  regression verifies both valid and invalid nested-pattern inputs. Pinned
  infinite-backtracking WPT passes **1/1**; broader constraints reach **917/921**,
  **27/29 files**, still failing on input-driver/execCommand facilities.
* Added a real rendering regression for tiny-step and unnamed-radio :valid/
  :invalid styling. Inspected the old executable's red PNG, rebuilt, and inspected
  its green PNG; reftests pass **54/54**.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  engine scripts **31/31**, frame focus **18/18** and workspace doctests pass.
  The full bb-js suite passes, including test262 parse/execution and robustness.
  The latest completed workspace snapshot above predates these constraint/
  pattern changes. No full workspace pass or release is claimed.

### Large-year validation parser safety (2026-11-29)

* Date/month/week/local-date-time numeric conversion widens before civil-date,
  month-offset and millisecond arithmetic. Valid years fitting the parser's i64
  representation cannot overflow these calculations or panic. Larger year
  strings still fail numeric conversion; arbitrary-precision years are not claimed.
* New extreme-year/calendar regressions and randomized date-string/year tests
  pass; DOM units **21/21**. Constraint WPT remains **917/921**, **27/29 files**.
  Formatting, workspace/Windows clippy, portable macOS checks, dependency checks
  and reftests **54/54** pass. The completed full snapshot above predates this
  safety fix; milestone E and release acceptance remain unfinished.

### Logical fixture ports (2026-11-29)

* The upstream fixture bridge restores logical default ports 80/443 in the
  request URL used by upstream substitutions; browser URL serialization had
  omitted them, making location[port] resolve to None and return HTTP 500.
  Explicit alternate ports are preserved and malformed logical URLs return 400.
* Extended bridge regressions fail before the fix and pass afterward for HTTP/
  HTTPS default and alternate ports, while Python/pipe/error checks still pass.
  Both affected pinned File API documents now serve unmodified with HTTP 200.
  Unicode-origin WPT passes; multi-global origin serialization now reaches the
  actual unfinished document.domain/access-control implementation.
* File API WPT is **1443/1595**, **85/113 files**, still failing. Formatting,
  workspace/Windows clippy, portable macOS checks, dependency checks and reftests
  **54/54** pass. Linux GUI smoke for the preceding form-validation snapshot
  passes **12/12**. The follow-up full workspace run failed WPT at
  **695344/709434**, **3051/5310 files**, leaving **14090 non-passing subtests**.
  It started before the launcher fix but loaded the updated launcher at WPT
  startup (File API URL **75/95**); its native snapshot includes the preceding
  form-validation changes. No full pass or release is claimed.

### Fetch/XHR cookie credentials across redirects (2026-11-29)

* Request.credentials validates and persists omit/same-origin/include through
  construction, cloning and cross-realm access. Fetch passes it through buffered
  and streamed uploads; XHR.withCredentials selects include rather than the
  default same-origin policy.
* Embedder transport carries the initiating origin into bb-net. Cookie sending/
  storage is decided at every redirect hop. Omit removes carried Cookie headers;
  same-origin becomes permanently tainted after leaving the initiating origin,
  even if redirected back. Include preserves ordinary cross-origin cookie policy.
* Worker script transport retains its initiating origin. Module worker options'
  credentials selection, RequestInit's full dictionary conversion ordering,
  authentication caches/client certificates, CORS/preflight and broader redirect/
  response taint enforcement remain unfinished; this is cookie credential plumbing.
  The WPT fixture bridge still deliberately does not supply real credential/TLS
  acceptance testing; actual transport is tested independently.
* New Web API regressions pass **5/5**; a real page/HTTP-server test passes through
  the engine embedder. HTTP integration passes **31/31** (four new credential
  tests), HTTP/2 **9/9**. Selected Request WPT is **1177/1396**, **37/97 files**,
  still failing. Existing Fetch/realm/Blob URL regressions pass.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  engine scripts **31/31**, frame focus **18/18**, reftests **54/54** and workspace
  doctests pass. No current full workspace or release pass is claimed.
* Origin-serialization investigation: document.domain relaxation cannot safely
  be added while same-origin cross-frame references are raw Window objects.
  Dynamic WindowProxy access checks/identity and origin-domain/PSL checks must
  land together; cached references must not bypass a later origin-domain change.

### Reject disallowed redirect targets before transport (2026-11-29)

* Explicit same-origin Fetch requests carry an allowed origin to bb-net, which
  checks every hop before transport/cache access. Buffered/streamed requests
  preserve it through the embedder. A cross-origin redirect is rejected before
  its response can send/store cookies, not merely filtered after completion.
* HTTP redirects cannot switch into file/data/about/FTP or other non-HTTP(S)
  schemes. Initial data URLs retain Fetch's exemption; initial data/file/about
  loads still pass their existing native tests.
* Added real HTTP regressions for initial/cross-redirect origin blocking,
  allowed same-origin redirects, data URL exceptions and non-HTTP scheme targets.
  HTTP integration passes **34/34**, HTTP/2 **9/9**. Web API credential/mode
  regressions pass **6/6**. The real engine HTTP/HTTPS regression verifies that a
  rejected redirect cannot set a cross-origin SameSite=None/Secure cookie.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  fixture transport, prior Fetch/realm tests, engine scripts **31/31**, frame
  focus **18/18** and reftests **54/54** pass. Linux GUI smoke for the preceding
  credentials snapshot passed **12/12**. Its completed full workspace run failed
  WPT at **695349/709434**, **3047/5310 files**, leaving **14085 non-passing
  subtests**, and predates this follow-up. Five additional harness timeouts
  (four static-NodeList tampering files and an encoding iframe file) explain
  the lower fully-passing-file total despite more passing assertions; they
  remain failures and are being investigated, not ignored.

### Request redirect modes and opaque-redirect filtering (2026-11-29)

* Request.redirect validates/persists follow/error/manual through copies, clones
  and foreign-realm access. Buffered/streamed Fetch requests pass it to transport;
  the engine stops automatic following for error/manual.
* Error mode rejects redirect statuses with TypeError. Manual mode returns a
  genuine opaque-redirect filtered response: zero status, empty status text/
  headers, null body and immutable headers, retaining the request URL. Cloning/
  empty body consumption preserves filtering and does not expose internal bytes.
* New Web API regressions pass **5/5**. The real engine HTTP/HTTPS regression
  verifies that manual/error modes never contact a cookie-setting redirect
  destination. Existing credential/mode/realm regressions pass. Request WPT
  reaches **1182/1396**, **37/97 files**, still failing.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  engine scripts **31/31**, frame focus **18/18**, reftests **54/54** and workspace
  doctests pass. Linux GUI smoke for the preceding redirect-origin snapshot
  passed **12/12**; that full workspace run remains pending. CORS/preflight,
  cache/referrer options, intermediate response taint and ServiceWorker remain
  gaps; this is not complete Fetch support or release acceptance.

### Static NodeList access without snapshot copies (2026-11-29)

* Static NodeList length, indexed properties and item() read the stored snapshot
  directly rather than cloning it for every lookup. Ordinary own/prototype
  properties still resolve normally, including replaced length getters. Live
  lists still recompute their contents; adoption still remaps snapshot members.
* All six pinned NodeList length-getter-tampering files pass **6/6 subtests,
  6/6 files**, including harness status, with unchanged fixtures/timeouts. The
  isolated pre-fix test passed its assertion but timed out after 66 seconds.
  Four new native regressions cover GC/wrapper identity, overridden length/
  iteration, live tree updates and same-host document adoption; **4/4** pass.
* Collection WPT remains **59/60**, **11/12 files**: assigning an own property on
  an object whose prototype is an HTMLCollection incorrectly exposes the
  inherited named element. This failure is retained, not excluded.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  indexed iteration **7/7**, engine scripts **31/31**, frame focus **18/18**,
  reftests **54/54** and workspace doctests pass.
* The preceding redirect-origin workspace run completed and failed WPT at
  **695349/709434**, **3046/5310 files**, leaving **14085 non-passing subtests**.
  It predates redirect modes and this optimization. No full pass or release
  acceptance is claimed.

### Legacy collection assignment uses the correct descriptor (2026-11-29)

* WebIDL legacy [[Set]] now ignores virtual named properties when resolving
  inherited assignments. An ordinary object with an HTMLCollection,
  NamedNodeMap, Storage or DOMStringMap prototype can create its own named
  property without modifying the underlying collection.
* The VM has a separate host descriptor hook for assignment; ordinary reads
  still expose supported names. Indexed restrictions, stored own descriptors,
  inherited setters, owning-realm dispatch and cross-origin Window security
  checks remain active. Non-legacy exotics retain their existing descriptors.
* Collection WPT now passes **60/60 subtests**, **12/12 files**. Six native
  regressions pass, including foreign collections and direct/inherited
  cross-origin assignments. The relevant new regressions and pinned WPT failed
  before the fix. No fixture, expectation or timeout was changed.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  indexed iteration **7/7**, NodeList access **4/4**, frame lifecycle **2/2**,
  Fetch security **4/4**, engine scripts **31/31**, frame focus **18/18**,
  reftests **54/54** and workspace doctests pass. Linux GUI smoke for the prior
  NodeList snapshot passes **12/12**. A fresh full workspace run is pending;
  milestone E and release acceptance remain blocked.

### Worker script credentials and entry-origin restrictions (2026-11-29)

* Dedicated/shared module workers pass WorkerOptions.credentials to entry
  requests and static/dynamic module imports. Both constructors validate the
  credentials enum before reading name/type; classic workers validate but ignore
  that option, retaining same-origin credentials for entry/importScripts.
* Worker entry requests now restrict every transport hop to the creator's
  origin, including inherited about:blank origins. A defensive final-origin
  check also prevents executing a disallowed response from an embedder that
  did not enforce the transport policy. Imports do not inherit this entry-only
  restriction; full module CORS enforcement remains unfinished.
* Six native regressions pass for both worker kinds, all three credential
  modes, static/dynamic imports, invalid options, inherited origins and rejected
  final entry origins. The real engine HTTP/HTTPS regression exercises twelve
  worker/credential combinations and four blocked entry redirects. Server-side
  script responses expose the Cookie header actually received; omitted module
  requests send no cookie, and blocked redirects cannot set destination cookies.
* Constructor WPT remains **140/145**, **31/34 files** (SharedWorker **38/38**,
  Worker **102/107**). Outstanding failures include worker error filenames,
  offline/online handlers, EventSource and WebSocket; no cases were excluded.
* Formatting, workspace/Windows clippy, portable macOS checks, dependencies,
  HTTP **34/34**, HTTP/2 **9/9**, engine scripts **31/31**, frame focus **18/18**,
  reftests **54/54**, doctests and previous Fetch/realm/Blob regressions pass.
  The full bb-js suite, including agreed test262 parse/execution and robustness,
  passed after the legacy-assignment VM change. The pending workspace snapshot
  predates these worker changes, so no new full pass is claimed.
* Script MIME checking, final redirect URL/base propagation, data-worker origin
  handling, CSP/integrity and complete SharedWorker options/lifetimes remain
  gaps. Credential propagation alone is not full worker security/conformance.

### Worker and reflected Window event handlers (2026-11-29)

* Dedicated/shared workers expose common WorkerGlobalScope handlers for
  languagechange, offline/online and promise-rejection events through the real
  listener mechanism. Assigning, replacing and clearing handlers affects dispatch.
* Handler registration removes one "on" prefix, not repeated prefixes, fixing
  ononline listening for "line" rather than "online". Body/frameset now expose
  WindowEventHandlers through their Window, including parsed handler attributes.
* Four native regressions pass across worker/window/body/frameset scopes.
  Constructor WPT reaches **142/145**, **32/34 files**: Worker **104/107** and
  SharedWorker **38/38**. Error-source propagation, EventSource and WebSocket
  still fail; handlers do not imply OS online-status monitoring is implemented.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  engine transport/scripts/focus, previous collection/security tests, reftests
  **54/54** and workspace doctests pass.
* The completed workspace snapshot containing redirect modes, optimized
  NodeLists and legacy assignment (before worker credential/handler follow-ups)
  failed WPT at **695355/709434**, **3053/5310 files**, leaving **14079 non-passing
  subtests**. All static-NodeList tampering files pass in this full run too.
  No full workspace pass or release acceptance is claimed.

### Request cache modes reach the real HTTP cache (2026-11-29)

* Request.cache validates and persists all six modes through construction,
  copies/clones and foreign-realm getters. only-if-cached requires same-origin
  mode, including inherited cache state; buffered and streamed Fetch requests
  pass their cache policy to the engine transport.
* bb-net implements cache-only hits for fresh/stale GET/HEAD entries, errors
  without networking on misses/disabled caches/Vary mismatches, and cannot fall
  back to the network after a cached redirect. Stored GETs satisfy HEAD without
  exposing or discarding representation bytes, including 304 revalidation.
* no-store/reload/no-cache supply Fetch's intermediary-cache request directives
  without overwriting author-supplied fields. Existing read/write/revalidation/
  force-cache policies are selected by the script's requested mode.
* Five Web API regressions and a real page/HTTP-cache integration pass. The page
  test verifies actual server hit counts, no-store preserving an older entry,
  reload updating it, revalidation and cache-only rejection without a request.
  Six new network regressions pass: HTTP integration **40/40**, HTTP/2 **9/9**;
  the complete bb-net suite also passes.
* Request WPT reaches **1198/1396**, **37/97 files**, still failing. Its physical
  fixture bridge does not yet forward cache policy into a logically partitioned
  client/cache, so cache transport assertions still fail there. This bridge
  limitation is not a conformance exemption; the separate engine/native tests
  prove real behavior, not a WPT cache pass.
* Formatting, workspace/Windows clippy, portable macOS checks, dependencies,
  fixture transport, previous Fetch/realm/worker/Blob regressions, engine scripts
  **31/31**, frame focus **18/18**, reftests **54/54** and workspace doctests pass.
  Linux GUI smoke for the preceding worker-policy/handler snapshot passed
  **12/12**; its full workspace run predates this cache change and remains
  pending. RequestInit dictionary conversion ordering, cache validation details,
  CORS/preflight and referrer policy remain gaps; no release pass is claimed.

### Request method conversion and inherited-body validation (2026-11-29)

* RequestInit.method converts primitive values instead of silently retaining
  GET. Undefined alone means absent; invalid converted tokens still throw.
* GET/HEAD reject inherited input bodies, including when init.body is null.
  Validation failure leaves the original byte/stream body unconsumed/unlocked.
  Four new native regressions pass, along with existing cache/credential/
  redirect/Blob URL regressions and engine transport/script/focus checks.
* Pinned disturbed-request WPT now reaches its later successful-construction
  bodyUsed assertion rather than failing to reject GET-with-body. It still
  fails: a copied Request must proxy its input stream, not merely reuse it or
  flip a bodyUsed flag. Full RequestInit conversion order remains unfinished.
* Formatting, workspace/Windows clippy, portable macOS checks, dependencies,
  reftests **54/54** and doctests pass. The completed worker-policy/handler
  workspace snapshot (before cache/method changes) failed WPT at
  **695360/709434**, **3056/5310 files**, leaving **14074 non-passing subtests**.
  Cache-snapshot Linux GUI smoke passed **12/12**; its workspace run is pending.
  No full pass or release acceptance is claimed.

### Request bodies use real stream proxies across live realms (2026-11-29)

* Successful construction from a Request creates a new body stream through a
  private identity transform, locking/disturbing the original stream without
  replacing its identity. Backpressure bounds prefetch; chunks, errors and
  cancellation traverse private reader capabilities, including pending reads.
  A replacement body does not consume the input, and unusable inputs reject.
* ReadableStream branding checks actual private slots, not prototype inheritance.
  Host helpers find the owning live realm's slots, allowing a third realm's
  stream to proxy into the Request constructor's realm. Byte-backed bodies keep
  their non-null source classification when exposed/proxied; they do not become
  forbidden no-cors streaming uploads merely because their stream was read.
* Nine native regressions pass for source identity/actual bytes, replacement,
  backpressure, cancellation during pending reads, errors, three realms, GC,
  patched public stream APIs/impostors and byte-source no-cors copying.
  The real engine/server test receives the bytes after multiple no-cors Request
  copies and verifies the source requests really become disturbed.
* Disturbed-request WPT passes all **27/27** assertions in window/dedicated/
  shared-worker scopes; its ServiceWorker harness still fails (**27/28** overall,
  **3/4 files**). Request WPT reaches **1204/1396**, **40/97 files**, still failing.
  Streams/encoding-stream selections remain **4530/4784**, **223/341 files**;
  no new failure messages versus the preceding completed snapshot.
* Formatting, workspace/Windows clippy, portable macOS checks, dependencies,
  previous Fetch/realm/Blob/poisoned-then regressions, engine transport/scripts/
  focus, reftests **54/54** and doctests pass. Detached-realm lifetime, transferable
  streams, complete RequestInit conversion ordering, CORS and ServiceWorker
  remain gaps; this is not full Fetch/Streams conformance.
* The completed cache workspace snapshot (before method/body follow-ups) failed
  WPT at **695377/709434**, **3056/5310 files**, leaving **14057 non-passing
  subtests**. Its Linux GUI smoke passed **12/12**. No current full workspace or
  release pass is claimed.
* Completed CI on `1c94aea` fails the strict WPT gate on all three platforms:
  Linux **695360/709434**, **3056/5310 files**; macOS **695355/709434**,
  **3054/5310 files**; Windows **695173/709233**, **3053/5310 files**. The Windows
  denominator difference remains to investigate, not an accepted exclusion.
  Packaging/release jobs were skipped. That snapshot predates cache/method/body
  fixes; current CI and a fresh full workspace/GUI snapshot are running.

### Fetch referrer policy is enforced on transport hops (2026-11-29)

* Request.referrer/referrerPolicy validate, normalize and persist through
  copies/clones and foreign access. Buffered/streamed Fetch and XHR convey
  referrer state to transport; client referrers use the document URL, with
  srcdoc resolving through its containing document and opaque origins suppressed.
* bb-net sanitizes username/password/fragments, reduces overlong URLs, and
  implements the eight policy states with same-origin and potentially-trustworthy
  downgrade checks. Redirect Referrer-Policy headers select their last recognized
  token; stripped paths or suppressed referrers cannot be restored later.
* Four algorithm/robustness tests and five Web API regressions pass. The real
  page/HTTP/HTTPS test performs 23 checks for policies, header sanitization,
  implicit/explicit/empty referrers, clones, redirects and streamed uploads.
  HTTP integration passes **44/44**, HTTP/2 **9/9**, and the full bb-net suite passes.
* Request WPT reaches **1219/1396**, **40/97 files**, still failing. Seven
  referrer serialization assertions now expose the harness's use of logical
  primary port 80: pinned tests construct expected URLs containing :80 while
  standard URL serialization removes it. The browser must not retain default
  ports to satisfy those expectations; fixture origin/config alignment remains
  to fix without modifying upstream tests.
* Formatting, workspace/Windows clippy, portable macOS checks, dependencies,
  existing Fetch/body/realm/worker/fixture regressions, engine scripts **31/31**,
  frame focus **18/18**, reftests **54/54** and doctests pass. The completed
  preceding request-body-proxy workspace run failed WPT at **695382/709434**,
  **3059/5310 files**, leaving **14052 non-passing subtests**; its Linux GUI
  smoke passed **12/12**. No current full conformance pass is claimed.
* Document/meta/CSP policy-container delivery, frame/worker script referrers,
  complete RequestInit dictionary conversion (including reset semantics for
  still-unimplemented members), integrity and CORS/preflight remain gaps.
  Explicit referrer transport policy is not full Fetch/security conformance.

### WPT primary origins match configured non-default ports (2026-11-29)

* Test page origins and wptserve now agree on HTTP 8000/HTTPS 8443, with alternate
  ports 8001/8444. Pinned fixtures concatenate their configured primary ports
  into expected URLs; using default 80/443 made correct browser serialization
  look wrong. No browser URL behavior or pinned fixture/expectation was changed.
* The fixture regression checks primary configuration against serialized origins
  and retains default 80/443 plus primary/alternate location-port substitution
  coverage. Request WPT reaches **1222/1396**, **40/97 files**. All seven previous
  referrer serialization failures are gone; four of those tests now reach later
  unimplemented integrity assertions rather than becoming full file passes.
* File API URL WPT remains **75/95**, **7/15 files**, with no changed failure
  messages. Single-byte iframe encoding passes **168/168**, **1/1 files**.
  Formatting, workspace/Windows clippy, portable macOS checks, fixture transport
  and dependency checks pass.
* That full workspace snapshot completed and failed WPT at **695432/709434**,
  **3062/5310 files**, leaving **14002 non-passing subtests**. Cargo stopped at
  WPT; this is not a workspace pass. Linux GUI smoke passed **12/12**.
* Completed CI `46314191111` (`4a0e4d0`) also fails WPT on every platform:
  Linux **695432/709434**, **3062/5310 files**; macOS **695428/709434**,
  **3060/5310 files**; Windows **695434/709434**, **3062/5310 files**.
  The latest Windows denominator matches Linux/macOS; the older smaller
  denominator's cause is not established. CI `46313892031` (`5a28658`) likewise
  failed on all platforms (Linux/Windows **695397/709434**, macOS
  **695392/709434**). All failures remain blocking; no release was created.

### Fetch integrity verifies actual response bytes (2026-11-29)

* Request.integrity converts and persists through copies/clones, foreign-realm
  getters, streamed uploads and resolved Blob URLs. Fetch verifies fully read
  internal decoded bytes before exposing a response; mismatches reject with
  TypeError. Nonempty integrity rejects opaque/opaque-redirect responses.
* First-party bb-crypto implements SHA-256/384/512 from FIPS 180-4, without
  dependencies or unsafe code. Four tests pass: standard known answers,
  million-byte vectors, independently generated padding-boundary corpus and
  randomized binary-input robustness. SRI uses the strongest understood algorithm,
  accepts alternatives at that strength, base64url/unpadded digests and ignored
  options, and does not fall back to a matching weaker digest.
* Eight Web API regressions and three SRI algorithm/robustness tests pass.
  A real page/HTTP/HTTPS test passes 17 checks including gzip-decoded bytes,
  cached responses, redirects, streamed uploads and pre-exposure rejection.
  Pinned integrity WPT passes **54/54**, **3/3 files** in window/dedicated/shared
  workers. Request WPT improves to **1227/1396**, **43/97 files**, still failing.
* The entire Fetch basic directory is now discovered, not only integrity tests.
  Its initial snapshot failed **884/1176**, **44/121 files**, including fixture
  panics on malformed chunk framing and bytes after bodyless responses.
  The runner now propagates transport errors through Fetch/script/document
  loading rather than panicking. Actual post-header streaming error delivery
  remains unimplemented: error-after-response WPT fails **0/7**, **0/4 files**.
* HTTP/1 bodyless responses retire their connections rather than risk late
  illegal bytes becoming another response. A raw TCP regression returns forged
  bytes without the fix, and passes with it for HEAD/204/304. This deliberately
  trades connection reuse on those responses for isolation; ordinary GET reuse
  still passes. Null-body WPT now passes all **33/33** supported-scope assertions
  (**33/34**, **3/4 files** overall; missing ServiceWorker remains a failure).
* Workspace clippy, Windows clippy, portable macOS checks, formatting,
  dependency checks, prior Fetch/realm/body/Blob regressions, engine scripts
  **31/31**, frame focus **18/18**, reftests **54/54** and doctests pass on the
  integrity snapshot. Complete bb-net, HTTP integration **44/44**, HTTP/2 **9/9**,
  fixture transport and real engine network checks pass after bodyless isolation.
  The refreshed basic-directory run fails **895/1187**, **45/121 files**, without
  fixture panics; the increased denominator reflects tests now reaching results.
  The expanded full workspace snapshot (before the last transport fixes) failed
  WPT at **696332/710620**, **3110/5431 files**, leaving **14288 non-passing
  subtests**, including an error-after-response fixture panic. The denominator
  now includes the whole Fetch basic directory; no current full pass is claimed.
  Document/meta/CSP
  policy containers, full RequestInit conversion, CORS/preflight, script/module
  integrity and streaming network bodies remain release gaps.

### Network field validation and Fetch Accept defaults (2026-11-29)

* HTTP/1 response fields and chunked trailers reject NUL/CR/LF, malformed names
  and orphan continuation lines before exposing the response. Folding appends
  only to the immediately preceding field, preserving earlier duplicate fields
  such as Set-Cookie. Existing legacy EOF-terminated heads, VT/FF field bytes
  and non-ASCII octets remain supported; stricter normalization is not substituted
  for the pinned browser-compatibility expectations.
* HTTP/2 rejects invalid header/trailer names and values, forbidden connection
  fields and trailer pseudo-fields with a stream reset, retaining the HPACK
  state and unrelated streams. An independent server deliberately emits malformed
  HEADERS frames; 24 cases verify that subsequent requests retain the connection.
* Fetch supplies `Accept: */*` on its network header list when absent, for both
  buffered/streamed uploads, without replacing author values (including empty
  values) or mutating Request.headers. A real engine/TCP test verifies defaults,
  a custom Accept, actual uploaded bytes and TypeError on a NUL response field.
* Header-byte regressions pass **7/7**, including 256 randomized wire fields;
  HTTP/2 passes **10/10**, full bb-net and HTTP integration **44/44** pass.
  Pinned null-header WPT passes **3/3** supported-scope assertions (**3/4** overall);
  default Accept passes **12/12** supported assertions (**12/13** overall).
  Both overall selections still fail on missing ServiceWorker setup.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  prior Fetch/integrity/credential/referrer/body regressions, real engine network
  tests, engine scripts **31/31**, frame focus **18/18** and reftests **54/54** pass.
  The full workspace snapshot above predates these fixes. The refreshed basic
  directory reaches **901/1187**, **51/121 files**, with no new failure messages
  versus the post-isolation snapshot (apart from changed echoed request bytes);
  its remaining **286** non-passing subtests still block conformance.
  Release remains blocked by E and later milestones.

### Ordered conversion of implemented RequestInit members (2026-11-29)

* RequestInit converts its implemented members once in WebIDL lexicographic
  order, before Fetch validates method syntax, mode/cache combinations, headers
  or bodies. BodyInit's string arm converts at its dictionary position; actual
  BufferSource/Blob/FormData bytes are extracted afterward, without extra
  brand-check copies. HeadersInit strings snapshot before later getters run.
* Dictionary primitives reject; null/undefined remain empty dictionaries.
  Signal values require a genuine nullable AbortSignal (including live foreign
  signals, not proxies). Non-null window options reject, priority enums validate,
  and recognized priority/window members participate in referrer reset semantics.
  Priority remains a scheduling hint, not a claim of priority-aware transport.
* Input Request live headers/body state is copied after dictionary getters, so
  mutations and stream exposure during conversion are observed. Errors leave
  input streams unconsumed/unlocked. Integrity uses DOMString conversion and
  retains lone UTF-16 surrogates through copies/clones rather than USV conversion.
* Ten new regressions pass. Request WPT reaches **1234/1396**, **48/97 files**;
  basic remains **901/1187**, **51/121 files**, with no new failure messages.
  These are still failures. Keepalive lifecycle/quotas, argument-wide input/URL
  conversion ordering, dependent Request signals/cross-realm abort propagation
  and remaining dictionary/reset details are unfinished; this is not full
  RequestInit/Fetch conformance.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  earlier Fetch/realm/body/Blob regressions, real engine transport tests, reftests
  **54/54** and doctests pass. The network-header snapshot's Linux GUI smoke passed
  **12/12**. Its full workspace run failed WPT at **696339/710621**,
  **3116/5431 files**, leaving **14282 non-passing subtests**, without fixture
  panics; it predates this conversion follow-up. CI for `1522e9c`, `09e1bbd`
  and `5dd6cd9` was still running at the latest check.
  No release/version bump has been made.

### Keepalive byte quotas and owned asynchronous worker requests (2026-11-29)

* Request.keepalive converts and persists through copies/clones and real transport
  metadata. Explicit stream bodies reject. Recognized keepalive options now
  participate in RequestInit conversion order and nonempty-init reset behavior.
* HTTP(S) Fetch reserves actual encoded body bytes against a rolling 64 KiB
  host fetch-group budget. Over-quota requests reject before transport. A
  completion frees only its own reservation, including transport failures;
  abort rejection does not prematurely free bytes while transport still runs.
* Worker asynchronous requests now run on owned transport threads, with
  completion queues/wakers rather than blocking the worker VM. Dedicated/shared
  workers can close while a keepalive transport remains active. The engine's
  existing request threads similarly retain their client after Page/VM teardown.
* Five quota/flag regressions pass. A dedicated/shared worker lifetime test
  verifies actual request bytes and completion after worker close and Window drop.
  A real engine/TCP test verifies rolling partial release, blocked requests never
  reaching the server, a fresh full-size request and a response sent only after
  Page/client owner teardown.
* WPT fixture Fetch/XHR requests now run concurrently, with separate per-frame
  completion queues to avoid host-local request-id collisions. Fixture delays
  and rolling quota completion order are no longer flattened by synchronous tasks.
  Pinned quota/flag WPT passes all **12/12** supported assertions (**12/13**,
  **7/8 files** overall; ServiceWorker is still missing). Request reaches
  **1240/1396**, **54/97 files**; basic **902/1187**, **51/121 files**. No new
  failure messages versus the preceding completed selections.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency checks,
  earlier Fetch/realm/body/Blob/worker regressions, fixture transport, real engine
  network tests, scripts **31/31**, frame focus **18/18** and reftests **54/54** pass.
  Linux GUI smoke passes **12/12**. The full workspace snapshot failed WPT at
  **696353/710621**, **3127/5431 files**, leaving **14268 non-passing subtests**;
  it started before the final worker idle-wait correction. Worker loops now wait
  for their completion waker rather than busy-polling unfinished network I/O.
  The targeted quota selection still passes **12/12** supported assertions after
  that correction. File API URL remains **75/95**, **7/15 files**.
* Unload/pagehide lifecycle dispatch still fails its WPT cases, and ordinary
  request cancellation on owner teardown remains incomplete. Buffered responses
  are still not streaming network bodies; complete fetch-group lifetime/cancellation,
  detached realms, CORS/preflight, policy containers and ServiceWorker remain
  release blockers. This is not complete keepalive/Fetch conformance.
* Completed CI `46316901967` (`1522e9c`) fails strict WPT on all platforms:
  Linux **696332/710621**, **3107/5431 files**; macOS **696328/710621**,
  **3108/5431 files**; Windows **696146/710420**, **3107/5431 files**.
  Downloaded artifacts narrow the 201-subtest Windows denominator deficit to
  `FileAPI/idlharness.any.js#worker` and `FileAPI/idlharness.worker.js`: both
  time out during `idl_test setup`, before the assertions seen on Linux register.
  The FileAPI root totals are Windows **196/225** versus Linux **383/426**;
  other directory denominators match. This explains the lost assertion count,
  not the underlying timeout or a conformance exemption. No tests were excluded
  or timeouts extended. Follow up these worker IDL setup paths in current CI.

### Actual selected-file state and FileList (2026-11-29)

* bb-dom stores selected file bytes, names, MIME types and timestamps, with a
  selection revision. Native callers supply actual data, not a path to open.
  File input value exposes only the specified fake-path string, required
  validation sees selection, and clearing/reset/type changes clear that state.
* FileList has genuine object-owned File slots, readonly WebIDL indexed
  properties, length/item/implicit iteration, required-argument/receiver brands,
  and worker exposure. Input.files caches until selection changes; assignment
  retains the supplied FileList/File identities, including live foreign values,
  while rejecting arrays, proxies and impostors. Cached lists are GC-traced.
* Form entry construction records selected-file provenance. FormData uses the
  original File objects and timestamps, not copied lookalikes; native submission
  shares the actual bytes. Empty file inputs produce the specified empty
  application/octet-stream File.
* Eight Web API regressions and two DOM state tests pass (DOM units **23/23**).
  A real Page/TCP upload test supplies native selections and checks multipart
  names, types and binary payload, File identity, fake-path value and validity.
  This does not add an OS picker UI.
* Pinned File API IDL now passes **383/383**, **4/4 files**, including both worker
  setups implicated in the Windows denominator investigation (local run, not a
  cross-platform claim). Broader File API improves to **1487/1595**, **90/113
  files**, and still fails. DataTransfer and FileList structured-clone graph
  handling remain missing, alongside the previously recorded URL/lifetime gaps.
* Added a file-input state reftest. Inspected the old binary's red PNG and the
  rebuilt binary's green PNG; reftests pass **55/55**. Formatting, workspace/
  Windows clippy, portable macOS checks, dependency checks, engine forms **24/24**,
  scripts **31/31**, frame focus **18/18**, transport regressions and doctests
  pass. Its full workspace run failed WPT at **696398/710621**,
  **3132/5431 files**, leaving **14223 non-passing subtests**. Linux GUI smoke
  passed **12/12**. This is not a workspace or release pass.

### Script-created DataTransfer stores and live file selection (2026-11-29)

* DataTransfer, DataTransferItemList and DataTransferItem implement script-created
  read/write stores, not just empty interfaces. Real string/File items preserve
  data/metadata, indexed list identity, normalized type matching, text/URL
  aliases, frozen type snapshots, duplicate rejection, removal/clear semantics
  and valid effect settings. DOMString types/data retain lone surrogates.
* getAsString queues a real task with captured data. getAsFile returns actual
  bytes/metadata. Removed items are disabled and release their data/owner
  references. Borrowed methods between live realms allocate results in the
  owner's realm and keep traced references across GC.
* FileLists and input elements share native selection cells containing no managed
  references. Later item mutations update existing FileLists, bound inputs'
  value/validity/style state and FormData's original File objects. Clearing an
  input detaches its selection without clearing another owner's list. Native
  document snapshots copy selection data instead of aliasing live stores.
* Eleven Web API regressions pass, including 200 randomized live mutations; both
  URI-list algorithm/robustness tests pass. DOM units include live-sharing/
  snapshot independence (**24/24**).
  FileList's eight regressions still pass. Both native-selection and script-created
  live-selection multipart HTTP engine tests pass (**2/2**).
* The File API file selection still fails **250/309**, **15/22 files**. Former
  DataTransfer constructor failures now reach form.submit and stall awaiting
  form-target navigation. Overall File API fails **1487/1590**, **90/113 files**:
  five formerly registered assertions are hidden by a never-completed form setup,
  not excluded or accepted as a smaller test scope. No conformance gain is
  claimed from this denominator change. Constraints remain **917/921**, **27/29**.
* Added a live-selection :valid rendering regression. The old binary's red and
  rebuilt binary's green PNGs were inspected; reftests pass **56/56**. Workspace/
  Windows clippy, portable macOS checks, dependency checks, engine forms **24/24**,
  scripts **31/31**, frame focus **18/18**, previous Fetch/realm/body regressions
  and doctests pass. Linux GUI verification passes **12/12**. Full workspace
  verification fails WPT at **696398/710616**, **3132/5431 files**. This snapshot
  predates the form-navigation fix below; five registrations were blocked by
  stalled form setup, not excluded or accepted as a lower testing denominator.
* Native drag event processing, protected/read-only UA modes, drag images and
  clipboard integration are not implemented; setDragImage is not installed as a
  no-op. FileList structured-clone graph handling, OS pickers, detached-realm
  lifetime and actual scripted form-target submission/navigation remain gaps.
  Next, connect form submissions to genuine transport/navigation, not a synthetic
  fixture onload acknowledgement. E and release acceptance remain unfinished.

### Scripted form-target transport and request snapshots (2026-11-29)

* Script form submissions now navigate existing frame contexts using real
  GET/POST requests and install the actual transport response before firing load.
  Native and script paths share form encoding/request construction. The entry
  list, selected bytes, action, method and submitter overrides are captured at
  submission, not reconstructed after later script mutations.
* Named targets are case-sensitive; _self/_parent/_top select existing contexts.
  Planned frame tasks coalesce per source form. Disconnected forms and destroyed
  targets do not send requests. Same-origin and descendant targets are allowed;
  this does not introduce general cross-origin ancestor-navigation permissions.
  Top-level requests are handed to the shell, as before, now as captured plans.
* requestSubmit validates controls before firing submit, honors novalidate and
  formnovalidate, suppresses recursive validation/submit events, distinguishes
  non-submit-button TypeError from wrong-owner NotFoundError, and retains the
  submitter's override attributes. Canceled submissions do not reach transport.
* Fixed hidden/default-on input value setters to reflect content attributes
  (including mutation records), acceptCharset to reflect accept-charset, and
  button.formNoValidate. Hidden _charset_ entries use the selected form encoding
  without changing the author's control value.
* The pinned File API file selection passes **314/314**, **22/22 files**, including
  actual multipart response checks with control characters and legacy encodings.
  Overall File API remains **1551/1595**, **97/113 files**: **44 non-passing
  subtests** remain. All five registrations lost to stalled form setup are back.
  Constraints remain **917/921**, **27/29 files**; test-driver input is still a gap.
* Ten form-navigation Web API regressions pass. A real TCP engine regression
  verifies exact multipart bytes after a live selection is cleared, Origin and
  Referer delivery, response text installation and frame load. Engine forms
  **24/24**, frame focus **18/18**, scripts **31/31**, FileList **8/8** and
  DataTransfer **11/11** pass. Reftests **56/56**, doctests, workspace/Windows
  clippy and portable macOS checks pass; the green file-validity PNG was inspected.
* CI for FileList commit 3267582 failed strict WPT on every OS: Linux
  **696398/710621**, Windows **696398/710621**, macOS **696390/710621**.
  Windows now registers the same denominator as Linux/macOS; its previous
  File API worker IDL setup timeouts did not recur in this run. This is not
  evidence of complete worker timing correctness or a release pass.
* Auxiliary windows/new named targets, sandbox/navigation authorization,
  dialog submissions, formdata-event entry-list mutation and complete planned
  top-level navigation task semantics remain unfinished. No new contexts are
  faked for unsupported targets. Detached realms, Blob URL partitioning/lifetimes,
  FileList clone graphs and other E gaps still block release. A new full workspace
  run failed strict WPT at **696515/710621**, **3138/5431 files**, leaving
  **14106 non-passing subtests**. Its Linux GUI check passes **12/12**.

### FileList structured-clone graphs and receiver realms (2026-11-29)

* Host serialization can now expose managed child fields to the VM's same
  structured-clone memory map. Deserialization registers a newly allocated host
  object before recursively rebuilding its fields, preserving cycles and aliases
  across JS containers and platform objects instead of flattening each host.
* FileList uses these graph edges for its actual File objects. The receiver gets
  an independent native selection with the same bytes, names, types, timestamps
  and internal aliases. Clones assign to file inputs, validate, expose fake-path
  values and construct FormData using their own original cloned File identities.
  Clearing the source live store does not mutate the cloned selection.
* Platform expandos, public getters and patched iterators are not consulted.
  FileList remains non-transferable; DataTransfer/items remain uncloneable rather
  than silently losing store state. Native selections contain no managed refs.
* Borrowed structuredClone methods now use their receiver global's relevant
  realm for deserialization, not the borrowed function's realm. Undefined/null
  receivers use the function's global; non-global/proxy receivers are rejected.
  Detached-global lifetime remains unfinished.
* The generic VM host cycle/alias regression passes (**1/1**), as do eight FileList
  clone regressions: opposite encounter orders, cross-realm receiver allocation,
  GC, input/FormData integration, real-thread worker-scope serialization,
  MessageChannel and actual dedicated-worker round trips. Real multipart
  uploads of native, live and cloned selections pass (**3/3**), plus the real
  form-target transport regression (**1/1**). Existing DataTransfer **11/11**,
  FileList **8/8**, form navigation **10/10** and worker lifetime checks pass.
* Structured-clone WPT improves from **266/293** to **273/293**,
  **1/3 files**. FileList's three previously failing cases and the four borrowed
  method realm assertions now pass. ImageData/ImageBitmap/OffscreenCanvas,
  transferable streams and the shared-buffer assertion still fail; no cases
  were excluded. The broader File API run failed **1348/1396**, **95/113 files**:
  both worker IDL setup/validation cases timed out again, losing 199 registrations
  compared with **1551/1595**. This is a failure, not an accepted smaller scope;
  isolated worker IDL diagnostics pass **383/383**, **4/4 files** with one runner
  thread. All newly observed report messages are these two worker files'
  setup/validation timeouts. Concurrent timing/registration remains unresolved;
  no timeout was increased. The full bb-js suite, including both agreed test262
  runners and the new host-graph test, passes.
* Formatting, workspace/Windows clippy, portable macOS checks, dependency guards
  and doctests pass. Its full workspace run failed strict WPT at
  **696528/710621**, **3143/5431 files**, leaving **14093 non-passing subtests**.
  E and the release remain blocked
  by the remaining strict failures and later milestones.

### ImageData graph serialization (2026-11-30)

* ImageData's real Uint8ClampedArray pixels now serialize through the same graph
  memory as surrounding arrays, views and buffers. Restored images keep actual
  width/height, pixel data and aliases without consulting public getters or
  serializing arbitrary expandos. This covers the implemented sRGB/RGBA8 model;
  Float16/pixel-format and wider-color-space support are still unfinished.
* A pixel buffer in the transfer list travels once; destination image/data/view
  references point to that transferred buffer. Already detached source pixels
  reject before unrelated transfer buffers are detached. ImageData itself is
  serializable, not transferable. Source and cloned pixels are independent.
* Borrowed ImageData getters read the receiver's object-owned slots across live
  realms. Destination prototypes use structuredClone's relevant receiver realm.
* Eight regressions pass: pixel graph identity and offsets, native canvas
  painting, transfer/detach errors, getter mutation ordering, live foreign realms
  and an actual dedicated-worker round trip, plus an 80-image randomized graph/
  pixel regression. All six formerly failing ImageData WPT
  assertions pass: structured-clone selection is **279/293**, **1/3 files**.
* Added a real cloned-pixel rendering regression. The old blank PNG and rebuilt
  green PNG were inspected; reftests pass **57/57**. Workspace/Windows clippy,
  portable macOS checks, doctests, engine scripts **31/31** and dependency guards
  pass. Its full workspace run failed strict WPT at **696551/710621**,
  **3148/5431 files**, leaving **14070 non-passing subtests**; Linux GUI smoke
  passes **12/12**. No workspace or release pass is
  claimed. ImageBitmap serialization/transfer and canvas-origin taint delivery
  still need a sound shared lifecycle/security model, not blindly copied pixels.

### Reachable detached realms and conditional host GC (2026-11-30)

* Removing/navigating a frame now detaches its realm instead of forcibly
  disabling all of its functions. External references keep saved closures,
  native methods, documents, collections and object-owned file/image data usable.
  The former hard-drop API remains available for actual forced host shutdown.
* GC follows realm edges from reachable functions, platform objects, suspended
  computations and detached globals. Only then are that realm's intrinsics,
  environments and host-managed caches traced. Detached host state is retained
  conditionally, not rooted through the active page's family forever; internal
  realm/cache cycles without external references are reclaimed.
* Removed documents do not rejoin the event loop: timers/animation callbacks and
  worker ownership are stopped. The existing Blob URL store is cleared during
  document destruction even when saved objects retain the host. This does not
  finish process-wide Blob stores/partitioning or unload/pagehide dispatch.
* Blob.slice creates its new Blob in the receiver's relevant realm, including
  calls borrowed from a detached frame. Saved detached globals are valid
  structuredClone receivers. All **5/5** pinned detached-frame Blob assertions now
  pass. Broader File API is **1556/1595**, **98/113 files**, with one runner
  thread; **39 non-passing subtests** remain. The default-concurrency IDL setup
  timing issue remains unresolved, not hidden by a timeout increase.
* Seven VM realm regressions pass, covering forced drops, retained host tracing,
  global anchors without prototypes, inter-realm cycles and suspended generators.
  Nine Web API regressions pass, including actual detached Blob bytes/streams,
  DOM/FileList/FormData/ImageData state, stopped automatic tasks, old-versus-new
  document identity, released object URLs and 30 discarded-frame GC cycles.
* Corrected an old engine regression that expected every saved function/document
  access to throw TypeError after frame removal. It now asserts their precise
  returned values **and** that timers queued before/after removal never run.
  No upstream fixture was changed or assertion made optional. Engine scripts
  **31/31**, forms **24/24**, frame focus **18/18**, uploads **3/3** and real form
  target transport **1/1** pass. Existing fetch/body/Blob realm regressions pass.
* The full bb-js suite including both agreed test262 runners passes (before the
  final suspended-generator follow-up; all seven final realm tests pass).
  Workspace clippy/doctests, dependency guards, Windows clippy and portable macOS
  checks pass. Reftests **57/57** pass and the green cloned-pixel PNG was inspected.
  Its final full-workspace run failed strict WPT at **696608/710622**,
  **3159/5431 files**, leaving **14014 non-passing subtests**. Linux GUI smoke
  passes **12/12**.
* CI for 255c874 failed strict WPT on Linux and Windows at **696528/710621**,
  **3143/5431 files** on both. macOS did not reach tests: its cached partial suite
  checkout could not fetch a promised object from GitHub (authentication/transport
  failure). This is an infrastructure failure, not a macOS conformance result.
* Detached-document network completion delivery, module-map lifetime, dynamic
  WindowProxy authorization/identity, cross-frame adoption, sandboxing and
  document.domain remain unfinished. Later milestones and strict conformance
  still block release; this is not a claim that all detached APIs now conform.

### Prepared script source and Blob URL lifetime (2026-11-30)

* Script preparation now snapshots script type, source URL, inline text and base
  URL into native state. Later src/type/base mutations do not change an already
  prepared script. Ordinary HTTP source fetching remains deferred to its task;
  this does not claim a fully asynchronous script-fetch pipeline.
* Blob sources resolve and retain actual decoded bytes during preparation, before
  an author can revoke the URL. Classic and module scripts execute those bytes
  without falling through to embedder HTTP fetching or author getters. Removing
  a prepared script does not silently discard its result. Already-revoked URLs
  correctly dispatch error and never execute a later replacement source.
* Parser-deferred modules use the same Blob source path; module imports can load
  registered local Blob sources. Classic Blob scripts use BOM/charset/fallback
  encoding and modules use UTF-8. Charset parameters use the existing quoted-
  parameter parser, not a semicolon split that accepts hidden quoted charsets.
* Object URL serialization uses the environment's actual origin, so inherited
  about:blank/srcdoc contexts do not incorrectly create blob:null URLs.
* Eight targeted regressions pass, including revocation/GC, module URL/type,
  source/base mutation, removed scripts, quoted MIME parameters, native decoding
  and inherited origin. The two pinned classic/module script revocation
  assertions now pass; the whole tags/revocation file still fails **2/7**, with
  frame snapshot/navigation and auxiliary-window handling still missing.
* Added a deferred Blob script rendering regression: inspected the old red and
  rebuilt green PNGs; reftests pass **58/58**. Engine scripts **31/31**, frame
  focus **18/18**, worker credentials **6/6**, Blob URL **6/6**, detached realms
  **9/9** and request-body proxy **9/9** pass. Formatting, workspace/Windows clippy,
  portable macOS checks, dependency guards and doctests pass.
* Broader File API fails **1560/1595**, **98/113 files**, with one runner thread:
  **35 non-passing subtests** remain. The four former classic/module script
  failures (normal loads and immediate revocation) are gone; no new failure
  messages appeared. Default-concurrency IDL timing remains an unresolved issue,
  not an accepted exemption.
  Its full workspace run failed strict WPT at **696612/710622**,
  **3159/5431 files**, leaving **14010 non-passing subtests**. Linux GUI smoke
  passes **12/12**. Shared/partitioned
  Blob registries, frame/top-level Blob navigation snapshots, module security/
  MIME/CSP/integrity enforcement, general script fetch lifecycle and later
  milestones still block release. No upstream fixture or expectation was changed.

### Resolved Blob frame documents, reload and same-page sharing (2026-11-30)

* Frame src and Location navigation capture a Blob URL's actual bytes, MIME type
  and creator origin when the navigation is scheduled, before author code can
  revoke it. The queued record owns only native data. It installs/runs the real
  document and fires load normally, without an embedder/network Blob fallback.
* Location assignment/href/assign/replace schedule frame navigation immediately
  into the task queue, using the initiating realm's base. Saved inactive Location
  objects cannot navigate a replacement document.
* The active Blob document retains its resolved URL entry as shared immutable
  native bytes. Reload reuses that entry, including from a parser script, without
  registering its revoked URL again. Arbitrary new fetches of the revoked string
  still fail. The entry is installed before the document's scripts execute.
* Same-origin globals within one page family can resolve/revoke entries created
  by their peers. Real origin identity is checked: different tuple origins and
  distinct opaque origins (both serialized as null) cannot read/revoke entries.
  This is explicitly **not** a process-wide storage-key/credentialless/worker
  partition implementation; those boundaries still require their own model.
* Eleven regressions pass, covering HTML/script bytes, charset precedence,
  revocation/GC, Location entry points, reloading, stopped stale navigation,
  same-page sharing/revocation and denied foreign/opaque access. A queued load
  still succeeds after its creator document and host have actually been collected.
* Broader File API fails **1566/1595**, **99/113 files**, with one runner thread:
  **29 non-passing subtests** remain. Its URL selection is **85/95**. The initial
  frame/revocation, Location navigation, reload and same-page cross-global
  revocation assertions now pass. No variants were removed or timeouts increased;
  default-concurrency IDL timing remains unresolved.
* Added a Blob frame rendering regression; inspected the old blank and rebuilt
  green PNGs. Reftests pass **59/59**. Engine forms **24/24**, scripts **31/31**,
  frame focus **18/18**, native/live/cloned uploads **3/3** and real form-target
  transport **1/1** pass. Existing Blob/script/detached/Fetch/Request regressions,
  workspace/Windows clippy, portable macOS checks, dependency guards and doctests
  pass. Fresh full-workspace and GUI verification is being started.
* New windows/opener/noopener, top-level Blob navigation delivery, full storage
  partitioning, process/worker URL lifetime, same-document fragment navigation,
  history URL entries and WindowProxy/sandbox foundations remain unfinished.
  E and later milestones still block release; no complete Blob URL or navigation
  conformance claim is made.

### Historical whatismybrowser.com check

The first check was documented by `75e62353e9d5cf6d094430b4c96b279dd9c26809`
(2026-11-24): a headless run with `--script-wait` reported rendering, JavaScript,
cookies and screen/window detection, with conflicting browser identification.
That note does not record the tested binary's exact build SHA. It is historical
smoke-test evidence, **not current v0.2 acceptance**; release acceptance must be
rerun and record its build, commands and artifacts.

## Verification

Baseline conformance measurements through `e98db80`, kept for comparison:

| Suite | Last recorded result |
|---|---|
| WPT URL | 904/904 |
| WPT IDNA: IdnaTestV2 + toascii | 2675/2675 + 87/87 |
| html5lib tokenizer | 7046/7046; no exclusions |
| WPT tree construction | 1959/1959, plus 14/14 script-on |
| Public Suffix List vectors | 78/78 |
| test262 parse and execution | 48803/48803 each in the agreed scope |
| Web API WPT | 105535/126687 subtests; **not 100%** |

Earlier frame/focus verification (before the strict WPT failure gate):

* Frame/focus integration tests: **18/18**; existing script **31/31**, form
  **24/24** and frame **7/7** integration tests pass.
* Reftests: **52/52** (50 existing + 2 new); frame-query headless PNG inspected.
* Focus-filtered Web API WPT: **75/200**, including `shadow-dom/focus`
  **72/113**. Navigation tests still need the test driver's native keys/layout;
  the engine integration tests exercise real engine input separately.
* Full Web API WPT rerun: **105550/126687 subtests**, **2109/3749 files**
  fully passing (2026-11-29). This is 15 more passing subtests than the previous
  recorded run; the suite is still incomplete.
* Workspace clippy, formatting and dependency guard/self-test pass.
* `cargo test --workspace`: **360 Rust tests pass, 0 failures, 0 ignored**
  (including suite runners and doctests), with all spec fixtures fetched.
  The initial HTTP/2 run lacked Python `h2`; the documented dependency was
  installed in an isolated temporary environment and the full workspace rerun
  passed, without skipping any tests.
  This historical Rust-runner success accepted partial WPT totals; it is not a
  pass under the strict gate added above.
* Windows clippy passed. Full macOS cross-check is blocked by `ring`'s C build
  without a macOS cross toolchain/SDK; the affected non-network crates
  (`bb-dom`, `bb-css`, `bb-style`, `bb-js`, `bb-webapi`) check for macOS.
* All **12/12 Linux GUI smoke tests** pass. The new `frame-focus.sh` covers
  initial autofocus, frame typing/key cancellation and the shell's preventScroll
  behavior with real OS input.
* Both new reftest pages were rendered on unmodified `e98db80` as well: red
  failure squares there, green squares with the fixes. Both PNG pairs inspected.

## Other known gaps

* **JS:** no hidden classes or JIT; weak collections retain entries strongly and
  FinalizationRegistry never calls back. Temporal is ISO-calendar-only; time-zone
  data is embedded IANA tzdata 2026e, and local-zone changes need a restart.
* **Layout/style/text:** Grid, fixed/sticky, complete flex/table/inline behavior,
  transforms, full bidi, font-face loading, counters, layer/nesting ordering and
  modern color functions remain for F. Textareas do not wrap yet.
* **Paint:** SVG, animation, filters and GPU rendering remain for G.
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
| F | CSS/layout/text gaps, Grid/transforms/fixed/sticky, fonts/full bidi, ≥150 reftests |
| G | SVG/animation/filters and wgpu rendering; full WebGPU and WebGL 1+2 |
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
