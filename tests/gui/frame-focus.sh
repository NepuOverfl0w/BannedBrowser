#!/usr/bin/env bash
# Real OS input: initial autofocus, trusted frame typing/key cancellation, and the
# shell honoring preventScroll rather than unconditionally revealing script focus.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/frame-focus.html"
wait_state '.title == "frame-focus" and .loading == false and .page_focus == "text"'
type_text "a"
wait_state '.title == "initial:a"'

click_target frame
wait_state '.page_focus == "text"'
type_text "zxw"
wait_state '.title == "frame:zw"'

click_target keep
wait_state '.page_focus == "button"'
key Return
wait_state '.title == "kept" and .page_focus == "text" and .scroll_y == 0'

click_target reveal
wait_state '.page_focus == "button"'
key Return
wait_state '.title == "revealed" and .page_focus == "text" and .scroll_y > 500'
pass "frame-focus"
