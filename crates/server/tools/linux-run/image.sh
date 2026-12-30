#!/bin/bash
# Runs an image as it ships (its own CMD, port 7860 and HEALTHCHECK) on the
# PostgreSQL of setup.sh, and prints: the health status and how long it
# took, /api/health, the client's index and first script (hashes, to compare
# the two images), the modes of /app and /data, and the exit of a plain
# `docker stop`.
# Usage: OUT=<scratch dir> bash image.sh <tag: test|go>
set -u
export MSYS_NO_PATHCONV=1
t=$1; db=ship_$t; n=hichat-w13-linux-ship; cd "$OUT" || exit 1
docker exec hichat-w13-linux-pg psql -U hichat_e2e -d postgres -qc "DROP DATABASE IF EXISTS $db WITH (FORCE)" -c "CREATE DATABASE $db"
docker rm -f $n >/dev/null 2>&1
docker run -d --name $n --network container:hichat-w13-linux-pg -v hichat-w13-linux-certs:/certs:ro \
  -e "DATABASE_URL=postgres://hichat_e2e@127.0.0.1:5432/$db?sslmode=verify-full&sslrootcert=/certs/ca.crt&sslcert=/certs/client.crt&sslkey=/certs/client.key" \
  -e JWT_SECRET=hichat-playwright-e2e-secret-key-not-for-production-use -e ENCRYPTION_KEY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef \
  -e LIVEKIT_URL= -e LIVEKIT_API_KEY= -e LIVEKIT_API_SECRET= -e APP_URL=http://localhost:3030/ "hichat-w13-linux:$t" >/dev/null
s=$(date +%s); h=starting
while [ $(($(date +%s) - s)) -lt 150 ]; do h=$(docker inspect -f '{{.State.Health.Status}}' $n); [ "$h" != starting ] && break; sleep 1; done
echo "health=$h after $(($(date +%s) - s))s"
curl -s -w '\n%{http_code} %{content_type}\n' http://127.0.0.1:9979/api/health
curl -s -o "idx-$t.html" -w 'index %{http_code} %{content_type} %{size_download}\n' http://127.0.0.1:9979/
a=$(grep -oE 'assets/[A-Za-z0-9_.-]+\.js' "idx-$t.html" | head -1)
curl -s -o "a-$t.js" -w "$a %{http_code} %{content_type} %{size_download}\n" "http://127.0.0.1:9979/$a"
sha256sum "idx-$t.html" "a-$t.js"
docker exec $n sh -c 'ls -ld /app /app/* /data/*'
docker stop $n >/dev/null; echo "stop exit=$(docker inspect -f '{{.State.ExitCode}}' $n)"
docker logs $n 2>&1 | tail -1
docker rm $n >/dev/null
