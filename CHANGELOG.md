# Changelog

All notable changes to BannedBrowser. Versions follow [SemVer](https://semver.org/);
the format is loosely based on [Keep a Changelog](https://keepachangelog.com/).

## [Unreleased] — v0.2

Everything on `main` after the 0.1.0 release commit counts toward v0.2.
The v0.2 scope is in [PROGRESS.md](PROGRESS.md).

### Testing
- WPT now covers `css/css-cascade/`; `bb-style`'s `layers` tests, `bb-webapi`'s own and a reftest cover
  cascade layers and the keywords that roll the cascade back too: random rules come out as sorting them
  declaration by declaration does, and thousands that roll back stay fast.
- WPT now covers `css/css-nesting/`; `bb-css`'s, `bb-style`'s and `bb-webapi`'s own tests and a reftest cover
  nested rules too: random ones style as the same rules written out, and brackets and rules nested 20,000
  deep are read.
- `bb-layout`'s own tests, with random trees of flex containers, and a reftest cover the alignment in flex
  containers.
- WPT now covers `css/css-sizing/` and `css/css-flexbox/`, and the runner lays pages out with their
  images, as the browser does; `bb-css`'s and `bb-layout`'s own tests, also with random and deeply
  nested trees, `bb-engine`'s `scrolling` test and a reftest cover aspect ratios and flexible lengths.
- `bb-layout`'s own tests, `bb-engine`'s `scrolling` test and a reftest cover what insets are relative to
  and their used values.
- WPT now covers `css/css-position/`; `bb-layout`'s own tests, also with random trees, `bb-engine`'s
  `scrolling` test, a reftest and `tests/gui/scrolling.sh` cover sticky positioning too.
- WPT now covers `css/css-fonts/` and `css/css-font-loading/`, and the runner's pages load their fonts
  themselves; `bb-text`'s and `bb-css`'s own tests, `bb-engine`'s `fonts` test and a reftest cover web
  fonts too, also with damaged files.
- WPT now covers `css/css-grid/`; `bb-css`'s and `bb-layout`'s own tests and a reftest cover grids too,
  also with random styles.
- WPT now covers `trusted-types/`; `bb-webapi`'s `trusted_types` test covers it too. The WPT runner
  gives the pages that it makes for `.window.js` and `.any.js` tests the headers of the script, as
  WPT's server does.
- `bb-engine`'s `clicks` test and `tests/gui/clicks.sh` cover what clicks and keys activate. Tab and
  Space in the WPT runner hold and let go of what they are pressed on, as in the browser.
- WPT now covers all of `content-security-policy/`; `bb-webapi`'s and `bb-engine`'s
  `content_security` tests cover it too, the latter over real HTTP with scripts on and off.
- WPT now covers `html/rendering/widgets/`; four reftests and `bb-engine`'s `buttons` test cover what
  is in buttons, how controls stand on a line, text in flex containers and cells with a height.
  `REFTESTS=<dir>` runs the reftests of another directory.
- WPT now covers `pointerevents/` and `uievents/`; `bb-dom`'s own tests, `bb-engine`'s `pointer` test
  and `tests/gui/mouse.sh` cover mouse and pointer events, focus and image maps. The WPT runner's
  pointers go through the browser's own code now, with hit testing, instead of a script's.
- `bb-dom`'s own tests, `bb-engine`'s `pointer` test and `tests/gui/hover.sh` cover `:hover`,
  `:active` and clicks, and that a page that was only restyled looks as if laid out anew; the WPT
  runner's mouse hovers and presses too.
- WPT now covers `css/css-transforms/`; seven reftests, `bb-css`'s, `bb-style`'s, `bb-paint`'s and
  `bb-layout`'s own tests, `bb-engine`'s `transforms` test and `tests/gui/transforms.sh` cover them
  too.
- WPT now covers `css/css-animations/` and `css/css-transitions/`; `bb-css`'s, `bb-style`'s and
  `bb-engine`'s own tests and `tests/gui/css-animations.sh` cover them too, and that a frame, which
  computes only the styles that something animates, gets the same ones as computing them all.
- The GUI tests put the browser's window at the top of the screen on Windows, which places each
  new window lower: in the end a page's bottom edge was behind the taskbar. `bb-net`'s test of
  streamed responses compares when the pieces arrive with each other, not with fixed times.
- WPT now covers `web-animations/`; `bb-css`'s, `bb-dom`'s, `bb-style`'s, `bb-webapi`'s and
  `bb-engine`'s own tests and `tests/gui/animation.sh` cover easing, combining values, timing,
  events, frames that share a timeline, and that a page repaints only while something plays.
- The WPT runner's input says when a test wants something the browser can't do yet (panning by
  touch, scrolling the focused box with keys): the test fails at once instead of timing out with
  the rest of its file.
- The WPT runner turns the wheel for `test_driver`'s scroll actions: the event at what is under
  the pointer, then the scrolling, as in the browser. `bb-webapi`'s `wheel` test, `bb-engine`'s
  `scrolling` test and `tests/gui/wheel.sh` cover the wheel's events.
- `bb-layout`'s own tests, two reftests, `bb-engine`'s `scrolling` test and
  `tests/gui/element_scrolling.sh` cover boxes that scroll: the wheel, scripts, fragments, focus,
  find in page, clipping and right-to-left and reversed boxes.
- Windows that a WPT test opens fetch in the background in the runner, as frames do; their
  requests used to block the page that opened them, so tests that watch a window load failed or
  not depending on the machine.
- `bb-layout`'s own tests, two reftests, `bb-engine`'s and `bb-webapi`'s `scrolling` tests and
  `tests/gui/scrolling.sh` cover fixed boxes in scrolled pages and frames, containing blocks and
  what clips a positioned box.
- The WPT runner lays documents out with bb-layout, so geometry, hit testing, used sizes and
  scrolling have real answers there. Some `css/cssom-view/` tests that had passed only because
  every box was empty now fail (elements that scroll their own overflow, vertical writing
  modes) and are in the known-failure lists; far more now pass.
- WPT now covers `html/browsers/browsing-the-web/scroll-to-fragid/`; `bb-webapi`'s and
  `bb-engine`'s `scrolling` tests, `bb-layout`'s own tests and `tests/gui/scrolling.sh` cover
  scrolling by scripts, fragments, history and the user, `fit-content` boxes and hit testing.
- WPT now covers `navigation-api/`; `bb-webapi`'s `navigation` test and `bb-engine`'s `frames`
  test cover entries, handled, canceled and aborted navigations, frames, and clicked links;
  `tests/gui/navigation.sh` covers clicks, Back and Forward in a page that handles them.
- `bb-webapi`'s `history` test, `bb-engine`'s `forms` test and `tests/gui/refresh.sh` cover
  which navigations replace a session history entry, and the page transition events.
- WPT now covers all of `html/browsers/browsing-the-web/navigating-across-documents/`,
  `html/browsers/origin/inheritance/` and `html/semantics/embedded-content/the-frame-element/`;
  `bb-webapi`'s `javascript_urls` test, `bb-engine`'s `frames` test and
  `tests/gui/script-links.sh` cover `javascript:` URLs in frames, opened windows and the tab.
- WPT now covers `html/browsers/sandboxing/`, `content-security-policy/sandbox/`,
  `html/browsers/origin/relaxing-the-same-origin-restriction/` and
  `html/semantics/embedded-content/the-iframe-element/`; `bb-webapi`'s `sandbox` test and
  `bb-engine`'s `frames` test cover sandboxed frames, popups, links and forms.
- WPT now covers `html/browsers/origin/api/` and `content-security-policy/nonce-hiding/`;
  `bb-webapi`'s `origin` test covers origins, SVG and MathML links, nonces and enumerated
  ARIA attributes, and `bb-css`'s `color` tests CSS Color 4 and 5's functions.
- WPT now covers `subresource-integrity/`; `bb-engine`'s `sheet_integrity` test covers style
  sheets and scripts changed on their way or not shared by their origin, and
  integrity policies with their reports, and `bb-webapi`'s
  `script_loading` test scripts' and preloads' integrity.
- `bb-webapi`'s `script_loading` test covers the order in which parser-blocking, async,
  deferred and script-inserted scripts run, `document.write()` from external scripts, and
  render blocking; `bb-js`'s `interp` test covers what replace, split and JSON.stringify
  let script observe.
- The WPT runner's `getComputedStyle` applies a style sheet once the page has loaded it (it
  fetched sheets itself, holding up the page), and `@import`s.
- WPT now covers `webstorage/` and `html/browsers/browsing-the-web/`'s `refresh/`;
  `bb-webapi`'s `web_storage` test covers session storage across navigations, `storage`
  events, refreshes in frames and QuotaExceededError.
- `tests/gui/refresh.sh`: a redirect by `<meta http-equiv=refresh>` in the tab's history and
  in a background tab, and sessionStorage by tab.
- `WPT_FILTER` takes several filters separated by commas.
- WPT now covers `css/cssom-view/` (most of it needs layout, which the runner doesn't have).
- WPT now covers `close-watcher/`.
- WPT now covers `html/editing/editing-0/` (autocapitalization, autocorrection, writing
  suggestions, contenteditable and designMode).
- WPT now covers `html/semantics/embedded-content/media-elements/` (with WPT's `/media/`
  files).
- WPT now covers `css/cssom/` (the CSSOM, `getComputedStyle()` and CSSStyleDeclaration).
- WPT now covers all of `html/webappapis/` (timers, microtasks, event handlers, the
  navigator, `document.write` and `document.open`, the scripting processing model).
- WPT now covers more of `html/semantics/` (document metadata, grouping and text-level
  semantics, sections, links, selectors, disabled elements, all of the interactive elements)
  and `html/infrastructure/`.
- WPT now covers `html/dom/` (reflection of every element's attributes, the document's tree
  accessors and named properties, global attributes, idlharness); `bb-webapi`'s
  `form_values` test covers enumerated and limited reflection and document named properties.
- WPT now covers all of `html/semantics/forms/` (select, form, fieldset, textarea, option,
  form submission, resetting and the others); `bb-webapi`'s `form_values` test covers form
  named properties, RadioNodeList, autocomplete and the reflection details.
- The runner's `test_driver` moves focus like the browser: Tab and Shift+Tab follow the
  sequential focus navigation order (shadow and slot scopes, positive tabindex, invoked
  popovers after their invokers), and a mousedown focuses what was pressed. Popovers used as
  dialogs focus with the dialog focusing steps.
- WPT now covers `html/semantics/forms/textfieldselection/`; `bb-webapi`'s `form_values` test
  covers the selection API.
- WPT now covers `html/semantics/forms/the-input-element/`; `bb-webapi`'s `form_values` test
  covers valueAsNumber, valueAsDate, stepping, range sanitization and cloning steps.
- WPT now covers `html/semantics/interactive-elements/the-dialog-element/`; `bb-webapi`'s
  `dialog` test covers modal dialogs, focus, closing, cancel, `closedBy` and `method=dialog`.
- WPT now covers `html/semantics/the-button-element/`; `bb-webapi`'s `popover` test covers
  invoker commands.
- WPT now covers `html/semantics/popovers/`; `bb-webapi`'s `popover` test covers showing,
  hiding, events, invokers, removal and attribute changes. The runner's `test_driver`
  clicks now run the DOM's activation behavior (the runner stands in for the browser,
  whose own clicks activate), so its clicks press buttons, follow labels and invoke
  popovers.
- WPT now covers `html/semantics/forms/` `the-output-element/`, `the-meter-element/`,
  `the-progress-element/` and `the-label-element/`; `bb-webapi`'s `form_values` test
  covers progress, meter and output values, labels, the options collection and the editing
  attributes.
- WPT now covers `html/semantics/tabular-data/`; `bb-webapi`'s `tables` test covers the
  table API.
- WPT now covers `preload/`; `bb-webapi`'s `resource_timing` test covers preload,
  prefetch and modulepreload links.
- WPT now covers `event-timing/`; `bb-webapi`'s `event_timing` test covers entries,
  durations, thresholds, interaction ids, first-input and eventCounts. The runner's
  `test_driver` emulation now sends boundary events when the pointer moves to another
  element, `dblclick` for a double click, clicks for Space and Enter on buttons and links,
  and keeps pressed buttons between action sequences.
- WPT now covers `paint-timing/`; `bb-webapi`'s `paint_timing` test covers the entries'
  order, timing, uniqueness and observers.
- WPT now covers `server-timing/`. The runner's test documents carry their fixture
  response's `Server-Timing` and `Content-Encoding` into their navigation entry, its img
  elements load through Fetch, and its scripts' responses reach Resource Timing.
- WPT now covers `navigation-timing/`. The runner gives each test document a navigation
  fetch (from the start of the test to its document's creation), and
  `bb-webapi`'s `navigation_timing` test covers the entry, the legacy interfaces,
  hidden cross-origin redirects and observers.
- WPT now covers `IndexedDB/`. `bb-webapi`'s `indexeddb` test covers opening and
  upgrading, write rules and their errors, cursors, aborts, version changes between
  connections, keys and ranges, and opaque origins.
- WPT now covers `hr-time/`, `performance-timeline/`, `user-timing/` and `resource-timing/`;
  the runner's fixture responses carry the bridge's network timing. The runner's pages
  have a real time origin (when the test file started) instead of 0.
- WPT now covers `eventsource/` (134 / 135). The runner streams fixture responses through
  the bridge (`WorkerNet::fetch_streaming`) with its cookie jar, and waits in real time
  while an EventSource connects or reconnects.
- WPT now covers `websockets/`. The fixture bridge also runs WPT's pywebsocket3 handlers
  (`websockets/handlers/`), and the runner connects the logical ws: and wss: ports to it
  over loopback, with its cookie jar. A test's `wpt_flags=https` variant loads over
  HTTPS, as wptrunner does. While a WebSocket is connecting, closing or recently busy,
  the runner waits in real time instead of skipping virtual time.
- The WPT runner has a cookie jar per test file (bb-net's, shared by its frames and
  workers): requests carry cookies as their credentials mode allows, responses' Set-Cookie
  headers are stored, and `document.cookie` works. The fixture bridge restores the Cookie
  header (bb-net's client drops one it didn't add).
- The WPT runner follows redirects for requests in Follow mode, as `Embedder::fetch_sync`
  promises and bb-engine's client does (worker scripts and their imports, parser-inserted
  scripts), checking each hop against the allowed origin; Error mode fails on a redirect.
- The WPT runner's fixture requests go through bb-net's HTTP cache (in memory, for the
  whole run), with each request's cache mode; its keys carry the logical origin. The
  `request-cache-*` fetch tests run as in a browser.
- The WPT runner answers `getComputedStyle` from bb-style's cascade (UA sheets and the
  document's own `<style>` and stylesheet links; no layout), so `:defined`, `:state()`
  and other selector tests that read styles run. An idle page gets a rendering update
  before virtual time skips ahead.
- WPT now covers `fullscreen/`. The runner's `sub` pipe fills in wptserve's hosts and ports
  (`{{hosts[alt][]}}`, `{{domains[www1]}}`, `{{ports[http][1]}}`, …), so cross-origin
  frames in substituted tests load as distinct origins instead of failing on an
  unsubstituted URL. Generated `.window.js`/`.any.js` pages keep `// META: timeout=long`.
  The emulated `send_keys` fires `keypress` for Enter, and input aimed at an iframe lands
  in its document, as hit testing would send it.
- WPT now covers `html/browsers/history` (the History and Location interfaces, joint
  session history). With `WPT_VERBOSE`, the runner reports when each file finishes and how
  long it took. A page that keeps queueing tasks lets virtual time advance after 100 busy
  rounds.
- The WPT runner emulates `test_driver` input (`click`, action sequences, `send_keys`):
  trusted pointer, mouse and key events go to the target element, with user activation.
  It has no hit testing, text editing or Tab navigation, which need bb-engine. See
  docs/TESTING.md.
- WPT now covers `html/browsers/the-window-object`, `html/browsers/windows`,
  `html/browsers/the-windowproxy-exotic-object` and `html/user-activation`.
  `WPT_TIMEOUT_MULTIPLIER` scales the runner's real-time waits for workers and fixture
  requests on slow machines (CI uses 3), and slows the real-time part of the pages'
  clock by as much: CPU-heavy tests such as the NodeList `length`-tampering loops no
  longer hit testharness.js's timeout on CI's slower runners. Workers' clocks slow down
  with the pages' (`WorkerNet::clock_rate`), so a worker's `performance.now()` stays
  behind its page's.

### Performance
- Columns of flex containers in each other took twice as long to lay out for each one more (25 took
  half a minute); now each is laid out once.
- When new styles differ only in colors, backgrounds, shadows and the like (as most `:hover` rules
  and many animations do), the page is painted again but no longer laid out.
- Rules that need a class or an id above an element are ruled out without a walk up the tree, and
  animation frames compute only the styles of what is animated: a WPT page with hundreds of such
  rules runs in half the time.
- `String.prototype.replace` and `split` with a RegExp that script hasn't customized no
  longer make a result array for each match or run the matcher where a match can't start:
  3 to 10 times faster. `JSON.stringify` writes into one buffer (twice as fast), and typed
  array element reads and writes don't allocate.
- Host property access is about 20 % faster in hot loops: node wrappers are found through
  an Fx-hashed table, and switching to the realm that is already current costs no call.
- `importScripts()` lets the collector run inside the scripts it imports, so long loops in
  imported scripts (most worker tests and libraries) no longer keep every allocation until
  they end: one WPT encoding test went from about 3 GB per worker copy to under 400 MB.
- Static NodeList length and indexed reads avoid copying the snapshot, resolving
  timeouts in the pinned length-getter tampering tests.

### Added
- **Cascade layers**: `@layer` puts rules in layers, named, nested or anonymous, and
  `@import … layer(name)` a whole sheet. Later layers win over earlier ones and rules in no layer over
  all of them, whatever the selectors, and the other way around for `!important`; `@keyframes` and
  `@font-face` rules go by layers too.
- The `all` property, and `revert`, `revert-layer` and `revert-rule`, which go back to what the browser's
  own style, the layers before or the rules before say. They did what `unset` does until now.
- `@import` with `supports()`, and `font-format()`, `font-tech()` and `at-rule()` in `@supports`.
- Scripts see layers: CSSLayerBlockRule's `name` and CSSLayerStatementRule's `nameList`.
- **CSS nesting**: style rules can be in style rules, with `&` for what the outer rule is about, or
  starting with `>`, `+`, `~` or any other selector. `@media`, `@supports`, `@layer` and `@starting-style`
  work in style rules, also with declarations directly in them, and declarations after a nested rule come
  after it in the cascade.
- Scripts see nested rules: CSSStyleRule has `cssRules`, `insertRule()` and `deleteRule()`, and
  declarations between rules are CSSNestedDeclarations.
- **Flexbox alignment**: `margin: auto` centers items or pushes them to an end, `align-content` places
  the lines of containers that wrap, and `align-items` and `align-self` line items up by their first or
  last baseline. Containers with `min-height` have their items centered or stretched in that height,
  and those with `max-height` wrap at it. Absolutely positioned children without insets are where the
  container's alignment puts them. Containers go by `writing-mode`, but text in them is still horizontal.
- `width: stretch` and its older names `-webkit-fill-available` and `-moz-available`.
- **`aspect-ratio`**: boxes keep the ratio that a page gives them: blocks, floats, positioned boxes,
  items of flex containers and grids, tables, images and canvases. What is in a box can make it
  higher, least and greatest sizes along one axis count for the other, and percentages in it are of
  the height that comes of the ratio. An image with `width` and `height` attributes has room of that
  ratio while it is loading, so the text below doesn't jump. Scripts can read, set and animate it.
- `flex-basis: content`, and `CSS.supports()` and `@supports` know `aspect-ratio`, `min-height`,
  `max-height`, `order`, `flex` and its relatives, with their values.
- **Sticky positioning**: boxes with `position: sticky` stay in view while the page, a frame or an
  element is scrolled, as far as what they are in goes: headings and toolbars, the heads of tables,
  items of grids and flex containers, inline boxes, and sticky boxes in others. Clicks, find in page
  and the geometry that scripts ask for go by where they are; `getComputedStyle()` gives their insets
  in pixels, and `CSS.supports()` and `@supports` know `sticky`.
- `CSS.supports()` and `@supports` know `top`, `right`, `bottom`, `left`, `inset` and its flow-relative
  relatives, with their values.
- `overflow: clip` stays as it is along one axis when the other one scrolls, so a box can scroll
  sideways only and leave the rest to what is around it (`named-feature(single-axis-scroll-container)`
  in `@supports`). Along an axis that is `visible` nothing is clipped.
- **Web fonts**: text is in the fonts that pages bring with `@font-face`, with scripts on or off, in
  frames and form controls too. TrueType, OpenType, WOFF and WOFF2 files work, also variable ones,
  which take the weight and slant that the text has. Only the fonts that a page's text needs
  are loaded (`unicode-range`); a new page waits for them for as long as `font-display` lets it hide
  text (three seconds at most, by default) and then shows another font until they come. `size-adjust`
  and the metric overrides work, and `document.fonts` has the rules of linked sheets too.
- **CSS Grid Layout** (Level 2): `display: grid` and `inline-grid` with fixed, flexible (`fr`),
  `minmax()`, `fit-content()`, `repeat()` (`auto-fill`, `auto-fit`) and content-sized tracks, named
  lines and areas, `span`, automatic placement (`dense` too), implicit tracks, gaps, `order`, and
  alignment of tracks and items, on shared baselines too. Positioned boxes can be in a grid area. The
  shorthands `grid`, `grid-template`, `grid-area`, `place-items` and the like work in style sheets and
  for scripts, `getComputedStyle()` tells the sizes of the tracks, and animations change them
  smoothly. Not yet: subgrids, vertical text, `grid-lanes`.
- `width: min-content` and `max-content`, and those and `fit-content` for `min-width` and `max-width`.
- `justify-self`, `align-self` and their containers' properties place positioned boxes between their
  insets; flex containers know `start`, `end`, `safe` and the other newer values.
- **Clicks with the mouse and with keys** do what a page's own `click()` does: buttons with
  `popovertarget` or `commandfor` open their popovers and dialogs, `<form method=dialog>` closes its
  dialog, a click on a label is one on its control too, and Enter or Space on a button, link, check
  box or summary sends the page a `click` event, which it can cancel. Enter in a text field clicks
  the form's default button. Space clicks when it is let go of, and the button looks pressed until
  then; moving the focus away gives the click up. An image button tells where it was clicked.
- Pages hear `keyup` when a key is really let go of, and `repeat` says that a key is held.
- **Trusted Types:** a page whose Content Security Policy says `require-trusted-types-for 'script'`
  can't put plain strings where they would run as code (`innerHTML`, `document.write()`, event handler
  attributes, scripts' text and URLs, `eval()`, timers, workers, `javascript:` URLs and the rest):
  they must come from a policy that the page made with `trustedTypes.createPolicy()`, or its default
  policy sees them first. `trusted-types` limits which policies there may be, `'trusted-types-eval'`
  allows `eval()` of vouched-for code, and a TrustedHTMLParserOptions vouches for how markup is parsed.
- **Content Security Policy** (CSP Level 3): the policies in a page's headers and `<meta>` elements
  decide which scripts, styles, images, fonts, media, frames, workers and connections it may load
  (also after a redirect), whether inline code, `eval()` and `javascript:` URLs run, where forms go,
  what `<base>` may say and who may frame it. Nonces, hashes, `strict-dynamic`, `unsafe-hashes` and
  report-only policies work; violations fire `securitypolicyviolation` and are reported to
  `report-uri` and `report-to`. Frames, workers, `blob:`, `data:` and `srcdoc` documents get the
  policies of what made them. It holds with scripts turned off too.
- `X-Frame-Options` (HTML §7.6): a page that denies being framed isn't shown in a frame.
- **Button contents:** what is in a `<button>` is laid out and painted: icons, images, styled text,
  `::before`, and flex containers. It stands in the middle of the button, which is as wide as it
  needs, and can be hovered and clicked. A button's text, a text field's and a drop-down's stand on
  the line with the text around them. Buttons and drop-downs lose their round corners once a page
  styles their border or background, as in other browsers.
- **Mouse and pointer events:** pages hear of the mouse as it moves (`mousemove`, `mouseover`,
  `mouseout`, `mouseenter`, `mouseleave` and their pointer events, `pointerrawupdate` with coalesced
  events), also when something else comes under it while it rests, through frames and shadow trees; of
  the middle and the secondary button (`auxclick`, `contextmenu`), double clicks (`dblclick`,
  `detail`), the keys that are held and the place on the screen. Tooltips, menus that scripts open,
  sliders and canvas games work with it. What a button is pressed on keeps the mouse until that is
  let go of, also outside of the page, and `setPointerCapture()` gives it to an element.
- Pages can show a context menu of their own instead of the browser's. Shift+right-click always
  shows the browser's.
- A middle click or Ctrl+click tells the page, which can cancel it, before it opens a new tab.
- The areas of image maps get the events of the mouse, and `elementFromPoint()` finds them.
- Dragging the thumb of `<input type=checkbox switch>` toggles it.
- **`:hover` and `:active` styles:** what the mouse is over and what it presses match them, with the
  elements around them, through frames, shadow trees and labels; also after the page scrolls or
  changes under a resting mouse. Pages without such rules aren't styled again when the mouse moves.
- CSS transforms, in 2D and 3D: `transform` with all its functions, `translate`, `rotate` and
  `scale`, `transform-origin`, `transform-box`, `perspective`, `perspective-origin`,
  `transform-style: preserve-3d` and `backface-visibility`. Text, images, borders, shadows and
  frames are drawn turned, scaled or in perspective and stay sharp; clicks, the wheel, focus rings,
  find in page, `getBoundingClientRect()`, `elementFromPoint()` and `offsetX`/`offsetY` follow
  them. They change smoothly in animations and transitions, so spinners spin and zoom effects zoom.
- `abs()`, `sign()` and `progress()` in `calc()`, and angles in it.
- CSS animations and transitions: `@keyframes` and the `animation-*` properties (with several
  animations, `animation-composition`, pseudo-elements and shadow trees), the `transition-*`
  properties with reversing and interrupted transitions, `@starting-style` and
  `transition-behavior: allow-discrete` (so that dialogs, popovers and other elements can fade in
  and out), their events, and `CSSAnimation` and `CSSTransition` for `getAnimations()`. Still
  missing: properties that BannedBrowser doesn't have yet
  (such as `filter`), and timelines that follow scrolling.
- `element.animate()` and the Web Animations API: pages can animate elements and their
  pseudo-elements, and play, pause, seek, reverse, speed up, finish or cancel that, with
  `Animation`, `KeyframeEffect`, `DocumentTimeline`, `getAnimations()`, `commitStyles()`,
  `finished` and `ready` promises and `finish`, `cancel` and `remove` events. Lengths,
  percentages, numbers, colours, shadows and background positions change smoothly, with all of
  CSS's easing functions (`linear()`, `cubic-bezier()`, `steps()`) and additive effects; other
  properties flip halfway.
- `getComputedStyle()` answers for background position, size, repeat and attachment, corner
  radii, box shadows, outline and text decoration colours, `text-decoration-line`,
  `align-content`, `object-fit`, the list and table properties and lengths in
  `vertical-align`; `background-position-x` and `background-position-y` can be set alone.
  Element styles have the flow-relative attributes, such as `marginInlineStart`.
- Pages hear the wheel: a `wheel` event at the element under the pointer (in frames too), which
  can keep the browser from scrolling, so that maps and the like can use the wheel themselves.
  Passive listeners can't, nor can those on the window, the document, `<html>` and `<body>` unless
  they are added with `passive: false`; the event is `cancelable` only when someone could cancel
  it. `mousewheel` listeners hear it by that name, and WheelEvent has `wheelDelta`,
  `wheelDeltaX` and `wheelDeltaY`.
- While the wheel keeps turning at one place, what it began at keeps scrolling: a page no longer
  stops when a box or a frame comes under the pointer.
- Boxes with `overflow: auto` or `scroll` scroll: with the wheel or touchpad (the innermost box
  under the pointer that can still go that way, then the page), sideways too (or with Shift and
  the wheel), and with the arrow and page keys in a page that doesn't scroll itself. They clip
  what is positioned in them and show a thin bar for how far they are. Fragments, focus and find
  in page scroll to what is in them, also with scripts off.
- Scripts can scroll elements, `overflow: hidden` ones too: `scrollTop`, `scrollLeft`,
  `scroll()`, `scrollTo()` and `scrollBy()`, with promises, smooth scrolling and `scroll` and
  `scrollend` events at the element. `scrollIntoView()` and `focus()` scroll all that is around
  an element.
- `position: fixed`: headers, bars and dialogs stay where they are in the window or frame while
  the page scrolls, and can be clicked, focused and searched there. They don't make the page
  longer, and showing one doesn't scroll the page. Inside a transformed box they are fixed to
  that box, which `offsetParent` tells scripts (CSS Transforms 1 §3).
- Scripts can scroll a page or a frame (CSSOM View): `scroll()`, `scrollTo()`, `scrollBy()`,
  `scrollIntoView()`, `scrollTop` and `scrollLeft` of the root element,
  `document.scrollingElement`, smooth scrolling, the promises these methods return, and the
  `scroll` and `scrollend` events (for what the user scrolls, too). Focusing an element by
  script shows it.
- A page opens at the place its URL's fragment names, with `:target` styles, also with
  scripts off. The Tab key goes on from there.
- Back, Forward and Reload return to where the page was scrolled when it has to be loaded
  again, unless it sets `history.scrollRestoration` to `"manual"`. The Navigation API's
  `scroll()` and scroll behavior work.
- `offsetParent` finds the positioned ancestor, table or cell that `offsetLeft` and `offsetTop`
  are now measured from, and mouse events' `offsetX` and `offsetY` are relative to their target.
- `width` and `height: fit-content`, and `auto` margins of positioned boxes: dialogs and
  popovers are as large as what is in them, in the middle of the window (they filled it).
- The Navigation API (HTML §7.2.6): `window.navigation` with its entries, `navigate()`,
  `reload()`, `traverseTo()`, `back()` and `forward()`, transitions and activation, and the
  `navigate` event, which lets a page cancel a navigation or handle it itself with
  `intercept()` (and precommit handlers, which can redirect it). Links the user clicks and
  forms the user submits go through it too, in the tab and in frames.
- Clicking a link to a place in the same page brings that place into view and adds a history
  entry, instead of loading the page again (while scripts are on). Back and Forward between
  the entries of one page return to where it was scrolled, unless the page sets
  `history.scrollRestoration` to `"manual"`.
- The `pageshow` event, after a page's or a frame's `load`. `pagehide` now comes only to a
  document that was showing.
- `javascript:` URLs (HTML §7.4.2.3.2) run: links, `location`, iframes' `src`, `window.open()`
  and forms. The script runs in the page or frame that is navigated, if the one that asks may
  script it; a string it completes with becomes the new document, at the same address and
  without a new history entry. "Open Link in New Tab" is off for such links.
- Sandboxing (HTML §7.1.5): the `sandbox` attribute of iframes, `iframe.sandbox` and
  Content-Security-Policy's `sandbox` directive. Without the matching `allow-…` keyword, a
  sandboxed document has an opaque origin (no storage, cookies or service workers), runs no
  scripts, and can't submit forms, open popups, navigate the page around it, show dialogs or
  start downloads. Popups and tabs it opens stay sandboxed unless
  `allow-popups-to-escape-sandbox` is there.
- `document.domain` (HTML §7.1.1.1): subdomains that both set it can script each other.
- CSS Color 4 and 5: `lab()`, `lch()`, `oklab()`, `oklch()`, `color()` with its colour
  spaces, relative colours (`rgb(from …)`), `color-mix()` and `contrast-color()`. Colours
  are painted in sRGB, and computed styles hold them as 8-bit sRGB.
- The Origin interface (HTML §7.1.1): `new Origin()`, `Origin.from()` (URLs, windows, workers'
  global objects, links and posted messages), `isSameOrigin()` and `isSameSite()`.
- SVGAElement, SVGGraphicsElement, SVGAnimatedString and MathMLAnchorElement: links in SVG
  and MathML have `href` and the URL's parts.
- `nonce` (HTML §3.2.6.4): the IDL attribute has its own value, and in documents with a
  Content-Security-Policy header the content attribute is emptied, so style sheets can't
  read it.
- Colour inputs' `alpha` and `colorspace` attributes, and any CSS colour as their value.
- Enumerated ARIA attributes reflect their canonical keywords (`el.ariaBusy = 'TRUE'` reads
  back as `true`).
- `reportError()`, `HTMLLinkElement.sizes` as a DOMTokenList, media elements' `loading`,
  `DataTransfer.setDragImage()`, and `requestAnimationFrame()` in dedicated workers.
- `Integrity-Policy` and `Integrity-Policy-Report-Only`: a page can refuse scripts and style
  sheets without `integrity`, or have them reported.
- Signature-based integrity: `integrity="ed25519-…"` takes only scripts, style sheets and
  other responses signed with that key (HTTP message signatures), and a response whose own
  `Unencoded-Digest` or signature doesn't match it isn't used.
- The Reporting API: `ReportingObserver`, and reports sent to the endpoints a page's
  `Reporting-Endpoints` header names.
- Subresource Integrity for modules (the `integrity` attribute, and import maps' `integrity`
  for imported ones) and for preloads, which a request uses only if it asks for the same.
- The page's external scripts are fetched in the background, all of a page's as they are
  reached: the parser stops at the ones that block it and goes on when they have come, while
  timers, events and animation frames go on. `async` scripts and modules run as they arrive,
  `defer` ones and modules in order at the end of parsing, and script-inserted ones with
  `async` false in the order they were inserted. Scripts with `crossorigin` make CORS
  requests, and module scripts need a JavaScript MIME type.
- Render blocking (HTML §4.2.6): the head's style sheets and blocking scripts,
  `blocking=render` on scripts, links and styles, and `<link rel=expect>` hold back animation
  frames until they are in.
- `<meta http-equiv=refresh>` and the `Refresh` header (HTML §4.2.5.3), in tabs, frames and
  popups: the page goes to the URL, or loads again, once it has loaded and the time has
  passed. (With scripting off, not yet.)
- `document.referrer` in frames and popups. (A tab's own page has none yet: the browser
  doesn't send a referrer with its navigations.)
- `storage` events at the page's other windows that share a storage area. (Not yet at other
  tabs' pages.)
- QuotaExceededError, a DOMException with `quota` and `requested` (WebIDL §3.14.3).
- WindowClient's `navigate()` (Service Workers §4.2.10): a service worker navigates a frame
  or popup it controls and gets the new document's client, or null when it's another
  origin's. A browser tab's own document navigates too, but the promise rejects then.
- WheelEvent (UI Events §6.2): `deltaX`, `deltaY`, `deltaZ`, `deltaMode` and the
  `DOM_DELTA_*` constants; the test driver's `wheel` events are WheelEvents.
- `matchMedia()` and MediaQueryList (CSSOM View §4.2): `media`, live `matches`, `change`
  events from the rendering update's "evaluate media queries and report changes",
  `addListener()`/`removeListener()`, `onchange`, and MediaQueryListEvent. Media queries see
  the window's viewport and the user's `prefers-color-scheme`; a frame's viewport is its
  container's size (the runner, which has no layout, takes it from the container's
  computed `width`/`height`, and none for `display: none`).
- Close watchers (HTML §6.9): each window's close watcher manager groups the close
  watchers of open dialogs, showing auto and hint popovers and the new `CloseWatcher`
  objects (`requestClose()`, `close()`, `destroy()`, `cancel` and `close` events, an
  AbortSignal that destroys it). A close request (Escape) closes the newest group, newest
  first; watchers made without a user activation in between share a group, and a cancel
  event can only prevent the close with history-action activation to spare.
- HTMLElement's `autocapitalize` (with form owner inheritance), `autocorrect` (off for
  URL, e-mail and password inputs) and `writingSuggestions` (inherited from the parent
  element) (HTML §6.8).
- `MessageEvent.initMessageEvent()`, and MessageEvent's `ports` is a frozen array that
  takes the MessagePorts given to the constructor.
- `getSVGDocument()` on iframe, embed and object, and object's `contentDocument` and
  `contentWindow` (null: no content navigable is made for an object element yet).
- BarProp is an interface (`window.toolbar instanceof BarProp`), `clientInformation` is a
  [Replaceable] accessor, and `HTMLVideoElement.videoWidth` / `videoHeight` (0: no video
  is decoded, so readyState stays HAVE_NOTHING).
- `CanvasRenderingContext2D.imageSmoothingQuality` (a hint; smoothing doesn't vary by it),
  and the obsolete `window.captureEvents()` / `releaseEvents()`, which do nothing.
- Navigator is an interface (HTML §8.9.1): its members are brand-checked prototype
  attributes, with UserActivation, empty PluginArray and MimeTypeArray (no PDF viewer,
  §8.9.1.6), Plugin and MimeType; `registerProtocolHandler()` is on the prototype only in
  secure contexts; `window.external` is an External object.
- `document.lastModified`, `hidden` and `visibilityState` (a window's document is visible,
  others hidden), `designMode`, and the `execCommand()` / `queryCommand*()` family, which
  answers as for unsupported commands (no editing commands yet).
- Timed text tracks (HTML §4.8.11.11, WebVTT): `textTracks` and `addTextTrack()`,
  TextTrackList (`addtrack`, `removetrack`, `change`), TextTrack (`mode`, `cues`,
  `activeCues`, `addCue()`, `removeCue()`), TextTrackCueList, VTTCue with its settings and
  `getCueAsHTML()`, VTTRegion, and `<track>` elements: their tracks, automatic selection of
  `default` tracks, `readyState`, and loading their WebVTT files through Fetch (`load` or
  `error`). The WebVTT parser reads cues, timings, settings and cue text markup (WebVTT §6);
  regions and style blocks are read past. No cue becomes active without a media timeline.
- Media elements' DOM interface without playback (HTML §4.8.11): network and ready states,
  the media element load algorithm and the resource selection algorithm (with "await a
  stable state" at the microtask checkpoint), `play()`, `pause()` and their promises,
  `volume`, `muted`, the playback rates, `currentTime`, `srcObject` (Blob), `getStartDate()`,
  pausing when removed from the document, MediaError, TimeRanges, empty AudioTrackList and
  VideoTrackList, and TrackEvent. No media format is supported yet (`canPlayType()` gives
  ""), so every resource fails with MEDIA_ERR_SRC_NOT_SUPPORTED and `play()` rejects with
  NotSupportedError; playback is milestone I.
- The CSSOM's style sheets (CSSOM §6): `document.styleSheets` and `ShadowRoot.styleSheets`,
  `sheet` on `<style>` and `<link>`, CSSStyleSheet (`cssRules`, `insertRule()`,
  `deleteRule()`, the legacy `addRule()`/`removeRule()`, `media`, `disabled`, `title`,
  `ownerNode`, `href`; cross-origin sheets hide their rules), constructable sheets with
  `replace()`/`replaceSync()`, CSSRuleList, MediaList, and the rule interfaces: CSSStyleRule
  (`selectorText`, `style`), CSSMediaRule, CSSSupportsRule, CSSImportRule (with its imported
  `styleSheet`), CSSFontFaceRule, CSSNamespaceRule and the grouping rules. Script's edits
  restyle the page.
- `adoptedStyleSheets` on documents and shadow roots (CSSOM §6.2.2): an ObservableArray of
  constructed sheets of the same document, applied after the tree's own sheets and
  restyling as the array or its sheets change; a constructed sheet's `baseURL` resolves
  its URLs.
- The `CSS` namespace: `CSS.escape()` and `CSS.supports()`.
- `<style>` elements fire `load` once their style sheet is made (HTML §4.2.6), after its
  `@import`s have loaded and before the window's load event.
- CSSImportRule's `layerName` and `supportsText` (CSS Cascade 5 §6.4.1), with `layer`,
  `layer(name)` and `supports()` kept and serialized; a false `supports()` condition
  imports no style sheet.
- Namespace prefixes in selectors (Selectors 4 §5.3, §6.2): a style sheet's `@namespace`
  rules declare the default namespace and the prefixes its `ns|E`, `*|E` and `|E` selectors
  use, in the cascade and the CSSOM (`insertRule()`, `selectorText` and their serialization).
- CSSPageRule (CSSOM §6.4.6): `@page` rules keep their page selectors (CSS Paged Media
  §4.1) and declarations; `selectorText` and `style`.
- CSSKeyframesRule and CSSKeyframeRule (CSS Animations §6): `name`, `cssRules`, the indexed
  keyframes, `appendRule()`, `findRule()`, `deleteRule()`, `keyText` and `style`.
- The AnimationEvent and TransitionEvent constructors. and `unregisterProtocolHandler()` in secure contexts
  (HTML §8.8.1.3: the scheme, `%s` and same-origin checks; no handler is registered yet),
  `taintEnabled()`, `window.clientInformation`, and `productSub` matching the Gecko
  compatibility mode that `vendor` "" selects.
- `document.all` (HTML §16.3.4): an HTMLAllCollection that is `[[IsHTMLDDA]]` (typeof
  "undefined", falsy, `== null`), with indexed and "all"-named properties, `item()`,
  `namedItem()` and a legacy caller; bb-js host objects can now be callable.
- Heading levels (HTML §4.3.11.1): `headingoffset`/`headingreset` and the `:heading` and
  `:heading(…)` pseudo-classes.
- `:read-write`/`:read-only` follow HTML §4.16.3: mutable text inputs, textareas and
  editable content (contenteditable) are read-write, everything else read-only.
- Attribute selectors match the values of HTML's case-insensitive attributes (HTML §4.16.2,
  the full list) ASCII case-insensitively only on HTML elements in HTML documents, and the
  `s` flag forces case-sensitive matching; `new Document()` is an XML document.
- WebIDL operations called with fewer arguments than their shortest overload takes throw a
  TypeError before they run (WebIDL §3.7.6): bb-js natives carry a minimum argument count,
  which `bb-webapi`'s operation helper sets to the operation's length.
- Directionality (HTML §3.2.6.4) and the `:dir()` pseudo-class: an element's `dir`, `dir=auto`
  from the first strong character of its text (skipping bdi, script, style, textarea and
  elements with their own `dir`, and taking the host's direction at a slot) or of a text
  control's value, a bdi's own text, and otherwise its parent's or shadow host's direction.
- More of HTML's IDL: `fetchPriority` (img, link, script), link `imageSizes` and
  `imageSrcset`, input `alpha` and `colorSpace`, `headingOffset`/`headingReset`, embed, input
  and marquee spacing, marquee `behavior`/`direction`, source `width`/`height`, `map.areas`,
  the HTMLOrSVGElement members (`dataset`, `nonce`, `tabIndex`, `autofocus`) on SVG and
  MathML elements, and the `onbeforematch`, `oncontextlost`, `oncontextrestored`,
  `onsecuritypolicyviolation`, `onwebkit*`, `onpagereveal` and `onpageswap` handlers.
- Reflection (HTML §2.6.1): enumerated attributes limited to known values (with missing and
  invalid value defaults, nullable `crossOrigin`) for `referrerPolicy`, `crossOrigin`,
  `formEnctype`, `formMethod`, `decoding`, `preload`, `scope`, track `kind`, `inputMode` and
  `enterKeyHint`; `[LegacyNullToEmptyString]` colour and spacing attributes; `size`,
  `cols` and `rows` limited to positive numbers; and the obsolete attributes of HTML §16.3.4
  (`hspace`, `longDesc`, `ch`/`chOff` over `char`/`charoff`, marquee's attributes, …).
- Document's named properties (HTML §3.1.6): `document[name]` gives the named embed, form,
  iframe (its WindowProxy), img or object, or an HTMLCollection of several, overriding the
  prototype's members; `document.dir` and the legacy `fgColor`, `bgColor`, `linkColor`,
  `vlinkColor` and `alinkColor`.
- Selects (HTML §4.10.7): `selectedOptions`, `showPicker()` (which also needs the select to
  be rendered), `datalist.options`, `input.list`, `option.form` (its select's form) and
  `output.form`.
- Forms (HTML §4.10): HTMLFormElement's indexed and named properties (its controls by id
  and name, then its img elements, then its past names map; named properties override the
  prototype's, so a control named "submit" hides `submit()`), HTMLFormControlsCollection and
  RadioNodeList (`value`), `document.getElementsByName()`, the `autocomplete` IDL attribute
  from the autofill processing model, the form's enumerated `autocomplete`, `action` and
  `formAction` that fall back to the document's URL, `minLength`/`maxLength` limited to
  non-negative numbers, `option.label` falling back to the text, `legend.form`, objects'
  `form`, and input `showPicker()` (activation, cross-origin and mutability checks).
- Script form submission constructs the entry list with the `formdata` event (so its
  listeners' entries are submitted) and honours the constructing-entry-list flag; file names
  normalize line breaks in urlencoded and text/plain bodies.
- Every input element but a hidden one has activation behavior, so a click listener that
  changes an input's type to submit submits the form.

- The text control selection API (HTML §4.10.18.4) on textareas and text, search, url, tel
  and password inputs: `selectionStart`, `selectionEnd`, `selectionDirection`,
  `setSelectionRange()`, `setRangeText()` (with its select modes) and `select()`, with a
  coalesced `select` event. A value that changes moves the cursor to the end; a type change
  that makes the API apply starts it at the beginning.
- HTMLInputElement's `valueAsNumber`, `valueAsDate`, `stepUp()` and `stepDown()` (HTML
  §4.10.5.4) for number, range, date, month, week, time and datetime-local inputs, with the
  number and date conversions of each type; `indeterminate` (and `:indeterminate` for
  checkboxes and value-less progress elements); range values default to the middle of the
  range and are clamped and stepped; datetime-local values are normalized ("T", shortest
  time); cloned inputs and textareas keep their value and checkedness with their dirty flags.
- The dialog element (HTML §4.11.4, `dialog.rs`): `show()`, `showModal()`, `close()` and
  `requestClose()`, `returnValue`, `closedBy`, `beforetoggle`/`toggle`, `cancel` and
  `close` events, the dialog focusing steps (autofocus, then the first focusable
  descendant, else the dialog) and focus restoration, modal dialogs (`:modal`, which also
  matches fullscreen elements, and the rest of the document inert while one is open),
  close requests (Escape, going to the newest dialog or popover) with history-action
  activation deciding whether `cancel` can be canceled, light dismiss for `closedby=any`,
  `method=dialog` form submission, and the `show-modal`, `close` and `request-close`
  commands.
- Invoker commands (HTML §4.10.6, `command.rs`): HTMLButtonElement's `command` and
  `commandForElement`, the CommandEvent interface (`oncommand`), and button activation that
  fires a cancelable `command` event at the `commandfor` element and runs `show-popover`,
  `hide-popover` and `toggle-popover` (custom `--` commands only fire the event). A button's
  missing or invalid `type` is the Auto state (Button with `command` or `commandfor`; in a
  form, such a button does nothing). ToggleEvent's and CommandEvent's `source` is retargeted
  across shadow trees and must be an Element.
- Popovers (HTML §6.12, `popover.rs`): the `popover` attribute (auto, manual and hint),
  `showPopover()`, `hidePopover()` and `togglePopover()` with a `source`, cancelable
  `beforetoggle` and coalesced `toggle` events (ToggleEvent's `source`, `onbeforetoggle`),
  the auto and hint popover stacks (nested popovers, an auto popover inside a hint joining
  the hint stack), focusing a popover's autofocus delegate and restoring focus,
  `:popover-open` with the UA style sheet's popover rules, light dismiss (a press outside,
  Escape), hiding on removal or when the attribute changes, and `popovertarget` invokers on
  buttons (`popoverTargetElement`, `popoverTargetAction`).
- Form control values and labels: HTMLProgressElement's `value`, `max` and `position`
  (HTML §4.10.13), HTMLMeterElement's `value`, `min`, `max`, `low`, `high` and `optimum`
  (HTML §4.10.14), HTMLOutputElement's `defaultValue` (with its default value override,
  cleared by a form reset), `value`, `type` and `htmlFor` (HTML §4.10.12), and `labels` on
  every labelable element (a live NodeList, HTML §4.10.4). An HTMLOptionsCollection
  interface for `select.options`, with a settable `length`, `add()`, `remove()`,
  `selectedIndex` and an indexed setter; `select.length` is settable too (HTML §2.6.3).
- HTMLElement's `translate`, `draggable`, `spellcheck`, `contentEditable` and
  `isContentEditable`; HTMLMetaElement's `httpEquiv`; settable `text` on HTMLAnchorElement
  and HTMLTitleElement (and `text` of title and script elements is their child text
  content). A label that can't take focus passes `focus()` on to its labeled control.
- Legacy `-webkit-` aliases in inline styles (`-webkit-filter`, `-webkit-transform`,
  `-webkit-transition`, `-webkit-box-shadow`, `-webkit-appearance`; CSS Cascade 4 §2.1) set,
  read and serialize as their unprefixed property, and `style.webkitFilter` exists.
- A parser-blocking classic script consumes a matching preload's response (HTML §4.6.7),
  waiting for it if it is still loading, instead of fetching the script again.
- The table API (`tables.rs`, HTML §4.9): HTMLTableElement's `caption`, `tHead`, `tFoot`
  (with their create and delete methods), `tBodies`, `createTBody()`, `rows`,
  `insertRow()` and `deleteRow()`; HTMLTableSectionElement's `rows`, `insertRow()` and
  `deleteRow()`; HTMLTableRowElement's `rowIndex`, `sectionRowIndex`, `cells`,
  `insertCell()` and `deleteCell()`; HTMLTableCellElement's `cellIndex`. Changes go
  through the DOM's insert and remove algorithms (mutation records, custom element
  reactions). `colSpan` and `span` are clamped to [1, 1000] and `rowSpan` to [0, 65534]
  (a new clamped `unsigned long` reflection).
- Transferable streams (Streams §4.2, §5.2, §6.2 transfer steps, §8 cross-realm
  transforms): a ReadableStream, WritableStream or TransformStream in a `postMessage`
  transfer list is piped through a cross-realm transform over a new MessageChannel, whose
  port is transferred and becomes the stream on the other side (in a frame, worker,
  shared worker or service worker). A locked stream can't be transferred, and a stream
  can't be cloned without being transferred (DataCloneError). A MessageEvent's `ports`
  holds only the MessagePorts among the transferred objects. bb-js gains
  `Vm::host_platform_object` (ordinary objects a host implements in script aren't
  serializable), and transferables need not be host objects.
- Preload, prefetch and modulepreload links (`preload.rs`, HTML §4.6.7), when the
  embedder doesn't load the page's subresources itself: a preload fetches with the
  destination its `as` gives (media and plugin destinations aren't preloaded), a
  potential-CORS request, initiator type `link`, and fires `load` unless the fetch was a
  network error; a prefetch fires `load` for an ok status; a module preload is a CORS
  fetch with initiator type `other` that needs an ok JavaScript response, and a
  destination that isn't script-like fires `error` without a fetch. A type that doesn't fit
  the destination isn't fetched. None of them delays the load event. A preload's
  response goes into the document's map of preloaded resources: the next request with
  its preload key (URL, destination, mode, credentials mode) consumes it instead of
  fetching, without an entry of its own; requests made through the embedder (parser
  scripts) don't consume it.
- `relList` on HTMLLinkElement, HTMLAnchorElement, HTMLAreaElement and HTMLFormElement (a
  DOMTokenList over `rel` that supports the link types each processes), and
  HTMLLinkElement's `as` reflected limited to known values.
- `blocking` on HTMLScriptElement, HTMLLinkElement and HTMLStyleElement (HTML §2.6.4): a
  [SameObject, PutForwards=value] DOMTokenList over the `blocking` attribute, whose only
  supported token is `render`. DOMTokenList now serves attributes other than `class`.
- Stylesheet links through Fetch (`stylesheet.rs`): when the embedder doesn't load the
  page's style sheets itself (`Embedder::preloads_stylesheets`; bb-engine does), a
  connected `<link rel=stylesheet>` fetches its style sheet (destination `style`,
  initiator type `link`, a CORS request with `crossorigin`), delays the document's load
  event, and fires `load` for an ok `text/css` response (any type for a CORS-same-origin
  one in quirks mode) or `error`. A parser-inserted link in the head is render-blocking.
  Changes to `href`, `rel`, `crossorigin`, `referrerpolicy`, `type` or `disabled` fetch again.
  A loaded sheet's `@import`s are fetched in turn (initiator type `css`; a cycle or
  repeat isn't fetched again, 64 at most), and the link's `load` waits for them; the
  imports of a CORS-cross-origin sheet aren't reported to Resource Timing.
  The parser's style sheets block scripts: before a parser-inserted script runs, the
  parser waits (taking the network's answers) until the links it inserted have loaded.
- Resource Timing for frame navigations: a navigation an iframe or frame (or its
  document's script) starts gets a PerformanceResourceTiming entry in the parent
  (`initiatorType` `iframe` or `frame`) when its response ends, if it passes the timing
  allow check. A cross-origin iframe without Timing-Allow-Origin reports HTML's fallback
  entry (start and end only) at its load event. Responses that make no document
  (downloads) aren't reported.
- Event Timing (`event_timing.rs`): PerformanceEventTiming entries for trusted input
  events in windows (the `event` and `first-input` entry types; `processingStart`,
  `processingEnd`, `cancelable`, `target` (null once disconnected), `interactionId`, and the
  tentative `targetSelector`), with durations measured to the next rendering update and
  rounded to 8 ms. Observers get entries of at least their `durationThreshold` (104 ms by
  default, 16 at least); entries of 104 ms or more are buffered for `buffered` observers but
  not on the performance timeline. A pointerdown's entry waits for its pointerup (or
  pointercancel or contextmenu), whose click shares its interaction id, as a keydown's
  keypress and keyup share theirs. `performance.eventCounts` (EventCounts, a maplike) and
  `performance.interactionCount`.
- Paint Timing: PerformancePaintTiming entries (`first-paint`, `first-contentful-paint`,
  the `paint` entry type, `paintTime`; `presentationTime` is null) marked in the
  rendering update (`paint.rs`). Without a layout in bb-webapi, what painted comes from
  the document and the embedder's computed styles: an element is rendered unless it or an
  ancestor is `display: none` or `opacity: 0`, or it isn't `visibility: visible`; first
  paint is the first rendered background or content, first contentful paint the first
  rendered non-whitespace text, available image, SVG, canvas with a context, background
  `url()` image or text control value. Positions and transforms aren't considered.
- bb-style serializes `background-image` among the computed values (`url("…")` or a
  gradient per layer, or `none`), so getComputedStyle reports it.
- `window.stop()` (HTML "stop loading"): the window's ongoing navigation is dropped and
  its document, and its frames' documents, are aborted: every fetch in flight that isn't
  keepalive ends as a network error (fetch() rejects, XHR fires `error`, images and
  scripts fail; a later answer from the network is dropped), and each EventSource's
  connection fails.
- Server Timing: resource and navigation entries have `serverTiming`, a frozen array of
  PerformanceServerTiming objects (name, duration, description) parsed from the
  response's `Server-Timing` headers (the first `dur` and `desc` of each metric count;
  malformed parts are skipped), and empty when the response fails the timing allow
  check.
- Resource Timing entries for parser-inserted and module scripts (through
  `Embedder::fetch_script_response`, which gives the script's response with its source),
  and `renderBlockingStatus` "blocking" for render-blocking scripts (`blocking=render`,
  or a classic script without `async` or `defer` before the body).
- `Embedder::preloads_images`: an embedder that loads the page's images itself (bb-engine)
  hands them to img elements; others leave img loads to Fetch, with their CORS checks,
  headers and resource timing entries (the WPT runner now does).
- Navigation Timing (Level 2, and the legacy Level 1 interfaces): each window has a
  PerformanceNavigationTiming entry (`getEntriesByType('navigation')`, the `navigation`
  entry type for PerformanceObserver), plus `performance.timing` (PerformanceTiming) and
  `performance.navigation` (PerformanceNavigation).
  - The entry's fetch phases come from the navigation's fetch: a frame's from
    `net::fetch_now_navigate` (its hops, the final response's transport timing, sizes,
    status and content encoding), a top-level document's from the embedder
    (`Window::set_navigation`). Redirects count, with their times, when every redirect is
    same origin with the document or passes the timing allow check for its origin.
  - Its load timing (DOM interactive, DOMContentLoaded, DOM complete, the load event)
    is recorded as the document loads; `document.open()` doesn't move it. After the load
    event the entry goes to observers.
  - The type is `navigate`, `reload` (location.reload(), or a reload in the shell) or
    `back_forward` (a history traversal, or Back/Forward in the shell).
  - Navigating a frame now unloads its previous document (`pagehide` and `unload`). Their
    times are the new document's unload timing when both documents and every redirect
    are same origin.
  - Each window's time origin is now its navigation's start (High Resolution Time §4), so
    a frame's `performance.now()`, event timestamps and animation frame times count
    from when its navigation began.
- `Document.onreadystatechange` and `onvisibilitychange`.
- `Date` follows the embedder's clock (bb-js `Vm::clock`; bb-webapi sets it to the
  embedder's time origin plus `now_ms()`), so `Date.now()` and `performance.timeOrigin +
  performance.now()` agree, as in a browser. A File's default `lastModified` (and a
  FormData entry's from a Blob) reads the same clock (`Vm::date_now`).
- IndexedDB 3.0 (`indexedDB`, IDBFactory, IDBOpenDBRequest, IDBDatabase, IDBTransaction,
  IDBObjectStore, IDBIndex, IDBCursor, IDBCursorWithValue, IDBKeyRange,
  IDBVersionChangeEvent), in windows and workers, plus the draft's `getAllRecords()`,
  IDBRecord and IDBGetAllOptions (`getAll({query, count, direction})`).
  - Databases live in memory for the process, by storage key (origin and storage
    partition, so private windows get their own); an opaque origin gets a SecurityError.
    They don't persist across runs yet.
  - Opening and deleting run the spec's connection queues across windows and workers:
    `versionchange` to the other connections, `blocked` while they stay open, upgrade
    transactions with `upgradeneeded`, VersionError for a lower version, and
    `databases()`.
  - Transactions are active only during the task or request event that created them and
    commit on their own once their requests are answered (or on `commit()`). They are
    scheduled by scope (read-only ones overlap; read/write ones and upgrades wait).
    `abort()`, an uncanceled request error or a throwing listener aborts one. An abort
    undoes its writes and, for an upgrade, the connection's version, store and index
    names and the handles' deleted states; its events are queued.
  - Keys and key paths follow §2.5 and §7 (numbers, dates, strings, binary, arrays;
    in-line keys, key generators up to 2^53, injection into the value, multiEntry and
    unique indexes). `createIndex()` indexes existing records in the transaction's
    request order, and a uniqueness clash aborts the transaction with ConstraintError.
    Requests placed before a store's rename or deletion still reach that store. A failed
    store leaves the key generator unchanged.
  - Cursors iterate in the four directions, with `continue()`, `continuePrimaryKey()`,
    `advance()`, `update()` and `delete()`, seeking through the ordered records.
- Resource Timing: fetch(), XMLHttpRequest, image, font and script requests that go through
  the Fetch layer get PerformanceResourceTiming entries.
  - bb-net records when each phase of an exchange happened (`Response::timing`: lookup,
    connect, TLS, request, first byte, end, and the encoded body size). The embedders
    pass these to bb-webapi as offsets from when they handed over the request
    (`HttpResponse::timing`).
  - The entry's phases are clamped to the fetch's span. Redirects get `redirectStart` and
    `redirectEnd`.
  - The timing allow check (Timing-Allow-Origin, on every response of the chain, before
    CORS filtering) guards the phases, `nextHopProtocol`, `deliveryType` and
    `transferSize`. Sizes, `responseStatus`, `contentType` and `contentEncoding` are
    exposed for CORS-same-origin responses.
  - Network errors get zeroed entries.
  - The resource timing buffer follows the spec: 250 entries, `setResourceTimingBufferSize()`,
    `clearResourceTimings()`, a secondary buffer, and `resourcetimingbufferfull`. Observers
    learn about dropped entries through `droppedEntriesCount`.
  - Stylesheets, frames, parser-blocking scripts and other element loads that don't go
    through the Fetch layer have no entries yet.
- The Performance interface (High Resolution Time), the Performance Timeline and User
  Timing, in windows and workers. `performance` is a Performance object (an EventTarget):
  - `now()`, `timeOrigin` and `toJSON()`, coarsened to 100 µs (High Resolution Time's
    "coarsen time"; nothing here is cross-origin isolated, and `crossOriginIsolated` is
    now false).
  - `mark()`, `measure()` (mark names, timestamps, and the options dictionary with
    `start`, `end`, `duration` and a structured-cloned `detail`), `clearMarks()`,
    `clearMeasures()`, and `getEntries()`, `getEntriesByType()` and
    `getEntriesByName()`, sorted by start time.
  - PerformanceEntry, PerformanceMark (with its constructor), PerformanceMeasure,
    PerformanceObserver (`observe()` with `entryTypes`, or with `type` and `buffered`,
    `disconnect()`, `takeRecords()`, and the frozen `supportedEntryTypes`) and
    PerformanceObserverEntryList. Observers are called from one queued task per batch.
  - Event `timeStamp`s are coarsened the same way, so they compare with
    `performance.now()`.
  - Navigation Timing's attribute names can't be mark names in a window. In
    `measure()` such a name stands for that `performance.timing` value (InvalidAccessError
    while it's 0), ahead of a worker's marks of the same name.
- EventSource (HTML §9.2, server-sent events), in windows and workers. bb-net can now
  stream a response (`Request::stream`): the final response's head goes to a sink as soon
  as it arrives and its body piece by piece, over HTTP/1.1 (chunked, Content-Length or
  close-delimited) and HTTP/2, with the sink able to stop it; a content-coded body is
  decoded and handed over at the end, and streamed responses bypass the HTTP cache.
  Each EventSource runs on a thread: it drives Fetch's CORS and redirect steps hop by hop
  (credentials per `withCredentials`, `Accept: text/event-stream`, no-store), checks for
  a 200 `text/event-stream` response, parses the stream as it arrives (UTF-8, one leading
  BOM, CR/LF/CRLF lines, `event`, `data`, `id`, `retry`), and re-establishes the
  connection after the reconnection time with the UTF-8 `Last-Event-ID`. A wrong status
  or type and CORS failures close it. Engines send `Last-Event-ID` on a cross-origin
  reconnection without a preflight, and so does BannedBrowser.
- WebSocket and CloseEvent (WebSockets Standard), in windows and workers. bb-net's `ws`
  module is a WebSocket client (RFC 6455): the opening handshake as Fetch §7.1 asks
  (Origin, subprotocols, cookies, URL credentials as Basic authorization, CONNECT through
  proxies, HTTP/1.1-only ALPN for wss:), masked framing with fragmentation, ping/pong and
  the closing handshake, and failing the connection on protocol errors (1002), bad UTF-8
  (1007) and oversized messages (1009). Each WebSocket runs its connection on a thread;
  the page sees `open`, `message` (text, Blob or ArrayBuffer), `error` and `close` as
  tasks, `bufferedAmount` drains as data reaches the network, one connection per host
  and port is established at a time (RFC 6455 §4.1), the handshake's cookies are stored
  in the task that fires `open`, and blocked ports and ws: from secure contexts fail
  without connecting. bb-crypto gains SHA-1 for `Sec-WebSocket-Accept`. WebSockets over
  HTTP/2 or HTTP/3 and WebSocketStream are not supported.
- Unhandled promise rejections (HTML §8.1.4.7): bb-js's HostPromiseRejectionTracker, the
  `unhandledrejection` event (cancelable; otherwise "Uncaught (in promise)" on the console)
  after a microtask checkpoint for rejected promises still without handlers,
  `rejectionhandled` for those handled later, and PromiseRejectionEvent, in windows and
  workers.
- Partitioned cookies (CHIPS): a `Partitioned` cookie (Secure only) is kept under the
  top-level site it was set in and goes only with requests under that site. Requests carry
  their client's site for cookies (`HttpRequest::site_for_cookies`: the top-level window's
  URL, a top-level navigation's own URL), which bb-engine uses for SameSite and partitions.
  The profile database moves to schema version 2 (a cookie's partition is part of its key);
  version 1 profiles are migrated when opened.
- Referrers for workers' scripts (HTML §10.2.4 "run a worker"): the entry script request
  has the creating document as referrer, with its referrer policy; a worker's scripts then
  have the worker's URL as referrer. A module worker's static imports use the creator's
  policy and its dynamic imports and `importScripts()` the worker's own, from its script's
  Referrer-Policy header. Frame and window documents take their policy from their
  response's Referrer-Policy header too (a `<meta name=referrer>` still wins).
- Service worker static routes (Service Workers §4.5.1 and Handle Fetch): `InstallEvent.addRoutes()`
  with RouterRule conditions (`urlPattern`, `requestMethod`, `requestMode`,
  `requestDestination`, `runningStatus`, `or`, `not`), Verify Router Condition and the
  registration limit; requests and navigations that match a rule go to the network or are
  answered from the Cache API (a named cache or all caches), or go to the fetch handler.
  A service worker records whether it handles fetch events after its script first runs.
  The `race-network-and-fetch-handler` source doesn't race yet: the fetch handler answers.
- URLPattern (URL Pattern Standard): constructor strings and URLPatternInit dictionaries
  with base URLs, components canonicalized through the URL parser, `test()`, `exec()` with
  named and numbered groups, `ignoreCase` and `hasRegExpGroups`, in windows and workers.
  WPT now covers `urlpattern/`; the tentative `compareComponent()` and `generate()`
  proposals are not implemented.
- CORS-mode image requests and canvas origin-clean flags (HTML §2.5.4, §4.12.5): an img
  with `crossorigin` makes a CORS request (a failed CORS check is a load error), and an
  image from an opaque response (a cross-origin no-cors image, or a service worker's
  opaque answer) is CORS-cross-origin. Drawing it, a pattern made from it or a tainted
  canvas or ImageBitmap taints a canvas; then `getImageData()`, `toDataURL()`, `toBlob()`
  and `convertToBlob()` throw a SecurityError, ImageBitmaps made from it carry the flag,
  and they can't be cloned or transferred. A page controlled by a service worker sends its
  images to the worker rather than using images the embedder already decoded.
- Fetch Metadata request headers (Fetch Metadata §2): `Sec-Fetch-Site`, `Sec-Fetch-Mode`
  and `Sec-Fetch-Dest` on requests to potentially trustworthy URLs, from `fetch()`, XHR,
  images, scripts, fonts, navigation preloads and frame navigations; the site is the least
  related URL of the redirect chain. The document's referrer policy (`<meta
  name=referrer>`, legacy keywords included) is the default for its requests (Fetch §4.1
  main fetch step 8), and a frame navigation or form submission sends the source
  document's URL as its referrer.
- Service worker navigation preload (Service Workers §3.6, Handle Fetch step 22):
  `registration.navigationPreload` (`enable()`, `disable()`, `setHeaderValue()`,
  `getState()`, in windows and workers), and a navigation's `FetchEvent.preloadResponse`:
  the worker's thread fetches the navigation with `Service-Worker-Navigation-Preload` and
  manual redirects. A worker's opaque-redirect answer to a frame navigation is followed
  (each hop offered to service workers again). `Request.isReloadNavigation` and
  `isHistoryNavigation` exist (false for script-made requests).
- Error after response: a body that breaks after the response head (a malformed chunk, a
  connection closing early) no longer fails the whole request. bb-net returns the head
  and what arrived, marked incomplete (and doesn't cache it); fetch() resolves, and its
  body stream errors with a TypeError after those bytes. XHR, scripts, workers' scripts,
  images and fonts treat it as a network error.
- CSS-connected font faces (CSS Font Loading §2.3): a document's `@font-face` rules (in its
  `<style>` sheets) are FontFaces at the start of `document.fonts`, which `add()` refuses,
  `delete()` keeps and `clear()` leaves. One starts loading once an element with text uses
  its family, so `document.fonts.ready` waits for it, and canvas text then draws with it.
- Canvas 2D text styles: `letterSpacing` and `wordSpacing` take any CSS length unit and
  keep it, so font-relative spacing follows the font; word spacing applies after word
  separators. `fontKerning`, `fontStretch`, `fontVariantCaps` and `textRendering` keep
  their enum values (they don't change rendering yet).
- The CSS Font Loading API in windows and workers: FontFace (family, the ten descriptors
  with their CSS Fonts grammars, string `src` lists of url()/local() and binary sources,
  `status`, `loaded`, `load()`), FontFaceSet (`document.fonts`, `self.fonts` and
  constructed sets: setlike members, `add`/`delete`/`clear`, `ready`, `status`, `check()`,
  `load()`, loading/loadingdone/loadingerror events) and FontFaceSetLoadEvent. Font URLs
  are fetched as CORS requests with destination "font"; TrueType/OpenType and WOFF 1.0
  data load into the font system. Canvas text resolves families in the loaded faces of
  its document's (or worker's) FontFaceSet first, so a page's web fonts don't leak into
  other pages. WPT fetches `fonts/` for the canvas tests.
- OffscreenCanvas in windows and workers (HTML §4.12.5.3): the constructor, `width`/`height`
  (a new size resets a 2D context), `getContext("2d" | "bitmaprenderer")` with
  OffscreenCanvasRenderingContext2D (the canvas element context's members over the same
  drawing model), `transferToImageBitmap()`, `convertToBlob()` (PNG), transfer to workers
  (the original is detached), and `transferControlToOffscreen()`: the canvas element becomes
  a placeholder that shows the OffscreenCanvas's bitmap from each rendering update, and its
  `width`/`height` setters throw. OffscreenCanvases are image sources for `drawImage()`,
  patterns and `createImageBitmap()`. ImageBitmapRenderingContext for canvas elements and
  OffscreenCanvases (`transferFromImageBitmap()`, `alpha: false`). Workers also get
  CanvasGradient, CanvasPattern and TextMetrics. The 2D context reads every
  CanvasRenderingContext2DSettings member in WebIDL order. WPT now covers
  `html/canvas/offscreen/`.
- Wide-gamut canvases and colour-managed images: bb-image reads ICC profiles' matrix/TRC
  model (RGB and grey; `curv` and `para` curves) from PNG `iCCP` (and `gAMA` with `cHRM`),
  JPEG and WebP, converts page images to sRGB, and keeps the profile for canvases. Canvas
  contexts take `colorSpace` ("srgb", "srgb-linear", "display-p3", "display-p3-linear")
  and `colorType: "float16"` (extended-range storage); colours, gradients, shadows, images,
  patterns and ImageData (with its `colorSpace`) are converted to the context's space;
  ImageBitmaps keep their image's colour space (`colorSpaceConversion: "none"` drops it)
  and are now serializable and transferable.
- The streaming HTML insertion methods (HTML §8.5.3): `streamHTML()`,
  `streamAppendHTML()`, `streamPrependHTML()`, `streamBeforeHTML()`, `streamAfterHTML()`,
  `streamReplaceWithHTML()` and their Unsafe forms return a WritableStream whose strings
  are parsed and inserted as they arrive. The fragment parser inserts straight into the
  target, through the insertion target redirection map, and sanitizes as it inserts;
  the stream errors with a "HierarchyRequestError" once its reference child moves away.
  Text added to an existing Text node queues a characterData record, nodes the sanitizer
  removed never load images, and with `runScripts` scripts run as they close (external
  defer and module scripts once the stream closes). bb-html's tokenizer can take open
  input: it waits at the end of what it has (also inside markup declarations, DOCTYPE
  keywords and character references) instead of treating it as end-of-file.
- A script element's "force async" flag (HTML §4.12.1): `async` is true for scripts made
  by script (`createElement`, `runScripts`) until the `async` setter or an added `async`
  attribute clears it; the parsers clear it for theirs. Script-inserted async external
  classic scripts are fetched in the background and run as soon as they arrive, not in
  insertion order.
- The HTML Sanitizer and the HTML insertion methods (HTML §8.5.2, §8.6):
  - The Sanitizer interface: its configuration is canonicalized and validated, `get()`
    sorts it, and `allowElement()`, `removeElement()`, `replaceElementWithChildren()`,
    `allowAttribute()`, `removeAttribute()`, the processing instruction methods,
    `setComments()`, `setDataAttributes()`, `setJavascriptURLs()` and `removeUnsafe()`
    change it as the standard says.
  - The built-in safe default configuration (each HTML element's sanitization category,
    and the MathML and SVG table) and the safe baseline.
  - `setHTML()`, `appendHTML()`, `prependHTML()` and their Unsafe forms on Element and
    ShadowRoot; `beforeHTML()`, `afterHTML()`, `replaceWithHTML()` and their Unsafe forms on
    Element and CharacterData; options to `Document.parseHTML()` and `parseHTMLUnsafe()`.
  - The safe methods always remove script-capable markup. The Unsafe ones sanitize only
    with a `sanitizer`, and run inserted scripts only with `runScripts` (a script the end
    of the input closed never runs).
  - The parsed tree is sanitized before its nodes reach the page, so removed elements
    run no constructors and load nothing. Text on both sides of a removed element merges,
    as the parser would.
  - The streaming methods and Trusted Types are missing.
- DeviceOrientationEvent and DeviceMotionEvent (Device Orientation §4.1–4.2, in secure
  contexts), with DeviceMotionEventAcceleration and DeviceMotionEventRotationRate made
  from the init dictionaries; `document.createEvent()` knows them. There are no sensors,
  so the browser never fires them, and `requestPermission()` is missing.
- WebIDL details: URL, URLSearchParams, `DOMMatrix.setMatrixValue()`,
  `DOMRectList.item()` and `CharacterData.substringData()` throw a TypeError when called
  with too few arguments; default `toJSON()` results of the geometry interfaces have
  enumerable properties (and DOMRect's edges are NaN when a size is, as its getters now
  are too); `DOMMatrix.fromMatrix.length` is 0; and the `[LegacyWindowAlias]` names
  `webkitURL`, `SVGPoint`, `SVGRect` and `SVGMatrix` exist on Window.
- A DOMParser makes its documents in its own window's realm, with that window's document
  URL (HTML §8.5.1), whichever frame's `parseFromString` is called on it; DOMParser and
  XMLSerializer objects work with any frame's methods.
- `Request` and `Response` `textStream()` (Fetch Body mixin): the body piped through a
  UTF-8 TextDecoderStream; a null body gives an empty stream and stays unused, and an
  unusable one throws a TypeError.
- Following a hyperlink navigates the link's own window through HTML §7.4.2.2 "navigate":
  a same-document fragment link is a fragment navigation at once (with `hashchange`), and
  a link in a frame navigates the frame, as `location` does.
- `importScripts()` fetches like HTML §8.1.3.2's "fetch a classic worker-imported script":
  the response must be ok and have a JavaScript MIME type, for `data:` and `blob:` URLs
  too, else a NetworkError.
- The rendering update runs the focus fixup rule (HTML §6.6.4): a focused element that a
  style change hid (or that became inert or disabled) loses focus, with `blur`.
- `Document::generation` changes with style-affecting state (custom element
  definedness, custom states, node flags), so cached styles see an upgrade; reserved
  names such as `font-face` are `:defined` (HTML §4.13.2).
- A custom element that becomes connected in any document gets its `connectedCallback`,
  not only in a window's document (DOM §4.2.3 insert step 7.7); only upgrades need a
  registry.
- `surroundContents()` and `insertAdjacentElement()` follow a node of another document
  to where adoption put it (the range selects it there; the method returns it), so
  `Range-surroundContents` passes in full.
- Nodes move between the documents of a page's frames. `appendChild()`, `adoptNode()`
  and the other mutation methods accept a node of another frame's document, and adopt it
  as they would any other (DOM §4.2.1).
  - The windows of a page share one node store, holding documents, wrappers, listeners,
    observers, ranges and custom element state. A node keeps its wrapper, and the
    wrapper keeps its realm.
  - A mutation's per-window steps run as the document's own window: preparing scripts,
    frames, focus, fullscreen and upgrades.
  - `defaultView`, `readyState` and `currentScript` look up the document's own window.
  - Each window has its own `customElements` registry id in the page's registry table.
  - The collector traces the shared store by realm. A frame that went away releases its
    documents once nothing of its realm is reachable.
- CompositionEvent, TextEvent, DragEvent, StorageEvent and BeforeUnloadEvent, with
  their init dictionaries and legacy init methods. `document.createEvent()` knows them
  and MessageEvent and HashChangeEvent.
- Attributes of processing instructions (DOM §4.13):
  - `getAttribute()`, `hasAttribute()`, `getAttributeNames()`, `hasAttributes()`,
    `setAttribute()`, `removeAttribute()` and `toggleAttribute()` on
    ProcessingInstruction.
  - Attributes are the data's pseudo-attributes (xml-stylesheet's PseudoAtts, with
    character and predefined entity references; malformed data has none) and are
    written back as `name="value"` with `&"<>` escaped, through "replace data".
  - Names must match XML's Name and values XML's Char (InvalidCharacterError).
  - `createProcessingInstruction()` checks its target against XML's Name too, so `:`
    and `xml:fail` are allowed and `Aª`, `A×` and lone surrogates throw.
  - An XML document that fails before its document element keeps the comments, PIs and
    doctype parsed so far; the parsererror element becomes its document element after
    them, as in browsers. A lone PI parsed with DOMParser is then `firstChild`.
  - The HTML tokenizer replaces U+0000 in PI data with U+FFFD.
- Element's ARIAMixin (WAI-ARIA §10.1):
  - `role` and the `aria*` attributes reflect their content attributes as nullable
    strings, so setting them runs custom element reactions like any attribute change.
  - The element-reference attributes (`ariaActiveDescendantElement`,
    `ariaControlsElements`, …) reflect explicitly set elements (held weakly, and visible
    only while in a shadow-including ancestor's tree) or the IDs in the content
    attribute.
  - The list getters return the same frozen array while its elements stay the same.
- Scoped custom element registries (HTML §4.13.4, DOM §4.9):
  - `new CustomElementRegistry()` makes a scoped registry whose definitions apply only to
    nodes that use it; `initialize()` gives a document, a shadow root and the elements
    of its tree that have no registry this one, for good, and upgrades them.
  - Elements, shadow roots and documents have a registry or none, readable through
    their `customElementRegistry`. It comes from `createElement(NS)`'s and
    `attachShadow()`'s `customElementRegistry` option, from `importNode()`'s (as the
    fallback for copies with none), from a declarative shadow root's
    `shadowrootcustomelementregistry` attribute (none, kept so) and an element's
    `customelementregistry` attribute, and from the context of `innerHTML` and
    `setHTMLUnsafe()`.
  - Cloning and adoption follow DOM's rules; `define()` upgrades the elements of the
    documents a scoped registry has been connected to.
  - `getHTML()` writes `shadowrootcustomelementregistry` for shadow roots whose registry
    isn't their document's; template elements reflect it as
    `shadowRootCustomElementRegistry`.
  - The HTML constructor resolves through the active custom element constructor map, so
    `new C()` during a scoped upgrade finds a globally defined `C`.
  - Valid custom element names follow the relaxed rule (any valid element local name
    that starts with a lowercase ASCII letter, has a hyphen and no uppercase ASCII):
    221 WPT keys.
  - `custom-elements/registries` is 2,787 / 2,930. What fails is moving nodes between
    frames, template contents' inert document, and registries of another window.
- SharedWorker's `extendedLifetime` option (HTML §10.2.6.4): such a worker outlives its last
  window for ten seconds, so a page that navigates finds it again. A request with another
  lifetime than the running worker's gets an error event, as another type would (8
  subtests of `shared-worker-options-mismatch.html`). The extendedLifetime WPT tests used
  to pass only when the worker hadn't closed yet.
- The Fullscreen API (Fullscreen Living Standard): `Element.requestFullscreen()` with its
  options, `Document.exitFullscreen()`, `fullscreenElement` (on documents and shadow roots,
  retargeted), `fullscreenEnabled`, `fullscreen`, the `fullscreenchange`/`fullscreenerror`
  events and their handlers, and `:fullscreen` with the standard's UA style sheet rules.
  - A request needs transient activation and consumes it. The steps the standard runs in
    parallel run in a task, and the events fire at the next rendering update.
  - A frame's element makes its containers fullscreen up to the top.
  - Removing a fullscreen element, or the frame it is in, leaves fullscreen.
  - Escape leaves fullscreen; with `keyboardLock: "browser"` it must be held.
  - Frames follow the "fullscreen" permissions policy: `'self'` by default, extended by
    `allowfullscreen` and `allow`, decided when the frame's document is created.
  - Each window's document has a top layer, used only by fullscreen elements so far.
  - The browser window doesn't go fullscreen yet (`Embedder::fullscreen` is false
    there), so requests fail in the browser as on a platform without fullscreen. Most
    user activation tests use the API to consume activation, so 16 of their failures
    now pass.
- Location is a real interface (HTML §7.2.4). The object has its members as its own
  [LegacyUnforgeable] properties, plus fixed `valueOf` and `@@toPrimitive`. Its prototype
  is immutable and it refuses `preventExtensions()`; cross-origin Location and Window
  wrappers do the same. `location.ancestorOrigins` lists the ancestors' origins, as "null"
  from an iframe with `referrerpolicy="no-referrer"` up, in a new DOMStringList.
- The History API (HTML §7.2.4) over a joint session history (§7.4.1):
  - `history.length`, `state`, `scrollRestoration`, `go()`, `back()`, `forward()`,
    `pushState()` and `replaceState()`, with SecurityError for URLs the document can't
    take and for a document that isn't fully active;
  - fragment navigations (`location.hash`, links to `#…`) at once, with `hashchange`;
  - traversals in a task, with `popstate` and `hashchange` for entries of the same
    document;
  - frame navigations as steps of the page's history: a traversal reloads a frame's
    earlier document;
  - PopStateEvent and HashChangeEvent;
  - Location setters for `protocol` (SyntaxError for a non-scheme), `host`, `hostname`,
    `port`, `pathname`, `search` and `hash`, and `location.replace()` replacing the entry.

  In the browser, Back and Forward between entries a page made traverse the page's own
  history, and the address bar follows `pushState()` and fragment changes.
- PointerEvent (Pointer Events §4.1) and InputEvent (UI Events §5.5) interfaces. A click in
  the browser fires `pointerdown` and `pointerup` (mouse, pointer id 1, primary) before
  `mousedown` and `mouseup`; canceling `pointerdown` suppresses the two mouse events but not
  the click (Pointer Events §11).
- Timers follow HTML §8.6's nesting levels: a timer set from a timer task is one level
  deeper, and beyond level 5 waits at least 4 ms.
- `window.open()`, `window.close()` and `window.opener` (HTML §7.2.2.1): a script can open
  a new top-level window in the page. It loads in a task and its opener can script it
  (same origin) or reach it through the cross-origin wrapper. The window has a name for
  link, form and `open()` targets, and `noopener`/`noreferrer` work. Its size and position
  features become its `innerWidth`/`innerHeight` and `screenX`/`screenY` (CSSOM View §4),
  and its bars (`locationbar` and so on, new) report whether it is a popup. `close()` fires
  `pagehide` and `unload` in a task, and `closed` reports it at once. User activation
  (HTML §6.4.3) follows trusted clicks and keys (`navigator.userActivation`). In the
  browser window, a popup opened after a click or key press opens in a new tab, and
  `window.open()` returns null there because the tab can't yet be scripted by its opener.
  A popup with no recent user input is blocked.
- WindowProxy objects (HTML §7.2.3): a window is reached through one object per navigable
  that keeps its identity across navigations and becomes the cross-origin wrapper when the
  window shown in it is of another origin. This covers `iframe.contentWindow`, `opener`,
  `parent`, `top`, `self`, `globalThis`, `this` at top level, `MessageEvent.source`,
  event targets and `document.defaultView`. What script put on a new window (expandos,
  `onload` and listeners) carries over to the first same-origin document loaded in it.
- Window attributes have their WebIDL shapes: [Replaceable] ones take assignments, and
  `window`, `document`, `location` and `top` are unforgeable. `status` and `external` are
  new.
- The img element's image loading (HTML §4.8.4.3–§4.8.4.4): `src`/`srcset` changes,
  `new Image()` and parsed or adopted images start a request that is fetched through the
  Fetch layer (no-cors, with credentials) and decoded; `load` or `error` fires, `complete`,
  `naturalWidth`/`naturalHeight`, `currentSrc` and `decode()` report it, `width`/`height`
  fall back to the natural size, and loading images delay the document's load event.
  Canvas `drawImage()` and `createImageBitmap()` use the element's decoded image (nothing
  is drawn before it loads; a broken one throws). Not yet: `<picture>`, `sizes`, lazy
  loading, `crossorigin` (CORS-mode image requests).
- Service workers (W3C Service Workers): `navigator.serviceWorker` in secure contexts
  (`register`, `getRegistration(s)`, `ready`, `controller`, `startMessages`, messages),
  ServiceWorkerRegistration (`update`, `unregister`, `installing`/`waiting`/`active`,
  `updatefound`), ServiceWorker (`state`, `statechange`, `postMessage`), and on its own
  thread a ServiceWorkerGlobalScope with `install`/`activate` (`waitUntil`), `message`
  (ExtendableMessageEvent), `skipWaiting`, Clients (`get`, `matchAll`, `claim`) and
  Client/WindowClient `postMessage`. Registrations are keyed by origin and storage partition,
  jobs of a scope run in order, and scripts are checked (MIME type, scope and
  `Service-Worker-Allowed`). Idle service workers stop and restart from their stored
  scripts; one whose last client is gone is stopped at once, aborting a running script.
  Not yet: navigation preload, and WindowClient `navigate()`/`focus()` (they reject).
- Service worker fetch interception (Handle Fetch): a controlled page's `fetch()` and XHR
  go to its service worker as a FetchEvent (`request`, `clientId`, `resultingClientId`,
  `handled`, `respondWith()`, `waitUntil()`). `respondWith()` answers with a Response,
  including stream bodies and the Fetch checks on its type; without it the request goes to
  the network, and a canceled event or a rejected promise is a network error. A frame
  navigation within a registration's scope goes to its active worker (mode `navigate`,
  destination `iframe`/`frame`) and the new document is controlled from the start. Not yet:
  top-level navigations, other subresources (images, scripts, styles) and workers'
  requests.
- The Cache API (Service Workers §5) in secure windows and workers: `caches` (`open`,
  `has`, `delete`, `keys`, `match`) and Cache (`match`, `matchAll`, `add`, `addAll`, `put`,
  `delete`, `keys`), with Query Cache's `ignoreSearch`/`ignoreMethod`/`ignoreVary` and Vary
  matching, `put()`/`addAll()` as atomic batches, and stream bodies read in. Caches are kept
  per storage key for the session, not across restarts.
- Blob-backed frames retain resolved bytes/origin through revocation and reload;
  same-origin windows within a page can resolve/revoke each other's entries.
- Prepared scripts retain their source/type/base snapshots and Blob bytes after
  URL revocation; classic and module Blob scripts execute without HTTP fallback.
- Detached frame objects retain usable realms and host state while referenced;
  GC reclaims unreachable realm/cache cycles. Removed-frame automatic tasks stay
  stopped, object URLs are released, and borrowed Blob.slice uses its receiver's realm.
- ImageData structured cloning preserves actual RGBA8 pixels and image/data/
  buffer graph identity, including pixel-buffer transfers and worker messages.
- FileList structured cloning preserves the shared File graph, independent
  native selections and cross-realm/worker message identity. Borrowed
  structuredClone methods deserialize into their receiver's relevant realm.
- Scripted form submissions navigate existing frames with actual GET/POST
  transport, captured entry lists and submitter overrides; native and script
  submissions share serialization. Validation, hidden values and legacy form
  charset reflection are corrected.
- Script-created DataTransfer stores carry real string/File items, frozen type
  snapshots, queued string callbacks and live FileLists shared with input/form
  state. Native drag events, protected modes and drag images remain unfinished.
- FileList and file-input selection state carry actual bytes and metadata,
  readonly indexed iteration, shared-list assignment, clearing/reset/type changes
  and required validation. FormData preserves selected File identities and
  uploads their bytes; OS file pickers and DataTransfer remain unfinished.
- Keepalive requests enforce a rolling 64 KiB encoded-body quota, releasing only
  completed reservations. Page/worker request transports retain their clients
  after owner teardown; asynchronous worker requests no longer block their VM.
- Implemented RequestInit members convert once in WebIDL order before Fetch
  validation, with early BodyInit string conversion and delayed byte extraction.
  Priority enums, signal brands and window constraints are validated; integrity
  metadata retains lone UTF-16 surrogates.
- Response field parsing rejects NUL/CR/LF and malformed names in HTTP/1 and
  malformed HTTP/2 headers/trailers without poisoning unrelated streams.
  HTTP/1 folding preserves earlier duplicate fields, including Set-Cookie.
- Fetch sends the empty-destination `Accept: */*` default on actual requests
  without replacing author headers or mutating `Request.headers`.
- Fetch verifies integrity metadata against actual response bytes using our own
  SHA-256/384/512 primitives, including strongest-algorithm selection and rejection
  before exposing a mismatched or opaque response.
- Bodyless HTTP/1 responses retire their connections so delayed illegal bytes
  cannot become a later response. WPT network errors reach Fetch rather than
  panicking in the fixture transport; the entire Fetch basic directory is gated.
- WPT primary origins use configured non-default ports, avoiding default-port
  expectation mismatches without changing browser URL serialization.
- Fetch referrer policies sanitize and constrain real HTTP headers at every
  redirect hop, including origin reduction, downgrade checks and suppression.
- Request body copies use real stream proxies with backpressure, cancellation,
  error propagation and live cross-realm ownership rather than reusing streams.
- Request method conversion handles primitives, and GET/HEAD reject inherited
  bodies without consuming the source request on failure.
- `Request.cache` selects actual HTTP cache policy, including cache-only misses
  that cannot access the network and cached GET responses serving HEAD.
- Worker common event handlers and body/frameset Window handlers participate in
  dispatch; `ononline` keeps the correct event name.
- Module workers honor credential options throughout their import graph;
  dedicated/shared entry scripts enforce the creator's origin across redirects.
- Assignments through legacy collection prototypes create ordinary receiver
  properties without being blocked by virtual named elements.
- `Request.redirect` controls real transport following; manual redirects return
  opaque-redirect responses and error mode rejects without following.
- Same-origin Fetch blocks disallowed redirect hops before transport. HTTP
  redirects cannot enter local files or other non-HTTP(S) schemes.
- Fetch/XHR cookie credentials reach transport, with omit/same-origin/include
  policy enforced across redirects and Request copies/clones.
- WPT fixture transport restores logical default ports for upstream substitutions,
  avoiding fixture HTTP 500s without changing pinned tests.
- Large date-input years cannot overflow validation's day/month/millisecond
  arithmetic.
- Boolean matching avoids revisiting equivalent regular-expression paths during
  pattern validation; nested regular patterns can finish without exhausting the
  backtracking budget. Capture-producing matching remains unchanged.
- Step validation retains tiny-step precision and decimal bases; unnamed radio
  buttons no longer acquire a required-group constraint.
- NamedNodeMap/select implicit indexed iteration and live select indexed/named
  properties, including option replacement, padding and removal.
- Multipart encoding preserves filenames' original line breaks while escaping
  them; field names and text values retain their required CRLF normalization.
- Request/XHR retain resolved Blob URL entries across revocation and cloning;
  asynchronous fetches keep their captured resource, with exact-match revocation.
- `Blob.textStream()` provides incremental UTF-8 text with backpressure and
  cancellation, independent of author-replaced stream/decoder constructors.
- Dedicated/shared workers support `FileReaderSync` for Blob array-buffer,
  binary-string, text and data-URL reads.
- Blob/File constructors convert arguments in WebIDL order; Blob text stays
  UTF-8-only, slice bounds round ties to even, and file timestamps wrap as signed
  64-bit integers.
- Multipart form parsing handles padded delimiter lines, quoted parameters and
  binary content without losing field BOMs; URL-encoded forms decode bytes in
  the specified order.
- Internal stream byte completions cannot be intercepted through a poisoned
  `Object.prototype.then`; normal JavaScript thenable resolution is preserved.
- Response construction and `Response.json()` share validation, preserve supplied
  status text/content type and reject bodies for null-body statuses.
- Fetch text/JSON body decoding no longer switches to UTF-16 on a BOM; only the
  leading UTF-8 BOM is stripped. XHR JSON follows the same UTF-8-only rule.
- Genuine slot-backed Fetch objects accept borrowed methods across iframe realms;
  byte results and clones use the receiver's relevant realm. DOM adoption and
  detached-realm lifetime remain unfinished.
- Live Range boundaries can use Attr nodes as separate zero-length roots,
  preserving attribute identity through mutations and same-host adoption.
  StaticRange continues to reject Attr containers as specified.
- HTTP/1 and HTTP/2 preserve raw header-value octets in both directions, including
  HTTP/2 trailers; invalid request fields fail before transport. Redirect
  Location values decode their raw UTF-8 bytes before URL parsing.
- Live Headers iteration/forEach and WebIDL iterator branding; HeadersInit honors
  custom iterators and observable ByteString/record conversion order.
- Request mode validation/preservation, no-CORS request-header guards and opaque
  response filtering; basic Fetch responses no longer expose cookie headers.
  Full CORS/credentials and redirect-chain enforcement remain unfinished.
- Defined custom elements upgrade in disconnected HTML fragments, with reactions
  scoped around the parsing API's DOM work; nested template contents stay inert.
- State-preserving `moveBefore` for ParentNode: preserves frame documents, focus
  and element state, updates ranges/observers and invokes custom elements'
  `connectedMoveCallback` (or the disconnected/connected fallback pair).
  Option selectedness and tree-scoped form ownership follow the final tree.
  Broader move-related rendering/API conformance remains incomplete.
- Same-origin frame encoding inheritance; srcdoc uses UTF-8. Frame navigation
  replaces its outgoing window without double-counting against the context cap,
  and the page cap is 1,024 contexts.
- Fetch restricted-port blocking before transport and after redirects, plus
  forbidden method-override request-header guards and header ByteString validation.
  Synchronous XHR network failures throw NetworkError without asynchronous
  completion events. Invalid hyperlink protocol getters return `:` as required by HTML.
- WebAssembly.Memory's 32-bit fixed-length allocation and growth, shared backing
  stores, old-buffer snapshots and non-shared detach protection. This is **not**
  WebAssembly module compilation/execution, memory64, resizable memory buffers
  or complete WebAssembly API support.
- Encoding fixes: persistent streaming TextDecoder state/BOM handling, fatal
  recovery, ASCII-only label whitespace, correctly branded/shared/detached
  encodeInto destinations and detached BufferSource copies. Documents retain
  their original encoding for scripts, frames and legacy hyperlink queries.
- Shadow-host focus flags are cleared after a focused descendant moves or is
  removed. Delegating-host focus/blur no longer mistakes slotted light children
  for shadow descendants.
- Frame clicks, keyboard/text input and form events now run in the child window's
  realm, with cancellation before default actions. Frames answer computed-style,
  geometry and hit-test queries with their own live viewport and layout.
- Partial focus improvements: frame-container chains, `preventScroll`, autofocus,
  scoped shadow/slot Tab order and distinct `:focus-visible` indication.
  Scrolled-frame rectangles and input coordinates are viewport-relative.
  Remaining focus/conformance gaps are listed in PROGRESS.md; milestone E is not complete.
- **International domain names follow UTS #46**: bb-url maps hosts with Unicode's IDNA
  mapping table (generated from Unicode 18 data), with CheckBidi and CheckJoiners; all of WPT's
  IdnaTestV2 and toascii cases pass (ASCII hosts are only lowercased, as the URL Standard's
  tests expect).
- Headless screenshots let the page's scripts run for a moment after load (`--script-wait <ms>`,
  default 1000), so pages that finish with timers or requests are captured as they settle.
- **Pages run JavaScript** (milestone E, in progress): the new `bb-webapi` crate gives each page
  a Window with the DOM (Node, Document, Element, Text, Attr, collections, HTML element
  interfaces, innerHTML), events with capture and bubbling and `on…` handlers, timers,
  `requestAnimationFrame`, `queueMicrotask`, console, `location` and `navigator`, `element.style`,
  `getComputedStyle` and element geometry (`getBoundingClientRect`, `offsetWidth`, …), `fetch()`,
  XMLHttpRequest, AbortController, URL/URLSearchParams, TextEncoder/TextDecoder, `localStorage`
  (saved in the profile), `sessionStorage` and `document.cookie`, MutationObserver, Range and
  StaticRange, NodeIterator and TreeWalker, `getSelection()` and named access on the Window, DOMParser and
  XMLSerializer over a new XML parser (`bb-xml`), XMLHttpRequest's `responseXML`, Blob, File,
  FileReader, FormData, blob URLs, `crypto.getRandomValues`/`randomUUID`, dedicated workers
  (own thread and VM; structured clone in bb-js), `structuredClone`, `window.postMessage`,
  MessageChannel/MessagePort (transferable to workers), BroadcastChannel, shared workers
  (`SharedWorker`, one per origin, URL and name across the process's windows), Canvas 2D
  (`<canvas>` with CanvasRenderingContext2D, Path2D, ImageData, `createImageBitmap`), and
  frames with their own windows: each iframe and frame runs its document's scripts in its own
  realm of the page's VM, `contentWindow`/`contentDocument`, `parent`, `top`, `frames[i]`,
  `frameElement` and `postMessage` work between them, and a frame of another origin is only
  reachable through a cross-origin wrapper (`postMessage`, `location` assignment, a few
  properties; anything else throws a SecurityError). `document.open`/`close` and
  `document.write` after loading replace the document, as in other browsers. Form events:
  the `<details>` `toggle` event and exclusive `name` groups,
  `focus()`/`blur()`, `activeElement` and focus/blur/focusin/focusout events (from scripts
  and the user), `:focus` and `:focus-within`,
  `input`/`change` from checkboxes, radios, selects and edited text fields, cancelable `reset`
  and `submit` (SubmitEvent with `submitter`), `form.submit()` and `requestSubmit()`, and
  activation behavior for clicks scripts dispatch (`checkbox.click()` toggles it, `link.click()`
  navigates, labels and summaries work). Module scripts import other modules (static and
  dynamic `import`), with import maps (`<script type=importmap>`, several merged, scopes,
  `import.meta.resolve()`), and module workers (`type: 'module'`) run. Custom
  elements: `customElements.define`, autonomous and customized built-in elements, upgrades,
  and connected/disconnected/adopted/attributeChanged callbacks (the parser constructs defined
  elements as it reads their start tags), `:defined`, ElementInternals
  (form-associated custom elements with form values, validity and form callbacks; custom
  states and `:state()`). Streams: ReadableStream,
  WritableStream, TransformStream, the queuing strategies, TextEncoderStream/TextDecoderStream,
  `Response.body` and `Blob.stream()`, readable byte streams with BYOB readers, and stream
  request bodies (`duplex: 'half'`). The
  Geometry Interfaces: DOMPoint, DOMQuad, DOMMatrix (with CSS transform strings) and
  `WebKitCSSMatrix`, structured-cloneable, and canvas transforms as DOMMatrix. Shadow DOM:
  `attachShadow`, ShadowRoot, slots with named and manual assignment and `slotchange`,
  declarative shadow DOM (`<template shadowrootmode>`, `setHTMLUnsafe`, `parseHTMLUnsafe`,
  `getHTML`), events retargeted across shadow boundaries with `composedPath()`, and pages
  rendering the flat tree with shadow-scoped styles (`:host`, `::slotted()`). The parser
  runs scripts as it goes, with `document.write`; script changes restyle and relayout the
  page; clicks and keys reach page listeners first and can be canceled. Measured with WPT's
  `dom/`, `domparsing/`, `FileAPI/`, `xhr/formdata/`, `url/`, `encoding/` and `fetch/api/headers/` tests
  and `workers/`, `webmessaging/`, structured clone, `custom-elements/`, `streams/`,
   `shadow-dom/` and `import-maps/` (696618/710622 subtests on 2026-11-30, with the runner's
   expanded discovery; not yet the 100 % that milestone E needs).
- **JavaScript engine (milestone D):** `bb-js` has a lexer and a parser
  for the whole ES2025 grammar (plus stage-3 import phases and `using`) with its early errors,
  measured against test262, and an interpreter: bytecode compiler, stack VM, garbage
  collector and the core built-ins (Object, Function, errors, Array, String, Number, Boolean,
  Symbol, Math, Reflect), then classes, generators, async functions and generators, Promise,
  Proxy, BigInt, JSON, Date, Map/Set and the weak collections, typed arrays and DataView,
  Atomics, iterator helpers and our own RegExp engine; then modules (`import`, `export`,
  `import()`, `import.meta`, top-level await), explicit resource management (`using`,
  `await using`, DisposableStack), realms, and the ES2026 and stage-3 built-ins test262
  covers (Array.fromAsync, Error.isError, Math.sumPrecise, Uint8Array base64/hex,
  JSON.rawJSON, iterator chunks/windows/includes/join/zip, Promise.allKeyed); then mapped
  `arguments`, `import defer`, ShadowRealm, immutable ArrayBuffers, Atomics.wait/waitAsync
  across `$262.agent` threads, `Error.prototype.stack`, Temporal (ISO calendar; the IANA
  time zone database, tzdata 2026e, which Date's local time uses too), [[IsHTMLDDA]] for `document.all` and the legacy RegExp statics
  (`RegExp.$1`, `RegExp.lastMatch`, …), proper tail calls, decorators and auto-accessors,
  JSON, text and bytes modules (`import … with { type: "json" }`) and source-phase imports:
  all of test262 (`language`, `built-ins`, `annexB`: 48803 tests, sloppy and strict) passes,
  and so does Unicode's normalization conformance test. It also has the structured clone
  algorithm (serialize, deserialize, transfer) that workers and `postMessage` use.
- **HTTP/2** (RFC 9113) with our own HPACK (RFC 7541, incl. Huffman coding), negotiated with
  ALPN `h2` over TLS (also through CONNECT proxies); HTTP/1.1 otherwise. One connection per
  origin carries every request to it (multiplexed, up to the server's
  `SETTINGS_MAX_CONCURRENT_STREAMS`), with flow control both ways, trailers, PING, and requests
  retried on a new connection after GOAWAY or REFUSED_STREAM. Server push is turned off.
  Tested against an independent server (the Python `h2` package) and live sites.
- **HTTP cache** (RFC 9111): responses are reused while fresh (`max-age`, `Expires`, or a
  heuristic from `Last-Modified`) and revalidated with `If-None-Match` / `If-Modified-Since`
  when stale (a 304 refreshes the stored headers); `Vary`, `no-store`, `no-cache`, and
  invalidation after POST and other unsafe methods. The cache is partitioned by top-level site,
  stored on disk (256 MB, least recently used entries evicted), and never stores or replays
  `Set-Cookie`. Reload revalidates, Ctrl+Shift+R / Ctrl+F5 / Shift+Reload bypass the cache,
  Back/Forward prefer it. Private windows get a memory-only cache, forgotten with the last
  private window.
- **Profile storage:** a profile directory (`--profile <dir>`, `$BB_PROFILE`, else the
  platform's data directory, e.g. `~/.local/share/BannedBrowser/profile`) with one SQLite
  database. Persistent cookies and `localStorage` survive restarts (session cookies and private
  windows' cookies and storage are never written); they are saved a moment after they change and at exit. The window size and
  maximized state are restored. A second BannedBrowser on the same profile runs without saving
  instead of overwriting it; a damaged database is moved aside and a new one started; a profile
  from a newer version is left untouched.
- **Forms work:** click or Tab into text fields and type (selection, word moves, undo, copy,
  cut, paste, IME, `maxlength`, `readonly`, `placeholder`, `size`); textareas (`rows`/`cols`,
  Enter, Up/Down); checkboxes and radio groups (mouse, Space, arrow keys); `<select>` drop-downs
  (with `<optgroup>`, disabled options, arrow keys on the closed select); buttons; `<label>`;
  `fieldset disabled`. Forms submit with GET or POST (`application/x-www-form-urlencoded`,
  `multipart/form-data`, `text/plain`) in the page's encoding, with `formaction`/`formmethod`/
  `formtarget`, image buttons, `_charset_`, `dirname`, Enter in a text field (implicit
  submission), reset buttons, and the `required` check (the empty field gets focus); later, full
  constraint validation (email/url types, `pattern`, lengths, ranges and steps, custom errors)
  with a message bubble on a blocked submission, `:valid`/`:invalid`, and the constraint
  validation API for scripts. The parser
  associates controls with their form across tables, as old sites need. Submissions follow
  `target` into frames and new tabs; Back/Forward/Reload re-send a POST.
- **Keyboard focus in pages:** Tab/Shift+Tab move through links, controls and `<summary>`
  (positive `tabindex` first, across frames), with a focus ring; Enter follows a focused link;
  Space/Enter toggle a focused `<details>`. Tab from the address bar enters the page, and Tab
  past the last element returns to the address bar.
- **≡ app menu:** New Tab, New Window, New Private Window, Find in Page…, About BannedBrowser, Exit/Quit.
- **Context menus:**
  - Page: Back, Forward, Reload, Find in Page….
  - Link: open in new tab, window or private window; Copy Link.
  - Image: Open Image in New Tab, Copy Image Link.
  - Tab: New, Reload, Duplicate, Close, Close Other Tabs, Reopen Closed Tab.
  - URL bar: Undo, Cut, Copy, Paste, Paste & Go, Delete, Select All.
- Menus work with the mouse (click, or press-drag-release) and keyboard (arrows, Enter, Esc, the
  context-menu key or Shift+F10). The last v0.1 checklist item, finished after the 0.1.0 release.

- **HTML tokenizer:** input is a sequence of code points that may include lone surrogates
  (HTML §13.2.3.5), via the new `bb-str` crate's WTF-8 strings. Surrogates are kept in every
  token; the html5lib tokenizer suite now runs without skipping any case.
- **Processing instructions** (`<?target data?>`, HTML §13.2.5.72–76): tokenized, inserted as
  `ProcessingInstruction` DOM nodes wherever comments go, and serialized as `<?target data?>`.
  Invalid or `xml`/`xml-stylesheet` targets still become bogus comments. Tokenizer: 7046/7046.

- **Option selectedness and `<selectedcontent>`** (customizable `<select>`): options keep a
  selectedness state (first enabled option by default, last `selected` one wins), and a
  `<selectedcontent>` inside the select's `<button>` mirrors the selected option's content
  (without scripts, frames, embeds or objects). The drop-down shows the option the DOM says is
  selected.

- **Cookies** (RFC 6265bis): `Set-Cookie` parsing (all date formats, Max-Age, Domain, Path,
  Secure, HttpOnly, SameSite), the Public Suffix List (a site can't set cookies for `co.uk` or
  `github.io`), SameSite rules for subresources and frames (unset means Lax), `__Secure-` and
  `__Host-` prefixes, eviction limits. Private windows have their own cookies, forgotten when
  the last private window closes. Persistent cookies are saved in the profile (see Profile storage).
- **Public Suffix List kept current:** the list isn't stored in the repository. The build
  downloads it and embeds it, and the browser downloads it again at first start and then at
  most once a day (publicsuffix.org's guidance), installing it only if it is a valid, newer
  list. Domains with a trailing dot keep it (`example.com.` → `com.`), and domains with empty
  labels have no registrable domain. Without any list (an offline build before the first
  download), `Domain` attributes that name a parent domain are ignored, so cookies stay
  host-only. The list's own `test_psl.txt` vectors run in CI.
- **Certificate error page:** "Go Back (Recommended)" (home when there's no history) and
  "Advanced…", which shows a readable reason (e.g. "the certificate expired on 2026-07-01"), an
  error code and **Accept the Risk and Continue**. Accepting trusts only that exact certificate
  for that host, for the session, and only works from the error page itself (a per-session
  secret token; web pages can't link past the warning).
- **About window** (≡ menu → About BannedBrowser): logo and wordmark, version and architecture,
  release name, an update check against the GitHub Releases API ("up to date" only after a
  successful answer; development builds and failures say so, with a link to the releases page),
  links to what's new, credits, license and source code, and the fan-project note. Light and
  dark, HiDPI, keyboard (Tab, Enter, Esc). Nothing is installed automatically.
- **`<details>` and `<summary>`:** closed details show only their summary (or a default
  "Details"), the summary comes first, and clicking it toggles `open`.

### Fixed
- `@import` and `@namespace` rules that come after other rules are ignored, as they should be.
- An invalid value in a `style` attribute no longer hides a valid one before it from scripts, for the
  properties whose values are checked.
- A page could crash the browser with some thousands of brackets in each other in a style sheet or a
  `style` attribute.
- `for (const sheet of document.styleSheets)`, and the same with `cssRules` and media lists.
- A wrong declaration in a style rule or in `@media` no longer takes the rule after it along, and one with
  a `{}` block ends there, as in other browsers.
- `:is()`, `:where()`, `:not()` and `:has()` don't take pseudo-elements: `:is(::before)` matched every
  element.
- A `<style>` element filled with the same text again gets a new sheet, without what scripts changed in the
  old one.
- Flex containers: `float` does nothing to items, `flex: -1` and other wrong values are ignored, a
  `flex-basis` in percent of a height that isn't known goes by the contents, an absolutely positioned
  child splits the text around it into items, and containers in floats, tables and the like are as wide
  as their items need when those grow, shrink or wrap in columns.
- What is in a box with `aspect-ratio` no longer makes it higher when it is only that high because the
  box is.
- Items of flex containers keep to `min-width`, `max-width` and the like while they grow and shrink, and
  what one can't take goes to the others; none gets smaller than its contents unless it scrolls or
  `min-width: 0` lets it (CSS Flexbox 1 §4.5, §9.7). Percentages in an item are of the height that it
  has after that.
- Images, canvases, videos and form controls can have heights in percent. Images and canvases keep their ratio when `min-width`,
  `max-height` and the like limit them. One that is as wide as a percentage says doesn't keep what it
  is in from getting narrower.
- Tables keep padding in percent above and below; it was lost.
- A canvas that nothing has been drawn on is transparent; it had the gray of an image that is loading.
- `getComputedStyle()` gives the used `top`, `right`, `bottom` and `left` of positioned boxes, in px also
  for `auto` and percentages (CSSOM §9), and has values for `margin`, `padding`, `inset`, the sides of
  `border` and the flow-relative names such as `margin-inline-start`, which were empty.
- `top` and `bottom` of a relatively positioned box can be percentages of a height that is known; they
  did nothing outside grids.
- An inline box that is positioned is the containing block of the absolutely positioned boxes in it,
  over all of its lines; they were put at the corner of the page.
- What is positioned absolutely without insets is on the right in text from right to left, and there
  `right` wins over `left` for relatively positioned boxes.
- Floats and blocks among text can have percentage heights.
- Fonts that a style sheet of another origin loads aren't in `performance.getEntries()`: scripts can't
  read such a sheet.
- A page's load event is a task of its own once its fonts are there, and comes before the timers that
  the load event of a frame in it set.
- A page that is in a frame of itself isn't loaded there again and again (it nested eight deep).
- A block in an inline box, such as a `<div>` in a link, has no empty line above it any more if there
  is only white space before it.
- A float isn't placed above one that comes before it.
- The height of an inline block can be a percentage.
- `min-width` and `max-width` work for items of flex containers that are columns.
- The space at the end of a line can't be scrolled to: it gave some boxes a horizontal scroll range
  of a few pixels.
- Popovers, modal dialogs and fullscreen elements are always out of flow, and `display: contents` makes
  blocks of them.
- Relative URLs in linked and imported style sheets are relative to the sheet, not to the page.
- Invalid `@font-face` descriptors aren't in `CSSFontFaceRule`'s style, and URLs, `local()` names and
  strings with line breaks are serialized so that they can be parsed again.
- `FontFaceSet` can't be constructed by scripts, as the spec has it now.
- Text fields are as wide as the font's digits make them, as in other browsers (they were a bit
  narrower), and can stretch in a flex or grid container.
- A `<canvas>` with a `max-width` keeps its proportions: its attributes had been taken for a style.
- Flex items paint one after the other, each with all that is in it; a float in one could cover
  the next, and `z-index` did nothing on them.
- What is at the `top` or `bottom` of a line makes it higher on the other side only.
- A caption with another `caption-side` than its table's is on that side, and `min-height` does
  nothing on table cells, as in other browsers.
- `getComputedStyle()` gives margins and paddings in percent as they are used, in pixels.
- Floats and positioned boxes that shrink to fit count their padding in percent.
- The frames of a `<frameset>` hear of the mouse, know their size (`innerWidth` was 0), and have
  boxes for `getBoundingClientRect()` and `elementFromPoint()`.
- `:scope` in `querySelector()`, `querySelectorAll()`, `matches()` and `closest()` is the element
  they are called on, not the root of the document (`el.querySelector(":scope > p")` found nothing).
- An image or link that a page put into another window's or a blank frame's document as markup never
  loaded.
- Text directly in a flex container didn't show, or took the container's border and background.
- The items of flex containers are blocks in scripts' and style's eyes too (`display` computes to
  the block kind).
- `vertical-align` moves what is in a table cell that has a `height`.
- A space at the end of a line no longer makes a table cell, float or other box that is as wide as
  its contents a space too wide.
- `font` and `line-height`, `font-weight`, `font-style` or `font-variant` in different rules: the
  one that comes later in the cascade wins (`font: inherit` on a control lost its line height).
- `display: flow` is understood, and form controls and images with `display: contents` have no box.
- A press gives what is under the mouse the focus, not the release, unless the page cancels
  `mousedown`; and what a page's click listener focuses keeps the focus.
- `click`, `auxclick` and `contextmenu` are PointerEvents, and mouse events have fractions of pixels
  only where the standard says so.
- A click needs the button to go down and up on the same thing: letting go of the mouse elsewhere no
  longer follows a link or presses a button there. `pointerdown` and `mousedown` come when the button
  goes down, not together with the `click`.
- The sides of a rounded border have their own colors, and a border with one side has only that
  one: all of it had the color of the first side. Borders of one color no longer show faint lines
  at their corners.
- Buttons, checkboxes, radio buttons, search fields and selects are as wide and high as `width`
  and `height` say, with their borders and padding within (`box-sizing: border-box`, as the
  standard's style sheet has it), and `getComputedStyle()` gives that size.
- Numbers in inline styles keep six decimals, not four: easing functions in them were a little
  off.
- Disabled buttons, inputs, selects and text areas no longer get `click` events from the mouse.
- A change of a style sheet's `media` attribute, or moving a `<style>` into another tree, takes
  effect at once.
- A border without a colour of its own has the element's text colour, not black, and follows it
  when it changes; custom properties understand `inherit`, `initial` and `unset`.
- CSSStyleDeclaration can be iterated, `animation` and `transition` set and give back their
  longhands, and the AnimationEvent and TransitionEvent constructors refuse infinite times.
- An element that a `scroll` listener removes no longer gets `scrollend` in the same frame, which
  happened when the end of a smooth scroll came late.
- `contentWindow` and `contentDocument` of a frame that another window's script made are no
  longer null.
- A negative result of `calc()` for `width`, `height` and their minimums counts as 0 instead of
  making the declaration invalid, and `flex-wrap: nowrap` is no longer reported as `no-wrap`.
- Reversed flex containers (`row-reverse`, `column-reverse`, `wrap-reverse`) and right-to-left
  ones begin at the end they should, so a chat pane made with `column-reverse` is at its last
  message.
- A block wider than a right-to-left container lines up with its right edge.
- `overflow-x: auto` with `overflow-y: visible` (or the other way around) computes to `auto` for
  both.
- Absolutely positioned boxes in a shifted `position: relative` box (or in one with a
  translation) were shifted twice.
- `overflow: hidden` clips absolutely positioned boxes if the box is their containing block, and
  no others; before, a positioned box's own children weren't clipped, and those in floats and
  inline blocks were clipped by any box around them. `overflow` on `<html>` or `<body>` applies to
  the window.
- What is positioned in a float or an inline block takes its place among the other positioned
  boxes by `z-index`, and `transform` makes a stacking context even when it moves nothing.
- Clicking something inside a positioned box hit the box rather than what is in it, and could hit
  what an ancestor clips away; hit testing now follows the painting order. What `inert` or a
  modal dialog makes inert can't be clicked, and a click on a modal dialog's backdrop is at
  the dialog.
- A page that scripts make longer can be scrolled to its new end.
- Clicking a control no longer scrolls back to it after its script has scrolled elsewhere.
- A line with only empty inline elements has no height; `hashchange` doesn't bubble; a slot's
  fallback content goes when `assign()` gives the slot nodes; the computed `width` and
  `height` of inline elements are as specified.
- A dialog that a page has open from the start, or puts back open, closes with Escape and
  clicks outside of it as its `closedby` says.
- Clicking a `commandfor` button of an open popover doesn't close and reopen it.
- Text with many characters that its fonts don't have no longer blocks the browser for a minute or
  more: fallback opened every installed font again for each of them.
- `unloadEventStart` and `unloadEventEnd` aren't 0 ("didn't happen") when the frame's next
  document arrives within the clock's first step.
- After `pushState()`, a change of the page's title no longer puts its first URL back into the
  address bar and the tab's history, and clicked links are resolved against the new URL.
- `popstate` now also comes with a fragment navigation, and `history.back()` and the like take
  their turn after messages sent before them. `location.replace()` on a frame of another origin
  replaces its history entry. Going back to a frame's earlier document restores the entries
  that belonged to it.
- A page from the network can't navigate to `file:` URLs. `history.pushState()` and IndexedDB
  refuse SharedArrayBuffers, as the standard's serialization for storage does.
- A `<meta http-equiv=refresh>` to the page itself counts as a reload.
- A page that sends itself elsewhere before it has finished loading, through `location` or its
  own form, no longer leaves an entry in the history that Back returns to, `load` and
  `pageshow` listeners included. The same goes for a frame and its `src`. A link,
  `window.open()` or something the user did still adds an entry.
- A page that submits a form or sets `location` as it loads, and does nothing else, goes there at
  once. The tab used to wait until something woke the page. When a page does both, the later
  one counts.
- A frame's or opened window's initial blank document never leaves a history entry, also after
  `pushState()` or a new fragment. `about:blank?…` and `about:blank#…` are such a document too.
- A frame or opened window that goes elsewhere while it loads has no `load` event of its own
  in between, and of several navigations started at once only the last one happens.
- `frame.contentWindow.open(url, '_self')` navigates the frame, not the page that calls it.
- A form that a script submits into a window it opened loads there.
- `event.target` of a window's `load` and `unload` events is the document.
- A new fragment in the `src` of another origin's frame fires the frame's `load` event, so a page
  can't find out that way which document the frame shows.
- An opened window gets its `pagehide` and `unload` events when it navigates, and a frame gets
  them before its new document is created rather than after.
- An `about:blank` document takes its base URL from the page that navigated to it, and keeps
  its origin and base URL when the session history returns to it. `about:` addresses with a
  query or fragment have the right base URL too.
- `document.open()` stops a navigation that is under way, with the document's own requests, and
  gives a frame's document the address of the page that opened it.
- When a page is stopped (`window.stop()`), its XMLHttpRequests end with `abort` rather than
  `error`, and images that were yet to load don't.
- `window.open()` sends the referrer that the page's referrer policy asks for.
- A frame can't navigate the page around it on its own any more: it needs the user to have
  just clicked or typed in it, the page's origin, or a sandbox that allows it.
- A link that script clicks opens a window for `target=_blank` and unknown names.
- A page's load event waits for frames whose navigation has yet to start.
- Reloading a frame shows its `srcdoc` again, and going back to one does too.
- A frame keeps its document when a response has no content (204, 205) or is an attachment.
- An iframe's `src` is parsed with its document's encoding.
- `isSecureContext` is false for `about:blank` and `srcdoc` documents of insecure pages, and
  `localhost` is secure.
- `performance.now()`, `timeOrigin` and the other high-resolution times move in steps of
  125 µs instead of 100 µs, which floats hold exactly: a worker's time origin could come out
  a fraction of a microsecond before its creator's `timeOrigin + now()`.
- Worker global scopes' members are on WorkerGlobalScope and its subclasses' prototypes, with
  brand checks, and `self.location` and `self.navigator` are WorkerLocation and
  WorkerNavigator objects.
- `click()` and synthetic clicks on links follow `target` (and `<base target>`) into existing
  windows and frames, and work on SVG and MathML links; a disconnected `<area>` isn't
  followed.
- A service worker's `self.serviceWorker` goes through its states, and messages it posts to
  itself arrive, also while it starts, with it as their source.
- A service worker that updated or posted to its registration before being a client itself
  ended its thread with a panic.
- `convertToBlob()` and `customElements.whenDefined()` called on something else return a
  rejected promise instead of throwing.
- A `<style blocking=render>` with `@import`s that a script inserts in the head always blocks
  rendering: its imports' fetches started late, so half the time it didn't.
- Resource Timing reports a response the server confirmed with 304 as the cache's
  (`deliveryType` "cache", a `transferSize` of 300).
- Security: style sheet links' `integrity` was ignored, so a sheet changed on its way still
  applied. One that doesn't match, or that another origin doesn't share, no longer does.
  Style sheet links with `crossorigin` make CORS requests.
- A script's `integrity` counts as it was when the script was prepared, and malformed
  metadata is ignored.
- `<link rel=stylesheet disabled>` no longer applies, and an alternative style sheet does once
  a script enables it.
- A module already in the page's module map isn't fetched again, and a module script whose
  imports can't be fetched fires `error` instead of reporting an exception.
- `FontFace` sources whose quoted URL has a parenthesis load.
- A frame's `load` event at its container waits for the frame's own load, and the page's
  waits for its frames.
- Links, media elements and refreshes that the streaming HTML methods insert load like those
  inserted by script, and aborting a stream cancels its pending script.
- Every window has its own module map: a second frame importing the same module got the first
  frame's instance, evaluated in the wrong window. A removed frame's modules are freed with it.
- Setting a frame's location replaces a form submission still planned for the frame.
- Style sheets that scripts insert no longer hold up the page's scripts.
- `moveBefore()` of a `<source>` within its media element continues resource selection.
- `sessionStorage` belongs to the tab (HTML §12.2.3): it used to start empty on every page.
  A popup starts with a copy of its opener's, and frames of one site in a page share it.
- A page in a background tab can redirect itself: its navigation used to be dropped.
- `location.replace()`, and navigations before a page has loaded, take the place of the
  page in the tab's history instead of adding an entry.
- Reading or writing a storage item no longer copies the site's whole storage area.
- `document.write()`: the parser stops at the insertion point after each call (HTML §8.4.3).
  Text at the end of a write used to run on into the page's next element, so a second write
  landed after it; tags, attributes, comments and character references can now also be
  split between writes.
- A page with two preloads of a URL and a style sheet using it no longer waits 30 seconds
  for a sheet that never comes: the sheet takes the first preload's response.
- A style sheet whose `media` doesn't match blocks neither scripts nor rendering, and a
  sheet's `@import`s block rendering when it does.
- Quadratic slowness: global regular expression replaces and matches over long strings
  (each match copied the whole string for `RegExp.leftContext` and `rightContext`, now made
  when read), and filling a `<select>` with many options.
- Service worker clients: every HTTP(S) frame and popup document is one (so
  `matchAll({includeUncontrolled: true})` lists it and `claim()` takes it), and a removed or
  navigated frame stops being one at once.
- A controlled page's requests wait until its service worker has activated, and a frame's
  navigation gives up on an unanswering service worker after 30 seconds, not 300.
- `scripts/fetch-spec-tests.sh` retries failed downloads, names the URL that failed and
  never keeps a partial file.
- Event listeners don't run on a target whose global is a Window whose document isn't fully
  active (its iframe was removed or navigated away), also when that happens during the
  dispatch (DOM §2.10 "inner invoke", whatwg/dom#1084); a node counts by its node
  document.
- A parser-inserted iframe without `src` fires its `onload` content attribute's handler:
  the parsed elements' handlers are registered before the frames' insertion steps run.
- An event made in one window of a page can be dispatched at another window's targets, and
  a listener's exception is reported to the global of the listener object's realm (DOM
  §2.10 "inner invoke").
- `document.location` is an own, non-configurable property of each Document (it's
  `[LegacyUnforgeable]`), and Window.prototype, WindowProperties and EventTarget.prototype in
  a window are immutable prototype exotic objects (WebIDL §3.7).
- `[LegacyLenientThis]` event handlers (Document's `onreadystatechange`, `onmouseenter`,
  `onmouseleave`) return undefined for a `this` that isn't an EventTarget; the
  `[PutForwards]` token list setters (`relList`, `blocking`, `htmlFor`) and TextTrack's
  `mode` setter check `this`; `play()` and `decode()` reject rather than throw for a wrong
  `this`.
- Window's attributes and operations throw a TypeError when `this` isn't a Window (a
  WindowProxy, a global, or undefined), and the 2D context's members check `this` before
  their arguments and throw for too few arguments (WebIDL §3.7.6).
- Location's members check that `this` is a Location, and `replace()` and `assign()` need
  their argument.
- URLs given to `window.open()`, `XMLHttpRequest.open()`, the Worker and SharedWorker
  constructors, `history.pushState()`/`replaceState()`, Location navigation, form actions
  and `<base href>` are encoding-parsed (HTML §2.4.2): their queries use the document's
  encoding, as attribute URLs already did.
- `Node.baseURI` is the node document's base URL, with its `<base>` element (DOM §4.4),
  not the window's URL. A `<base>` whose URL is `data:` or `javascript:` falls back to the
  fallback base URL (HTML §2.4.1).
- Cloning a document copies its URL, encoding and mode even when shallow, and the clone's
  fallback base URL is the source's base URL (DOM §4.5, whatwg/dom#454).
- The `search` setter of `<a>` and `<area>` encodes as UTF-8 (HTML §4.6.4).
- `getComputedStyle(element, "::before")` (and `::after`, `::marker`, `::first-line`,
  `::first-letter`, `::selection`, `::placeholder`) gives the pseudo-element's own style,
  whether or not it generates a box, not the element's (`Embedder::computed_pseudo_style`).
- `getComputedStyle()` with a pseudo-element argument that doesn't parse or isn't
  supported (`::part()`, `::slotted()`, `::highlight` without a name…) returns an empty
  declaration block (CSSOM §9), not the element's style.
- The CSSOM's style sheet, rule and list objects stay alive while script can reach them
  through the page (the collector didn't see the store's cache).
- `getComputedStyle()` returns a live object: its values follow later style changes.
- `:lang()` keeps the case of its argument when serialized.
- The `onwebkitanimation*` and `onwebkittransitionend` handlers listen for their camel-cased
  event types; a body or frameset element in a document without a window ignores the
  window's event handlers (getting gives null).
- The WPT runner's `navigator.userAgent` is the `User-Agent` its requests send.
- `base.href` resolves against the document's fallback base URL and is the document's URL
  when the attribute is missing.
- `document.body` is null unless the document element is an HTML `html` element.
- A select's `selectedIndex` and `value` setters leave only the chosen option selected (none
  for -1 or an unknown value) instead of running the user's selection, which toggled in a
  `multiple` select; options inserted together keep the last selected one; a select has no
  named properties; `options.length` growing past 100,000 does nothing (shrinking works);
  `size=0` is display size 1; and a list box (display size above 1) has no placeholder
  label option, so a selected empty first option is a value.
- `option.text` skips SVG `script` elements too.
- Setting `option.selected` now sets the option's selectedness either way (false was ignored,
  and true toggled in a `multiple` select); the `Option()` constructor's `selected` argument
  wins over `defaultSelected`.
- An empty `form` attribute associates with no form; a parser-associated control that is
  removed from its form's tree loses that association.
- `change` and `reset` events fired by activation are no longer composed.
- A textarea's `defaultValue` is its child text content, not its text content.
- The clones a `<selectedcontent>` gets of the selected option's content now get their custom
  element reactions (upgrades, `connectedCallback`), and the custom elements it removes their
  `disconnectedCallback`: bb-dom logs its selectedcontent updates and bb-webapi runs their
  reactions at the end of each [CEReactions] scope (including the `selectedIndex`, `value`
  and `selected` setters).
- Changing an input's type runs the value mode change steps (HTML §4.10.5): a value moves
  into the `value` attribute when the new type has no value of its own (checkbox, button,
  …), an input entering the value mode starts from the attribute, and the value is
  sanitized for the new type. E-mail inputs with `multiple` trim and comma-join their
  addresses, and a change of `multiple`, `min`, `max` or `step` sanitizes a dirty value again.
- Inertness (`inert` and modal dialogs) is decided once per element: the focus checks no
  longer treated an element as inert because an ancestor outside a modal dialog was.
- An `<input type=button>` has activation behavior, a `<button>` with an invalid `type` is
  a submit button, and a label without a labeled control has no activation behavior (so a
  button around it is activated).
- Clicking an input inside a label no longer recurses until the stack overflows: a label
  does nothing for clicks aimed at interactive content inside it (HTML §4.10.4), doesn't
  click a disabled control, and doesn't run again for the click it sends to a
  non-interactive control such as a meter.
- A label's `for` attribute finds its control in the label's own tree (so a detached tree
  labels its own elements), and an empty `for` labels nothing.
- `removeNamedItem()` and `removeNamedItemNS()` remove attributes through the DOM's
  "remove an attribute", so they queue mutation records and attributeChangedCallback.
- A FetchEvent's request carries its integrity metadata (fetch()'s `integrity`, a
  script element's `integrity` attribute); it was always empty.
- A script-inserted script's fetch delays its document's load event (HTML §4.12.1.1);
  the load event could fire before such scripts ran (seen on slow CI in
  `server-timing/server_timing_header-parsing.https.html`).
- A script-inserted (async) classic script with `crossorigin` makes a CORS request
  (HTML §2.5.4; it was always no-cors), and its network error fires `error`; its
  response is checked against its `integrity` metadata (Subresource Integrity), a
  mismatch being a network error.
- Resource and navigation entries' `contentType` is the minimized MIME type (MIME
  Sniffing §4.7: JavaScript types become `text/javascript`, JSON types
  `application/json`, XML types `application/xml`, unsupported types and Content-Type
  values that don't parse the empty string) instead of the raw essence.
- An exception thrown by a worker's own `onerror` handler is reported to its Worker object
  (HTML "report an exception": a global in error reporting mode doesn't get the event
  again, so the exception isn't handled); it used to be dropped.
- A module script's top-level exception is reported (HTML "run a module script": upon
  rejection of the evaluation promise), so a module worker's reaches its Worker object.
- A module service worker's scripts are fetched without credentials (the WPT credentials
  tests; the Update algorithm's module script graph fetch with "omit").
- A dedicated or shared worker's URL is its script response's URL (HTML "run a worker"), so
  after a redirect its `location` and the base URL of its `importScripts()`, `fetch()` and
  nested workers are the final script's; the request's fragment carries over.
- A worker's `importScripts()` of a script from another origin (directly or after a
  redirect) has muted errors: what the script throws, a parse error included, becomes a
  "NetworkError" DOMException from `importScripts()` (HTML "import scripts into worker
  global scope" step 8.2.2), so its details don't leak.
- Scripts whose responses are audio, image, video or `text/csv` fail to load (Fetch §4.1
  "should response to request be blocked due to its MIME type?"), in pages and in the
  browser's parser-inserted script fetches.
- A service worker's `importScripts()` fetches with the `no-cache` mode when the update via
  cache mode it was fetched for is "none" (Service Workers §6.3.2), so an update doesn't
  take imported scripts from the HTTP cache.
- Service workers: a FetchEvent's request has its referrer determined by its referrer
  policy (and an empty policy becomes strict-origin-when-cross-origin), as main fetch does
  before HTTP fetch. A worker's `basic`, `cors`, `opaque` and `opaqueredirect` responses
  reach the page with that type (only script-made `default` responses take the request's
  tainting), with redirect mode `error` still rejecting redirects; a navigation refuses
  only opaque answers. Navigation requests offered to a worker have redirect mode
  `manual`.
- A fetch whose request couldn't start (a cross-origin no-cors request that doesn't follow
  redirects, Fetch §4.1 main fetch step 12) now rejects instead of never settling.
- Frame navigations through service workers: each redirect hop a worker answers with an
  opaque redirect keeps the client reserved by an earlier same-origin hop (HTML "create
  navigation params by fetching"), so the document takes that client id even when it ends
  up uncontrolled. The Cache API stores an opaque or opaque-redirect response with its
  internal headers and status (a cached opaque redirect still has its Location), while
  Vary matching still ignores them.
- A Blob, FormData or URLSearchParams from another realm (a parent window's, passed to a
  frame's `fetch()`/`Request`) is used as a body instead of being stringified: WebIDL
  interface checks no longer depend on the object's realm there.
- Service worker messages to the windows of one page now run in the order the manager sent
  them, as tasks of their shared event loop. Before, each window drained its own channel,
  so a frame's `controllerchange` could run before its parent saw the registration's new
  active worker, and a test that then posted to `registration.active` reached the old,
  redundant worker (`skip-waiting-using-registration.https.html` failed about one run in
  ten).
- touchstart, touchmove, wheel and mousewheel listeners added to a window, a document,
  its root element or its body without a `passive` option are passive (DOM §2.10
  "default passive value").
- XHR's `responseText` and text `response` decode with the response's charset, or
  `overrideMimeType()`'s (XHR §3.6.9), not always UTF-8: 180 WPT encoding keys.
- `fetch()` and XHR reject about: URLs and URLs of schemes no fetch is defined for
  (Fetch §4.2 "scheme fetch"); only http(s), data, blob and file go out.
- Selectors:
  - `[att|=val]` parses as the dash-match operator (it was read as a namespace prefix).
  - `[*=val]` is invalid.
  - `[ns|att]` and `ns|E` with an undeclared prefix are invalid.
  - `|E` and `|*` match only elements in no namespace.
  - `:link` and `:any-link` match `a` and `area` elements only, not `link`.
  - `querySelector()`, `querySelectorAll()`, `matches()` and `closest()` without an
    argument throw TypeError.
- Documents made by `new Document()`, `createDocument()` and `createHTMLDocument()` have
  the URL about:blank, not their creator's.
- A service worker whose install fails tells its clients that it became redundant and that
  their registration changed in one message, so a page never sees one without the other
  (a flaky `waitUntil()` rejection test).
- `Object.prototype` is an immutable prototype exotic object in every realm (a frame's
  too), not only the first (ECMAScript §10.4.7).
- A window's event loop runs one frame navigation per call (the next one waits, as
  navigations take network time) and at most 10,000 tasks, so a page that keeps queueing
  work (a frame that reloads itself in a loop) no longer starves its timers and the
  browser.
- `window.open()` chooses and opens from the entry global's document (HTML §7.2.2.1 step
  2), not the immediate caller's, so a call made across windows consumes the right
  window's user activation (bb-js now reports the entry realm).
- Frame and popup documents follow HTTP redirects in the Fetch layer (mode "navigate",
  each hop with the redirect steps of fetch()), instead of relying on the embedder.
- Event listeners and handlers whose callback comes from a removed frame's (or closed
  window's) realm are no longer called (DOM "inner invoke", HTML's event handler
  processing algorithm). A removed frame's `window.parent` and `window.top` are null.
- BroadcastChannel matched channels by the serialized origin, so every opaque origin
  ("null", such as data: URL documents and workers) heard every other one. Channels now
  match by origin identity and storage partition. A detached frame's `postMessage()` does
  nothing.
- A worker created from a `blob:` URL has its creator's origin (an opaque one keeps its
  identity), not a new opaque origin.
- `self.origin` of an initial about:blank document is its creator's origin.
- **Security:** fetch() and XHR enforce CORS (Fetch §3.2, §4.4, §4.7–§4.9). Before, a page
  could read any other site's response and send any request to it. Cross-origin cors-mode
  requests carry an `Origin` header, requests that aren't simple are preflighted (`OPTIONS`
  with `Access-Control-Request-Method`/`-Headers`, the allowed methods and headers checked,
  answers kept in a CORS-preflight cache for their `Access-Control-Max-Age`), and responses
  are exposed only when `Access-Control-Allow-Origin` (and `-Allow-Credentials` with
  credentials) allow them, as `cors` responses that show only safelisted and
  `Access-Control-Expose-Headers` headers. Synchronous XHR follows the same rules.
- fetch() and XHR follow redirects in the Fetch layer, hop by hop (Fetch §4.4): the CORS
  check and the request's mode apply to each hop, POST becomes GET on 301/302/303,
  `Authorization` doesn't cross origins, a cross-origin hop from another origin taints the
  origin (`null`), a redirect's `Referrer-Policy` applies and the referrer is reduced per
  hop. `redirect: "error"` and `same-origin` mode are checked by the Fetch layer, not the
  transport.
- `new Request(request)` keeps a navigation request's `navigate` mode when no init member
  is given and turns it into `same-origin` otherwise (Fetch §5.4); only `init.mode:
  "navigate"` throws. `Request.destination` reports the request's destination.
- Private windows and the profile no longer share service worker registrations or shared
  workers: the shell gives each network client its own storage partition, which shared
  workers are now matched by.
- Dedicated, shared and service workers use their owner's storage partition (a service
  worker its registration's), so a worker and its page see the same caches.
- HTTP/1 responses with a malformed header line load again, as in other browsers: a line
  without a colon or with an invalid name (and its folded continuations) is skipped,
  whitespace before the colon is trimmed, and a bare CR reads as a space. Only NUL in the
  response head is a network error. (A stricter parser had rejected the whole response.)
- A named `<button>` submitted an empty value with its form; it now submits its `value`.
- Frame navigations are session history entries: Back after following a link inside a frameset
  goes back to the previous frame contents instead of leaving the frameset, and only the frames
  that differ are reloaded.
- `</font>` (and other end tags) no longer reach past a `<select>`: `select` is a scope boundary.
- `<frameset>` after a `<template>` in the head: implicitly inserting `<body>` resets the
  frameset-ok flag (current spec).
- `<form>` inside template contents, including `template` fragments: the form element pointer
  follows the spec's "parsing template contents" (template on the stack, or a template context).
- A page's second inline module script ran: every inline module was keyed by the document URL
  in the module map, so later ones got the first one's record. Inline modules now resolve
  against, and report as `import.meta.url`, the document's base URL (`<base href>` included).
- `document.createElement` no longer throws when a custom element constructor returns an
  unsuitable element: the error is reported and an HTMLUnknownElement is made (DOM §4.9).
- An element's `is` value is serialized when it has no `is` attribute (HTML §13.3).
- Slots see children the parser inserts into a shadow host (`slotchange`).
- Event handler attributes (`onmessage = {…}`) keep any object, as WebIDL's
  `[LegacyTreatNonObjectAsNull]` says; only a callable one is called.
- A worker's `name` is `[Replaceable]`, and workers no longer have the JavaScript shell's
  `print()` global.
- `new Worker()` with a cross-origin script fires `error` instead of throwing.
- `<script type=" module">` is no longer a module script: only JavaScript MIME types may have
  whitespace around them (HTML §4.12.1.1).

### Changed
- `about:bannedbrowser` matches the README: tagline, what we wrote ourselves, the name's origin
  (Silver Wolf's handle `@Banned_Player`, replacing the old "nickname" claim) with the
  trademark disclaimer, acknowledgements, license, and links to the repository and releases.
- The README status banner points at the 0.1.0 release.
- Version is `0.2.0-dev` on `main`.

### Development
- The WPT fixture server sends without Nagle's algorithm: every reused connection waited
  ~40 ms for a delayed ACK, enough to push fixture-heavy tests into their harness timeout.
- The Web API WPT run includes `service-workers/service-worker/` and
  `service-workers/cache-storage/`.
- The Web API WPT run includes `fetch/api/cors/`. The fixture bridge sends the `Referer` a
  browser would (Referrer Policy now lives in `bb_url::referrer`, shared by bb-net and
  bb-webapi).
- Each WPT test file gets its own storage partition, so service worker registrations don't
  leak between files running in parallel. Windows and macOS have known-failure baselines.
- WPT regression check: each OS has a known-failure baseline (`crates/bb-webapi/tests/wpt-baseline/`);
  a failure outside it fails the WPT test first and CI's "WPT regressions" step. The 100 % gate
  stays.
- CI runs every test layer even when one fails: `cargo test --workspace --no-fail-fast`, and the
  reftest and GUI steps run after a failed unit/spec step. The WPT gate kept them from running
  between 2026-11-29 and 2026-11-30.
- The Web API WPT runner now fails incomplete runs instead of merely printing
  partial totals. Secure/substituted/legacy/stream tests and explicitly requested
  worker scopes are discovered; missing ServiceWorker support remains a failure.
- WPT fixtures now run through the pinned upstream test server, including Python
  handlers, header sidecars and response pipes, instead of serving Python source
  as document bytes.
- The WPT runner runs each `<meta name="variant">` / `// META: variant=` variant, applies
  wptserve's `sub` pipe (`.sub.` files and `?pipe=sub`: `{{GET[…]}}`, `{{host}}`), serves
  `data:` URLs (scripts, modules and worker fetches), and `scripts/fetch-spec-tests.sh` widens an existing checkout whenever
  its path list grows.
- GUI tests run on Windows and macOS too, with real OS input (`SendInput`, `CGEvent`), in CI on
  every push. They now also assert window resizing and maximizing.
- Snapshot regressions render with bundled, openly licensed fonts (`tests/fonts/`: Liberation,
  Inter, Noto Naskh Arabic, small Noto Sans SC / Noto Sans subsets) instead of the system's, so
  they run on Linux, Windows and macOS rather than being skipped off Linux.
- Tree-construction tests come from WPT (`html/syntax/parsing/resources`, where they moved from
  html5lib-tests), pinned to a WPT commit. Tokenizer 7046/7046 and tree construction 1959/1959; both suites
  must now pass 100 %.
- Ready for a public repository: `SECURITY.md` (private vulnerability reporting),
  `CODE_OF_CONDUCT.md`, issue templates (bug, website compatibility, feature) and a pull
  request template; `docs/CONTRIBUTING.md` now covers setup per OS, every test layer, and
  good first areas.
- "Re-publish release" workflow: manually re-creates a release and its tag on another
  commit of `main` (used after history rewrites). It refuses before deleting anything when the
  Actions token couldn't re-create the tag, and keeps a tag that already points at the target.
- `scripts/check-deps.sh` enforces the `unsafe` policy:
  - Every crate except `crates/bb-media-os` must inherit `unsafe_code = "forbid"`.
  - No `allow(unsafe_code)` anywhere else.
  - Each `unsafe` in `bb-media-os` needs a `// SAFETY:` comment.
  - Its self-test now runs in CI, and works with macOS's BSD tools (it used GNU-only `sed -i`).
- `AGENTS.md` is the rulebook for every coding agent; `CLAUDE.md` holds Claude-specific notes.
- The v0.2 plan in PROGRESS.md covers:
  - dependency decisions (wgpu, OS video decoders + own VP9, cpal);
  - no excluded and no failing tests;
  - certificate-error page buttons;
  - a Firefox-inspired About window.

## [0.1.0] — "Hello, Old Web" — 2026-11-21

The first milestone: a from-scratch engine and shell that render the static, 1990s-style
web and simple modern pages. No JavaScript yet. See [PROGRESS.md](PROGRESS.md) for the
complete, honest status, including the known gaps.

### Engine
- **URL:** WHATWG URL Standard parser incl. IDNA/Punycode hosts. Passes 904/904 of WPT `urltestdata`.
- **Networking:**
  - HTTP/1.1 with keep-alive pooling, chunked transfer and gzip/deflate/brotli.
  - Redirects; HTTPS through rustls with webpki roots and extra CAs.
  - `HTTP(S)_PROXY`/`NO_PROXY` with CONNECT.
  - `data:`, `file:` and `about:` URLs.
  - Encoding sniffing: BOM → header → `<meta>` prescan → fallback.
- **HTML:** full tokenizer and tree builder, including the current-spec `<select>` parsing. html5lib-tests: 99.60 % tokenizer, 99.72 % tree construction.
- **CSS:**
  - Syntax 3 parser; Selectors 4 incl. `:is/:where/:not/:has`.
  - Cascade with origins and `!important`; custom properties; `calc()/min()/max()/clamp()`.
  - Media queries and `@supports`.
  - Colors incl. `light-dark()`, HTML §15 UA stylesheet, quirks mode and presentational hints.
- **Layout:**
  - Block and inline formatting with margin collapsing; floats and clear.
  - UAX #14 line breaking and basic bidi.
  - HTML tables (auto/fixed, colspan/rowspan); basic flexbox; relative/absolute positioning.
  - Replaced elements, list markers, image maps.
- **Frames:**
  - `<frameset>`/`<frame>` with rows/cols and borders; `<iframe src|srcdoc>`.
  - Link targets (`_self/_parent/_top/_blank`, named frames, `<base target>`).
  - Per-frame scrolling; depth/count limits.
- **Paint:**
  - Anti-aliased software rasterizer with subpixel-positioned glyph cache.
  - Borders, backgrounds and gradients, box shadows, clips, opacity.
- **Images:** PNG, JPEG, GIF (first frame), WebP, plus our own BMP/ICO decoders.
- **Find in page** with highlights.

### Browser shell
- Proton-inspired window with tab strip, toolbar, URL bar (editing, IME, undo) and favicons.
- Loading indicator, link hover status, overlay scrollbar and a find bar.
- Tabs: new, close, reopen, switch; Ctrl/middle-click opens background tabs.
- Multiple windows and private windows; light/dark themes.
- The UI thread never blocks: each tab runs on its own worker thread. Panics show a "hit a snag" page.
- Headless mode: `--screenshot`, `--dump-dom/style/layout`, `--user-agent`.

### Quality
- 48 reftests; offline snapshot regressions of real sites (example.com, theoldnet.com, myip.wtf, and
  five archived 1996–99 sites: GeoCities ×2, Netscape, WinZip, Microsoft IE) and our own
  retro and frames pages.
- GUI tests under Xvfb + Fluxbox (basic flow, scrollbar, frames, find).
- Randomized robustness tests for every parser.
- CI on Linux, Windows and macOS; packages: Linux tarball, Windows zip, macOS `.app`.
