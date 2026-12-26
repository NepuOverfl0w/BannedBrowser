#!/usr/bin/env bash
# element.animate(): a button moves across the page by itself, and can be clicked where it ends.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/animation.html"
key Return
wait_state '.title == "Animation" and .loading == false and .history_len == 2'
click_target moving
wait_state '.title == "Animation: clicked 1 at 20"'
shot animation-01
click_target start
wait_state '.title == "Animation: finished" and .targets["moving"][0] > 450'
shot animation-02
click_target moving
wait_state '.title == "Animation: clicked 2 at 420"'
pass "animation"
