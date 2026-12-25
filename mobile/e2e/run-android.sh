#!/usr/bin/env bash
# Starts an emulator, the test server and the web client, then runs android.mjs. For CI on Linux.
#   HICHAT_E2E_POSTGRES_DSN=... bash e2e/run-android.sh <apk> <output folder>
set -euo pipefail
apk=$(realpath "$1")
mkdir -p "$2"
out=$(realpath "$2")
cd "$(dirname "$0")/../.."

export PATH="$JAVA_HOME/bin:$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/emulator:$ANDROID_HOME/platform-tools:$PATH"
export ANDROID_USER_HOME="$RUNNER_TEMP/hichat-android"
export ANDROID_AVD_HOME="$ANDROID_USER_HOME/avd"
mkdir -p "$ANDROID_AVD_HOME"
image='system-images;android-35;google_apis;x86_64'
sdkmanager "$image" > /dev/null
echo no | avdmanager create avd --name hichat-rn --package "$image" --device pixel_6 --force
sudo chmod a+rw /dev/kvm

# The emulator knows this computer as 10.0.2.2; with that address here too, both sides
# of a call can use the one address that the media server gives out.
sudo ip addr add 10.0.2.2/32 dev lo
livekit=$(docker run -d --network host livekit/livekit-server:v1.9.12@sha256:2c13cbf2edcbf13ea7b20d05c10b394d04d8fb3fe358269cff845a90b4de9576 \
  --dev --node-ip 10.0.2.2 --config-body 'rtc: { tcp_port: 7881, udp_port: 7882, enable_loopback_candidate: true }')

HICHAT_E2E_RUN_ID="run-$(date +%s)-$$-$(openssl rand -hex 8)" node e2e/scripts/start-server.mjs > "$out/server.log" 2>&1 &
server=$!
(cd client && HICHAT_DEV_API_TARGET=http://127.0.0.1:9090 exec node node_modules/vite/bin/vite.js) > "$out/web.log" 2>&1 &
web=$!
emulator -avd hichat-rn -no-window -no-audio -no-boot-anim -gpu swiftshader_indirect -camera-front emulated -camera-back emulated > "$out/emulator.log" 2>&1 &
emulator=$!
finish() {
  kill "$server" "$web" "$emulator" 2>/dev/null || true
  docker logs "$livekit" > "$out/livekit.log" 2>&1 || true
  docker rm -f "$livekit" > /dev/null || true
}
trap finish EXIT

deadline=$((SECONDS + 420))
until [[ "$(timeout 5 adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == 1 ]] &&
  curl -fsS -o /dev/null http://127.0.0.1:9090/api/health 2>/dev/null &&
  curl -fsS -o /dev/null http://127.0.0.1:7880 2>/dev/null &&
  curl -fsS -o /dev/null http://localhost:3030 2>/dev/null; do
  if ! kill -0 "$emulator" 2>/dev/null || ! kill -0 "$server" 2>/dev/null || ! kill -0 "$web" 2>/dev/null || ((SECONDS >= deadline)); then
    tail -50 "$out/emulator.log" "$out/server.log" "$out/web.log"
    exit 1
  fi
  sleep 2
done
adb shell settings put global window_animation_scale 0
adb shell settings put global transition_animation_scale 0
adb shell settings put global animator_duration_scale 0
node mobile/e2e/android.mjs "$apk" "$out"
