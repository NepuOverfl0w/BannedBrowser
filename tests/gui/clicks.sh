#!/usr/bin/env bash
# What clicks do, with the mouse and with keys: buttons open popovers and dialogs, a label's click is
# one on its control, Space clicks when it is let go of, and Enter in a field clicks the default
# button.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/clicks.html"
key Return
wait_state '.title == "Clicks: ready" and .loading == false and .history_len == 2'

click_target menu
wait_state '.title == "Clicks: popover open"'
sleep 0.5
shot clicks-01-popover
click_target menu
wait_state '.title == "Clicks: popover closed" and .page_focus == "button"'
key Return
wait_state '.title == "Clicks: popover open"'
key space
wait_state '.title == "Clicks: popover closed"'

key Tab
key space
wait_state '.title == "Clicks: dialog open"'
sleep 0.5
shot clicks-02-dialog
key Return
wait_state '.title == "Clicks: dialog closed, fine"'

click_target label
wait_state '.title == "Clicks: box on, by the user" and .page_focus == "checkbox"'
key space
wait_state '.title == "Clicks: box off, by the user"'

click_target count
wait_state '.title == "Clicks: count 1"'
if [ "$GUI_OS" = x11 ]; then
  # Nothing is clicked while Space is held, however long.
  xdotool keydown space
  wait_state '.title == "Clicks: held"'
  sleep 1
  shot clicks-03-held
  wait_state '.title == "Clicks: held"'
  xdotool keyup space
else
  key space
fi
wait_state '.title == "Clicks: count 2"'

click_target field
wait_state '.page_focus == "text"'
type_text "words"
key Return
wait_state '.title == "Clicks: default button submits words" and .history_len == 2'
pass "clicks"
