#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later
#
# A loopback Soulseek network for the streaming tests of aulos and rmpd: soulfind, a Nicotine+
# headless peer that shares one FLAC, and orfd logged in beside them. Nothing here touches the
# real network.
#
#   eval "$(scripts/stream-fixture.sh start DIR)"   # prints exports and leaves the fixture running
#   scripts/stream-fixture.sh stop DIR
#
# Needs SOULFIND_BIN (see scripts/build-soulfind.sh), `nicotine` (or NICOTINE_BIN), ffmpeg, curl
# and jq. ORFD_BIN defaults to target/debug/orfd (`cargo build -p orfd`).
#
# Exports: ORF_FIXTURE_URL (orfd), ORF_FIXTURE_KEY (an API key), ORF_FIXTURE_USER (the peer) and
# ORF_FIXTURE_FILE (the name of the shared file).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
action="${1:?start or stop}"
dir="$(realpath -m "${2:?a directory for the fixture}")"
pids="$dir/pids"

free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }

wait_for() { # <what> <timeout s> <command...>
    local what="$1" limit="$2"
    shift 2
    for _ in $(seq $((limit * 10))); do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep 0.1
    done
    echo "$what did not come up; logs are in $dir" >&2
    return 1
}

if [[ "$action" == stop ]]; then
    [[ -f "$pids" ]] && xargs -r kill <"$pids" 2>/dev/null || true
    exit 0
fi

mkdir -p "$dir/share" "$dir/orfd-app" "$dir/home"
: >"$pids"
password=fixture-password
peer=fixture-peer
file=Tone.flac
ffmpeg -y -v error -f lavfi -i "sine=frequency=440:duration=20" -c:a flac "$dir/share/$file"

server_port="$(free_port)"
setsid "${SOULFIND_BIN:?SOULFIND_BIN}" -p "$server_port" -d "$dir/soulfind.db" >"$dir/soulfind.log" 2>&1 &
echo $! >>"$pids"
wait_for soulfind 20 bash -c "exec 3<>/dev/tcp/127.0.0.1/$server_port"

peer_port="$(free_port)"
cat >"$dir/nicotine-config" <<CONF
[server]
server = ('127.0.0.1', $server_port)
login = $peer
passw = $password
auto_connect_startup = True
upnp = False
portrange = ($peer_port, $peer_port)

[transfers]
rescanonstartup = True
shared = [('fixture', '$dir/share')]

[ui]
trayicon = False
CONF
mkdir -p "$dir/nicotine-data" "$dir/nicotine-home"
HOME="$dir/nicotine-home" XDG_DATA_HOME="$dir/nicotine-home" XDG_CONFIG_HOME="$dir/nicotine-home" \
    setsid "${NICOTINE_BIN:-nicotine}" --headless --config "$dir/nicotine-config" --user-data "$dir/nicotine-data" \
    >"$dir/nicotine.log" 2>&1 &
echo $! >>"$pids"
wait_for "Nicotine+" 60 grep -q "Rescan complete" "$dir/nicotine.log"

key=fixture-api-key-0123456789
cat >"$dir/orf.toml" <<CONF
[network]
upnp = false
nat_pmp = false
port_check = false
CONF
cp "$dir/orf.toml" "$dir/orfd-app/orf.toml"
cat >"$dir/orfd-app/slskd.yml" <<CONF
web:
  authentication:
    api_keys:
      fixture:
        key: $key
        role: administrator
CONF
http_port="$(free_port)"
setsid env -i PATH="$PATH" HOME="$dir/home" \
    SLSKD_APP_DIR="$dir/orfd-app" SLSKD_HTTP_PORT="$http_port" \
    SLSKD_USERNAME=admin SLSKD_PASSWORD=fixture-admin-password \
    ORF_SERVER="127.0.0.1:$server_port" ORF_USERNAME=fixture-orfd ORF_PASSWORD="$password" \
    ORF_LISTEN_PORT="$(free_port)" ORF_DOWNLOAD_DIR="$dir/downloads" \
    "${ORFD_BIN:-$root/target/debug/orfd}" >"$dir/orfd.log" 2>&1 &
echo $! >>"$pids"
url="http://127.0.0.1:$http_port"
get() { curl -fsS -H "X-API-Key: $key" "$url$1"; }
wait_for "orfd" 30 bash -c "exec 3<>/dev/tcp/127.0.0.1/$http_port"
wait_for "the orfd session" 30 bash -c "$(declare -f get); key=$key; url=$url; get /api/orf/v1/session | grep -q '\"connected\":true'"
wait_for "the peer's share" 90 bash -c "$(declare -f get); key=$key; url=$url; get /api/orf/v1/users/$peer/browse | grep -q $file"

cat <<OUT
export ORF_FIXTURE_URL=$url
export ORF_FIXTURE_KEY=$key
export ORF_FIXTURE_USER=$peer
export ORF_FIXTURE_FILE=$file
OUT
