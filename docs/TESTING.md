# Testing BannedBrowser

| Layer | Command | Notes |
|---|---|---|
| Unit tests | `cargo test --workspace` | every crate |
| Spec suites | `scripts/fetch-spec-tests.sh`, then the URL/HTML/PSL/test262 test commands in `AGENTS.md` (`TEST262_FILTER=substring` narrows JS tests) | html5lib tokenizer (HEAD), pinned WPT tree construction, URL vectors, PSL vectors, pinned test262 language/built-ins/annexB; JS parse and execution floors are 100%, with failures in `target/test262-{parse,exec}-failures.txt` |
| Web API tests | `cargo test -p bb-webapi --test wpt -- --nocapture` (after `scripts/fetch-spec-tests.sh`) | WPT testharness.js tests from the directories in `DIRS` in `crates/bb-webapi/tests/wpt.rs` (`dom/` nodes, collections, events, lists, abort, ranges and traversal, `domparsing/`, `FileAPI/`, `xhr/formdata/`, `workers/`, `html/webappapis/structured-clone/`, `webmessaging/`, `html/canvas/element/`, `url/`, `encoding/`, `fetch/api/headers/`, `fetch/api/request/`, `fetch/api/response/`, `fetch/api/body/`, `css/geometry/`, `custom-elements/`, `streams/`, `shadow-dom/`, `html/semantics/interactive-elements/the-details-element/`, `html/semantics/forms/constraints/`, `import-maps/`), served from the checkout at `http://web-platform.test/`, with wptserve's `sub` pipe for `.sub.` files and `?pipe=sub` URLs (`{{GET[name]}}` and `{{host}}`). Each `<meta name="variant">` (or `// META: variant=`) variant runs as its own test (`X.html?variant`). `.any.js` tests run in a window and in a dedicated worker (`X.any.js#worker`). Queued tasks and messages run before any time passes; animation frames run every 16 ms of virtual time; otherwise a virtual clock skips to the next timer (real time while workers run). idlharness tests read WPT's `interfaces/*.idl` (`/resources/WebIDLParser.js` is served from `resources/webidl2/lib/webidl2.js`, as wptserve does). Prints per-directory subtest numbers; failures go to `target/wpt-failures.txt`. `WPT_FILTER=dom/nodes/Node-` narrows, `WPT_VERBOSE=1` prints panics and console output, `WPT_THREADS=n` sets parallelism. Reftests, `-expected` files and `non-automated` tests are not run here. `cargo test -p bb-webapi --test tree_script_on` runs the `#script-on` tree-construction cases |
| Page scripts | `cargo test -p bb-engine --test scripts` | whole pages with scripts through the engine: DOM changes relayout, events, fetch, storage, workers, canvases painted |
| Frame input/layout and focus | `cargo test -p bb-engine --test frame_focus` | trusted/cancelable frame input, nested realms, focus chains, removal during listeners, same-task resize/geometry, scrolled hit testing, preventScroll, autofocus, shadow/slot Tab order and focus-visible |
| Network integration | `cargo test -p bb-net --test http_integration` and `--test h2_integration` | spawn `tests/server/testserver.py` (HTTP + HTTPS with a test-only CA; HTTP/2 via `tests/server/h2server.py`, which needs `pip install -r tests/server/requirements.txt`, the Python `h2` package). The HTTP cache tests use its `/cache` endpoint |
| Reftests | `scripts/run-reftests.sh` | `tests/reftests/*.html` with `<link rel="match">`; diffs land in `tests/reftests/out/` |
| Robustness | part of `cargo test` | proptest / seeded random input for URL, HTML, CSS, HTTP decoding, images |
| Headless screenshots | `bannedbrowser --headless --screenshot out.png --window-size 1024x768 URL` | look at them! |
| GUI | `scripts/gui-smoke.sh` | real OS input: xdotool (Linux, Xvfb + Fluxbox), SendInput (Windows), CGEvent (macOS); asserts on `BB_TEST_STATE` JSON |

`tests/gui/frame-focus.sh` checks initial autofocus, frame typing and keyboard
cancellation, and that the shell scrolls for normal script focus but not for
`preventScroll`. The two new rendering pairs are `focus-visible.html` and
`frame-layout-query.html`.

## Interpreting conformance results

Fetch basic tests (`fetch/api/basic/`) are included in the strict WPT gate.
`cargo test -p bb-crypto` checks FIPS known answers, million-byte vectors and an
independent padding-boundary corpus. `cargo test -p bb-webapi --test fetch_integrity`
checks metadata ownership and pre-exposure verification; `cargo test -p bb-engine
--test fetch_integrity` exercises real HTTP, gzip, cache, redirects and uploads.
`cargo test -p bb-net --test bodyless_connections` checks that delayed unsolicited
bytes after HEAD/204/304 cannot poison subsequent responses.
`cargo test -p bb-webapi --test fetch_keepalive --test worker_fetch_lifetime`
checks rolling byte reservations and worker-owner teardown; `cargo test -p
bb-engine --test fetch_keepalive` verifies actual HTTP requests, quota rejections
before transport and completion after the Page/VM is dropped.
`cargo test -p bb-webapi --test file_list` checks indexed lists, File identity,
metadata, GC, assignment/reset/type changes and FormData. `cargo test -p bb-engine
--test file_input` supplies real native selection through
`Document::set_selected_files` and verifies actual multipart bytes over HTTP;
this does not simulate an implemented OS picker dialog.
`cargo test -p bb-webapi --test data_transfer` checks script-created item stores,
frozen types, actual File data, live input/FormData linkage, cross-realm ownership,
task callbacks and randomized mutations. The engine's `file_input` test also
uploads a live script-created DataTransfer selection over real HTTP.
`cargo test -p bb-webapi --test form_navigation` checks request snapshots,
named/child targets, validation, cancellation, submitters and queued navigation.
`cargo test -p bb-engine --test form_frame_upload` verifies actual multipart POST
bytes, navigation headers, response installation and a frame's load event.
`cargo test -p bb-webapi --test file_list_clone` checks File identity across the
whole clone graph, realm allocation, native input/FormData state and worker/
MessageChannel round trips. `cargo test -p bb-js --test structured_clone_hosts`
checks generic host-field cycles and aliases. The engine's `file_input` tests
also upload a cloned selection after clearing its live source store.
`cargo test -p bb-webapi --test image_data_clone` checks actual pixels, buffer/
view aliases, worker messages, realm allocation, detach/transfer failures and
randomized small image graphs. `cloned-image-data.html` renders the cloned pixels
after clearing their source; its reference is a green square.
`cargo test -p bb-js --test realms` distinguishes forced realm shutdown from
detached-but-referenced realms and checks conditional GC/host tracing.
`cargo test -p bb-webapi --test detached_realms` covers retained Blob/DOM/file/
image objects, stopped timers, navigation, object-URL cleanup and eventual
collection of detached hosts without leaking their internal cache cycles.
`cargo test -p bb-webapi --test script_blob_urls` covers prepared classic/module
Blob source bytes, revocation/GC, source/type/base mutations, MIME charset
parameters, removed elements and inherited origins. `prepared-blob-script.html`
checks that a deferred Blob script executes after revocation and paints green.
`cargo test -p bb-webapi --test frame_blob_urls` checks real Blob document bytes/
scripts/origins, queued navigation, reload, creator-host collection, same-page
sharing and denied foreign/opaque access. `prepared-blob-frame.html` renders the
captured frame after its Blob URL is revoked; its reference is a green square.

The Web API WPT runner **fails** on failed subtests, harness errors, panics,
missing fixtures or an empty selection. A fully passing file must have passing
subtests and no harness errors. The old successful exits with partial totals
were not conformance passes.

Secure/substituted HTML, legacy-encoded documents and encoding streams are
included. HTML support documents without a testharness script are resources,
not standalone tests; their owning tests load them normally. Document decoding
preserves transport/BOM/meta encoding, and response-header sidecars are served.
Explicit `global=worker` metadata also runs shared- and service-worker variants;
missing ServiceWorker support is reported as failure, not silently excluded.

Set `WPT_FAILURES=/path/to/failures.txt` for concurrent selections so they do not
overwrite `target/wpt-failures.txt`. Engine input tests use the real input/layout
paths independently of WPT's unfinished test-driver support.

### WPT fixture server

Install `python3 -m pip install -r tests/server/requirements.txt` (use `python`
on Windows) and fetch the suites before running WPT. The runner starts the
unmodified, pinned `wptserve` from `third_party/wpt/tools/wptserve/`, through
`tests/server/wptserver.py`. Python fixtures actually execute; static files,
substitutions, response pipes and header sidecars use the same upstream server.
Only generated worker wrappers and the harness-result reporter are supplied by
the Rust runner.

Transport goes through our `bb-net` client over loopback HTTP, preserving the
test's logical URL/origin/scheme for the fixture. This is **not** a TLS transport
test or proof of browser CORS enforcement. Closing the runner's server guard
shuts down the HTTP server and its stash subprocess. `PYTHON` selects a Python
executable, for example one in a virtual environment. The test clock waits for
real requests rather than advancing virtual timers past in-flight work.
The bridge restores logical default ports 80/443 for upstream
`location[port]` substitutions; explicit alternate ports remain unchanged.
Primary test pages now use `http://web-platform.test:8000/` and
`https://web-platform.test:8443/`, matching upstream fixture configuration.
Alternate ports are 8001/8444. Non-default primary ports are important: some
pinned fixtures concatenate explicit configured ports into expected URL strings,
whereas the URL Standard correctly removes explicit default 80/443 ports.
The fixture regression still tests default-port restoration independently.
Asynchronous Fetch/XHR fixture requests run concurrently rather than serially
blocking a host task. Each frame has a separate completion queue because fetch
ids are host-local. This preserves real fixture delays and completion ordering,
including the rolling keepalive quota tests.

Failed CI runs upload WPT and test262 failure reports alongside reftest and GUI
output in the platform's `test-output` artifact.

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

## Cloud VM helpers

`vdisplay-start` (Xvfb `:99` + Fluxbox), `vshot out.png [title]`,
`vwait-window <title> [timeout]`. Export `DISPLAY=:99`.
