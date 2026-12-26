#!/usr/bin/env bash
# <meta http-equiv=refresh>: a redirect takes the place of its page in the tab's history, and
# works in a background tab. sessionStorage lasts for the tab's pages, and no other tab's.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/refresh.html"
key Return
wait_state '.title == "Landed refresh" and .history_len == 2 and .loading == false'
# Back skips the page that redirected.
key_until alt+Left '.title == "GUI Start" and .history_index == 0'

# So it does for a page whose script submits its form or sets its location while it loads.
for page in submits:form moves:location; do
  key accel+l
  type_text "$BASE/gui/${page%%:*}.html"
  key Return
  wait_state ".url.endswith('landing.html?by=${page##*:}') and .history_len == 2 and .loading == false"
  key_until alt+Left '.title == "GUI Start" and .history_index == 0'
done

# In the background: the redirect comes due while another tab is shown.
key accel+l
type_text "$BASE/gui/refresh.html?5"
key Return
wait_state '.title == "Refreshing" and .loading == false'
key accel+t
wait_state '.window_tabs == 2 and .focused == "urlbar"'
type_text "$BASE/gui/landing.html"
key Return
wait_state '.title == "Landed undefined" and .loading == false'
sleep 6
wait_state '.title == "Landed undefined" and .active_tab == 1'
key accel+w
wait_state '.window_tabs == 1 and .title == "Landed refresh" and .history_len == 2'
pass "refresh"
