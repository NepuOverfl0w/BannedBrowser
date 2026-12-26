#!/usr/bin/env bash
# The Navigation API with a user's clicks: the page shows a link's destination itself, a link
# to a place in the page brings it into view, and Back goes over both without loading anything.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/navigation.html"
key Return
wait_state '.title == "App: home" and .loading == false and .history_len == 2'
click_target view
wait_state '.title == "App: view push!" and .history_len == 3 and .loading == false'
# (The title comes later than the URL, which stays. No path that starts with a slash here: Git
# Bash on Windows rewrites those in the arguments of native programs.)
wait_state '.url.endswith("gui/app/view")'
shot navigation-01
key_until alt+Left '.title == "App: navigation.html push! traverse!" and .history_index == 1'
click_target far
wait_state '.title == "App: push! traverse! push!" and .history_len == 3 and .scroll_y > 2000 and .loading == false'
shot navigation-02
# Back where the page was scrolled before.
key_until alt+Left '.history_index == 1 and .scroll_y == 0'
key_until alt+Right '.history_index == 2 and .scroll_y > 2000'
pass "navigation"
