#!/usr/bin/env bash
# CSS transforms: a card grows when it is clicked, and clicks reach a turned button and what is in
# an upside down frame.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

start_browser "$BASE/gui/start.html"
wait_state '.title == "GUI Start" and .loading == false'
key accel+l
type_text "$BASE/gui/transforms.html"
key Return
wait_state '.title == "Transforms" and .loading == false and .history_len == 2'
click_target card
wait_state '.title.startswith("Transforms: matrix(1.494")'
shot transforms-01
click_target spot
wait_state '.title == "Transforms: frame hit"'
click_target turned
wait_state '.title == "Transforms: turned 400 1"'
shot transforms-02
pass "transforms"
