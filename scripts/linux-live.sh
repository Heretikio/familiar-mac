#!/bin/zsh
# Runs the Linux live suite on the test machine (LINUX-VIABILITY 4.5, LINUX-PACKAGES.md
# package 4): cross-builds the static binaries (scripts/build-linux.sh),
# copies them to ~/familiar-desktop/bin on the test machine, with fixture-gtk/ and
# packaging/linux-test/ beside them (the layout fm-livetest expects), runs
# `fm-livetest linux` there (it starts the approved test unit
# familiar-test-session.service, a private headless GNOME session, and
# stops it again), keeps the log in target/linux/live/, and stops the unit
# once more on the way out, also when the suite fails.
#
#   scripts/linux-live.sh [--host <ssh alias>] [--arch x86_64|aarch64] [--no-build]
#                        [--dry-run] [-- <fm-livetest linux arguments>]
#
# The test machine is the ssh alias given with --host, else FM_LINUX_HOST.
#
# Only the agent (or person) that owns the test machine runs this. It never enables a
# unit, installs nothing, opens no port and uses no sudo; the test unit must
# already be installed on the test machine (it is not copied from here). The unit is
# stopped on every exit, and its state is printed at the end.
set -euo pipefail
source "${0:A:h}/lib.zsh"
cd "$REPO"

host=${FM_LINUX_HOST:-} arch=x86_64 build=1 dry=0
suite=()
while (( $# )); do
  case $1 in
    --host) host=${2:-}; shift 2 ;;
    --arch) arch=${2:-}; shift 2 ;;
    --no-build) build=0; shift ;;
    --dry-run) dry=1; shift ;;
    --) shift; suite=("$@"); break ;;
    -h|--help) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) fm_die "unknown argument: $1 (see --help)" ;;
  esac
done
case $arch in
  x86_64|aarch64) ;;
  *) fm_die "--arch must be x86_64 or aarch64 (got ${arch:-nothing})" ;;
esac
[[ -n $host ]] || fm_die "name the test machine: --host <ssh alias>, or set FM_LINUX_HOST"
[[ $host =~ '^[A-Za-z0-9][A-Za-z0-9._-]*$' ]] || fm_die "--host must be an ssh host alias (got ${host:-nothing})"

unit=familiar-test-session.service
remote_dir='familiar-desktop'
local_build=$REPO/target/linux/$arch
stamp=$(date -u +%Y-%m-%dT%H-%M-%SZ)
logdir=$REPO/target/linux/live
log=$logdir/$host-$stamp.log
bins=(familiar-desktop familiar-desktop-app fm-atspi-record fm-livetest)
ssh_opts=(-o BatchMode=yes -o ConnectTimeout=10)

# The script run on the test machine, fed on stdin to bash. Its arguments are the suite's.
read -r -d '' remote <<'REMOTE' || true
set -u
unit=familiar-test-session.service
dir="$HOME/familiar-desktop/bin"
stopped=0
stop_unit() {
  if [ "$stopped" = 0 ]; then
    systemctl --user stop "$unit" >/dev/null 2>&1 || true
    stopped=1
    echo "linux-live: $unit is $(systemctl --user is-active "$unit" 2>/dev/null || true)"
  fi
}
if ! systemctl --user cat "$unit" >/dev/null 2>&1; then
  echo "linux-live: $unit is not installed on this machine; nothing was started" >&2
  exit 3
fi
trap stop_unit EXIT
trap 'exit 130' INT TERM
# fm-livetest starts and stops the unit itself; it must be stopped before.
cd "$dir"
rc=0
./fm-livetest linux "$@" || rc=$?
stop_unit
exit "$rc"
REMOTE

run() {
  if (( dry )); then
    print -- "would run: ${(q-)@}"
  else
    "$@"
  fi
}

if (( build )); then
  run scripts/build-linux.sh --arch "$arch"
fi
if (( ! dry )); then
  for b in $bins; do
    [[ -x $local_build/$b ]] || fm_die "missing $local_build/$b (run scripts/build-linux.sh --arch $arch, or drop --no-build)"
  done
fi

fm_note "linux-live: copying the build to $host:~/$remote_dir"
run ssh $ssh_opts "$host" "mkdir -p ~/$remote_dir/bin ~/$remote_dir/linux-test ~/$remote_dir/fixture-gtk"
run scp -q $ssh_opts "${bins[@]/#/$local_build/}" "$host:$remote_dir/bin/"
run scp -q $ssh_opts "$REPO"/fixture-gtk/*(.) "$host:$remote_dir/fixture-gtk/"
[[ -d $REPO/fixture-gtk/web ]] && run scp -q -r $ssh_opts "$REPO/fixture-gtk/web" "$host:$remote_dir/fixture-gtk/"
run scp -q $ssh_opts "$REPO"/packaging/linux-test/*(.) "$host:$remote_dir/linux-test/"

fm_note "linux-live: running fm-livetest linux on $host (log: $log)"
if (( dry )); then
  print -r -- "would run on $host: bash -s -- ${(j: :)${(@q)suite}} (starts $unit, runs ./fm-livetest linux, stops $unit)"
  exit 0
fi
mkdir -p "$logdir"
rc=0
# ssh joins its arguments into one remote command line: quote each one.
ssh $ssh_opts "$host" "bash -s -- ${(j: :)${(@q)suite}}" <<<"$remote" 2>&1 | tee "$log" || rc=${pipestatus[1]}
# Belt and braces: whatever happened above, the test unit must be stopped.
state=$(ssh $ssh_opts "$host" "systemctl --user stop $unit >/dev/null 2>&1; systemctl --user is-active $unit" 2>/dev/null || true)
print -- "linux-live: $unit on $host is ${state:-unknown}; log in $log"
[[ $state == inactive || $state == failed ]] || fm_note "linux-live: WARNING: $unit may still be running on $host"
exit $rc
