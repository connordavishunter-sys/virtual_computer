//! Live sound output straight to ALSA, with its own thread.
//!
//! ALSA is the Linux sound interface; PipeWire and PulseAudio both answer to it through their
//! `default` device. We talk to `libasound` ourselves instead of piping samples into a player
//! program: the player adds a buffer of its own (often a second or more) that we cannot see or
//! shrink, and ALSA lets us ask for a buffer of a few tens of milliseconds.
//!
//! The library is opened with `dlopen` when sound is first asked for, not linked, so Pebble
//! starts and runs everywhere and only a machine with no `libasound.so.2` loses the live output
//! (it then falls back to a player program, see [`crate::audio::AudioOpts`]).
//!
//! The CPU thread must never wait for the sound card, so [`LiveSink`] only appends samples to a
//! queue. A thread of its own takes them off and does the blocking `snd_pcm_writei`. Not a
//! single call here is made from the CPU thread except the library's loading.

use crate::audio::{AudioSink, Volume};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr, CString};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

// the dynamic loader (in libc since glibc 2.34, and in libdl before; std links both)
extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}
const RTLD_NOW: c_int = 2;

const PLAYBACK: c_int = 0;
const FORMAT_S16_LE: c_int = 2;
const ACCESS_RW_INTERLEAVED: c_int = 3;
/// Errors ALSA reports as negative errnos.
const EPIPE: c_int = 32;
const ESTRPIPE: c_int = 86;

/// Sound card buffer, in microseconds. Long enough to ride out a busy host, short enough not to
/// be heard as delay.
const BUFFER_US: c_uint = 60_000;
/// How far ahead of the clock the emulator should keep the sound card fed (see `AudioSink::lead_ms`).
const LEAD_MS: u32 = 40;
/// Most that may wait in our own queue: if the card stops taking samples we throw away the oldest
/// rather than grow.
const QUEUE_MAX: usize = 44_100 / 2;
/// Samples handed to ALSA at a time.
const PERIOD: usize = 1024;

type Open = unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
type SetParams = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
type Writei = unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long;
type Recover = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Strerror = unsafe extern "C" fn(c_int) -> *const c_char;

/// The few functions we use, found in the loaded library.
#[derive(Clone, Copy)]
struct Lib {
    open: Open,
    set_params: SetParams,
    writei: Writei,
    recover: Recover,
    drain: Close,
    close: Close,
    strerror: Strerror,
}

impl Lib {
    fn load() -> Result<Lib, String> {
        let mut handle = std::ptr::null_mut();
        for name in [&b"libasound.so.2\0"[..], b"libasound.so\0"] {
            // SAFETY: a NUL-terminated name; the result is checked
            handle = unsafe { dlopen(name.as_ptr().cast(), RTLD_NOW) };
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return Err("the ALSA library (libasound.so.2) is not installed".to_string());
        }
        fn sym<T: Copy>(handle: *mut c_void, name: &str) -> Result<T, String> {
            assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
            let c = CString::new(name).unwrap();
            // SAFETY: `handle` came from dlopen; the result is checked
            let p = unsafe { dlsym(handle, c.as_ptr()) };
            if p.is_null() {
                return Err(format!("libasound has no {name}"));
            }
            // SAFETY: a function pointer of the type the caller named, as asserted by the sizes
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
        }
        Ok(Lib {
            open: sym(handle, "snd_pcm_open")?,
            set_params: sym(handle, "snd_pcm_set_params")?,
            writei: sym(handle, "snd_pcm_writei")?,
            recover: sym(handle, "snd_pcm_recover")?,
            drain: sym(handle, "snd_pcm_drain")?,
            close: sym(handle, "snd_pcm_close")?,
            strerror: sym(handle, "snd_strerror")?,
        })
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: snd_strerror returns a static string
        let p = unsafe { (self.strerror)(code) };
        if p.is_null() {
            return format!("ALSA error {code}");
        }
        // SAFETY: non-null and NUL-terminated
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// An open playback device (mono, 16-bit, 44.1 kHz).
struct Pcm {
    lib: Lib,
    handle: *mut c_void,
}

// the handle is only ever used from the one thread that owns the `Pcm`
unsafe impl Send for Pcm {}

impl Pcm {
    fn open(lib: Lib, device: &str) -> Result<Pcm, String> {
        let name = CString::new(device).map_err(|_| "bad device name".to_string())?;
        let mut handle = std::ptr::null_mut();
        // SAFETY: valid out-pointer and name
        let r = unsafe { (lib.open)(&mut handle, name.as_ptr(), PLAYBACK, 0) };
        if r < 0 {
            return Err(format!("cannot open the sound device \"{device}\": {}", lib.error(r)));
        }
        let pcm = Pcm { lib, handle };
        // SAFETY: an open handle
        let r = unsafe { (lib.set_params)(handle, FORMAT_S16_LE, ACCESS_RW_INTERLEAVED, 1, 44_100, 1, BUFFER_US) };
        if r < 0 {
            return Err(format!("the sound device \"{device}\" will not play 44.1 kHz mono: {}", lib.error(r)));
        }
        Ok(pcm)
    }

    /// Play all of `samples`, waiting as long as the card needs. Recovers from an underrun.
    /// Returns how many underruns it recovered from.
    fn play(&mut self, mut samples: &[i16]) -> Result<u64, String> {
        let mut xruns = 0;
        while !samples.is_empty() {
            // SAFETY: an open handle and a buffer of `len` 16-bit frames
            let n = unsafe { (self.lib.writei)(self.handle, samples.as_ptr().cast(), samples.len() as c_ulong) };
            if n >= 0 {
                samples = &samples[(n as usize).min(samples.len())..];
                continue;
            }
            let code = n as c_int;
            if code == -EPIPE || code == -ESTRPIPE {
                xruns += 1;
            }
            // SAFETY: an open handle
            let r = unsafe { (self.lib.recover)(self.handle, code, 1) };
            if r < 0 {
                return Err(self.lib.error(r));
            }
        }
        Ok(xruns)
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: an open handle, used no more after this
        unsafe {
            (self.lib.drain)(self.handle); // plays what is buffered
            (self.lib.close)(self.handle);
        }
    }
}

#[derive(Default)]
struct Shared {
    queue: VecDeque<i16>,
    closed: bool,
    failed: Option<String>,
    /// Underruns the card reported.
    xruns: u64,
    /// Times samples were thrown away because the card fell behind.
    dropped: u64,
}

type State = Arc<(Mutex<Shared>, Condvar)>;

/// Plays what it is given on the sound card, without ever making the caller wait.
pub struct LiveSink {
    state: State,
    thread: Option<JoinHandle<()>>,
    volume: Volume,
    device: String,
}

impl LiveSink {
    /// Open the `default` ALSA device, or the one `PEBBLE_ALSA_DEVICE` names (`hw:1,0`, `pulse`, ...).
    /// `volume` is a percentage (0 to 100) that can be changed while it plays.
    pub fn open(volume: Volume) -> Result<LiveSink, String> {
        let device = std::env::var("PEBBLE_ALSA_DEVICE").ok().filter(|d| !d.is_empty());
        Self::open_device(device.as_deref().unwrap_or("default"), volume)
    }

    pub fn open_device(device: &str, volume: Volume) -> Result<LiveSink, String> {
        let lib = Lib::load()?;
        let mut pcm = Pcm::open(lib, device)?;
        let state: State = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let st = state.clone();
        let thread = std::thread::Builder::new()
            .name("pebble-sound".into())
            .spawn(move || {
                let (lock, cv) = &*st;
                let mut chunk = Vec::with_capacity(PERIOD);
                loop {
                    {
                        let mut g = lock.lock().unwrap();
                        while g.queue.is_empty() && !g.closed {
                            g = cv.wait(g).unwrap();
                        }
                        if g.queue.is_empty() {
                            return; // closed, and everything has been played
                        }
                        chunk.clear();
                        let n = g.queue.len().min(PERIOD);
                        chunk.extend(g.queue.drain(..n));
                    }
                    match pcm.play(&chunk) {
                        Ok(x) if x > 0 => lock.lock().unwrap().xruns += x,
                        Ok(_) => {}
                        Err(e) => {
                            let mut g = lock.lock().unwrap();
                            g.failed = Some(e);
                            g.queue.clear();
                            return;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(LiveSink { state, thread: Some(thread), volume, device: device.to_string() })
    }

    /// Times the sound card ran out of samples (a click or a gap), and times samples were dropped
    /// because it fell behind.
    pub fn counts(&self) -> (u64, u64) {
        let g = self.state.0.lock().unwrap();
        (g.xruns, g.dropped)
    }

    fn close(&mut self) {
        {
            let mut g = self.state.0.lock().unwrap();
            g.closed = true;
            self.state.1.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl AudioSink for LiveSink {
    fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        let gain = self.volume.load(Ordering::Relaxed).min(100) as i32;
        let mut g = self.state.0.lock().unwrap();
        if let Some(e) = &g.failed {
            return Err(io::Error::other(e.clone()));
        }
        if gain == 100 {
            g.queue.extend(samples.iter().copied());
        } else {
            g.queue.extend(samples.iter().map(|&s| (s as i32 * gain / 100) as i16));
        }
        if g.queue.len() > QUEUE_MAX {
            let extra = g.queue.len() - QUEUE_MAX;
            g.queue.drain(..extra);
            g.dropped += 1;
        }
        self.state.1.notify_one();
        Ok(())
    }

    fn lead_ms(&self) -> Option<u32> {
        Some(LEAD_MS)
    }

    fn describe(&self) -> String {
        format!("ALSA {}", self.device)
    }

    fn glitches(&self) -> u64 {
        let (xruns, dropped) = self.counts();
        xruns + dropped
    }

    fn finish(&mut self) -> io::Result<()> {
        self.close();
        match &self.state.0.lock().unwrap().failed {
            Some(e) => Err(io::Error::other(e.clone())),
            None => Ok(()),
        }
    }
}

impl Drop for LiveSink {
    fn drop(&mut self) {
        self.close();
    }
}
