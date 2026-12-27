#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/adb.sh
source "$ROOT_DIR/scripts/adb.sh"

echo "[echo-dot] 1/6 running config tests..."
(cd "$ROOT_DIR" && python3 -m unittest discover -s test -p "test_*.py")

echo "[echo-dot] 2/6 ensuring partition backup exists..."
bash "$ROOT_DIR/scripts/backup.sh"

echo "[echo-dot] 3/6 building ARMv7 mayphus-node and mayphus-echo-audio..."
bash "$ROOT_DIR/scripts/build.sh"

echo "[echo-dot] 4/6 verifying connected Echo Dot..."
echo_dot_select_adb
CODENAME="$(dot_adb shell getprop ro.product.device | tr -d '\r\n')"
if [ "${FORCE:-0}" != "1" ] && [ "$CODENAME" != "biscuit_puffin" ] && [ "$CODENAME" != "biscuit" ]; then
  echo "[echo-dot] ERROR: expected biscuit_puffin/biscuit, got '$CODENAME' (set FORCE=1 to override)" >&2
  exit 1
fi

TMP_ENV="$(mktemp "${TMPDIR:-/tmp}/echo-dot-node.env.XXXXXX")"
TMP_AUTH=""
TMP_SECRETS=""
TMP_SCM=""
TMP_DTLN=""
TMP_PBFW=""
cleanup() {
  rm -f "$TMP_ENV"
  if [ -n "$TMP_AUTH" ]; then
    rm -f "$TMP_AUTH"
  fi
  if [ -n "$TMP_SECRETS" ]; then
    rm -f "$TMP_SECRETS"
  fi
  if [ -n "$TMP_SCM" ]; then
    rm -f "$TMP_SCM"
  fi
  if [ -n "$TMP_DTLN" ]; then
    rm -f "$TMP_DTLN"
  fi
  if [ -n "$TMP_PBFW" ]; then
    rm -f "$TMP_PBFW"
  fi
}
trap cleanup EXIT

if [ "${ECHO_DOT_EXPLICIT_DEVICE_NAME:-0}" != "1" ]; then
  EXISTING_NODE_ID="$(dot_adb shell 'sed -n "s/^MAYPHUS_NODE_ID=//p" /data/local/mayphus/node.env 2>/dev/null | head -n 1' 2>/dev/null | tr -d '\r\n' || true)"
  if [ -n "$EXISTING_NODE_ID" ]; then
    DEVICE_NAME="$EXISTING_NODE_ID"
    echo "[echo-dot] preserving existing MAYPHUS_NODE_ID=$DEVICE_NAME"
  fi
fi

KWS_ENGINE="${MAYPHUS_KWS:-pryon}"
cat > "$TMP_ENV" <<EOF
MAYPHUS_NODE_ID=${DEVICE_NAME}
MAYPHUS_AUDIO_BACKEND=${AUDIO_BACKEND:-alsa}
MAYPHUS_KWS=${KWS_ENGINE}
VOICE_URL=${VOICE_URL}
PEERS=${PEERS:-}
MAYPHUS_VOICE_URL=${VOICE_URL}
MAYPHUS_PEERS=${PEERS:-}
EOF

echo "[echo-dot] 5/6 syncing clock, auth/brain, wake model, binaries & config to /data/local/mayphus/..."
UTC_NOW="$(date -u +%m%d%H%M%Y.%S)"
dot_adb shell "date -u $UTC_NOW >/dev/null 2>&1 || true; echo \"[echo-dot] clock: \$(date -u)\""

dot_adb shell "mkdir -p /data/local/mayphus/data"
dot_adb push "$ROOT_DIR/build/mayphus-node" /data/local/mayphus/mayphus-node >/dev/null
dot_adb push "$ROOT_DIR/build/mayphus-echo-audio" /data/local/mayphus/mayphus-echo-audio >/dev/null
dot_adb push "$ROOT_DIR/scripts/start-mayphus.sh" /data/local/mayphus/start-mayphus.sh >/dev/null
dot_adb push "$ROOT_DIR/config/services.disable" /data/local/mayphus/services.disable >/dev/null
dot_adb push "$TMP_ENV" /data/local/mayphus/node.env >/dev/null

# Sync local DSP binary assets (INT8 DTLN-aec-256 + pre-warmed PBFDAF weights).
sync_dsp_asset() {
  local dest_name="$1"
  local local_a="$2"
  local local_b="$3"
  local remote_path="$4"
  local out_var="$5"
  if [ -f "$local_a" ]; then
    dot_adb push "$local_a" "/data/local/mayphus/$dest_name" >/dev/null
    dot_adb shell "chmod 644 /data/local/mayphus/$dest_name"
    echo "[echo-dot] synced $dest_name from $local_a"
  elif [ -f "$local_b" ]; then
    dot_adb push "$local_b" "/data/local/mayphus/$dest_name" >/dev/null
    dot_adb shell "chmod 644 /data/local/mayphus/$dest_name"
    echo "[echo-dot] synced $dest_name from $local_b"
  else
    local tf
    tf="$(mktemp "${TMPDIR:-/tmp}/echo-dot-${dest_name}.XXXXXX")"
    if scp -q -o ConnectTimeout=3 "${HUB_HOST:-pb62}:$remote_path" "$tf" 2>/dev/null; then
      dot_adb push "$tf" "/data/local/mayphus/$dest_name" >/dev/null
      dot_adb shell "chmod 644 /data/local/mayphus/$dest_name"
      eval "$out_var=\"\$tf\""
      echo "[echo-dot] synced $dest_name from ${HUB_HOST:-pb62}:$remote_path"
    else
      rm -f "$tf"
      echo "[echo-dot] WARNING: $dest_name not found locally or on ${HUB_HOST:-pb62}:$remote_path"
    fi
  fi
}
sync_dsp_asset "dtln_aec.bin" \
  "$ROOT_DIR/build/assets/dtln_aec.bin" \
  "$HOME/.mayphus/echo-dot-assets/dtln_aec_256.bin" \
  "~/mayphus-audio-lab/local-assets/dtln_aec_256.bin" \
  TMP_DTLN
sync_dsp_asset "pbfdaf_w.bin" \
  "$ROOT_DIR/build/assets/pbfdaf_w.bin" \
  "$HOME/.mayphus/echo-dot-assets/pbfdaf_w.bin" \
  "~/mayphus-audio-lab/local-assets/pbfdaf_w.bin" \
  TMP_PBFW

# Sync optional Sherpa-ONNX English KWS runtime & model (skip re-pushing if KWS=pryon and already present).
SHERPA_LOCAL="$HOME/.mayphus/echo-dot-assets/sherpa"
if [ "$KWS_ENGINE" = "pryon" ] && dot_adb shell "test -f /data/local/mayphus/sherpa/lib/libsherpa-onnx-c-api.so" 2>/dev/null; then
  echo "[echo-dot] keeping existing sherpa-onnx KWS assets on device (MAYPHUS_KWS=pryon)"
elif [ -d "$SHERPA_LOCAL/lib" ] && [ -d "$SHERPA_LOCAL/kws-en" ]; then
  dot_adb shell "mkdir -p /data/local/mayphus/sherpa/lib /data/local/mayphus/sherpa/kws-en"
  dot_adb push "$SHERPA_LOCAL/lib/." /data/local/mayphus/sherpa/lib/ >/dev/null
  dot_adb push "$SHERPA_LOCAL/kws-en/." /data/local/mayphus/sherpa/kws-en/ >/dev/null
  [ -f "$SHERPA_LOCAL/keywords.txt" ] && dot_adb push "$SHERPA_LOCAL/keywords.txt" /data/local/mayphus/sherpa/keywords.txt >/dev/null
  echo "[echo-dot] synced sherpa-onnx KWS from $SHERPA_LOCAL"
elif ssh -o ConnectTimeout=2 "${HUB_HOST:-pb62}" 'test -f ~/mayphus-audio-lab/sherpa-android/android-std/jniLibs/armeabi-v7a/libsherpa-onnx-c-api.so' 2>/dev/null; then
  dot_adb shell "mkdir -p /data/local/mayphus/sherpa/lib /data/local/mayphus/sherpa/kws-en"
  SHERPA_TMP="$(mktemp -d "${TMPDIR:-/tmp}/echo-dot-sherpa.XXXXXX")"
  mkdir -p "$SHERPA_TMP/lib" "$SHERPA_TMP/kws-en"
  scp -q "${HUB_HOST:-pb62}:~/mayphus-audio-lab/sherpa-android/android-std/jniLibs/armeabi-v7a/libonnxruntime.so" "$SHERPA_TMP/lib/"
  scp -q "${HUB_HOST:-pb62}:~/mayphus-audio-lab/sherpa-android/android-std/jniLibs/armeabi-v7a/libsherpa-onnx-c-api.so" "$SHERPA_TMP/lib/"
  NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_HOME:-$HOME/Library/Android/sdk}/ndk/27.0.12077973}"
  HOST_TAG="darwin-x86_64"
  [ -d "$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG" ] || HOST_TAG="linux-x86_64"
  if [ -x "$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG/bin/armv7a-linux-androideabi24-clang" ]; then
    "$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG/bin/armv7a-linux-androideabi24-clang" -shared -nostdlib -Wl,-soname,libandroid.so -x c /dev/null -o "$SHERPA_TMP/lib/libandroid.so"
  fi
  for f in encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx decoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx tokens.txt; do
    scp -q "${HUB_HOST:-pb62}:~/mayphus-audio-lab/models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/$f" "$SHERPA_TMP/kws-en/"
  done
  printf '%s\n' '▁COMP U TER @COMPUTER' > "$SHERPA_TMP/keywords.txt"
  dot_adb push "$SHERPA_TMP/lib/." /data/local/mayphus/sherpa/lib/ >/dev/null
  dot_adb push "$SHERPA_TMP/kws-en/." /data/local/mayphus/sherpa/kws-en/ >/dev/null
  dot_adb push "$SHERPA_TMP/keywords.txt" /data/local/mayphus/sherpa/keywords.txt >/dev/null
  rm -rf "$SHERPA_TMP"
  echo "[echo-dot] synced sherpa-onnx KWS from ${HUB_HOST:-pb62}"
fi

# Sync auth.json (Gemini / DeepInfra keys) for standalone mode.
if [ -f "$HOME/.mayphus/auth.json" ]; then
  dot_adb push "$HOME/.mayphus/auth.json" /data/local/mayphus/data/auth.json >/dev/null
  dot_adb shell "chmod 600 /data/local/mayphus/data/auth.json"
  echo "[echo-dot] synced local ~/.mayphus/auth.json"
elif [ -n "${HUB_HOST:-}" ] && ssh -o ConnectTimeout=2 "$HUB_HOST" 'test -f ~/.mayphus/auth.json' 2>/dev/null; then
  TMP_AUTH="$(mktemp "${TMPDIR:-/tmp}/echo-dot-auth.json.XXXXXX")"
  chmod 600 "$TMP_AUTH"
  scp -q "$HUB_HOST:~/.mayphus/auth.json" "$TMP_AUTH"
  dot_adb push "$TMP_AUTH" /data/local/mayphus/data/auth.json >/dev/null
  dot_adb shell "chmod 600 /data/local/mayphus/data/auth.json"
  echo "[echo-dot] synced ~/.mayphus/auth.json from $HUB_HOST"
else
  echo "[echo-dot] WARNING: no auth.json found locally or on HUB_HOST (Gemini Live needs it for standalone voice)"
fi

# Sync living brain mayphus.scm if present locally or on HUB_HOST.
if [ -f "$HOME/.mayphus/mayphus.scm" ]; then
  dot_adb push "$HOME/.mayphus/mayphus.scm" /data/local/mayphus/data/mayphus.scm >/dev/null
  dot_adb shell "chmod 644 /data/local/mayphus/data/mayphus.scm"
  echo "[echo-dot] synced local ~/.mayphus/mayphus.scm"
elif [ -n "${HUB_HOST:-}" ] && ssh -o ConnectTimeout=2 "$HUB_HOST" 'test -f ~/.mayphus/mayphus.scm' 2>/dev/null; then
  TMP_SCM="$(mktemp "${TMPDIR:-/tmp}/echo-dot-mayphus.scm.XXXXXX")"
  scp -q "$HUB_HOST:~/.mayphus/mayphus.scm" "$TMP_SCM"
  dot_adb push "$TMP_SCM" /data/local/mayphus/data/mayphus.scm >/dev/null
  dot_adb shell "chmod 644 /data/local/mayphus/data/mayphus.scm"
  echo "[echo-dot] synced ~/.mayphus/mayphus.scm from $HUB_HOST"
fi

dot_adb shell "chmod 755 /data/local/mayphus/mayphus-node /data/local/mayphus/mayphus-echo-audio /data/local/mayphus/start-mayphus.sh && chmod 644 /data/local/mayphus/services.disable /data/local/mayphus/node.env"

if [ -n "${WIFI_SSID:-}" ] && [[ "${ECHO_DOT_SERIAL:-}" != *:* ]]; then
  bash "$ROOT_DIR/scripts/wifi.sh"
fi

echo "[echo-dot] 6/6 starting Mayphus node and verifying hardware..."
dot_adb shell "/system/bin/sh /data/local/mayphus/start-mayphus.sh"
sleep 2

dot_adb shell '
  echo "--- audio chime test ---"
  /data/local/mayphus/mayphus-echo-audio earcon wake 45
  echo "earcon_exit=$?"
  echo "--- LED pulse test ---"
  LED=/sys/devices/soc/11007000.i2c/i2c-0/0-003f/frame
  printf "%s" "005577005577005577005577005577005577005577005577005577005577005577005577" > "$LED"
  sleep 0.4
  printf "%s" "000000000000000000000000000000000000000000000000000000000000000000000000" > "$LED"
'

bash "$ROOT_DIR/scripts/status.sh"
NODE_COUNT="$(dot_adb shell 'pidof mayphus-node' 2>/dev/null | tr -d '\r' | wc -w | tr -d ' ')"
if [ "${NODE_COUNT:-0}" != "1" ]; then
  echo "[echo-dot] ERROR: expected exactly 1 mayphus-node process, found '${NODE_COUNT}'" >&2
  exit 1
fi
echo "[echo-dot] deploy complete."
