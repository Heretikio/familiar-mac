#!/bin/zsh
# Bundle checks of the app package (DESIGN 20.3 "Done when"), on the signed
# dev bundle built by scripts/bundle.sh --variant dev. No permission is
# needed or requested: the app runs with --fake-backend (no AX call at all),
# nothing is clicked or typed, and every file goes under a scratch folder.
#
#   crates/fm-app/scripts/bundle-checks.sh [--no-build] [--scratch <dir>]
#
# 1. open -g -j -a with a scratch HOME and socket and FAMILIAR_MAC_NO_ONBOARDING=1:
#    a signed test client gets hello_ack; an unsigned one is refused; the app is
#    its own responsible process (method responsibility); the stop key registers.
# 2. The executable started directly: it relaunches through LaunchServices and
#    exits without binding the socket, leaving exactly one new instance.
# 3. FAMILIAR_MAC_SHOW_ONBOARDING=1: the onboarding page finishes loading in the
#    signed hardened-runtime bundle (logged by the navigation delegate).
#
# Exit 0 when every check passes, 1 on a failure, 77 when this Mac has no
# Apple Development identity.
set -euo pipefail
source "${0:A:h}/../../../scripts/lib.zsh"
cd "$REPO"

build=1
scratch=${TMPDIR:-/tmp}/fm-app-bundle
while (( $# )); do
  case $1 in
    --no-build) build=0; shift ;;
    --scratch) scratch=${2:?}; shift 2 ;;
    *) fm_die "unknown argument: $1" ;;
  esac
done

identities=("${(@f)$(security find-identity -v -p codesigning 2>/dev/null \
  | sed -n 's/^ *[0-9][0-9]*) [0-9A-Fa-f]\{40\} "\(.*\)"$/\1/p' | grep '^Apple Development: ' | sort -u || true)}")
identities=(${identities:#})
if (( ${#identities} == 0 )); then
  print -u2 -- "bundle-checks: skipped: no Apple Development signing identity on this Mac"
  exit 77
fi
(( ${#identities} == 1 )) || fm_die "more than one Apple Development identity; this script needs exactly one"
identity=${identities[1]}

if (( build )); then
  scripts/bundle.sh --variant dev >/dev/null
fi
app="$REPO/target/bundle/dev/Familiar for Mac (dev).app"
exe="$app/Contents/MacOS/familiar-mac-app"
snapshot="$REPO/crates/fm-ax-api/testdata/textedit.json"
[[ -x $exe ]] || fm_die "no dev bundle at $app"
[[ -f "$app/Contents/Resources/web/onboarding.html" ]] || fm_die "the bundle has no Resources/web/onboarding.html"
[[ -f "$app/Contents/Resources/web/activity.html" ]] || fm_die "the bundle has no Resources/web/activity.html"

# Short paths: a socket path must fit in 104 bytes.
rm -rf -- "$scratch"
mkdir -p "$scratch/bin"
cargo build --release -q -p fm-app --example fm-hello-client
client="$scratch/bin/fm-hello-client"
cp "$REPO/target/release/examples/fm-hello-client" "$client"
# The signed copy passes the app's peer check like the real helper.
codesign --force --options runtime --timestamp=none -i io.heretik.familiar-mac.dev.helper -s "$identity" "$client" >/dev/null 2>&1 \
  || fm_die "cannot sign the test client"
unsigned="$scratch/bin/fm-hello-client-unsigned"
cp "$REPO/target/release/examples/fm-hello-client" "$unsigned"

fail=0
ok() { print -- "ok   $*" }
bad() { print -- "FAIL $*"; fail=1 }
note() { print -- "note $*" }

# Pids of running instances of this bundle's executable.
instances() { ps -axo pid=,comm= | awk -v exe="$exe" '{p=$1; $1=""; sub(/^ /,""); if ($0 == exe) print p}' }
ppid_of() { ps -o ppid= -p "$1" | tr -d ' ' }
stop_all() {
  local p
  for p in $(instances); do kill -TERM "$p" 2>/dev/null || true; done
  for _ in {1..50}; do [[ -z "$(instances)" ]] && return 0; sleep 0.1; done
  for p in $(instances); do kill -KILL "$p" 2>/dev/null || true; done
}
trap stop_all EXIT
wait_for() { # seconds command...
  local n=$(( $1 * 10 )); shift
  for _ in {1..$n}; do "$@" >/dev/null 2>&1 && return 0; sleep 0.1; done
  return 1
}
log_of() { print -- "$1/Library/Logs/Familiar for Mac (dev)/app.log" }
answers() { "$client" hello "$1" >/dev/null 2>&1 }
quit_app() { # socket pid
  local out
  out=$("$client" call "$1" familiar/quit 2>/dev/null || true)
  if [[ $out != *'"quitting":true'* ]]; then
    kill -TERM "$2" 2>/dev/null || true
  fi
  wait_for 12 sh -c "! kill -0 $2 2>/dev/null" || kill -KILL "$2" 2>/dev/null || true
}

stop_all
[[ -z "$(instances)" ]] || fm_die "a dev instance is still running"

# 1. Through LaunchServices.
h1=$scratch/h1; s1=$scratch/s1/mac.sock
mkdir -p "$h1"
open -g -j -a "$app" --env "HOME=$h1" --env "FAMILIAR_MAC_SOCK=$s1" --env FAMILIAR_MAC_NO_ONBOARDING=1 \
  --args --fake-backend "$snapshot"
if wait_for 20 answers "$s1"; then ok "open -g -j -a: the app answers on the scratch socket"; else bad "open -g -j -a: no answer on $s1"; fi
pids=($(instances))
pid=${pids[1]:-0}
(( ${#pids} == 1 )) && ok "exactly one instance (pid $pid)" || bad "instances: ${pids[*]:-none}"
[[ $(ppid_of $pid) == 1 ]] && ok "its parent is launchd" || bad "parent is $(ppid_of $pid)"
ack=$("$client" hello "$s1" s-bundle1 || true)
[[ $ack == *'"type":"hello_ack"'*'"session":"s-bundle1"'* ]] && ok "signed client: hello_ack with the session from FAMILIAR_SESSION" || bad "signed client: $ack"
refused=$("$unsigned" hello "$s1" || true)
[[ $refused == *'"type":"hello_error"'*'"code":"app_updated"'* ]] && ok "unsigned client: refused with hello_error app_updated" || bad "unsigned client: $refused"
log1=$(log_of "$h1")
grep -q "startup: responsibility ok=true method=responsibility pid=$pid responsible_pid=$pid " "$log1" \
  && ok "log: responsible pid equals its own pid ($pid), method responsibility" || bad "log: responsibility line missing or wrong"
grep -q "hotkey: registered status=0 handler_status=0" "$log1" && ok "the stop key registered with noErr" || bad "the stop key did not register"
grep -q "socket: pid [0-9]* admitted: peer verified by code signature as io.heretik.familiar-mac.dev.helper" "$log1" \
  && ok "log: the signed client was verified by code signature" || bad "log: no signature admission line"
! grep -q "onboarding: window opened" "$log1" && ok "no onboarding window with FAMILIAR_MAC_NO_ONBOARDING=1" || bad "onboarding opened"
[[ $(stat -f %Lp "$s1") == 600 && $(stat -f %Lp "${s1:h}") == 700 ]] && ok "socket 0600 in a 0700 folder" || bad "socket modes $(stat -f %Lp "$s1") $(stat -f %Lp "${s1:h}")"
st=$("$client" call "$s1" familiar/status || true)
if [[ $st == *'"result"'* ]]; then
  [[ $st == *'"method":"responsibility"'* && $st == *"\"responsible_pid\":$pid"* && $st == *"\"pid\":$pid"* ]] \
    && ok "familiar/status: responsible pid equals its own pid, method responsibility" || bad "familiar/status: ${st[1,300]}"
else
  note "familiar/status not served yet (fm_mcp::serve_connection is a stub until the mcp package merges); the log line above checked the same fact"
fi
quit_app "$s1" "$pid"
[[ -z "$(instances)" ]] && ok "the app quit" || bad "still running: $(instances)"

# 2. The executable started directly (charged to this terminal): relaunch.
h2=$scratch/h2; s2=$scratch/s2/mac.sock
mkdir -p "$h2"
rc=0
HOME=$h2 FAMILIAR_MAC_SOCK=$s2 FAMILIAR_MAC_NO_ONBOARDING=1 "$exe" --fake-backend "$snapshot" >"$scratch/direct.out" 2>&1 &
first=$!
wait $first || rc=$?
(( rc == 0 )) && ok "direct start: the first instance exited (status 0)" || bad "direct start: the first instance exited with $rc"
log2=$(log_of "$h2")
grep -q "\[$first\] startup: responsibility ok=false .* decision=Relaunch" "$log2" && ok "direct start: charged to another process, decision Relaunch" || bad "direct start: no Relaunch decision logged"
grep -q "\[$first\] socket: listening" "$log2" && bad "direct start: the first instance bound the socket" || ok "direct start: the first instance did not bind the socket"
newpid=$(sed -n "s/^.*\[$first\] relaunch: started a new instance (pid \([0-9]*\)).*/\1/p" "$log2" | head -1)
[[ -n $newpid ]] && ok "direct start: relaunched as pid $newpid" || bad "direct start: no relaunch line"
if wait_for 20 answers "$s2"; then ok "the relaunched instance answers on the scratch socket"; else bad "the relaunched instance does not answer on $s2"; fi
pids=($(instances))
(( ${#pids} == 1 )) && [[ ${pids[1]} == $newpid ]] && ok "exactly one instance, the relaunched one" || bad "instances: ${pids[*]:-none} (expected $newpid)"
[[ -n $newpid && $(ppid_of $newpid) == 1 ]] && ok "the relaunched instance's parent is launchd" || bad "relaunched parent: $(ppid_of ${newpid:-0})"
grep -q "\[$newpid\] startup: responsibility ok=true method=responsibility pid=$newpid responsible_pid=$newpid .*relaunched=true" "$log2" \
  && ok "the relaunched instance is its own responsible process and carries the marker" || bad "relaunched instance: responsibility line missing or wrong"
[[ -n $newpid ]] && quit_app "$s2" "$newpid"

# 3. The onboarding page loads in the signed, hardened-runtime bundle.
h3=$scratch/h3; s3=$scratch/s3/mac.sock
mkdir -p "$h3"
sig=$(codesign -dv "$app" 2>&1 || true)
[[ $sig == *flags=*runtime* ]] && ok "the bundle has the hardened runtime" || bad "no hardened runtime"
open -g -j -a "$app" --env "HOME=$h3" --env "FAMILIAR_MAC_SOCK=$s3" --env FAMILIAR_MAC_SHOW_ONBOARDING=1 \
  --args --fake-backend "$snapshot"
log3=$(log_of "$h3")
if wait_for 30 grep -q "onboarding: page loaded" "$log3"; then
  ok "onboarding: the page finished loading (navigation delegate)"
else
  bad "onboarding: the page did not finish loading"
fi
grep -q "onboarding: navigation to .* cancelled" "$log3" && bad "onboarding: a navigation was cancelled" || ok "onboarding: no navigation left the web folder"
pid3=$(instances | head -1)
[[ -n $pid3 ]] && quit_app "$s3" "$pid3"

stop_all
(( fail )) && { print -u2 -- "bundle-checks: FAILED"; exit 1 }
print -- "bundle-checks: ok"
