#!/usr/bin/env bash
# run.sh <profile folder> <query> [seconds]: one trial run, always cleaned up.
cd "$(dirname "$0")"; export TRIAL_PROFILE="$(cygpath -w "$1")" TRIAL_PAGE="${TRIAL_PAGE:-$(cygpath -w "$PWD/page")}" TRIAL_QUERY="$2"
timeout "${3:-30}" ./target/release/hichat-tauri-viability.exe; rc=$?
[ $rc = 0 ] || pwsh -NoProfile -File stop.ps1 "$TRIAL_PROFILE"
exit $rc
