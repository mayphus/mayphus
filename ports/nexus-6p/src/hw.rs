use crate::a2ui::IndicatorState;
use serde::Serialize;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const LED_RED: &str = "/sys/class/leds/red/brightness";
const LED_GREEN: &str = "/sys/class/leds/green/brightness";
const LED_BLUE: &str = "/sys/class/leds/blue/brightness";
const BAT_DIR: &str = "/sys/class/power_supply/battery";

#[cfg(any(target_os = "linux", target_os = "android"))]
fn write_sysfs(path: &str, val: &str) {
    if let Err(e) = std::fs::write(path, val) {
        tracing::debug!("sysfs write {path}={val}: {e}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn write_sysfs(_path: &str, _val: &str) {}

fn read_sysfs_string(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedMode {
    Idle,
    Connecting,
    Listen,
    Think,
    Speak,
    Muted,
    Error,
    Static(u8, u8, u8),
}

struct LedShared {
    mode: LedMode,
    mode_started: Instant,
    pulse_until: Option<Instant>,
    pulse_rgb: (u8, u8, u8),
    shutdown: bool,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn scale_rgb(rgb: (u8, u8, u8), factor: f32) -> (u8, u8, u8) {
    let f = factor.clamp(0.0, 1.0);
    (
        (rgb.0 as f32 * f).round() as u8,
        (rgb.1 as f32 * f).round() as u8,
        (rgb.2 as f32 * f).round() as u8,
    )
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn compute_led_rgb(mode: LedMode, elapsed_secs: f32) -> (u8, u8, u8) {
    let phase = |period: f32| 0.5 * (1.0 - (2.0 * std::f32::consts::PI * elapsed_secs / period).cos());
    match mode {
        LedMode::Idle => (0, 0, 0),
        LedMode::Connecting => scale_rgb((0, 90, 255), 0.15 + 0.70 * phase(0.8)),
        LedMode::Listen => scale_rgb((20, 210, 255), 0.55 + 0.45 * phase(2.6)),
        LedMode::Think => scale_rgb((255, 130, 0), 0.10 + 0.85 * phase(1.3)),
        LedMode::Speak => scale_rgb((0, 140, 255), 0.18 + 0.62 * phase(2.0)),
        LedMode::Muted => scale_rgb((160, 0, 0), 0.15 + 0.40 * phase(3.5)),
        LedMode::Error => {
            if elapsed_secs < 0.90 && (elapsed_secs % 0.30) < 0.15 {
                (255, 0, 0)
            } else {
                (0, 0, 0)
            }
        }
        LedMode::Static(r, g, b) => (r, g, b),
    }
}

fn write_rgb_sysfs(rgb: (u8, u8, u8)) {
    write_sysfs(LED_RED, &rgb.0.to_string());
    write_sysfs(LED_GREEN, &rgb.1.to_string());
    write_sysfs(LED_BLUE, &rgb.2.to_string());
}

pub struct RgbLed {
    shared: Arc<(Mutex<LedShared>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl RgbLed {
    pub fn init() -> Self {
        write_sysfs("/sys/class/leds/red/trigger", "none");
        write_sysfs("/sys/class/leds/green/trigger", "none");
        write_sysfs("/sys/class/leds/blue/trigger", "none");
        write_rgb_sysfs((0, 0, 0));

        let shared = Arc::new((
            Mutex::new(LedShared {
                mode: LedMode::Idle,
                mode_started: Instant::now(),
                pulse_until: None,
                pulse_rgb: (220, 220, 220),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        #[cfg(any(target_os = "linux", target_os = "android"))]
        let thread = {
            let shared_c = shared.clone();
            std::thread::Builder::new()
                .name("n6p-led".to_string())
                .spawn(move || {
                    let mut last_written: Option<(u8, u8, u8)> = None;
                    let (lock, cv) = &*shared_c;
                    loop {
                        let (mode, started, pulse_until, pulse_rgb) = {
                            let mut st = lock.lock().unwrap();
                            loop {
                                if st.shutdown {
                                    write_rgb_sysfs((0, 0, 0));
                                    return;
                                }
                                let pulsing = st
                                    .pulse_until
                                    .map(|u| Instant::now() < u)
                                    .unwrap_or(false);
                                if !pulsing {
                                    st.pulse_until = None;
                                }
                                let settled = matches!(st.mode, LedMode::Idle | LedMode::Static(_, _, _));
                                if settled && !pulsing {
                                    let target = match st.mode {
                                        LedMode::Static(r, g, b) => (r, g, b),
                                        _ => (0, 0, 0),
                                    };
                                    drop(st);
                                    if last_written != Some(target) {
                                        write_rgb_sysfs(target);
                                        last_written = Some(target);
                                    }
                                    st = lock.lock().unwrap();
                                    let still_pulsing = st
                                        .pulse_until
                                        .map(|u| Instant::now() < u)
                                        .unwrap_or(false);
                                    let still_settled =
                                        matches!(st.mode, LedMode::Idle | LedMode::Static(_, _, _));
                                    if !st.shutdown && still_settled && !still_pulsing {
                                        st = cv.wait(st).unwrap();
                                    }
                                    continue;
                                }
                                break (st.mode, st.mode_started, st.pulse_until, st.pulse_rgb);
                            }
                        };

                        let now = Instant::now();
                        let rgb = if pulse_until.map(|u| now < u).unwrap_or(false) {
                            pulse_rgb
                        } else {
                            let elapsed = now.saturating_duration_since(started).as_secs_f32();
                            if mode == LedMode::Error && elapsed >= 0.90 {
                                let mut st = lock.lock().unwrap();
                                if st.mode == LedMode::Error && st.mode_started == started {
                                    st.mode = LedMode::Idle;
                                }
                                (0, 0, 0)
                            } else {
                                compute_led_rgb(mode, elapsed)
                            }
                        };

                        if last_written != Some(rgb) {
                            write_rgb_sysfs(rgb);
                            last_written = Some(rgb);
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                })
                .ok()
        };

        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let thread = None;

        Self { shared, thread }
    }

    fn set_mode(&self, next: LedMode) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if st.mode != next {
            st.mode = next;
            st.mode_started = Instant::now();
            cv.notify_all();
        }
    }

    pub fn set_rgb(&self, r: u8, g: u8, b: u8) {
        if r == 0 && g == 0 && b == 0 {
            self.set_mode(LedMode::Idle);
        } else {
            self.set_mode(LedMode::Static(r, g, b));
        }
    }

    pub fn pulse(&self, duration_ms: u64) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        let until = Instant::now() + Duration::from_millis(duration_ms);
        if st.pulse_until.map(|cur| until > cur).unwrap_or(true) {
            st.pulse_until = Some(until);
        }
        st.pulse_rgb = (220, 220, 220);
        cv.notify_all();
    }

    pub fn set_for_state(&self, state: IndicatorState) {
        let next = match state {
            IndicatorState::Idle => LedMode::Idle,
            IndicatorState::Connecting => LedMode::Connecting,
            IndicatorState::Listen => LedMode::Listen,
            IndicatorState::Think => LedMode::Think,
            IndicatorState::Speak(_) => LedMode::Speak,
            IndicatorState::Muted => LedMode::Muted,
            IndicatorState::Error => LedMode::Error,
            IndicatorState::Volume(_) => return,
        };
        self.set_mode(next);
    }
}

impl Drop for RgbLed {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut st = lock.lock().unwrap();
            st.shutdown = true;
            cv.notify_all();
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        write_rgb_sysfs((0, 0, 0));
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BatteryInfo {
    pub capacity: Option<u8>,
    pub status: String,
    pub voltage_mv: Option<i64>,
    pub temp_c: Option<f32>,
    pub charging_enabled: Option<bool>,
}

pub struct BatteryGuard {
    min_pct: u8,
    max_pct: u8,
}

impl BatteryGuard {
    pub fn new(min_pct: u8, max_pct: u8) -> Self {
        Self { min_pct, max_pct }
    }

    pub fn read(&self) -> BatteryInfo {
        let capacity = read_sysfs_string(&format!("{BAT_DIR}/capacity"))
            .and_then(|s| s.parse::<u8>().ok());
        let status = read_sysfs_string(&format!("{BAT_DIR}/status"))
            .unwrap_or_else(|| "unknown".to_string());
        let voltage_mv = read_sysfs_string(&format!("{BAT_DIR}/voltage_now"))
            .and_then(|s| s.parse::<i64>().ok())
            .map(|uv| uv / 1000);
        let temp_c = read_sysfs_string(&format!("{BAT_DIR}/temp"))
            .and_then(|s| s.parse::<f32>().ok())
            .map(|t| t / 10.0);
        let charging_enabled = read_sysfs_string(&format!("{BAT_DIR}/charging_enabled"))
            .map(|s| s != "0");
        BatteryInfo {
            capacity,
            status,
            voltage_mv,
            temp_c,
            charging_enabled,
        }
    }

    pub fn enforce(&self) -> BatteryInfo {
        let info = self.read();
        if let Some(cap) = info.capacity {
            if cap >= self.max_pct && info.charging_enabled == Some(true) {
                tracing::info!("battery {cap}% >= {}%; pausing charging", self.max_pct);
                write_sysfs(&format!("{BAT_DIR}/charging_enabled"), "0");
            } else if cap <= self.min_pct && info.charging_enabled == Some(false) {
                tracing::info!("battery {cap}% <= {}%; resuming charging", self.min_pct);
                write_sysfs(&format!("{BAT_DIR}/charging_enabled"), "1");
            }
        }
        info
    }

    pub fn restore_charging(&self) {
        write_sysfs(&format!("{BAT_DIR}/charging_enabled"), "1");
    }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub enum InputEvent {
    Tap { x: i32, y: i32 },
    PowerShort,
    PowerLong,
    VolumeUp,
    VolumeDown,
    FingerprintTap,
    ProximityNear,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn spawn_input_reader(tx: mpsc::UnboundedSender<InputEvent>) {
    std::thread::Builder::new()
        .name("n6p-input".to_string())
        .spawn(move || {
            use std::ffi::CStr;
            use std::os::unix::io::RawFd;
            use std::time::{Duration, Instant};

            const EV_KEY: u16 = 0x01;
            const EV_ABS: u16 = 0x03;
            const SYN_REPORT: u16 = 0x00;
            const EV_SYN: u16 = 0x00;
            const ABS_MT_POSITION_X: u16 = 0x35;
            const ABS_MT_POSITION_Y: u16 = 0x36;
            const ABS_MT_TRACKING_ID: u16 = 0x39;
            const KEY_POWER: u16 = 116;
            const KEY_VOLUMEDOWN: u16 = 114;
            const KEY_VOLUMEUP: u16 = 115;

            #[repr(C)]
            #[derive(Clone, Copy)]
            struct LinuxInputEvent {
                tv_sec: libc::c_long,
                tv_usec: libc::c_long,
                ev_type: u16,
                code: u16,
                value: i32,
            }

            #[derive(Clone, Copy, PartialEq, Eq)]
            enum DevKind {
                Touch,
                Proximity,
                Fingerprint,
                Buttons,
            }

            struct Dev {
                fd: RawFd,
                kind: DevKind,
            }

            let mut devs: Vec<Dev> = Vec::new();
            for i in 0..8 {
                let path = format!("/dev/input/event{i}");
                let Ok(cp) = std::ffi::CString::new(path.as_str()) else { continue };
                let fd = unsafe { libc::open(cp.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
                if fd < 0 {
                    continue;
                }
                let mut name_buf = [0u8; 128];
                let req = (2u64 << 30) | ((name_buf.len() as u64) << 16) | ((b'E' as u64) << 8) | 0x06;
                let rc = unsafe { libc::ioctl(fd, req as _, name_buf.as_mut_ptr()) };
                let name = if rc >= 0 {
                    unsafe { CStr::from_ptr(name_buf.as_ptr() as *const _) }
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };
                let kind = if name.contains("synaptics") {
                    Some(DevKind::Touch)
                } else if name.contains("VL6180") || name.contains("proximity") {
                    Some(DevKind::Proximity)
                } else if name.contains("fpc1020") {
                    Some(DevKind::Fingerprint)
                } else if name.contains("qpnp_pon") || name.contains("gpio-keys") {
                    Some(DevKind::Buttons)
                } else {
                    None
                };
                if let Some(k) = kind {
                    tracing::info!("input attached: {path} ('{name}')");
                    devs.push(Dev { fd, kind: k });
                } else {
                    unsafe { libc::close(fd) };
                }
            }

            if devs.is_empty() {
                tracing::warn!("no usable /dev/input devices opened");
                return;
            }

            let mut pfds: Vec<libc::pollfd> = devs
                .iter()
                .map(|d| libc::pollfd {
                    fd: d.fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();

            let mut cur_x: i32 = 720;
            let mut cur_y: i32 = 1280;
            let mut touch_down = false;
            let mut touch_pending = false;
            let mut last_tap = Instant::now() - Duration::from_secs(1);
            let mut last_prox = Instant::now() - Duration::from_secs(2);
            let mut last_fp = Instant::now() - Duration::from_secs(1);
            let mut power_down_at: Option<Instant> = None;
            let mut ev_buf = [unsafe { std::mem::zeroed::<LinuxInputEvent>() }; 16];

            loop {
                let n = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, 200) };
                if n <= 0 {
                    continue;
                }
                for (idx, pfd) in pfds.iter().enumerate() {
                    if pfd.revents & libc::POLLIN == 0 {
                        continue;
                    }
                    let kind = devs[idx].kind;
                    let bytes = unsafe {
                        libc::read(
                            pfd.fd,
                            ev_buf.as_mut_ptr() as *mut libc::c_void,
                            std::mem::size_of_val(&ev_buf),
                        )
                    };
                    if bytes <= 0 {
                        continue;
                    }
                    let count = bytes as usize / std::mem::size_of::<LinuxInputEvent>();
                    for ev in &ev_buf[..count] {
                        match kind {
                            DevKind::Touch => match ev.ev_type {
                                EV_ABS => match ev.code {
                                    ABS_MT_POSITION_X => cur_x = ev.value,
                                    ABS_MT_POSITION_Y => cur_y = ev.value,
                                    ABS_MT_TRACKING_ID => {
                                        if ev.value >= 0 {
                                            touch_down = true;
                                            touch_pending = true;
                                        } else {
                                            touch_down = false;
                                        }
                                    }
                                    _ => {}
                                },
                                EV_SYN if ev.code == SYN_REPORT => {
                                    if touch_down && touch_pending {
                                        touch_pending = false;
                                        if last_tap.elapsed() > Duration::from_millis(220) {
                                            last_tap = Instant::now();
                                            let _ = tx.send(InputEvent::Tap { x: cur_x, y: cur_y });
                                        }
                                    }
                                }
                                _ => {}
                            },
                            DevKind::Proximity => {
                                if ev.ev_type == EV_ABS && ev.value > 0 && last_prox.elapsed() > Duration::from_millis(900) {
                                    last_prox = Instant::now();
                                    let _ = tx.send(InputEvent::ProximityNear);
                                }
                            }
                            DevKind::Fingerprint => {
                                if ev.ev_type == EV_KEY && ev.value == 1 && last_fp.elapsed() > Duration::from_millis(400) {
                                    last_fp = Instant::now();
                                    let _ = tx.send(InputEvent::FingerprintTap);
                                }
                            }
                            DevKind::Buttons => {
                                if ev.ev_type == EV_KEY {
                                    match ev.code {
                                        KEY_POWER => {
                                            if ev.value == 1 {
                                                power_down_at = Some(Instant::now());
                                            } else if ev.value == 0 {
                                                if let Some(t0) = power_down_at.take() {
                                                    if t0.elapsed() >= Duration::from_millis(700) {
                                                        let _ = tx.send(InputEvent::PowerLong);
                                                    } else {
                                                        let _ = tx.send(InputEvent::PowerShort);
                                                    }
                                                }
                                            }
                                        }
                                        KEY_VOLUMEUP if ev.value == 1 => {
                                            let _ = tx.send(InputEvent::VolumeUp);
                                        }
                                        KEY_VOLUMEDOWN if ev.value == 1 => {
                                            let _ = tx.send(InputEvent::VolumeDown);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .expect("spawn n6p-input");
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn spawn_input_reader(_tx: mpsc::UnboundedSender<InputEvent>) {}

/// Poke standalone Android `wpa_supplicant` via its Unix datagram control socket so it
/// starts scanning and associates without needing `wpa_cli` or Android's Wi-Fi framework.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn kick_wifi_supplicant() {
    use std::os::unix::net::UnixDatagram;
    use std::path::Path;

    let sock_path = Path::new("/data/vendor/wifi/wpa/sockets/wlan0");
    if !sock_path.exists() {
        return;
    }
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let mut sent = false;
    for cmd in [b"ENABLE_NETWORK 0".as_slice(), b"REASSOCIATE".as_slice()] {
        if sock.send_to(cmd, sock_path).is_ok() {
            sent = true;
        }
    }
    if sent {
        tracing::info!("kicked wpa_supplicant (ENABLE_NETWORK 0, REASSOCIATE)");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn kick_wifi_supplicant() {}
