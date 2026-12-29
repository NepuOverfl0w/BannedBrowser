#!/usr/bin/env bash
# Scrolling that the page or a fragment does: the window follows scripts and links to places in
# the page, and Back, Forward and Reload return to where each entry was left.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/scrolling.html"
key Return
wait_state '.title == "Scrolling" and .loading == false and .history_len == 2'
click_target lower
wait_state '.scroll_y == 500 and .title == "Scrolling: 500 none"'
# What is fixed to the viewport stays there, and can be clicked there.
click_target fixed
wait_state '.scroll_y == 500 and .title == "Fixed: 1 500 seen"'
shot scrolling-fixed
# What is sticky is at the top of it now.
click_target stuck
wait_state '.scroll_y == 500 and .title == "Stuck: 500 0 top"'
key_until Home '.scroll_y == 0 and .title == "Scrolling: 0 none"'
click_target far
wait_state '.scroll_y > 3000 and .title.endswith(" there") and .history_len == 3'
shot scrolling-01
# The page becomes longer and goes to its new end.
click_target more
wait_state '.scroll_y > 8000 and .title.endswith(" there")'
shot scrolling-02
key_until alt+Left '.history_index == 1 and .scroll_y == 0 and .title == "Scrolling: 0 none"'
key_until alt+Right '.history_index == 2 and .scroll_y > 8000 and .title.endswith(" there")'
# A page that is loaded again (shorter, as it was at first) lands where it was, or at its end.
key accel+r
wait_state '.loading == false and .scroll_y > 4000 and .scroll_y < 8000 and .title.endswith(" there")'
# So does one that comes back from the history.
key_until Home '.scroll_y == 0'
click_target away
wait_state '.loading == false and .history_len == 4 and .scroll_y == 0 and .url.endswith("landing.html")'
key_until alt+Left '.history_index == 2 and .loading == false and .scroll_y == 0 and .title.startswith("Scrolling")'
pass "scrolling"
