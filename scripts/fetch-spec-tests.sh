#!/usr/bin/env bash
# Fetch the external conformance suites into third_party/ (git-ignored).
#   - html5lib-tests: tokenizer tests (HEAD).
#   - WPT html/syntax/parsing/resources/*.dat: the tree-construction tests, which moved
#     from html5lib-tests to WPT in 2026; WPT resources/ (testharness.js) and dom/ for
#     bb-webapi's WPT runner. Pinned to WPT_COMMIT for reproducible runs; bump it
#     deliberately and fix what the new tests reveal.
#   - WPT url/resources/urltestdata.json
#   - WHATWG entities.json (used to regenerate the named character reference table)
#   - test262 (test/language, test/built-ins, test/annexB, harness), pinned to TEST262_COMMIT:
#     the v0.2 JavaScript scope (intl402 and staging are out of scope).
#   - The Public Suffix List's own test vectors (tests/test_psl.txt, HEAD). The list itself
#     is downloaded by bb-net's build script, so both are current.
#   - Unicode 17 NormalizationTest.txt (UAX #15 conformance for String.prototype.normalize).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TP="$ROOT/third_party"
mkdir -p "$TP"
cd "$TP"

# Servers answer 429 and 503 now and then: retry before failing a whole CI job.
# retry <command...>: up to 5 tries, 5, 10, 20 and 40 s apart.
retry() {
  local delay=5 try
  for try in 1 2 3 4 5; do
    "$@" && return 0
    [ "$try" = 5 ] && break
    echo "try $try failed: $*; again in ${delay}s" >&2
    sleep "$delay"
    delay=$((delay * 2))
  done
  echo "failed after 5 tries: $*" >&2
  return 1
}
# get <file> <url>: download unless the file is there. It gets its name only once complete.
get() {
  [ -s "$1" ] && return 0
  retry curl -fsSL -o "$1.part" "$2"
  mv "$1.part" "$1"
}

if [ ! -d html5lib-tests/.git ]; then
  retry git clone -q --depth 40 https://github.com/html5lib/html5lib-tests html5lib-tests
fi

WPT_COMMIT="9986bb32c9e97707eff870ab284ebc5cc7ae8d21" # 2026-11-21
WPT_PATHS="html/syntax/parsing/resources/ resources/ dom/ url/ encoding/ fetch/api/ common/ domparsing/ FileAPI/ xhr/formdata/ workers/ html/webappapis/ webmessaging/ html/canvas/element/ html/canvas/offscreen/ html/canvas/resources/ fonts/ images/ css/geometry/ css/cssom/ css/support/ interfaces/ custom-elements/ streams/ shadow-dom/ import-maps/ service-workers/ tools/wptserve/ websockets/ eventsource/ hr-time/ performance-timeline/ user-timing/ resource-timing/ html/browsers/the-window-object/ html/browsers/windows/ html/browsers/the-windowproxy-exotic-object/ html/user-activation/ html/browsers/history/ fullscreen/ urlpattern/ IndexedDB/ navigation-timing/ server-timing/ paint-timing/ event-timing/ preload/ html/semantics/tabular-data/ html/semantics/popovers/ html/semantics/the-button-element/ html/semantics/interactive-elements/ html/semantics/forms/ html/dom/ html/semantics/document-metadata/ html/semantics/grouping-content/ html/semantics/text-level-semantics/ html/semantics/sections/ html/semantics/links/ html/semantics/selectors/ html/semantics/disabled-elements/ html/semantics/embedded-content/media-elements/ media/ html/infrastructure/ html/editing/editing-0/ close-watcher/ css/cssom-view/ webstorage/ html/browsers/browsing-the-web/navigating-across-documents/ html/browsers/origin/inheritance/ html/semantics/embedded-content/the-frame-element/ subresource-integrity/ html/browsers/origin/api/ content-security-policy/ html/browsers/sandboxing/ html/semantics/embedded-content/the-iframe-element/ html/browsers/origin/relaxing-the-same-origin-restriction/ navigation-api/ html/browsers/browsing-the-web/scroll-to-fragid/ web-animations/ css/css-animations/ css/css-cascade/ css/css-transitions/ css/css-transforms/ pointerevents/ uievents/ html/rendering/widgets/ trusted-types/ css/css-grid/ css/css-font-loading/ css/css-fonts/ css/css-flexbox/ css/css-nesting/ css/css-position/ css/css-sizing/"
if [ "$(git -C wpt rev-parse HEAD 2>/dev/null || true)" != "$WPT_COMMIT" ]; then
  rm -rf wpt
  git init -q wpt
  (cd wpt
   git remote add origin https://github.com/web-platform-tests/wpt
   # No leading "/": Git Bash on Windows would rewrite it into a Windows path. A pattern
   # with a slash in the middle is anchored at the root anyway.
   git sparse-checkout set --no-cone $WPT_PATHS
   retry git fetch -q --depth 1 --filter=blob:none origin "$WPT_COMMIT"
   retry git -c advice.detachedHead=false checkout -q FETCH_HEAD)
fi
# A checkout from before WPT_PATHS last grew: widen it.
[ "$(git -C wpt sparse-checkout list | tr '\n' ' ')" = "$WPT_PATHS " ] \
  || (cd wpt && retry git sparse-checkout set --no-cone $WPT_PATHS)
[ -f wpt/resources/testharness.js ] || { echo "WPT resources missing after fetch" >&2; exit 1; }
[ -d wpt/html/syntax/parsing/resources ] || { echo "WPT parsing tests missing after fetch" >&2; exit 1; }

mkdir -p wpt-url
get wpt-url/urltestdata.json \
  https://raw.githubusercontent.com/web-platform-tests/wpt/master/url/resources/urltestdata.json
get wpt-url/setters_tests.json \
  https://raw.githubusercontent.com/web-platform-tests/wpt/master/url/resources/setters_tests.json
get entities.json https://html.spec.whatwg.org/entities.json
TEST262_COMMIT="ebf6ae620a0f292b4845cd4099cb9096735e64ae" # 2026-11-23
if [ "$(git -C test262 rev-parse HEAD 2>/dev/null || true)" != "$TEST262_COMMIT" ]; then
  rm -rf test262
  git init -q test262
  (cd test262
   # Byte-exact files on every OS: some tests check line terminators in source text
   # (Function.prototype.toString), which Git for Windows would turn into CRLF.
   git config core.autocrlf false
   git remote add origin https://github.com/tc39/test262
   git sparse-checkout set --no-cone test/language/ test/built-ins/ test/annexB/ harness/
   retry git fetch -q --depth 1 --filter=blob:none origin "$TEST262_COMMIT"
   retry git -c advice.detachedHead=false checkout -q FETCH_HEAD)
fi
[ -d test262/test/language ] || { echo "test262 missing after fetch" >&2; exit 1; }

mkdir -p psl
get psl/test_psl.txt \
  https://raw.githubusercontent.com/publicsuffix/list/main/tests/test_psl.txt

# Unicode normalization conformance (UAX #15), for String.prototype.normalize.
mkdir -p ucd
get ucd/NormalizationTest.txt \
  https://www.unicode.org/Public/17.0.0/ucd/NormalizationTest.txt
echo "spec suites ready in $TP"
