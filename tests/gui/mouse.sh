#!/usr/bin/env bash
# What scripts hear of the mouse: a slider is dragged (also outside of the page), a tip goes with the
# mouse, double clicks count, and a page can show a menu of its own in the place of the browser's.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

# Move the mouse to the middle of a target.
to() {
  local xy
  xy=$(target_xy "$1")
  # shellcheck disable=SC2086
  mouse_move $xy
}

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/mouse.html"
key Return
wait_state '.title == "Mouse: ready" and .loading == false and .history_len == 2'

to thumb
mouse_down
xy=$(target_xy thumb)
x=${xy% *}
y=${xy#* }
mouse_move $((x + 180)) "$y"
wait_state '.title == "Mouse: slider at 50%"'
shot mouse-01-slider
# Over the toolbar it is still the page that has the mouse.
mouse_move $((x + 90)) 20
wait_state '.title == "Mouse: slider at 25%"'
mouse_up
wait_state '.title == "Mouse: slider at 25%, done" and .tabs == 1'

to twice
wait_state '.title == "Mouse: tip"'
sleep 0.5
shot mouse-02-tip
double_click
wait_state '.title == "Mouse: double-clicked 2"'
to plain
wait_state '.title == "Mouse: tip gone"'
left_click
wait_state '.title == "Mouse: field focused" and .page_focus != None'

to menu
right_click
wait_state '.title == "Mouse: own menu" and .menu == None'
sleep 0.5
shot mouse-03-own-menu
# Where the page doesn't cancel it, the browser's menu comes.
to link
right_click
wait_state '.menu != None and "Open Link in New Tab" in .menu["items"]'
key Escape
wait_state '.menu == None'
if [ "$GUI_OS" = x11 ]; then
  xdotool click 2
  wait_state '.tabs == 2 and .title == "Mouse: own menu"'
fi
click_target link
wait_state '.title == "GUI Page Two"'
pass "mouse"
