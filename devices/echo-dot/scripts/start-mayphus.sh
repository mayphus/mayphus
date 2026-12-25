#!/system/bin/sh
# Runs on Echo Dot 2 (RS03QR / biscuit_puffin) as root.
set -u

BASE=/data/local/mayphus
ENV_FILE="$BASE/node.env"
SECRETS_FILE="$BASE/secrets.env"
DISABLE_LIST="$BASE/services.disable"
LOG_FILE="$BASE/mayphus-node.log"
PID_FILE="$BASE/mayphus-node.pid"
SUPERVISOR_PID_FILE="$BASE/supervisor.pid"
LED_DIR="/sys/devices/soc/11007000.i2c/i2c-0/0-003f"
VOL_FILE="$BASE/volume"
WAKE_MODEL="$BASE/alexa.tflite"
TS_DIR="$BASE/tailscale"
TS_BIN="$TS_DIR/tailscaled"
TS_SOCK="$TS_DIR/tailscaled.sock"
TS_STATE="$TS_DIR/state"
TS_LOG="$TS_DIR/tailscaled.log"
TS_PID_FILE="$TS_DIR/tailscaled.pid"

wpa_wlan() {
  wpa_cli -g@android:wpa_wlan0 IFNAME=wlan0 "$@" 2>/dev/null || \
    wpa_cli -p /data/misc/wifi/sockets -i wlan0 "$@" 2>/dev/null || true
}

start_tailscaled() {
  [ -x "$TS_BIN" ] || return 0
  mkdir -p "$TS_STATE" "$TS_DIR/tmp"
  rm -f "$TS_SOCK"
  TS_TUN="userspace-networking"
  if [ -c /dev/tun ] || [ -c /dev/net/tun ]; then
    mkdir -p /dev/net 2>/dev/null || true
    [ -e /dev/net/tun ] || ln -sf /dev/tun /dev/net/tun 2>/dev/null || true
    if [ -c /dev/net/tun ]; then
      TS_TUN="tailscale0"
    fi
  fi
  HOME="$TS_DIR" TMPDIR="$TS_DIR/tmp" GOMEMLIMIT=32MiB GOGC=20 \
    nohup "$TS_BIN" \
      --tun="$TS_TUN" \
      --statedir="$TS_STATE" \
      --socket="$TS_SOCK" \
      --no-logs-no-support \
      >> "$TS_LOG" 2>&1 < /dev/null &
  echo $! > "$TS_PID_FILE"
}

# Detached watchdog mode (run via exec/nohup so adbd/init shell FDs are released).
if [ "${1:-}" = "--watchdog" ]; then
  set -a
  [ -f "$ENV_FILE" ] && . "$ENV_FILE"
  set +a
  AUDIO_BACKEND="${MAYPHUS_AUDIO_BACKEND:-alsa}"
  swept=0
  wifi_ticks=0
  gw_fail=0
  reconn_tries=0
  last_ntp=$(date +%s 2>/dev/null || echo 0)
  while true; do
    sleep 15
    wifi_ticks=$((wifi_ticks + 1))
    if [ "$swept" -eq 0 ] && [ -f "$DISABLE_LIST" ]; then
      while IFS= read -r line || [ -n "$line" ]; do
        svc=$(printf '%s' "$line" | sed 's/#.*//; s/^[[:space:]]*//; s/[[:space:]]*$//')
        [ -z "$svc" ] && continue
        if [ "$AUDIO_BACKEND" = "mixer" ]; then
          case "$svc" in
            mixer|shmd|ace_eventmgr|perfmonitord|pwrsvcd|acebuttond) continue ;;
          esac
        fi
        stop "$svc" >/dev/null 2>&1 || true
      done < "$DISABLE_LIST"
      swept=1
    fi
    if [ "$AUDIO_BACKEND" = "mixer" ]; then
      for msvc in shmd ace_eventmgr perfmonitord pwrsvcd acebuttond mixer; do
        if ! pidof "$msvc" >/dev/null 2>&1; then
          echo "[mayphus/watchdog] $msvc not running; starting..." >> "$LOG_FILE"
          start "$msvc" >/dev/null 2>&1 || true
        fi
      done
    fi
    # Sidewalk restarts halo-regiond whenever DHCP finishes (dhcp.wlan0.result=ok).
    if [ "$(getprop init.svc.halo-regiond 2>/dev/null || true)" = "running" ]; then
      stop halo-regiond >/dev/null 2>&1 || true
    fi
    # Self-healing Wi-Fi check using Fire OS global wpa_supplicant socket.
    if ! pidof wpa_supplicant >/dev/null 2>&1; then
      echo "[mayphus/watchdog] wpa_supplicant not running; starting p2p_supplicant..." >> "$LOG_FILE"
      start p2p_supplicant >/dev/null 2>&1 || true
      sleep 2
    fi
    wstate=$(wpa_wlan status | sed -n 's/^wpa_state=//p' | head -n 1)
    wip=$(ifconfig wlan0 2>/dev/null | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p' | head -n 1)
    cur_year=$(date -u +%Y 2>/dev/null || echo 2010)
    if [ "$wstate" != "COMPLETED" ]; then
      reconn_tries=$((reconn_tries + 1))
      ifconfig wlan0 up >/dev/null 2>&1 || true
      wpa_wlan enable_network all >/dev/null 2>&1 || true
      wpa_wlan reconnect >/dev/null 2>&1 || true
      if [ $((reconn_tries % 3)) -eq 0 ]; then
        echo "[mayphus/watchdog] Wi-Fi still ${wstate:-unknown} (try $reconn_tries); reconfiguring..." >> "$LOG_FILE"
        wpa_wlan reconfigure >/dev/null 2>&1 || true
        wpa_wlan enable_network all >/dev/null 2>&1 || true
        wpa_wlan reassociate >/dev/null 2>&1 || true
      fi
    elif [ -z "$wip" ]; then
      reconn_tries=0
      start dhcpcd-wlan0 >/dev/null 2>&1 || true
      if ! ps 2>/dev/null | grep -q '[d]hcpcd'; then
        dhcpcd -n wlan0 >/dev/null 2>&1 || dhcpcd wlan0 </dev/null >/dev/null 2>&1 &
      fi
    else
      reconn_tries=0
      if [ $((wifi_ticks % 4)) -eq 0 ]; then
        gw=$(getprop dhcp.wlan0.gateway 2>/dev/null || true)
        if [ -n "$gw" ]; then
          if ping -c 1 -W 2 "$gw" >/dev/null 2>&1; then
            gw_fail=0
          else
            gw_fail=$((gw_fail + 1))
            if [ "$gw_fail" -ge 3 ]; then
              echo "[mayphus/watchdog] gateway $gw unreachable 3x; reassociating Wi-Fi + renewing DHCP..." >> "$LOG_FILE"
              wpa_wlan reassociate >/dev/null 2>&1 || true
              dhcpcd -n wlan0 >/dev/null 2>&1 || true
              gw_fail=0
            fi
          fi
        fi
      fi
      # Retry NTP whenever the clock is still unset (e.g. cold boot before Wi-Fi), or daily.
      now_ts=$(date +%s 2>/dev/null || echo 0)
      if [ -x "$BASE/mayphus-echo-audio" ]; then
        if [ "$cur_year" -lt 2024 ] 2>/dev/null || [ $((now_ts - last_ntp)) -ge 86400 ] 2>/dev/null; then
          if "$BASE/mayphus-echo-audio" sync-clock >/dev/null 2>&1; then
            last_ntp=$(date +%s 2>/dev/null || echo "$now_ts")
            new_year=$(date -u +%Y 2>/dev/null || echo 2010)
            if [ "$cur_year" -lt 2024 ] 2>/dev/null && [ "$new_year" -ge 2024 ] 2>/dev/null && [ -x "$TS_BIN" ]; then
              echo "[mayphus/watchdog] clock jumped to $new_year; restarting tailscaled for clean TLS..." >> "$LOG_FILE"
              old_ts=$(cat "$TS_PID_FILE" 2>/dev/null || true)
              [ -n "$old_ts" ] && kill "$old_ts" >/dev/null 2>&1 || true
              killall tailscaled >/dev/null 2>&1 || true
              sleep 1
              start_tailscaled
            fi
            cur_year="$new_year"
          fi
        fi
      fi
    fi
    if [ -f "$LOG_FILE" ]; then
      sz=$(wc -c < "$LOG_FILE" 2>/dev/null || echo 0)
      if [ "$sz" -gt 524288 ] 2>/dev/null; then
        tail -n 500 "$LOG_FILE" > "${LOG_FILE}.tmp" 2>/dev/null && mv "${LOG_FILE}.tmp" "$LOG_FILE" 2>/dev/null || true
      fi
    fi
    npid=$(cat "$PID_FILE" 2>/dev/null || true)
    if [ -z "$npid" ] || ! kill -0 "$npid" 2>/dev/null; then
      echo "[mayphus/watchdog] mayphus-node not running; restarting..." >> "$LOG_FILE"
      sleep 2
      nohup "$BASE/mayphus-node" >> "$LOG_FILE" 2>&1 < /dev/null &
      echo $! > "$PID_FILE"
    fi
    if [ -x "$TS_BIN" ]; then
      if [ -f "$TS_LOG" ]; then
        tsz=$(wc -c < "$TS_LOG" 2>/dev/null || echo 0)
        if [ "$tsz" -gt 262144 ] 2>/dev/null; then
          tail -n 300 "$TS_LOG" > "${TS_LOG}.tmp" 2>/dev/null && mv "${TS_LOG}.tmp" "$TS_LOG" 2>/dev/null || true
        fi
      fi
      tspid=$(cat "$TS_PID_FILE" 2>/dev/null || true)
      if [ -z "$tspid" ] || ! kill -0 "$tspid" 2>/dev/null; then
        echo "[mayphus/watchdog] tailscaled not running; restarting..." >> "$TS_LOG"
        start_tailscaled
      elif [ $((wifi_ticks % 4)) -eq 0 ] && [ -n "$wip" ] && [ "$cur_year" -ge 2024 ] 2>/dev/null && [ -x "$TS_DIR/tailscale" ]; then
        ts_state=$("$TS_DIR/tailscale" --socket="$TS_SOCK" status --json 2>/dev/null | sed -n 's/.*"BackendState":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
        if [ "$ts_state" = "Stopped" ]; then
          echo "[mayphus/watchdog] tailscale BackendState=Stopped; running up..." >> "$TS_LOG"
          "$TS_DIR/tailscale" --socket="$TS_SOCK" up --accept-dns=false --accept-routes=false --netfilter-mode=off --timeout=10s >/dev/null 2>&1 || true
        fi
      fi
    fi
  done
  exit 0
fi

mkdir -p "$BASE/data"
if [ ! -f "$VOL_FILE" ]; then
  echo 70 > "$VOL_FILE"
fi

set -a
if [ -f "$ENV_FILE" ]; then
  # shellcheck disable=SC1090
  . "$ENV_FILE"
fi
if [ -f "$SECRETS_FILE" ]; then
  # shellcheck disable=SC1090
  . "$SECRETS_FILE"
fi
set +a

AUDIO_BACKEND="${MAYPHUS_AUDIO_BACKEND:-alsa}"
echo "[mayphus] stopping Amazon cloud/Alexa/audio services (audio_backend=$AUDIO_BACKEND)..."
if [ -f "$DISABLE_LIST" ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    svc=$(printf '%s' "$line" | sed 's/#.*//; s/^[[:space:]]*//; s/[[:space:]]*$//')
    [ -z "$svc" ] && continue
    if [ "$AUDIO_BACKEND" = "mixer" ]; then
      case "$svc" in
        mixer|shmd|ace_eventmgr|perfmonitord|pwrsvcd|acebuttond) continue ;;
      esac
    fi
    stop "$svc" >/dev/null 2>&1 || true
  done < "$DISABLE_LIST"
fi

for proc in \
  PuffinApp \
  SmartHomed \
  puffinmrmd \
  AlexaHybridExecutionControllerLitespeed \
  SkillContainer \
  oobed \
  uxeventd \
  ledcontroller \
  ledctrl \
  mixer \
  dacd \
  BTSinkPlayer \
  btmanagerd \
  commsd \
  trackerd \
  provisionerd \
  factory-reset \
  LocalAutomationExecutionD \
  UdssCampD \
  assetmgrd \
  ace_blemesh_service \
  amakit_server \
  ace_metric_daemon \
  ace_usagestat_protod \
  aceusagestatd \
  acedropboxd \
  perfmonitord \
  perfrecoveryd \
  acebuttond \
  aceinputmanager \
  tokend \
  ace_sensorsd \
  ace_thermald \
  ace_coex_metric \
  ace_powerd \
  halo_bssid_scan \
  ace_otad \
  ace_messaging_service \
  ace_eventmgr \
  logmgr \
  halo_regiond \
  halo-hub-broker \
  pwrsvcd \
  fireos-dha \
  neo-service-coordinator \
  neo-init \
  shmd \
  sntp; do
  if [ "$AUDIO_BACKEND" = "mixer" ]; then
    case "$proc" in
      mixer|shmd|ace_eventmgr|perfmonitord|pwrsvcd|acebuttond) continue ;;
    esac
  fi
  killall "$proc" >/dev/null 2>&1 || true
  pkill -f "/system/bin/$proc" >/dev/null 2>&1 || true
  pkill -f "/vendor/bin/$proc" >/dev/null 2>&1 || true
done

# Give mixer/ledcontroller a moment to release PCM and I2C.
sleep 1

echo "[mayphus] stopping Amazon OOBE hotspot (p2p0)..."
ifconfig p2p0 down >/dev/null 2>&1 || true

echo "[mayphus] applying iptables firewall (root-only WAN + 9123/5555)..."
if [ -x /system/bin/iptables ]; then
  /system/bin/iptables -N MAYPHUS_OUT >/dev/null 2>&1 || true
  /system/bin/iptables -F MAYPHUS_OUT >/dev/null 2>&1 || true
  /system/bin/iptables -A MAYPHUS_OUT -o lo -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -o tailscale0 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -d 127.0.0.0/8 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -d 192.168.0.0/16 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -d 10.0.0.0/8 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -d 172.16.0.0/12 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -d 224.0.0.0/4 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -m state --state ESTABLISHED,RELATED -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -m owner --uid-owner 0 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -p udp --dport 53 -m owner --uid-owner 1010 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -p tcp --dport 53 -m owner --uid-owner 1010 -j RETURN
  /system/bin/iptables -A MAYPHUS_OUT -j DROP
  /system/bin/iptables -C OUTPUT -j MAYPHUS_OUT >/dev/null 2>&1 || \
    /system/bin/iptables -I OUTPUT 1 -j MAYPHUS_OUT >/dev/null 2>&1 || true
  /system/bin/iptables -C OUTPUT -o tailscale0 -j ACCEPT >/dev/null 2>&1 || \
    /system/bin/iptables -I OUTPUT 3 -o tailscale0 -j ACCEPT >/dev/null 2>&1 || true
  /system/bin/iptables -C INPUT -i tailscale0 -j ACCEPT >/dev/null 2>&1 || \
    /system/bin/iptables -I INPUT 1 -i tailscale0 -j ACCEPT >/dev/null 2>&1 || true
  LOCK_ADB_TS=0
  if [ "${MAYPHUS_ADB_TAILSCALE_ONLY:-0}" = "1" ] && [ -x "$TS_BIN" ] && { [ -c /dev/tun ] || [ -c /dev/net/tun ]; }; then
    LOCK_ADB_TS=1
  fi
  for cidr in 192.168.0.0/16 10.0.0.0/8 172.16.0.0/12; do
    /system/bin/iptables -C INPUT -s "$cidr" -p tcp --dport 9123 -j ACCEPT >/dev/null 2>&1 || \
      /system/bin/iptables -I INPUT 1 -s "$cidr" -p tcp --dport 9123 -j ACCEPT >/dev/null 2>&1 || true
    if [ "$LOCK_ADB_TS" -eq 1 ]; then
      while /system/bin/iptables -D INPUT -s "$cidr" -p tcp --dport 5555 -j ACCEPT >/dev/null 2>&1; do :; done
    else
      /system/bin/iptables -C INPUT -s "$cidr" -p tcp --dport 5555 -j ACCEPT >/dev/null 2>&1 || \
        /system/bin/iptables -I INPUT 1 -s "$cidr" -p tcp --dport 5555 -j ACCEPT >/dev/null 2>&1 || true
    fi
  done
  if [ "$LOCK_ADB_TS" -eq 1 ]; then
    while /system/bin/iptables -D INPUT -p tcp --dport 5555 -j ACCEPT >/dev/null 2>&1; do :; done
    /system/bin/iptables -C INPUT -i tailscale0 -j ACCEPT >/dev/null 2>&1 || \
      /system/bin/iptables -I INPUT 1 -i tailscale0 -j ACCEPT >/dev/null 2>&1 || true
    echo "[mayphus] ADB TCP 5555 restricted to tailscale0 only"
  fi
fi
if [ -w /proc/sys/net/ipv6/conf/all/disable_ipv6 ]; then
  echo 1 > /proc/sys/net/ipv6/conf/all/disable_ipv6 2>/dev/null || true
fi

# Ensure wireless ADB stays enabled (still guarded by ro.adb.secure=1 + Mac key).
setprop service.adb.tcp.port 5555 2>/dev/null || true

# Wait for wlan0 IPv4 after cold boot so NTP sync works before Gemini TLS.
echo "[mayphus] waiting for wlan0 IPv4..."
WLAN_IP=""
i=0
while [ "$i" -lt 20 ]; do
  WLAN_IP=$(ifconfig wlan0 2>/dev/null | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p' | head -n 1)
  if [ -n "$WLAN_IP" ]; then
    break
  fi
  if [ "$i" -eq 4 ]; then
    ifconfig wlan0 up >/dev/null 2>&1 || true
    wpa_wlan enable_network all >/dev/null 2>&1 || true
    wpa_wlan reconnect >/dev/null 2>&1 || true
  fi
  if [ "$i" -eq 8 ]; then
    state=$(wpa_wlan status | sed -n 's/^wpa_state=//p' | head -n 1)
    if [ "$state" = "COMPLETED" ]; then
      start dhcpcd-wlan0 >/dev/null 2>&1 || dhcpcd -n wlan0 >/dev/null 2>&1 || dhcpcd wlan0 >/dev/null 2>&1 &
    fi
  fi
  i=$((i + 1))
  sleep 1
done
echo "[mayphus] wlan0=${WLAN_IP:-none}"

# Sync UTC clock on cold boot (MT8163 has no RTC battery and boots at 2010-01-01).
CUR_YEAR=$(date -u +%Y 2>/dev/null || echo 2010)
if [ -n "$WLAN_IP" ] || [ "$CUR_YEAR" -lt 2024 ]; then
  if [ -x "$BASE/mayphus-echo-audio" ]; then
    echo "[mayphus] syncing UTC clock via NTP..."
    if ! "$BASE/mayphus-echo-audio" sync-clock; then
      sleep 2
      "$BASE/mayphus-echo-audio" sync-clock || true
    fi
    echo "[mayphus] clock=$(date -u)"
  fi
fi

if [ "$AUDIO_BACKEND" = "mixer" ]; then
  echo "[mayphus] ensuring Amazon shmd + ace_eventmgr + perfmonitord + pwrsvcd + acebuttond + mixer are running..."
  for msvc in shmd ace_eventmgr perfmonitord pwrsvcd acebuttond; do
    if ! pidof "$msvc" >/dev/null 2>&1; then
      start "$msvc" >/dev/null 2>&1 || true
      sleep 1
    fi
  done
  pidof mixer >/dev/null 2>&1 || start mixer >/dev/null 2>&1 || true
  mx_i=0
  while [ "$mx_i" -lt 15 ]; do
    if pidof mixer >/dev/null 2>&1 && [ "$(getprop audio_mixer.init 2>/dev/null || true)" = "true" ]; then
      break
    fi
    mx_i=$((mx_i + 1))
    sleep 1
  done
  echo "[mayphus] shmd=$(pidof shmd 2>/dev/null || echo none) ace_eventmgr=$(pidof ace_eventmgr 2>/dev/null || echo none) perfmonitord=$(pidof perfmonitord 2>/dev/null || echo none) pwrsvcd=$(pidof pwrsvcd 2>/dev/null || echo none) acebuttond=$(pidof acebuttond 2>/dev/null || echo none) mixer=$(pidof mixer 2>/dev/null || echo none) audio_mixer.init=$(getprop audio_mixer.init 2>/dev/null || echo unset)"
  priv=$(cat /sys/devices/soc/10010000.keypad/amz_privacy/state 2>/dev/null || echo 0)
  if [ "$priv" = "0" ] && [ -x /system/bin/lipc-set-prop ]; then
    /system/bin/lipc-set-prop -i com.doppler.buttond muteState 0 >/dev/null 2>&1 || true
    /system/bin/lipc-set-prop -i com.doppler.audiod AllowMic 1 >/dev/null 2>&1 || true
    /system/bin/lipc-set-prop -i com.doppler.lasp LASP_CMD_SET_LISTENING_MODE 0 >/dev/null 2>&1 || true
  fi
  if [ -x /system/bin/audio_manager_set_prop ]; then
    init_vol=$(cat "$VOL_FILE" 2>/dev/null | tr -dc '0-9')
    if [ -z "$init_vol" ] || [ "$init_vol" -lt 5 ] || [ "$init_vol" -gt 100 ] 2>/dev/null; then
      init_vol=60
    fi
    /system/bin/audio_manager_set_prop Mute 0 >/dev/null 2>&1 || true
    /system/bin/audio_manager_set_prop MainVolume "$init_vol" >/dev/null 2>&1 || true
    /system/bin/audio_manager_set_prop TTSVolume "$init_vol" >/dev/null 2>&1 || true
  fi
else
  echo "[mayphus] configuring ALSA mixer for 7-mic array + speaker..."
  if [ -x /system/bin/tinymix ]; then
    for adc in ADC_A ADC_B ADC_C ADC_D; do
      tinymix "${adc} Left Ip Select ${adc} DIF1_L switch" 1 >/dev/null 2>&1 || true
      tinymix "${adc} Right Ip Select ${adc} DIF1_R switch" 1 >/dev/null 2>&1 || true
      tinymix "${adc} MICPGA Volume Ctrl" 48 48 >/dev/null 2>&1 || true
      tinymix "${adc} DIF1_L Input Gain" 0 >/dev/null 2>&1 || true
      tinymix "${adc} DIF1_R Input Gain" 0 >/dev/null 2>&1 || true
      tinymix "${adc} Left Mute" Off >/dev/null 2>&1 || true
      tinymix "${adc} Right Mute" Off >/dev/null 2>&1 || true
    done
    tinymix "SpiTimeStamps" 0 >/dev/null 2>&1 || true
    tinymix "HPL Output Mixer L_DAC Switch" 1 >/dev/null 2>&1 || true
    tinymix "HPR Output Mixer R_DAC Switch" 1 >/dev/null 2>&1 || true
    tinymix "HP DAC Playback Switch" 0 0 >/dev/null 2>&1 || true
    tinymix "Ext_Speaker_Amp_Switch" Off >/dev/null 2>&1 || true
    tinymix "Auto-mute Switch" 1 >/dev/null 2>&1 || true
    tinymix "Headphone_Speaker_Mux" Speaker >/dev/null 2>&1 || true
    tinymix "Ext_Amp_Gain" 6dB >/dev/null 2>&1 || true
    tinymix "Audio_DacMux_Setting" Off >/dev/null 2>&1 || true
    tinymix "Right Channel Only" On >/dev/null 2>&1 || true
    tinymix "PCM Playback Volume" 127 127 >/dev/null 2>&1 || true
    tinymix "HP Driver Gain Volume" 6 6 >/dev/null 2>&1 || true
    tinymix "biquad coefficients" 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 128 0 1 0 0 0 0 0 0 0 0 0 0 0 0 127 247 0 0 128 9 0 0 127 239 0 0 0 17 0 0 0 17 0 0 127 222 0 0 15 0 0 >/dev/null 2>&1 || true
  fi
fi

echo "[mayphus] resetting LED ring..."
if [ -d "$LED_DIR" ]; then
  echo 0 > "$LED_DIR/boot_animation" 2>/dev/null || true
  echo 2 > "$LED_DIR/led_current" 2>/dev/null || true
  printf '%s' "000000000000000000000000000000000000000000000000000000000000000000000000" > "$LED_DIR/frame" 2>/dev/null || true
fi

# Stop any prior supervisor, mayphus-node, and audio helper instances cleanly (force-kill survivors).
if [ -f "$SUPERVISOR_PID_FILE" ]; then
  old_sup=$(cat "$SUPERVISOR_PID_FILE" 2>/dev/null || true)
  if [ -n "$old_sup" ]; then
    kill "$old_sup" >/dev/null 2>&1 || true
  fi
  rm -f "$SUPERVISOR_PID_FILE"
fi
if [ -f "$PID_FILE" ]; then
  old_pid=$(cat "$PID_FILE" 2>/dev/null || true)
  if [ -n "$old_pid" ]; then
    kill "$old_pid" >/dev/null 2>&1 || true
  fi
fi
if [ -f "$TS_PID_FILE" ]; then
  old_ts=$(cat "$TS_PID_FILE" 2>/dev/null || true)
  if [ -n "$old_ts" ]; then
    kill "$old_ts" >/dev/null 2>&1 || true
  fi
fi
killall mayphus-node >/dev/null 2>&1 || true
killall mayphus-echo-audio >/dev/null 2>&1 || true
killall tailscaled >/dev/null 2>&1 || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if ! pidof mayphus-node >/dev/null 2>&1 && ! pidof mayphus-echo-audio >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
if pidof mayphus-node >/dev/null 2>&1; then
  echo "[mayphus] force-killing lingering mayphus-node: $(pidof mayphus-node)"
  killall -9 mayphus-node >/dev/null 2>&1 || true
fi
if pidof mayphus-echo-audio >/dev/null 2>&1; then
  killall -9 mayphus-echo-audio >/dev/null 2>&1 || true
fi
sleep 0.2

# Cap log size on startup (keep last 500 lines if > 512 KB).
if [ -f "$LOG_FILE" ]; then
  log_size=$(wc -c < "$LOG_FILE" 2>/dev/null || echo 0)
  if [ "$log_size" -gt 524288 ] 2>/dev/null; then
    tail -n 500 "$LOG_FILE" > "${LOG_FILE}.tmp" && mv "${LOG_FILE}.tmp" "$LOG_FILE"
  fi
fi

export HOME="$BASE"
export MAYPHUS_NODE_ID="${MAYPHUS_NODE_ID:-echo-dot}"
export MAYPHUS_LISTEN="${MAYPHUS_LISTEN:-0.0.0.0:9123}"
export MAYPHUS_DATA_DIR="$BASE/data"
export MAYPHUS_FEATURES="${MAYPHUS_FEATURES:-voice,mic,speaker,led,buttons,wake-word}"
export MAYPHUS_LED_RING_PATH="$LED_DIR"
export MAYPHUS_EVDEV_PATH="/dev/input/event1"
export MAYPHUS_EVDEV_KEY_CODE="138"
export MAYPHUS_VOL_EVDEV_PATH="/dev/input/event2"
export MAYPHUS_VOLUME_FILE="$VOL_FILE"
BOOT_VOL=$(cat "$VOL_FILE" 2>/dev/null | tr -dc '0-9')
if [ -n "$BOOT_VOL" ] && [ "$BOOT_VOL" -ge 0 ] && [ "$BOOT_VOL" -le 100 ] 2>/dev/null; then
  export MAYPHUS_VOICE_VOLUME="$BOOT_VOL"
fi
export MAYPHUS_PRIVACY_PATH="/sys/devices/soc/10010000.keypad/amz_privacy/state"
export MAYPHUS_CAPTURE_CMD="$BASE/mayphus-echo-audio capture"
export MAYPHUS_PLAYBACK_CMD="$BASE/mayphus-echo-audio play"
export MAYPHUS_AUDIO_BIN="$BASE/mayphus-echo-audio"
export MAYPHUS_VOICE_IDLE_SECS="${MAYPHUS_VOICE_IDLE_SECS:-20}"
export MAYPHUS_TZ_OFFSET_SECS="${MAYPHUS_TZ_OFFSET_SECS:-28800}"
if [ "$AUDIO_BACKEND" = "mixer" ]; then
  export LD_LIBRARY_PATH="/system/lib:/vendor/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  export MAYPHUS_AUDIO_BACKEND="mixer"
  export MAYPHUS_DUPLEX_AEC="${MAYPHUS_DUPLEX_AEC:-0}"
  export MAYPHUS_EDGE_NOISE_GATE="${MAYPHUS_EDGE_NOISE_GATE:-0}"
  export MAYPHUS_MIXER_MIC_LEVEL="${MAYPHUS_MIXER_MIC_LEVEL:--24}"
  export MAYPHUS_ECHO_GUARD_MS="${MAYPHUS_ECHO_GUARD_MS:-250}"
  export MAYPHUS_EVDEV_GRAB="${MAYPHUS_EVDEV_GRAB:-1}"
  rm -f "$BASE/.playing"
  export MAYPHUS_WAKE_CMD="${MAYPHUS_WAKE_CMD:-$BASE/mayphus-echo-audio wake-capture}"
  unset MAYPHUS_BARGE_WATCH_CMD
elif [ "$AUDIO_BACKEND" = "pb62" ]; then
  export MAYPHUS_AUDIO_BACKEND="pb62"
  export MAYPHUS_DSP_ADDR="${MAYPHUS_DSP_ADDR:-192.168.66.170:9125}"
  export MAYPHUS_DUPLEX_AEC="${MAYPHUS_DUPLEX_AEC:-0}"
  export MAYPHUS_EDGE_NOISE_GATE="${MAYPHUS_EDGE_NOISE_GATE:-0}"
  export MAYPHUS_ECHO_GUARD_MS="${MAYPHUS_ECHO_GUARD_MS:-150}"
  export MAYPHUS_VAD_START_SENSITIVITY="${MAYPHUS_VAD_START_SENSITIVITY:-HIGH}"
  export MAYPHUS_WAKE_CMD="${MAYPHUS_WAKE_CMD:-$BASE/mayphus-echo-audio wake-capture}"
  unset MAYPHUS_BARGE_WATCH_CMD
else
  export MAYPHUS_AUDIO_BACKEND="alsa"
  export MAYPHUS_DUPLEX_AEC="${MAYPHUS_DUPLEX_AEC:-0}"
  export MAYPHUS_EDGE_NOISE_GATE="${MAYPHUS_EDGE_NOISE_GATE:-0}"
  export MAYPHUS_ECHO_GUARD_MS="${MAYPHUS_ECHO_GUARD_MS:-150}"
  export MAYPHUS_VAD_START_SENSITIVITY="${MAYPHUS_VAD_START_SENSITIVITY:-HIGH}"
  export MAYPHUS_DTLN_MODEL="${MAYPHUS_DTLN_MODEL:-$BASE/dtln_aec.bin}"
  export MAYPHUS_PBFDAF_WEIGHTS="${MAYPHUS_PBFDAF_WEIGHTS:-$BASE/pbfdaf_w.bin}"
  export MAYPHUS_DTLN_THREADS="${MAYPHUS_DTLN_THREADS:-2}"
  if [ -f "$BASE/sherpa/kws-en/tokens.txt" ] && [ -f "$BASE/sherpa/lib/libsherpa-onnx-c-api.so" ]; then
    export LD_LIBRARY_PATH="$BASE/sherpa/lib:/system/lib:/vendor/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export MAYPHUS_SHERPA_LIB_DIR="${MAYPHUS_SHERPA_LIB_DIR:-$BASE/sherpa/lib}"
    export MAYPHUS_SHERPA_KWS_DIR="${MAYPHUS_SHERPA_KWS_DIR:-$BASE/sherpa/kws-en}"
    export MAYPHUS_SHERPA_KEYWORDS_FILE="${MAYPHUS_SHERPA_KEYWORDS_FILE:-$BASE/sherpa/keywords.txt}"
    export MAYPHUS_SHERPA_KEYWORDS="${MAYPHUS_SHERPA_KEYWORDS:-▁COMP U TER @COMPUTER}"
    export MAYPHUS_SHERPA_SCORE="${MAYPHUS_SHERPA_SCORE:-2.6}"
    export MAYPHUS_SHERPA_THR="${MAYPHUS_SHERPA_THR:-0.10}"
    export MAYPHUS_SHERPA_THREADS="${MAYPHUS_SHERPA_THREADS:-2}"
    export MAYPHUS_SHERPA_BEAMS="${MAYPHUS_SHERPA_BEAMS:-1}"
    export MAYPHUS_WAKE_CMD="${MAYPHUS_WAKE_CMD:-$BASE/mayphus-echo-audio wake-capture}"
  else
    export MAYPHUS_WAKE_MODEL="$WAKE_MODEL"
    export MAYPHUS_WAKE_CUTOFF="${MAYPHUS_WAKE_CUTOFF:-0.72}"
    export MAYPHUS_WAKE_WINDOW="${MAYPHUS_WAKE_WINDOW:-5}"
    if [ -f "$WAKE_MODEL" ]; then
      export MAYPHUS_WAKE_CMD="${MAYPHUS_WAKE_CMD:-$BASE/mayphus-echo-audio wake-capture $WAKE_MODEL $MAYPHUS_WAKE_CUTOFF $MAYPHUS_WAKE_WINDOW}"
    fi
  fi
  unset MAYPHUS_BARGE_WATCH_CMD
fi
export MAYPHUS_VOICE_URL="${MAYPHUS_VOICE_URL:-${VOICE_URL:-ws://127.0.0.1:9123/voice/stream}}"
export MAYPHUS_PEERS="${MAYPHUS_PEERS:-${PEERS:-}}"
export MAYPHUS_EDGE_AUDIO="${MAYPHUS_EDGE_AUDIO:-1}"
export MAYPHUS_SELF_EVOLVE="0"

echo "[mayphus] starting mayphus-node..."
nohup "$BASE/mayphus-node" >> "$LOG_FILE" 2>&1 < /dev/null &
echo $! > "$PID_FILE"
echo "[mayphus] started pid=$(cat "$PID_FILE")"

if [ -x "$TS_BIN" ]; then
  if [ -f "$TS_LOG" ]; then
    ts_log_size=$(wc -c < "$TS_LOG" 2>/dev/null || echo 0)
    if [ "$ts_log_size" -gt 262144 ] 2>/dev/null; then
      tail -n 300 "$TS_LOG" > "${TS_LOG}.tmp" && mv "${TS_LOG}.tmp" "$TS_LOG"
    fi
  fi
  echo "[mayphus] starting tailscaled (GOMEMLIMIT=32MiB)..."
  start_tailscaled
  echo "[mayphus] tailscaled pid=$(cat "$TS_PID_FILE") tun=${TS_TUN:-unknown}"
fi

# Lightweight watchdog: cap log size, recover Wi-Fi/clock, and restart mayphus-node if it exits.
nohup /system/bin/sh "$BASE/start-mayphus.sh" --watchdog </dev/null >/dev/null 2>&1 &
echo $! > "$SUPERVISOR_PID_FILE"
