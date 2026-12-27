# ESP32-S3 Voice & Display Cube

A standalone Rust (`esp-idf`) thin client for an **ESP32-S3** board with a 240×240 ST7789 screen, microphone, and speaker. It has zero dependency on Mayphus server crates—point `server_url` at any Mayphus node (`ws://` or `wss://`) for `/voice/stream` voice and `/mesh/ws` cards.

Part of [Mayphus](../../README.md).

## Verified Hardware & Pinout ([src/board.rs](src/board.rs))

Tested on the **Xingzhi Cube 1.54" TFT** (`ESP32-S3`, 16 MB Flash, 8 MB Octal PSRAM, 240×240 ST7789):

| Function | Pins |
| :--- | :--- |
| **I2S Mic** | `WS=4`, `BCLK=5`, `DIN=6` |
| **I2S Speaker** | `DOUT=7`, `BCLK=15`, `WS=16` |
| **Buttons** | `PTT/BOOT=0`, `MUTE=39`, `UNMUTE=40` |
| **ST7789 SPI** | `MOSI=10`, `CLK=9`, `DC=8`, `CS=14`, `RST=18`, `BL=13` |
| **Power Hold** | `POWER_HOLD=21` |

## On-Device Rendering & Audio

- **Native A2UI v1.0 renderer ([src/a2ui.rs](src/a2ui.rs)):** Renders the same JSON card envelope used by Web, Pi 4, and Nexus 6P straight to 240×240 RGB565, with solar light/dark auto theming, JPEG/PNG decoding, a 10 KB dedicated Latin TTF + embedded CJK font, and local countdowns.
- **Internal-SRAM DMA streaming ([src/display.rs](src/display.rs)):** Streams 8-row bands (`3840 bytes`) over 40 MHz SPI from internal DMA-capable SRAM (`MALLOC_CAP_DMA | MALLOC_CAP_INTERNAL`), avoiding Octal PSRAM DMA issues.
- **Half-duplex audio guard ([src/audio.rs](src/audio.rs)):** Pauses mic RX while TTS is playing to prevent feedback loops. `PTT` starts or interrupts a voice turn; `MUTE` cancels/mutes.

## Build, Provision & Flash

From the repo root:

```sh
make deploy-esp32           # build & flash locally via espflash
FLASH=0 make deploy-esp32   # build only
```

Put optional remote flash settings (`ESP_HOST=<ssh-host>`, `ESP_PORT=/dev/ttyACM2`) in gitignored `ports/esp32/.env.local`.

Utility scripts in [scripts/](scripts/):
- [scripts/build_and_flash.sh](scripts/build_and_flash.sh) — Build and flash wrapper used by `make deploy-esp32`
- [scripts/provision.py](scripts/provision.py) — Provision Wi-Fi and `server_url` onto the device
- [scripts/build_font.py](scripts/build_font.py) — Rebuild the embedded font asset
