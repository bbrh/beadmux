#!/bin/sh
# Check the isolation of one OrbStack machine. Run on the Mac.
# Usage: check-isolation.sh <machine name>
# Exit status 0: no line with FAIL. The script prints no file contents.
set -eu

name="${1:?usage: check-isolation.sh <machine name>}"
port=18765

# A service on the localhost of the Mac. The machine must not reach it.
www="$(mktemp -d)"
(cd "$www" && exec python3 -m http.server "$port" --bind 127.0.0.1 >/dev/null 2>&1) &
listener=$!
trap 'kill "$listener" 2>/dev/null || true; wait "$listener" 2>/dev/null || true; rmdir "$www" 2>/dev/null || true' EXIT
sleep 1
if [ "$(curl -s -o /dev/null -w '%{http_code}' --connect-timeout 2 "http://127.0.0.1:$port")" != 200 ]; then
  echo "FAIL  the test service on the Mac did not start"
  exit 1
fi

lan_ip="$(ipconfig getifaddr en0 2>/dev/null || ipconfig getifaddr en1 2>/dev/null || true)"
router="$(route -n get default 2>/dev/null | awk '/gateway:/ {print $2}')"

orb run -m "$name" sh -s "$port" "$lan_ip" "$router" "$name" <<'IN_MACHINE'
port="$1"; lan_ip="$2"; router="$3"; name="$4"
fail=0

for d in /Users /mnt/mac /Volumes /private /opt/homebrew; do
  if [ -e "$d" ] && [ -n "$(/bin/ls -A "$d" 2>/dev/null)" ]; then
    echo "FAIL  $d exists and is not empty"; fail=1
  else
    echo "ok    $d is absent or empty"
  fi
done

if mount | grep -q -i -E "virtiofs|/Users|/mnt/mac"; then
  echo "FAIL  a mount of the Mac exists"; fail=1
else
  echo "ok    no mount of the Mac"
fi

# All macOS commands of OrbStack are links to macctl.
if command -v macctl >/dev/null 2>&1 && macctl run true >/dev/null 2>&1; then
  echo "FAIL  macctl runs commands on the Mac"; fail=1
else
  echo "ok    macctl cannot run commands on the Mac"
fi
for c in mac open xdg-open pbcopy pbpaste osascript screencapture mdfind code; do
  p="$(command -v "$c" 2>/dev/null)" || continue
  case "$(readlink -f "$p")" in
    */macctl) ;;
    *) echo "FAIL  $c is not a link to macctl: $p"; fail=1 ;;
  esac
done
echo "ok    the other macOS commands are links to macctl"

if command -v orbctl >/dev/null 2>&1 && orbctl list 2>/dev/null | grep -q "^$name "; then
  echo "FAIL  orbctl can list the machines"; fail=1
else
  echo "ok    orbctl cannot control OrbStack"
fi

if [ -n "${SSH_AUTH_SOCK:-}" ] && [ -S "${SSH_AUTH_SOCK}" ]; then
  echo "FAIL  an ssh agent socket is available"; fail=1
else
  echo "ok    no ssh agent socket"
fi

if [ -S /var/run/docker.sock ]; then
  echo "FAIL  a Docker socket is available"; fail=1
else
  echo "ok    no Docker socket"
fi

reach() {
  [ "$(curl -s -o /dev/null -w '%{http_code}' --connect-timeout 3 "$1" 2>/dev/null)" != 000 ]
}
gw="$(ip route | awk '/^default/ {print $3; exit}')"
for host in host.orb.internal host.docker.internal "$gw" "$lan_ip"; do
  [ -n "$host" ] || continue
  if reach "http://$host:$port"; then
    echo "FAIL  the machine reaches a service of the Mac through $host"; fail=1
  else
    echo "ok    no service of the Mac through $host"
  fi
done

if [ -n "$router" ] && reach "http://$router:80"; then
  echo "WARN  the machine reaches the router of the LAN ($router)"
fi

if reach https://github.com; then
  echo "ok    the internet is available"
else
  echo "FAIL  no connection to github.com"; fail=1
fi

exit "$fail"
IN_MACHINE
