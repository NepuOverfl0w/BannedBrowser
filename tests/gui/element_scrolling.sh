#!/usr/bin/env bash
# Boxes with overflow of their own: the wheel scrolls the one under the pointer until it is at its
# end, then the page; fragments, the Tab key and find in page show what is in them.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/element-scrolling.html"
key Return
wait_state '.title == "Boxes" and .loading == false and .history_len == 2'
read -r x y <<<"$(target_xy box)"
wheel_at "$x" "$y" 2
wait_state '.scroll_y == 0 and .title.startswith("Boxes: ") and .title != "Boxes: 0 0 0"'
shot element-scrolling-01
# At its end it hands the wheel to the page.
wheel_at "$x" "$y" 30
wait_state '.scroll_y > 0'
key_until Home '.scroll_y == 0'
click_target top
wait_state '.title == "Boxes: 0 0 0"'
# A fragment is scrolled to in the box (and with that in the page), where the button after it can
# be clicked then.
click_target link
wait_state '.history_len == 3 and .title.endswith(" 0 0") and .title != "Boxes: 0 0 0"'
key_until Home '.scroll_y == 0'
click_target inner
wait_state '.scroll_y == 0 and .title.endswith(" 0 1")'
shot element-scrolling-02
click_target top
wait_state '.title == "Boxes: 0 0 1"'
# Focus: from "Top", Tab goes to the button in the box.
key Tab
wait_state '.scroll_y == 0 and .title.endswith(" 0 1") and .title != "Boxes: 0 0 1"'
click_target top
wait_state '.title == "Boxes: 0 0 1"'
key accel+f
type_text "needle"
wait_state '.scroll_y == 0 and .title.endswith(" 0 1") and .title != "Boxes: 0 0 1"'
shot element-scrolling-03
key Escape
# While the wheel turns it stays the page's, though a box comes under the pointer.
key_until Home '.scroll_y == 0'
read -r x y <<<"$(target_xy low)"
wheel_at "$x" "$((y - 130))" 8
wait_state '.scroll_y > 300 and .title.startswith("Boxes: ")'
pass "element_scrolling"
