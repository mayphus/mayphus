#!/usr/bin/env bash
set -euo pipefail

ENV_FILE=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --env-file)
      ENV_FILE="${2:-}"
      shift 2
      ;;
    *)
      echo "usage: $0 [--env-file PATH]" >&2
      exit 2
      ;;
  esac
done

if [[ -n "$ENV_FILE" ]]; then
  if [[ ! -f "$ENV_FILE" ]]; then
    echo "error: env file not found: $ENV_FILE" >&2
    exit 2
  fi
  set -a
  # shellcheck disable=SC1090
  source "$ENV_FILE"
  set +a
fi

RTSP_SOURCE="${RTSP_SOURCE:-rtsp://127.0.0.1:8554/tplink}"
YOUTUBE_RTMP_URL="${YOUTUBE_RTMP_URL:-rtmp://a.rtmp.youtube.com/live2}"
YOUTUBE_STREAM_KEY="${YOUTUBE_STREAM_KEY:-}"
AUDIO_MODE="${AUDIO_MODE:-camera}"
VIDEO_BITRATE="${VIDEO_BITRATE:-3000k}"
VIDEO_MAXRATE="${VIDEO_MAXRATE:-3500k}"
VIDEO_BUFSIZE="${VIDEO_BUFSIZE:-6000k}"
OVERLAY_FONT="${OVERLAY_FONT:-/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc}"
if [[ ! -f "$OVERLAY_FONT" ]]; then
  OVERLAY_FONT="/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"
fi
OVERLAY_HEADER_FILE="${OVERLAY_HEADER_FILE:-}"
OVERLAY_STATUS_FILE="${OVERLAY_STATUS_FILE:-}"

if [[ -z "$YOUTUBE_STREAM_KEY" ]]; then
  echo "error: YOUTUBE_STREAM_KEY is required" >&2
  exit 2
fi

TARGET_URL="${YOUTUBE_RTMP_URL%/}/${YOUTUBE_STREAM_KEY}"

VF_CHAIN="scale=1920:1080"
if [[ -f "$OVERLAY_FONT" ]]; then
  if [[ -n "$OVERLAY_HEADER_FILE" && -f "$OVERLAY_HEADER_FILE" ]]; then
    VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${OVERLAY_HEADER_FILE}:reload=1:x=36:y=32:fontsize=30:fontcolor=white:line_spacing=10:box=1:boxcolor=black@0.58:boxborderw=16"
  fi
  if [[ -n "$OVERLAY_STATUS_FILE" && -f "$OVERLAY_STATUS_FILE" ]]; then
    VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${OVERLAY_STATUS_FILE}:reload=1:x=36:y=h-th-32:fontsize=26:fontcolor=0xA7F3D0:line_spacing=8:box=1:boxcolor=black@0.58:boxborderw=14"
  fi
fi

COMMON_IN=(
  -hide_banner
  -loglevel warning
  -stats
  -stats_period 10
  -fflags +genpts+discardcorrupt
  -rtsp_transport tcp
  -timeout 15000000
  -i "$RTSP_SOURCE"
)

VIDEO_OUT=(
  -vf "$VF_CHAIN"
  -c:v libx264
  -preset veryfast
  -pix_fmt yuv420p
  -threads 4
  -b:v "$VIDEO_BITRATE"
  -maxrate "$VIDEO_MAXRATE"
  -bufsize "$VIDEO_BUFSIZE"
  -r 30
  -g 60
  -keyint_min 60
  -sc_threshold 0
)

AUDIO_OUT=(
  -c:a aac
  -ar 44100
  -ac 2
  -b:a 128k
)

case "$AUDIO_MODE" in
  camera)
    exec /usr/bin/ffmpeg \
      "${COMMON_IN[@]}" \
      -map 0:v:0 -map 0:a:0 \
      "${VIDEO_OUT[@]}" \
      -af "aresample=async=1:first_pts=0" \
      "${AUDIO_OUT[@]}" \
      -f flv -flvflags no_duration_filesize \
      "$TARGET_URL"
    ;;
  silent)
    exec /usr/bin/ffmpeg \
      "${COMMON_IN[@]}" \
      -f lavfi -i "anullsrc=channel_layout=stereo:sample_rate=44100" \
      -map 0:v:0 -map 1:a:0 \
      "${VIDEO_OUT[@]}" \
      "${AUDIO_OUT[@]}" \
      -f flv -flvflags no_duration_filesize \
      "$TARGET_URL"
    ;;
  *)
    echo "error: unsupported AUDIO_MODE='$AUDIO_MODE' (expected 'camera' or 'silent')" >&2
    exit 2
    ;;
esac
