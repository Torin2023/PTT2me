#!/bin/bash
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted ]]
[[ "$(uname -m)" == arm64 && -n "${RUNNER_TEMP:-}" ]]
case "$(sw_vers -productVersion)" in 15|15.*) ;; *) exit 2 ;; esac
sw_vers
uname -m
rustc --version
kind="${CASE:?}"
case "$kind" in full|update) ;; *) exit 2 ;; esac
base=3.0.1
target=3.1.0
[[ "${TARGET_SOURCE_COMMIT:?}" =~ ^[0-9a-f]{40}$ && "${TARGET_BUILD:?}" =~ ^[0-9]{12}$ ]]
[[ "${PTT2ME_PRIVATE_INPUTS:?}" == "$RUNNER_TEMP"/ptt2me-private-dmgs.* ]]
qa_binary="$PWD/target/debug/examples/verify_fixture_install"
qa() { DYLD_LIBRARY_PATH="${qa_binary%/*}" "$qa_binary" "$@"; }
root="$(mktemp -d "$RUNNER_TEMP/ptt2me-install-cycle.XXXXXX")"
mount="$root/mount"
mkdir -p "$mount" "$root/Applications"
support="$HOME/Library/Application Support/PTT2me"
app="$root/Applications/PTT2me.app"
id=com.ptt2me.app
gate() { echo "FAIL: $*" >&2; exit 1; }
cleanup() {
  local pid
  while read -r pid; do
    if [[ "$pid" =~ ^[0-9]+$ ]]; then kill -TERM "$pid" 2>/dev/null || true; fi
  done < <(gui_pids)
  hdiutil detach "$mount" >/dev/null 2>&1 || true
  if [[ "${root:?}" == "$RUNNER_TEMP"/ptt2me-install-cycle.* ]]; then
    rm -rf -- "$root"
  fi
}
[[ ! -e "$support" ]] || gate "runner already contains PTT2me data"
pgrep -x PTT2me >/dev/null && gate "preexisting running session"
# Clean only files and processes in this fresh authenticated hosted runner.
# Traps are installed once the exact process-matching function is defined.
log stream --level debug --style compact --predicate 'process == "PTT2me" AND subsystem == "com.ptt2me.app"' > "$root/app.log" 2>&1 &
log_pid=$!
fetch_public() {
  local version="$1" asset="$2"
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --max-time 300 \
    "https://github.com/Torin2023/PTT2me/releases/download/v$version/$asset" -o "$root/$asset"
}
fetch_target() {
  [[ -f "$PTT2ME_PRIVATE_INPUTS/$1" && ! -L "$PTT2ME_PRIVATE_INPUTS/$1" ]]
  cp -- "$PTT2ME_PRIVATE_INPUTS/$1" "$root/$1"
}
install_image() {
  hdiutil verify "$1" > /dev/null
  hdiutil attach "$1" -nobrowse -readonly -noautoopen -mountpoint "$mount" > /dev/null
  /usr/bin/osascript - "$mount/PTT2me.app" "$root/Applications" <<'APPLESCRIPT'
on run argv
    set incoming to POSIX file (item 1 of argv) as alias
    set destinationFolder to POSIX file (item 2 of argv) as alias
    tell application "Finder" to duplicate incoming to destinationFolder with replacing
end run
APPLESCRIPT
  hdiutil detach "$mount" > /dev/null
  codesign --verify --deep --strict "$app"
}
await_version() {
  /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist" | grep -Fxq "$1"
}
gui_pids() {
  # The ASR worker has the same executable name. Match the installed normal
  # launch's full command, excluding the production --asr-worker process.
  ps -ax -o pid=,command= | awk -v exe="$app/Contents/MacOS/PTT2me" '
    { pid=$1; sub(/^[[:space:]]*[0-9]+[[:space:]]+/, "");
      if ($0 == exe || index($0, exe " -psn_") == 1) print pid }
  '
}
trap 'kill "$log_pid" 2>/dev/null || true; cleanup' EXIT
launch_app() {
  open -n "$app"
  local pid
  for attempt in {1..20}; do
    pid="$(gui_pids)"
    if [[ "$pid" =~ ^[0-9]+$ ]]; then
      sleep 1
      if [[ "$(gui_pids)" == "$pid" ]]; then
        last_pid="$pid"
        printf 'Installed main process PID: %s\n' "$last_pid"
        return 0
      fi
    fi
    sleep 1
  done
  ps -ax -o pid=,command= | awk -v exe="$app/Contents/MacOS/PTT2me" 'index($0,exe) && $0 !~ /awk/ {print}'
  grep -E 'state=|error_category' "$root/app.log" | tail -20 || true
  gate "installed main app did not stay running"
}
quit_app() {
  /usr/bin/osascript -e 'tell application id "com.ptt2me.app" to quit'
  for attempt in {1..20}; do
    pgrep -x PTT2me >/dev/null || return 0
    sleep 1
  done
  gate "installed app did not quit"
}
require_runtime_ready_or_permission_blocked() {
  for attempt in {1..35}; do
    if grep -E "PTT2me\[$last_pid:[^]]+\].*state=\"permission_reset_failed\"" "$root/app.log" > /dev/null; then
      gate "the installed candidate failed permission setup"
    fi
    if grep -E "PTT2me\[$last_pid:[^]]+\].*state=\"(permission_blocked|ready)\"" "$root/app.log"; then
      return 0
    fi
    sleep 1
  done
  gate "no observed permission state for installed candidate process $last_pid"
}
wait_model() {
  for attempt in {1..30}; do
    qa model "$support" >/dev/null 2>&1 && return 0
    sleep 1
  done
  gate "installed app did not provision the exact v4 model"
}
old="PTT2me-$base-full-macos-arm64.dmg"
old_manifest="PTT2me-$base-signed-update-manifest.json"
fetch_public "$base" "$old"
fetch_public "$base" "$old_manifest"
qa published-full "$root/$old" "$root/$old_manifest"
install_image "$root/$old"
await_version "$base"
launch_app
wait_model
# The previous release already has the exact same verified v4 model. Update
# must retain that directory rather than silently unpacking a second model.
model_path="$(qa model "$support")"
[[ "$model_path" == "$support/models/"* ]] || gate "unexpected verified model location"
model_before="$(stat -f '%d:%i' "$model_path")"
quit_app
defaults write "$id" 'ptt2me.output.append-space' -bool true
new="PTT2me-$target-$kind-macos-arm64.dmg"
new_manifest="PTT2me-$target-signed-update-manifest.json"
fetch_target "$new"
fetch_target "$new_manifest"
qa target "$root/$new_manifest" "$support" "$kind" "$root/$new" "$TARGET_SOURCE_COMMIT" "$TARGET_BUILD"
install_image "$root/$new"
await_version "$target"
for pair in "CFBundleVersion:$TARGET_BUILD" "PTT2meSourceCommit:$TARGET_SOURCE_COMMIT" "LSMinimumSystemVersion:15.0"; do
  /usr/libexec/PlistBuddy -c "Print :${pair%%:*}" "$app/Contents/Info.plist" | grep -Fxq "${pair#*:}" ||
    gate "installed application identity disagrees with the signed target: ${pair%%:*}"
done
validate_retained_model() {
  wait_model
  [[ "$(qa model "$support")" == "$model_path" ]] || gate "model path changed after replacement"
  if [[ "$kind" == update ]]; then
    [[ "$(stat -f '%d:%i' "$model_path")" == "$model_before" ]] || gate "Update recreated the existing v4 model directory"
  fi
}
launch_app
validate_retained_model
require_runtime_ready_or_permission_blocked
[[ "$(defaults read "$id" 'ptt2me.output.append-space')" == 1 ]] || gate "output preference did not survive update"
quit_app
launch_app
validate_retained_model
require_runtime_ready_or_permission_blocked
[[ "$(defaults read "$id" 'ptt2me.output.append-space')" == 1 ]] || gate "output preference did not survive second launch"
quit_app
grep -E 'permission_blocked|resetting_permissions|permission_reset_failed|ready' "$root/app.log" | tail -15 || true
printf 'PASS: %s -> %s via verified %s, Finder replacement, v4 model and preferences after two launches\n' "$base" "$target" "$kind"
printf '%s\n' "- **PASS**: $base → $target ($kind); independently verified image, Finder replacement, v4 and non-default preference retained on both launches." >> "$GITHUB_STEP_SUMMARY"
