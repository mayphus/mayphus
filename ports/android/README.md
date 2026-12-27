# Android Port (`appliance` / `phone` / `tv`)

One embedded **Rust JNI core** (`jni/` → `libmayphus_android.so`, `arm64-v8a`) and a shared Java/WebView shell (`common/`), compiled straight with `aapt2 + javac + d8 + apksigner`—no Gradle daemon, no wrapper, no reflection.

Part of [Mayphus](../../README.md). Each APK runs as a full Mayphus mesh peer.

## Three Compile-Time Flavors

Flavors are wired at build time via per-flavor `FlavorBridge.java`:

| Flavor | Package | Target & Behavior |
| :--- | :--- | :--- |
| **`appliance`** | `org.mayphus.node` | Headless Xiaomi Mi 8 (`dipper`): `BlackHomeActivity` (`HOME`), `BootReceiver`, `SmsReceiver`, `TelephonyHelper`, `CameraCaptureHelper` (`camera_look`), and `mayphus-hw.c`. |
| **`phone`** | `org.mayphus.app` | Normal non-root phone app: standard `LAUNCHER`, `/display?mode=touch`, minimal voice pill, built-in Settings dialog. Zero telephony, SMS, camera, or location permissions. |
| **`tv`** | `org.mayphus.tv` | Non-root Android TV app: `LEANBACK_LAUNCHER` + `tv_banner`, `/display?mode=tv`, `FLAG_KEEP_SCREEN_ON`, and D-pad/remote controls (`OK`/`Enter`/`PlayPause`/`Search` toggle voice, `Menu`/`Settings`/`Info` open setup, `Back` dismisses card or exits). |

## Build & Install

From `ports/android/`:

```sh
make build-all        # build all 3 APK flavors
make build-appliance  # Mi 8 headless appliance APK
make build-phone      # non-root phone APK
make build-tv         # Android TV APK

make deploy           # deploy appliance APK via ADB
make install-phone    # adb install -r phone APK
make install-tv       # adb install -r tv APK
make status           # inspect running node on device
make test             # run Python config tests in test/
```

Put device/hub LAN IPs in gitignored `ports/android/.env.local`. [scripts/adb.sh](scripts/adb.sh) automatically falls back to `ADB_HOST` (via shared `ops/adb-common.sh`) when direct Wi-Fi ADB isn't reachable.

## Directory Layout

- [jni/](jni/) — Rust JNI library (`mayphus-android` → `libmayphus_android.so`)
- [common/](common/) — Shared Java/WebView core
- [flavors/](flavors/) — Per-flavor code, manifests, and resources (`appliance/`, `phone/`, `tv/`)
- [scripts/](scripts/) — Direct `aapt2`/`javac`/`d8`/`apksigner` build, ADB, and status scripts
- [test/](test/) — Python config/script tests
