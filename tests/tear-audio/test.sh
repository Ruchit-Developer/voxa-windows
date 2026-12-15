#!/bin/bash
set -eu
cd "$(dirname "$0")"
bash meeting-fixtures.sh
if [ ! -e node_modules ]; then ln -s ../tear/node_modules node_modules; fi
exec ../tear/node_modules/.bin/tear test meeting-start.tear.ts "$@"
