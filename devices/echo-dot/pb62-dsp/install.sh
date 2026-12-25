#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DATA_DIR="${MAYPHUS_AUDIO_LAB_DIR:-$HOME/mayphus-audio-lab}"
MODELS_DIR="$DATA_DIR/models"
PORT="${MAYPHUS_DSP_PORT:-9125}"
DTLN_VARIANT="${MAYPHUS_DTLN_VARIANT:-512}"

mkdir -p "$MODELS_DIR" "$DATA_DIR/captures" "$HOME/.config/systemd/user"

if [ ! -d "$DATA_DIR/.venv" ]; then
  echo "[pb62-dsp] creating uv virtualenv (Python 3.12) in $DATA_DIR/.venv..."
  uv venv --python 3.12 "$DATA_DIR/.venv"
fi

echo "[pb62-dsp] installing Python dependencies..."
uv pip install --python "$DATA_DIR/.venv/bin/python" -r "$SCRIPT_DIR/requirements.txt"

echo "[pb62-dsp] ensuring DTLN-aec-${DTLN_VARIANT} models..."
for part in 1 2; do
  f="$MODELS_DIR/dtln_aec_${DTLN_VARIANT}_${part}.tflite"
  if [ ! -s "$f" ]; then
    curl -sSL -o "$f" "https://github.com/breizhn/DTLN-aec/raw/main/pretrained_models/dtln_aec_${DTLN_VARIANT}_${part}.tflite"
  fi
done

echo "[pb62-dsp] ensuring Sherpa-ONNX Zipformer KWS models (EN + ZH)..."
if [ ! -d "$MODELS_DIR/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01" ]; then
  curl -sSL -o "$MODELS_DIR/kws-en.tar.bz2" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2"
  tar -xjf "$MODELS_DIR/kws-en.tar.bz2" -C "$MODELS_DIR"
  rm -f "$MODELS_DIR/kws-en.tar.bz2"
fi

if [ ! -d "$MODELS_DIR/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01" ]; then
  curl -sSL -o "$MODELS_DIR/kws-zh.tar.bz2" \
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01.tar.bz2"
  tar -xjf "$MODELS_DIR/kws-zh.tar.bz2" -C "$MODELS_DIR"
  rm -f "$MODELS_DIR/kws-zh.tar.bz2"
fi

echo "[pb62-dsp] installing dsp_server.py and systemd user unit..."
cp "$SCRIPT_DIR/dsp_server.py" "$DATA_DIR/dsp_server.py"
chmod 755 "$DATA_DIR/dsp_server.py"

cat > "$HOME/.config/systemd/user/mayphus-dsp.service" <<EOF
[Unit]
Description=Mayphus Echo Dot 9-ch Remote DSP + Neural AEC + KWS Server
After=network-online.target

[Service]
Type=simple
WorkingDirectory=$DATA_DIR
ExecStart=$DATA_DIR/.venv/bin/python $DATA_DIR/dsp_server.py --dtln $DTLN_VARIANT --port $PORT
Restart=always
RestartSec=1
StandardOutput=append:$DATA_DIR/dsp_server.log
StandardError=append:$DATA_DIR/dsp_server.log

[Install]
WantedBy=default.target
EOF

systemctl --user daemon-reload
systemctl --user enable mayphus-dsp.service
systemctl --user restart mayphus-dsp.service
echo "[pb62-dsp] installed and started mayphus-dsp.service on port $PORT (dtln=$DTLN_VARIANT)"
echo "[pb62-dsp] note: allow TCP port $PORT from your LAN subnet if ufw is active."
