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
TTS_QUEUE_DIR="${TTS_QUEUE_DIR:-/home/mayphus/.mayphus/youtube-live/tts_queue}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AUDIO_FEEDER="${AUDIO_FEEDER:-${SCRIPT_DIR}/audio_feeder.py}"
OVERLAY_FEEDER="${OVERLAY_FEEDER:-${SCRIPT_DIR}/overlay_feeder.py}"
MAYPHUS_URL="${MAYPHUS_URL:-http://127.0.0.1:9123}"
OVERLAY_A2UI="${OVERLAY_A2UI:-1}"
OVERLAY_A2UI_WIDTH="${OVERLAY_A2UI_WIDTH:-360}"
OVERLAY_A2UI_HEIGHT="${OVERLAY_A2UI_HEIGHT:-420}"
OVERLAY_A2UI_FPS="${OVERLAY_A2UI_FPS:-1}"
VIDEO_WIDTH="${VIDEO_WIDTH:-1280}"
VIDEO_HEIGHT="${VIDEO_HEIGHT:-720}"
VIDEO_CROP="${VIDEO_CROP:-}"
VIDEO_FPS="${VIDEO_FPS:-15}"
VIDEO_GOP="${VIDEO_GOP:-30}"
VIDEO_PRESET="${VIDEO_PRESET:-veryfast}"
VIDEO_SHARPEN="${VIDEO_SHARPEN:-3:3:0.35}"
VIDEO_BITRATE="${VIDEO_BITRATE:-1600k}"
VIDEO_MAXRATE="${VIDEO_MAXRATE:-1900k}"
VIDEO_BUFSIZE="${VIDEO_BUFSIZE:-1600k}"
AUDIO_BITRATE="${AUDIO_BITRATE:-64k}"
OVERLAY_FONT="${OVERLAY_FONT:-/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf}"
if [[ ! -f "$OVERLAY_FONT" ]]; then
  OVERLAY_FONT="/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc"
fi
OVERLAY_HEADER_FILE="${OVERLAY_HEADER_FILE:-}"
OVERLAY_STATUS_FILE="${OVERLAY_STATUS_FILE:-}"
OVERLAY_REPLY_FILE="${OVERLAY_REPLY_FILE:-}"

if [[ -z "$YOUTUBE_STREAM_KEY" ]]; then
  echo "error: YOUTUBE_STREAM_KEY is required" >&2
  exit 2
fi

TARGET_URL="${YOUTUBE_RTMP_URL%/}/${YOUTUBE_STREAM_KEY}"

if [[ -n "$VIDEO_CROP" ]]; then
  if [[ "$VIDEO_CROP" == "${VIDEO_WIDTH}:${VIDEO_HEIGHT}:"* ]]; then
    VF_CHAIN="crop=${VIDEO_CROP}"
  else
    VF_CHAIN="crop=${VIDEO_CROP},scale=${VIDEO_WIDTH}:${VIDEO_HEIGHT}:flags=lanczos"
  fi
else
  VF_CHAIN="scale=${VIDEO_WIDTH}:${VIDEO_HEIGHT}:flags=lanczos"
fi
if [[ -n "$VIDEO_SHARPEN" ]]; then
  VF_CHAIN+=",unsharp=${VIDEO_SHARPEN}"
fi
if [[ -f "$OVERLAY_FONT" ]]; then
  # FFmpeg 8.0 drawtext renders '\n' inside textfile= as .notdef tofu boxes,
  # so split multi-line overlays into separate newline-free single-line files.
  if [[ -n "$OVERLAY_HEADER_FILE" && -f "$OVERLAY_HEADER_FILE" ]]; then
    HDR_LINES=()
    while IFS= read -r raw_line || [[ -n "$raw_line" ]]; do
      clean_line="${raw_line%$'\r'}"
      if [[ -n "${clean_line// /}" ]]; then
        HDR_LINES+=("$clean_line")
      fi
    done < "$OVERLAY_HEADER_FILE"
    HDR_COUNT=${#HDR_LINES[@]}
    if [[ $HDR_COUNT -gt 0 ]]; then
      BOX_H=$((18 + HDR_COUNT * 27))
      VF_CHAIN+=",drawbox=x=14:y=14:w=810:h=${BOX_H}:color=black@0.60:t=fill"
      for i in "${!HDR_LINES[@]}"; do
        LINE_FILE="${OVERLAY_HEADER_FILE}.line$((i + 1))"
        printf '%s' "${HDR_LINES[$i]}" > "$LINE_FILE"
        if [[ $i -eq 0 ]]; then
          FS=18
          FC="white"
          Y_POS=24
        else
          FS=17
          FC="0xE5E7EB"
          Y_POS=$((25 + i * 27))
        fi
        VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${LINE_FILE}:reload=1:expansion=none:x=26:y=${Y_POS}:fontsize=${FS}:fontcolor=${FC}"
      done
    fi
  fi
  if [[ -n "$OVERLAY_STATUS_FILE" && -f "$OVERLAY_STATUS_FILE" && -n "$OVERLAY_REPLY_FILE" && -f "$OVERLAY_REPLY_FILE" ]]; then
    VF_CHAIN+=",drawbox=x=14:y=ih-78:w=1080:h=64:color=black@0.60:t=fill"
    VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${OVERLAY_STATUS_FILE}:reload=1:expansion=none:x=26:y=h-66:fontsize=17:fontcolor=0xA7F3D0"
    VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${OVERLAY_REPLY_FILE}:reload=1:expansion=none:x=26:y=h-39:fontsize=17:fontcolor=white"
  elif [[ -n "$OVERLAY_STATUS_FILE" && -f "$OVERLAY_STATUS_FILE" ]]; then
    VF_CHAIN+=",drawtext=fontfile=${OVERLAY_FONT}:textfile=${OVERLAY_STATUS_FILE}:reload=1:expansion=none:x=24:y=h-th-22:fontsize=18:fontcolor=0xA7F3D0:box=1:boxcolor=black@0.58:boxborderw=10"
  fi
fi

COMMON_IN=(
  -hide_banner
  -loglevel warning
  -stats
  -stats_period 10
  -fflags +nobuffer+genpts+discardcorrupt
  -flags low_delay
  -max_delay 500000
  -rtsp_transport tcp
  -timeout 15000000
  -i "$RTSP_SOURCE"
)

VIDEO_ENC=(
  -c:v libx264
  -preset "$VIDEO_PRESET"
  -tune zerolatency
  -pix_fmt yuv420p
  -threads 4
  -b:v "$VIDEO_BITRATE"
  -maxrate "$VIDEO_MAXRATE"
  -bufsize "$VIDEO_BUFSIZE"
  -r "$VIDEO_FPS"
  -g "$VIDEO_GOP"
  -keyint_min "$VIDEO_GOP"
  -sc_threshold 0
)

AUDIO_OUT=(
  -c:a aac
  -ar 44100
  -ac 2
  -b:a "$AUDIO_BITRATE"
)

USE_A2UI=0
if [[ "$OVERLAY_A2UI" == "1" && -f "$OVERLAY_FEEDER" ]]; then
  USE_A2UI=1
fi

run_stream() {
  local audio_mode="$1"
  local -a extra_in=()
  local -a map_args=()
  local -a filter_args=()
  local -a af_args=()
  local a2ui_idx=""

  case "$audio_mode" in
    tts)
      mkdir -p "$TTS_QUEUE_DIR"
      extra_in+=(
        -thread_queue_size 64
        -f s16le -ar 24000 -ac 1
        -i <(python3 -u "$AUDIO_FEEDER" --queue-dir "$TTS_QUEUE_DIR")
      )
      a2ui_idx="2"
      if [[ "$USE_A2UI" == "1" ]]; then
        map_args=(-map "[vout]" -map 1:a:0)
      else
        map_args=(-map 0:v:0 -map 1:a:0)
      fi
      ;;
    camera)
      a2ui_idx="1"
      af_args=(-af "aresample=async=1:first_pts=0")
      if [[ "$USE_A2UI" == "1" ]]; then
        map_args=(-map "[vout]" -map 0:a:0)
      else
        map_args=(-map 0:v:0 -map 0:a:0)
      fi
      ;;
    silent)
      extra_in+=(
        -f lavfi -i "anullsrc=channel_layout=stereo:sample_rate=44100"
      )
      a2ui_idx="2"
      if [[ "$USE_A2UI" == "1" ]]; then
        map_args=(-map "[vout]" -map 1:a:0)
      else
        map_args=(-map 0:v:0 -map 1:a:0)
      fi
      ;;
    *)
      echo "error: unsupported AUDIO_MODE='$audio_mode' (expected 'tts', 'camera', or 'silent')" >&2
      exit 2
      ;;
  esac

  if [[ "$USE_A2UI" == "1" ]]; then
    local -a feeder_args=(
      --mayphus-url "$MAYPHUS_URL"
      --width "$OVERLAY_A2UI_WIDTH"
      --height "$OVERLAY_A2UI_HEIGHT"
      --fps "$OVERLAY_A2UI_FPS"
    )
    extra_in+=(
      -thread_queue_size 16
      -f rawvideo
      -pix_fmt rgba
      -s "${OVERLAY_A2UI_WIDTH}x${OVERLAY_A2UI_HEIGHT}"
      -r "$OVERLAY_A2UI_FPS"
      -i <(python3 -u "$OVERLAY_FEEDER" "${feeder_args[@]}")
    )
    filter_args=(
      -filter_complex "[0:v]${VF_CHAIN}[base];[base][${a2ui_idx}:v]overlay=x=W-w-20:y=20:shortest=0:eof_action=pass[vout]"
    )
  else
    filter_args=(-vf "$VF_CHAIN")
  fi

  exec /usr/bin/ffmpeg \
    "${COMMON_IN[@]}" \
    "${extra_in[@]}" \
    "${filter_args[@]}" \
    "${map_args[@]}" \
    "${VIDEO_ENC[@]}" \
    "${af_args[@]}" \
    "${AUDIO_OUT[@]}" \
    -flush_packets 1 \
    -f flv -flvflags no_duration_filesize \
    "$TARGET_URL"
}

run_stream "$AUDIO_MODE"
