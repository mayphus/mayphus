use anyhow::Result;
use std::sync::atomic::AtomicBool;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod platform {
    use anyhow::{anyhow, Result};
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_int, c_uint, c_void, CString};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use tracing::{info, warn};

    const PCM_OUT: c_uint = 0x0000_0000;
    const PCM_IN: c_uint = 0x1000_0000;
    const PCM_FORMAT_S16_LE: c_uint = 0;

    const TX_RATE: c_uint = 48_000;
    const TX_CHANS: usize = 2;
    const TX_PERIOD_FRAMES: usize = 1024;
    const TX_PERIOD_COUNT: c_uint = 8;
    const TX_START_FRAMES: c_uint = 2048;
    const TX_PERIOD_SAMPLES: usize = TX_PERIOD_FRAMES * TX_CHANS;
    const TX_PREBUF_SAMPLES: usize = 2048 * TX_CHANS;

    #[repr(C)]
    struct PcmConfig {
        channels: c_uint,
        rate: c_uint,
        period_size: c_uint,
        period_count: c_uint,
        format: c_uint,
        start_threshold: c_uint,
        stop_threshold: c_uint,
        silence_threshold: c_uint,
        avail_min: c_uint,
    }

    type FnPcmOpen = unsafe extern "C" fn(c_uint, c_uint, c_uint, *mut PcmConfig) -> *mut c_void;
    type FnPcmIsReady = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnPcmGetError = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type FnPcmRead = unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint) -> c_int;
    type FnPcmWrite = unsafe extern "C" fn(*mut c_void, *const c_void, c_uint) -> c_int;
    type FnPcmClose = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnMixerOpen = unsafe extern "C" fn(c_uint) -> *mut c_void;
    type FnMixerClose = unsafe extern "C" fn(*mut c_void);
    type FnMixerGetCtl = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    type FnMixerSetEnum = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
    type FnMixerSetVal = unsafe extern "C" fn(*mut c_void, c_uint, c_int) -> c_int;

    struct TinyAlsa {
        _handle: *mut c_void,
        pcm_open: FnPcmOpen,
        pcm_is_ready: FnPcmIsReady,
        pcm_get_error: FnPcmGetError,
        pcm_read: FnPcmRead,
        pcm_write: FnPcmWrite,
        pcm_close: FnPcmClose,
        mixer_open: FnMixerOpen,
        mixer_close: FnMixerClose,
        mixer_get_ctl_by_name: FnMixerGetCtl,
        mixer_ctl_set_enum_by_string: FnMixerSetEnum,
        mixer_ctl_set_value: FnMixerSetVal,
    }

    unsafe impl Send for TinyAlsa {}
    unsafe impl Sync for TinyAlsa {}

    impl TinyAlsa {
        fn load() -> Result<Self> {
            let path = CString::new("/system/lib64/libtinyalsa.so")?;
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
            if handle.is_null() {
                return Err(anyhow!("dlopen libtinyalsa.so failed"));
            }
            macro_rules! load_sym {
                ($name:ident, $ty:ty) => {{
                    let sym = CString::new(stringify!($name))?;
                    let ptr = unsafe { libc::dlsym(handle, sym.as_ptr()) };
                    if ptr.is_null() {
                        return Err(anyhow!("missing symbol {}", stringify!($name)));
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
                }};
            }
            Ok(Self {
                _handle: handle,
                pcm_open: load_sym!(pcm_open, FnPcmOpen),
                pcm_is_ready: load_sym!(pcm_is_ready, FnPcmIsReady),
                pcm_get_error: load_sym!(pcm_get_error, FnPcmGetError),
                pcm_read: load_sym!(pcm_read, FnPcmRead),
                pcm_write: load_sym!(pcm_write, FnPcmWrite),
                pcm_close: load_sym!(pcm_close, FnPcmClose),
                mixer_open: load_sym!(mixer_open, FnMixerOpen),
                mixer_close: load_sym!(mixer_close, FnMixerClose),
                mixer_get_ctl_by_name: load_sym!(mixer_get_ctl_by_name, FnMixerGetCtl),
                mixer_ctl_set_enum_by_string: load_sym!(mixer_ctl_set_enum_by_string, FnMixerSetEnum),
                mixer_ctl_set_value: load_sym!(mixer_ctl_set_value, FnMixerSetVal),
            })
        }

        fn set_int(&self, mixer: *mut c_void, name: &str, val: i32) {
            let Ok(cn) = CString::new(name) else { return };
            let ctl = unsafe { (self.mixer_get_ctl_by_name)(mixer, cn.as_ptr()) };
            if ctl.is_null() {
                warn!("mixer missing int ctl '{name}'");
                return;
            }
            if unsafe { (self.mixer_ctl_set_value)(ctl, 0, val) } < 0 {
                warn!("mixer failed int ctl '{name}'={val}");
            }
        }

        fn set_enum(&self, mixer: *mut c_void, name: &str, val: &str) {
            let (Ok(cn), Ok(cv)) = (CString::new(name), CString::new(val)) else {
                return;
            };
            let ctl = unsafe { (self.mixer_get_ctl_by_name)(mixer, cn.as_ptr()) };
            if ctl.is_null() {
                warn!("mixer missing enum ctl '{name}'");
                return;
            }
            if unsafe { (self.mixer_ctl_set_enum_by_string)(ctl, cv.as_ptr()) } < 0 {
                warn!("mixer failed enum ctl '{name}'='{val}'");
            }
        }

        fn pcm_err(&self, pcm: *mut c_void) -> String {
            if pcm.is_null() {
                return "null pcm".to_string();
            }
            unsafe {
                let ptr = (self.pcm_get_error)(pcm);
                if ptr.is_null() {
                    "unknown".to_string()
                } else {
                    std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            }
        }
    }

    struct MixerPtr(*mut c_void);
    unsafe impl Send for MixerPtr {}
    unsafe impl Sync for MixerPtr {}

    struct TxQueue {
        samples: VecDeque<i16>,
        gain: u8,
        active: bool,
        draining: bool,
        stop_req: bool,
        running: bool,
        shutdown: bool,
    }

    struct TxShared {
        queue: Mutex<TxQueue>,
        cv: Condvar,
    }

    fn enable_tx_mixer(api: &TinyAlsa, mixer: *mut c_void, gain: u8) {
        let g = gain.clamp(0, 20) as i32;
        api.set_int(mixer, "QUAT_MI2S_RX Audio Mixer MultiMedia1", 1);
        api.set_enum(mixer, "Receiver Enable", "Off");
        api.set_enum(mixer, "Imon Enable", "Off");
        api.set_enum(mixer, "Vmon Enable", "Off");
        api.set_enum(mixer, "ClassD Only", "On");
        api.set_enum(mixer, "Boost Output Voltage", "6.5V");
        api.set_int(mixer, "Left Speaker Gain", g);
        api.set_int(mixer, "Right Speaker Gain", g);
        api.set_enum(mixer, "Left Speaker Enable", "On");
        api.set_enum(mixer, "Right Speaker Enable", "On");
    }

    fn disable_tx_mixer(api: &TinyAlsa, mixer: *mut c_void) {
        api.set_enum(mixer, "Left Speaker Enable", "Off");
        api.set_enum(mixer, "Right Speaker Enable", "Off");
        api.set_int(mixer, "QUAT_MI2S_RX Audio Mixer MultiMedia1", 0);
    }

    fn tx_worker_loop(api: Arc<TinyAlsa>, mixer: Arc<Mutex<MixerPtr>>, shared: Arc<TxShared>) {
        let mut pcm: *mut c_void = std::ptr::null_mut();
        let mut period_buf = vec![0i16; TX_PERIOD_SAMPLES];
        let mut last_l: i16 = 0;
        let mut last_r: i16 = 0;
        let mut prebuffered = false;

        loop {
            let (should_open, gain, do_close, filled_count) = {
                let mut q = shared.queue.lock().unwrap();
                loop {
                    if q.shutdown {
                        break (false, q.gain, true, 0usize);
                    }
                    if q.stop_req {
                        q.samples.clear();
                        q.active = false;
                        q.draining = false;
                        q.stop_req = false;
                        break (false, q.gain, true, 0usize);
                    }
                    if !q.active {
                        if !pcm.is_null() {
                            break (false, q.gain, true, 0usize);
                        }
                        q = shared.cv.wait(q).unwrap();
                        continue;
                    }
                    if !prebuffered && q.samples.len() < TX_PREBUF_SAMPLES && !q.draining {
                        let (nq, _) = shared.cv.wait_timeout(q, Duration::from_millis(60)).unwrap();
                        q = nq;
                        if q.samples.len() < TX_PREBUF_SAMPLES && !q.draining && !q.stop_req {
                            continue;
                        }
                    }
                    if q.samples.is_empty() {
                        if q.draining {
                            q.active = false;
                            q.draining = false;
                            break (false, q.gain, true, 0usize);
                        }
                        // Brief mid-stream underrun: emit a clean fade-out silence period.
                        break (pcm.is_null(), q.gain, false, 0usize);
                    }
                    let take = q.samples.len().min(TX_PERIOD_SAMPLES);
                    for dst in period_buf.iter_mut().take(take) {
                        *dst = q.samples.pop_front().unwrap_or(0);
                    }
                    if take < TX_PERIOD_SAMPLES {
                        let end_l = if take >= 2 { period_buf[take - 2] } else { last_l };
                        let end_r = if take >= 2 { period_buf[take - 1] } else { last_r };
                        let rem_frames = (TX_PERIOD_SAMPLES - take) / TX_CHANS;
                        let fade_frames = rem_frames.min(32);
                        for f in 0..fade_frames {
                            let s = 1.0 - ((f + 1) as f32 / (fade_frames as f32 + 1.0));
                            period_buf[take + f * 2] = (end_l as f32 * s) as i16;
                            period_buf[take + f * 2 + 1] = (end_r as f32 * s) as i16;
                        }
                        for dst in period_buf.iter_mut().skip(take + fade_frames * 2) {
                            *dst = 0;
                        }
                    }
                    break (pcm.is_null(), q.gain, false, take);
                }
            };

            if do_close {
                if !pcm.is_null() {
                    if last_l != 0 || last_r != 0 {
                        period_buf.fill(0);
                        for f in 0..32 {
                            let s = 1.0 - ((f + 1) as f32 / 33.0);
                            period_buf[f * 2] = (last_l as f32 * s) as i16;
                            period_buf[f * 2 + 1] = (last_r as f32 * s) as i16;
                        }
                        let _ = unsafe {
                            (api.pcm_write)(
                                pcm,
                                period_buf.as_ptr() as *const c_void,
                                (TX_PERIOD_SAMPLES * 2) as c_uint,
                            )
                        };
                    }
                    unsafe { (api.pcm_close)(pcm) };
                    pcm = std::ptr::null_mut();
                    let m = mixer.lock().unwrap();
                    if !m.0.is_null() {
                        disable_tx_mixer(&api, m.0);
                    }
                }
                last_l = 0;
                last_r = 0;
                prebuffered = false;
                let mut q = shared.queue.lock().unwrap();
                q.running = false;
                shared.cv.notify_all();
                if q.shutdown {
                    return;
                }
                continue;
            }

            if should_open {
                {
                    let m = mixer.lock().unwrap();
                    if !m.0.is_null() {
                        enable_tx_mixer(&api, m.0, gain);
                    }
                }
                let mut cfg = PcmConfig {
                    channels: TX_CHANS as c_uint,
                    rate: TX_RATE,
                    period_size: TX_PERIOD_FRAMES as c_uint,
                    period_count: TX_PERIOD_COUNT,
                    format: PCM_FORMAT_S16_LE,
                    start_threshold: TX_START_FRAMES,
                    stop_threshold: 0,
                    silence_threshold: 0,
                    avail_min: 0,
                };
                let opened = unsafe { (api.pcm_open)(0, 0, PCM_OUT, &mut cfg) };
                if opened.is_null() || unsafe { (api.pcm_is_ready)(opened) } == 0 {
                    let err = api.pcm_err(opened);
                    warn!("pcm_open(OUT) failed: {err}");
                    if !opened.is_null() {
                        unsafe { (api.pcm_close)(opened) };
                    }
                    let m = mixer.lock().unwrap();
                    if !m.0.is_null() {
                        disable_tx_mixer(&api, m.0);
                    }
                    let mut q = shared.queue.lock().unwrap();
                    q.active = false;
                    q.draining = false;
                    q.samples.clear();
                    q.running = false;
                    shared.cv.notify_all();
                    continue;
                }
                pcm = opened;
                prebuffered = true;
                let mut q = shared.queue.lock().unwrap();
                q.running = true;
            }

            if filled_count == 0 {
                // Smoothly fade from last sample to zero across a full silence period.
                period_buf.fill(0);
                for f in 0..32 {
                    let s = 1.0 - ((f + 1) as f32 / 33.0);
                    period_buf[f * 2] = (last_l as f32 * s) as i16;
                    period_buf[f * 2 + 1] = (last_r as f32 * s) as i16;
                }
                last_l = 0;
                last_r = 0;
            } else {
                last_l = period_buf[TX_PERIOD_SAMPLES - 2];
                last_r = period_buf[TX_PERIOD_SAMPLES - 1];
            }

            if !pcm.is_null() {
                let rc = unsafe {
                    (api.pcm_write)(
                        pcm,
                        period_buf.as_ptr() as *const c_void,
                        (TX_PERIOD_SAMPLES * 2) as c_uint,
                    )
                };
                if rc != 0 {
                    warn!("pcm_write failed: {}", api.pcm_err(pcm));
                    unsafe { (api.pcm_close)(pcm) };
                    pcm = std::ptr::null_mut();
                    let m = mixer.lock().unwrap();
                    if !m.0.is_null() {
                        disable_tx_mixer(&api, m.0);
                    }
                    prebuffered = false;
                    last_l = 0;
                    last_r = 0;
                    let mut q = shared.queue.lock().unwrap();
                    q.running = false;
                    shared.cv.notify_all();
                }
            }
        }
    }

    pub struct AudioIo {
        api: Arc<TinyAlsa>,
        mixer: Arc<Mutex<MixerPtr>>,
        rx: *mut c_void,
        tx_shared: Arc<TxShared>,
        tx_thread: Option<JoinHandle<()>>,
        prev_sample: i16,
    }

    unsafe impl Send for AudioIo {}

    impl AudioIo {
        pub fn init() -> Result<Self> {
            let api = Arc::new(TinyAlsa::load()?);
            let raw_mixer = unsafe { (api.mixer_open)(0) };
            if raw_mixer.is_null() {
                return Err(anyhow!("mixer_open(0) failed"));
            }
            let mixer = Arc::new(Mutex::new(MixerPtr(raw_mixer)));
            let tx_shared = Arc::new(TxShared {
                queue: Mutex::new(TxQueue {
                    samples: VecDeque::with_capacity(48_000 * 2),
                    gain: 12,
                    active: false,
                    draining: false,
                    stop_req: false,
                    running: false,
                    shutdown: false,
                }),
                cv: Condvar::new(),
            });
            let api_c = api.clone();
            let mixer_c = mixer.clone();
            let shared_c = tx_shared.clone();
            let tx_thread = std::thread::Builder::new()
                .name("n6p-audio-tx".to_string())
                .spawn(move || tx_worker_loop(api_c, mixer_c, shared_c))
                .ok();
            info!("audio initialized via /system/lib64/libtinyalsa.so (card 0, threaded TX)");
            Ok(Self {
                api,
                mixer,
                rx: std::ptr::null_mut(),
                tx_shared,
                tx_thread,
                prev_sample: 0,
            })
        }

        pub fn set_gain(&mut self, gain: u8) {
            let g = gain.clamp(0, 20);
            self.tx_shared.queue.lock().unwrap().gain = g;
            let m = self.mixer.lock().unwrap();
            if !m.0.is_null() {
                self.api.set_int(m.0, "Left Speaker Gain", g as i32);
                self.api.set_int(m.0, "Right Speaker Gain", g as i32);
            }
        }

        pub fn push_pcm24k_mono(
            &mut self,
            pcm24k_le: &[u8],
            gain: u8,
            cancel: &AtomicBool,
            mut on_level: impl FnMut(u8),
        ) -> Result<()> {
            if pcm24k_le.len() < 2 || cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let in_samples = pcm24k_le.len() / 2;
            let mut sum2 = 0.0f64;
            let mut prev = self.prev_sample as i32;
            {
                let mut q = self.tx_shared.queue.lock().unwrap();
                q.gain = gain.clamp(0, 20);
                q.samples.reserve(in_samples * 4);
                for ch in pcm24k_le.chunks_exact(2) {
                    let s = i16::from_le_bytes([ch[0], ch[1]]) as i32;
                    // Apply -2.5 dB headroom to avoid MAX98925 clipping/distortion.
                    let s_head = (s * 3) / 4;
                    let mid = (prev + s_head) / 2;
                    q.samples.push_back(mid as i16);
                    q.samples.push_back(mid as i16);
                    q.samples.push_back(s_head as i16);
                    q.samples.push_back(s_head as i16);
                    sum2 += (s as f64) * (s as f64);
                    prev = s_head;
                }
                q.active = true;
                q.draining = false;
                q.stop_req = false;
                self.tx_shared.cv.notify_all();
            }
            self.prev_sample = prev as i16;

            let rms = (sum2 / in_samples.max(1) as f64).sqrt();
            let lv = ((rms / 6500.0).clamp(0.0, 1.0) * 255.0) as u8;
            on_level(lv);
            Ok(())
        }

        pub fn finish_tx(&mut self) {
            let mut q = self.tx_shared.queue.lock().unwrap();
            if q.active {
                q.draining = true;
                self.tx_shared.cv.notify_all();
            }
            self.prev_sample = 0;
        }

        pub fn stop_tx(&mut self) {
            let mut q = self.tx_shared.queue.lock().unwrap();
            q.samples.clear();
            q.draining = false;
            q.stop_req = true;
            q.active = false;
            self.prev_sample = 0;
            self.tx_shared.cv.notify_all();
            if q.running {
                let _ = self
                    .tx_shared
                    .cv
                    .wait_timeout_while(q, Duration::from_millis(250), |st| st.running);
            }
        }

        pub fn play_chime(&mut self, freq_hz: f32, ms: u32, gain: u8) {
            let frames = (24_000u64 * ms as u64 / 1000) as usize;
            if frames == 0 {
                return;
            }
            let mut bytes = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let mut env = 1.0f32;
                if i < 240 {
                    env = i as f32 / 240.0;
                } else if i + 240 > frames {
                    env = (frames - i) as f32 / 240.0;
                }
                let s = (2.0 * std::f32::consts::PI * freq_hz * i as f32 / 24_000.0).sin()
                    * 4500.0
                    * env;
                bytes.extend_from_slice(&(s as i16).to_le_bytes());
            }
            let cancel = AtomicBool::new(false);
            let _ = self.push_pcm24k_mono(&bytes, gain, &cancel, |_| {});
            self.finish_tx();
        }

        pub fn start_rx(&mut self) -> Result<()> {
            if !self.rx.is_null() {
                return Ok(());
            }
            {
                let m = self.mixer.lock().unwrap();
                if !m.0.is_null() {
                    self.api.set_int(m.0, "MultiMedia1 Mixer SLIM_0_TX", 1);
                    self.api.set_int(m.0, "AIF1_CAP Mixer SLIM TX7", 1);
                    self.api.set_int(m.0, "AIF1_CAP Mixer SLIM TX8", 0);
                    self.api.set_enum(m.0, "SLIM TX7 MUX", "DEC6");
                    self.api.set_enum(m.0, "DEC6 MUX", "ADC1");
                    self.api.set_enum(m.0, "SLIM_0_TX Channels", "One");
                    self.api.set_int(m.0, "ADC1 Volume", 16);
                    self.api.set_int(m.0, "DEC6 Volume", 84);
                }
            }

            let mut cfg = PcmConfig {
                channels: 1,
                rate: 16_000,
                period_size: 320,
                period_count: 4,
                format: PCM_FORMAT_S16_LE,
                start_threshold: 0,
                stop_threshold: 0,
                silence_threshold: 0,
                avail_min: 0,
            };
            let pcm = unsafe { (self.api.pcm_open)(0, 0, PCM_IN, &mut cfg) };
            if pcm.is_null() || unsafe { (self.api.pcm_is_ready)(pcm) } == 0 {
                let err = self.api.pcm_err(pcm);
                if !pcm.is_null() {
                    unsafe { (self.api.pcm_close)(pcm) };
                }
                return Err(anyhow!("pcm_open(IN) failed: {err}"));
            }
            self.rx = pcm;
            Ok(())
        }

        pub fn read_mic_pcm16(&mut self, out: &mut [i16]) -> Result<usize> {
            if self.rx.is_null() {
                self.start_rx()?;
            }
            let bytes = out.len() * 2;
            let rc = unsafe {
                (self.api.pcm_read)(self.rx, out.as_mut_ptr() as *mut c_void, bytes as c_uint)
            };
            if rc != 0 {
                return Err(anyhow!("pcm_read failed: {}", self.api.pcm_err(self.rx)));
            }
            Ok(out.len())
        }

        pub fn stop_rx(&mut self) {
            if !self.rx.is_null() {
                unsafe { (self.api.pcm_close)(self.rx) };
                self.rx = std::ptr::null_mut();
            }
            let m = self.mixer.lock().unwrap();
            if !m.0.is_null() {
                self.api.set_int(m.0, "MultiMedia1 Mixer SLIM_0_TX", 0);
                self.api.set_int(m.0, "AIF1_CAP Mixer SLIM TX7", 0);
            }
        }
    }

    impl Drop for AudioIo {
        fn drop(&mut self) {
            self.stop_rx();
            {
                let mut q = self.tx_shared.queue.lock().unwrap();
                q.shutdown = true;
                self.tx_shared.cv.notify_all();
            }
            if let Some(h) = self.tx_thread.take() {
                let _ = h.join();
            }
            let mut m = self.mixer.lock().unwrap();
            if !m.0.is_null() {
                unsafe { (self.api.mixer_close)(m.0) };
                m.0 = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod platform {
    use anyhow::Result;
    use std::sync::atomic::AtomicBool;

    pub struct AudioIo;

    impl AudioIo {
        pub fn init() -> Result<Self> {
            Ok(Self)
        }
        pub fn set_gain(&mut self, _gain: u8) {}
        pub fn push_pcm24k_mono(
            &mut self,
            _pcm24k_le: &[u8],
            _gain: u8,
            _cancel: &AtomicBool,
            _on_level: impl FnMut(u8),
        ) -> Result<()> {
            Ok(())
        }
        pub fn finish_tx(&mut self) {}
        pub fn stop_tx(&mut self) {}
        pub fn play_chime(&mut self, _freq_hz: f32, _ms: u32, _gain: u8) {}
        pub fn start_rx(&mut self) -> Result<()> {
            Ok(())
        }
        pub fn read_mic_pcm16(&mut self, _out: &mut [i16]) -> Result<usize> {
            Ok(0)
        }
        pub fn stop_rx(&mut self) {}
    }
}

pub use platform::AudioIo;
#[allow(dead_code)]
fn _unused(_: &AtomicBool, _: Result<()>) {}
