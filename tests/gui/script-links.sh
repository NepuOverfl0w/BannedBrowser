#!/usr/bin/env bash
# javascript: links: the script runs in the page, without a navigation; a string it completes
# with is the page's new document, at the same URL and in the same history entry.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/script-links.html"
key Return
wait_state '.title == "Script links" and .loading == false and .history_len == 2'
click_target title
wait_state '.title == "Script links!" and .history_len == 2 and .loading == false'
# A new tab isn't part of the page: nothing runs, and no tab opens.
click_target blank
click_target title
wait_state '.title == "Script links!!" and .window_tabs == 1'
click_target write
wait_state '.title == "Made by a script" and .history_len == 2 and "go" in .targets and .loading == false'
shot script-links-01
# Its relative links are resolved against the URL it kept.
click_target go
wait_state '.title == "Landed undefined" and .history_len == 3 and .loading == false'
key_until alt+Left '.title == "Script links" and .history_index == 1'
pass "script-links"
