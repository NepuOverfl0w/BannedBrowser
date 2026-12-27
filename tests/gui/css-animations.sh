#!/usr/bin/env bash
# CSS transitions and animations: a click changes a class, and buttons move to their new places.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/css-animations.html"
key Return
wait_state '.title == "CSS animations" and .loading == false and .history_len == 2'
click_target moving
wait_state '.title == "CSS animations: moving at 20"'
click_target sliding
wait_state '.title == "CSS animations: sliding at 420"'
shot css-animations-01
click_target go
wait_state '.title == "CSS animations: 2 ended" and .targets["moving"][0] > 450'
shot css-animations-02
click_target moving
wait_state '.title == "CSS animations: moving at 420"'
click_target sliding
wait_state '.title == "CSS animations: sliding at 420"'
pass "css-animations"
