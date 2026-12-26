#!/usr/bin/env bash
# Wheel events: a page keeps the wheel over its map; elsewhere the page scrolls, and hears of it.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/wheel.html"
key Return
wait_state '.title == "Wheel: 0 0" and .loading == false and .history_len == 2'
# The title: how often the map had the wheel, and how often the window heard of it. (xdotool's
# notches come twice, by X11's button presses and releases.)
read -r x y <<<"$(target_xy map)"
wheel_at "$x" "$y" 3
wait_state '.scroll_y == 0 and int(.title.split()[1]) >= 3 and .title.split()[1] == .title.split()[2]'
shot wheel-01
read -r x y <<<"$(target_xy plain)"
wheel_at "$x" "$y" 2
wait_state '.scroll_y > 0 and int(.title.split()[2]) >= int(.title.split()[1]) + 2'
pass "wheel"
