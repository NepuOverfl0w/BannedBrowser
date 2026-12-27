#!/usr/bin/env bash
# :hover and :active: a menu opens under the mouse and stays while the mouse is in it, a button
# looks pressed while it is, and scrolling brings something else under the mouse.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

# Move the mouse to the middle of a target.
hover() {
  local xy
  xy=$(target_xy "$1")
  # shellcheck disable=SC2086
  mouse_move $xy
}

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
mouse_move 5 5
key accel+l
type_text "$BASE/gui/hover.html"
key Return
wait_state '.title == "Hover: none/none" and .loading == false and .history_len == 2'
hover one
wait_state '.title == "Hover: one/none" and .targets["second"][1] > 0'
hover second
wait_state '.title == "Hover: one second/none"'
sleep 0.5
shot hover-01-menu
hover button
wait_state '.title == "Hover: button/none"'
sleep 0.5
shot hover-02-button
mouse_down
wait_state '.title == "Hover: button/button"'
sleep 0.5
shot hover-03-pressed
# Let go of elsewhere, it isn't clicked.
mouse_move 800 600
mouse_up
wait_state '.title == "Hover: none/none"'
mouse_move 640 400
wheel_down 8
wait_state '.scroll_y > 300'
mouse_move 5 5
wait_state '.title == "Hover: none/none"'
pass "hover"
