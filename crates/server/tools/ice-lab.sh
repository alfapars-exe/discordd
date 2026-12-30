#!/usr/bin/env bash
# The networks for contract/parity/music-ice.mjs, and the runs in them.
#
#   ice-lab.sh <layout> <go-server> <rust-server> <bin dir> <pg dir> <out dir> <scenario>...
#
# Two Docker networks: the music bot's server is in the near one, the listener
# in the far one, LiveKit in both. The bot reaches LiveKit's signalling (through
# signal-proxy.mjs) and its TURN server; the media address is
#   far      LiveKit's in the far network, which the bot cannot reach
#   near     LiveKit's in the near network, reachable
#   tcp      as near, but LiveKit offers its TCP port only (rtc.force_tcp)
#   far-tcp  as far, and the TURN server is plain TCP on 5349 (turn.external_tls)
#   lossy    as near, and the media passes through the proxy too; LiveKit is
#            ICE-lite, or it would find the way around the proxy itself, and
#            the listener is in the near network as well
# The two servers are Linux programs in <bin dir>, with yt-dlp, ffmpeg,
# music-subscriber and an empty deno beside them; <pg dir> has the e2e
# database's certificates (harness.mjs). Keys and certificates are made for
# the run and removed after it. The test CA is given to the server's process
# alone (SSL_CERT_FILE). Needs docker, node, openssl and the images
# livekit/livekit-server, debian:bookworm-slim, node:22-bookworm-slim and
# python:3.12-slim. ICE_LAB_LIVEKIT is LiveKit's version (v1.13.11),
# ICE_LAB_ONLY one of go and rust.
set -euo pipefail
export MSYS_NO_PATHCONV=1
layout=$1 go=$2 rust=$3 bin=$4 pg=$5 out=$6; shift 6
root="$(cd "$(dirname "$0")/../../.." && (pwd -W 2>/dev/null || pwd))"
N=hichat-ice-lab-$$ near=172.28.213 far=172.28.214
tmp="$(mktemp -d "$out/lab.XXXXXX")"
clean() {
  docker rm -f $N-lk $N-bot $N-pg $N-proxy $N-ear >/dev/null 2>&1 || true
  docker network rm $N-near $N-far >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
[ -n "${ICE_LAB_KEEP:-}" ] || trap clean EXIT
key="APIlab$(openssl rand -hex 4)" secret="$(openssl rand -hex 24)"
( cd "$tmp"
  printf 'basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n' > ca.ext
  printf 'subjectAltName=DNS:turn.test\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n' > leaf.ext
  openssl ecparam -name prime256v1 -genkey -noout -out ca.key; openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
  openssl req -new -key ca.key -subj "/CN=ice-lab test CA" -out ca.csr; openssl req -new -key leaf.key -subj "/CN=turn.test" -out leaf.csr
  openssl x509 -req -in ca.csr -signkey ca.key -days 2 -extfile ca.ext -out ca.pem
  openssl ecparam -name prime256v1 -genkey -noout -out other.key; openssl req -new -key other.key -subj "/CN=ice-lab other CA" -out other.csr
  openssl x509 -req -in other.csr -signkey other.key -days 2 -extfile ca.ext -out other.pem
  openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 -extfile leaf.ext -out leaf.pem ) >/dev/null 2>&1
mkdir "$tmp/tls" "$tmp/ca"; mv "$tmp/leaf.pem" "$tmp/leaf.key" "$tmp/tls/"; mv "$tmp/ca.pem" "$tmp/other.pem" "$tmp/ca/"; rm "$tmp"/ca.* "$tmp"/other.* "$tmp"/leaf.*
chmod 644 "$tmp/tls/leaf.key"

node_ip=$far.10 tcp="" lite=true tls="tls_port: 443
  cert_file: /tls/leaf.pem
  key_file: /tls/leaf.key"
case $layout in
  far) ;;
  near) node_ip=$near.10 lite=false ;;
  tcp) node_ip=$near.10 lite=false tcp="force_tcp: true" ;;
  far-tcp) tls="tls_port: 5349
  external_tls: true" ;;
  lossy) node_ip=$near.10 ;;
  *) echo "no layout $layout" >&2; exit 2 ;;
esac
# v1.13 relays to a private address only when it is told to.
peers="allow_restricted_peer_cidrs: [172.28.0.0/16]"
case ${ICE_LAB_LIVEKIT:-} in v1.9.*) peers="" ;; esac
config="port: 19880
logging: {level: debug, pion_level: ${ICE_LAB_PION:-warn}}
rtc:
  tcp_port: 19881
  udp_port: 19882
  node_ip: $node_ip
  use_external_ip: false
  use_ice_lite: $lite
  # LiveKit names node_ip for whichever interface it finds first.
  ips: {includes: [${node_ip%.*}.0/24]}
  $tcp
turn:
  enabled: true
  domain: turn.test
  udp_port: 19478
  $peers
  $tls
room: {enable_remote_unmute: true}
keys: {$key: $secret}"
docker network create --subnet $near.0/24 $N-near >/dev/null
docker network create --subnet $far.0/24 $N-far >/dev/null
docker create --pull never --name $N-lk --network $N-near --ip $near.10 --network-alias turn.test --network-alias other.test -p 127.0.0.1:19880:19880 -p 127.0.0.1:19831:19831 -v "$tmp/tls:/tls:ro" -e LIVEKIT_CONFIG="$config" livekit/livekit-server:${ICE_LAB_LIVEKIT:-v1.13.11} >/dev/null
docker network connect --ip $far.10 $N-far $N-lk
docker start $N-lk >/dev/null
# The proxy shares LiveKit's network, so that both have one address.
media=(); [ $layout = lossy ] && media=(19882 19832 $near.10)
docker run -d --pull never --name $N-proxy --network container:$N-lk -e SIGNAL_PROXY_BIND=0.0.0.0 -e SIGNAL_PROXY_UPSTREAM=$near.10 -v "$root/contract/parity:/parity:ro" node:22-bookworm-slim node /parity/signal-proxy.mjs 19830 19831 19880 "${media[@]}" >/dev/null
docker run -d --pull never --name $N-bot --network $N-near --ip $near.20 -p 127.0.0.1:19820:19820 -v "$bin:/in:ro" -v "$pg:/pg:ro" -v "$tmp/ca:/ca:ro" debian:bookworm-slim sh -c 'mkdir /w; cp /in/* /w/; chmod +x /w/*; exec sleep infinity' >/dev/null
docker run -d --pull never --name $N-ear --network $N-far --ip $far.30 -v "$bin:/in:ro" debian:bookworm-slim sh -c 'mkdir /w; cp /in/music-subscriber /w/; chmod +x /w/*; exec sleep infinity' >/dev/null
ear_url=ws://$far.10:19880
[ $layout = lossy ] && { docker network connect --ip $near.30 $N-near $N-ear; ear_url=ws://$near.10:19880; }
# The database answers on this machine; its certificate names 127.0.0.1.
pgport="$(node -p 'new URL(process.env.HICHAT_E2E_POSTGRES_DSN.replace(/^postgres(ql)?:/, "http:")).port')"
docker run -d --pull never --name $N-pg --network container:$N-bot python:3.12-slim python -c "
import asyncio
async def pipe(r, w):
    try:
        while d := await r.read(65536):
            w.write(d); await w.drain()
    except OSError: pass
    finally: w.close()
async def on(r, w):
    a, b = await asyncio.open_connection('host.docker.internal', $pgport)
    await asyncio.gather(pipe(r, b), pipe(a, w))
async def main():
    async with await asyncio.start_server(on, '127.0.0.1', $pgport) as s: await s.serve_forever()
asyncio.run(main())" >/dev/null
for i in $(seq 1 30); do [ "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:19880/)" = 200 ] && break; sleep 1; done
export MUSIC_AUDIO_LIVEKIT_KEY=$key MUSIC_AUDIO_LIVEKIT_SECRET=$secret MUSIC_ICE_CONTAINER=$N-bot MUSIC_ICE_EAR=$N-ear MUSIC_ICE_CA=/ca/ca.pem MUSIC_ICE_OTHER_CA=/ca/other.pem
export MUSIC_ICE_LIVEKIT_API=http://127.0.0.1:19880 MUSIC_ICE_LIVEKIT_EAR=$ear_url MUSIC_PROXY_CONTROL=http://127.0.0.1:19831 MUSIC_PROXY_SIGNAL=ws://$near.10:19830
tag="$layout${ICE_LAB_TAG:-}"
failed=
for who in go rust; do
  [ -n "${ICE_LAB_ONLY:-}" ] && [ "$ICE_LAB_ONLY" != $who ] && continue
  [ $who = go ] && exe=$go || exe=$rust
  since="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  node "$root/contract/parity/music-ice.mjs" /w/$exe 19820 "$@" > "$out/$tag-$who.txt" 2> "$out/$tag-$who.err" || { echo "$who: exit $?"; failed=1; }
  # Which pair LiveKit saw: without its keys and tokens.
  docker logs --since "$since" $N-lk 2>&1 | grep -iE "candidate|connectionType|turn" | sed "s/$secret/SECRET/g" > "$out/$tag-$who.livekit" || true
done
if [ -z "${ICE_LAB_ONLY:-}" ]; then diff "$out/$tag-go.txt" "$out/$tag-rust.txt" && [ -z "$failed" ] && echo "$tag: equal"; fi
[ -z "$failed" ]
