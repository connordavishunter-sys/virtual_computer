//! The sound device: four channels, each a ring of notes, mixed to mono 16-bit samples at 44.1 kHz.
//!
//! The guest queues notes through `AUDIO_CMD` (see `isa.rs` and the README). Everything else is
//! here: the rings, the four voices that turn notes into samples, the clock that decides how many
//! samples have been played by now, and the sinks that receive them (a WAV file, a pipe to the
//! host's audio player, or a buffer in a test).
//!
//! The device has no thread of its own. The CPU calls [`Audio::sync`] now and then (every 1024
//! steps, while it sleeps in `wfi`, and before each command), and `sync` plays whatever time has
//! passed on the device's [`Clock`]. Playing a sample means taking the next note from a ring when
//! the last one ends, which is how the guest sees free space grow.

use crate::platform::{
    AUDIO_CHANNELS, AUDIO_FREQ_MASK, AUDIO_RING_NOTES, AUDIO_SAMPLE_RATE, AUDIO_SQUARE, AUDIO_SAW,
    AUDIO_TRIANGLE, PCM_CAPACITY,
};
use std::collections::VecDeque;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::AtomicU8;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHANNELS: usize = AUDIO_CHANNELS as usize;
const RING: usize = AUDIO_RING_NOTES as usize;
const RATE: u64 = AUDIO_SAMPLE_RATE;

/// Samples rendered per chunk.
const CHUNK: usize = 2048;
/// How far ahead of the clock real-time playback runs when no sink asks for something else (60 ms).
/// It is the margin that keeps a player from starving, and it is also the delay between a note
/// being queued and the first of it being heard, so a sink with its own buffer can ask for less.
const DEFAULT_LEAD_MS: u32 = 60;
/// If the wall clock has run this far ahead of playback (the host was suspended, or sat in the
/// debugger), the machine was not running: carry on from here instead of racing to catch up.
const MAX_CATCH_UP: u64 = RATE / 4;

/// How loud the live output is, as a percentage (0 to 100). Shared, so an interface can change it
/// while the sound plays. It does not touch what goes to a WAV file.
pub type Volume = Arc<AtomicU8>;

/// A volume at full.
pub fn full_volume() -> Volume {
    Arc::new(AtomicU8::new(100))
}

/// What decides how much has been played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// The host's clock: 44100 samples per real second. What `pebble run --audio` uses.
    Wall,
    /// The machine's own clock: one sample for every `n` steps (instructions) the CPU has taken.
    /// Deterministic, so a run is repeatable and independent of the host's speed.
    Steps(u64),
}

/// A place the mixed samples go.
pub trait AudioSink {
    /// Mono samples at 44.1 kHz.
    fn write(&mut self, samples: &[i16]) -> io::Result<()>;
    /// How far ahead of the wall clock this sink wants to be fed, in milliseconds (the smallest
    /// wish among the sinks wins). `None` takes the default.
    fn lead_ms(&self) -> Option<u32> {
        None
    }
    /// What this sink is, for the interface ("wav out.wav", "ALSA default").
    fn describe(&self) -> String {
        String::new()
    }
    /// Times this sink could not keep up (a gap in the sound, or samples thrown away).
    fn glitches(&self) -> u64 {
        0
    }
    /// No more samples are coming: finish the file, or wait for the player.
    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Four rings of notes and the voices that play them.
pub struct Audio {
    rings: [Ring; CHANNELS],
    voices: [Voice; CHANNELS],
    sinks: Vec<Box<dyn AudioSink>>,
    errors: Vec<String>,
    clock: Clock,
    /// Samples of machine time played so far (including the ones the sinks never saw).
    elapsed: u64,
    /// Set by the first note ever queued: until then the sinks get nothing, not even silence.
    started: bool,
    wall_origin: Instant,
    /// Wall time zero corresponds to this many samples of machine time (it moves when the host stalls).
    wall_base: i64,
    scratch: Vec<i16>,
    /// Real-time playback runs this many samples ahead of the wall clock.
    lead: u64,
    /// Samples the guest streamed in (see `PCM_CMD`), waiting to be played.
    pcm: VecDeque<i16>,
    /// The stream has had data and has not yet run dry.
    pcm_playing: bool,
    /// Times the stream ran dry while playing.
    pcm_underruns: u64,
}

impl Default for Audio {
    fn default() -> Audio {
        Audio::new()
    }
}

impl Audio {
    /// A device with no sinks, on the wall clock.
    pub fn new() -> Audio {
        Audio {
            rings: std::array::from_fn(|_| Ring::new()),
            voices: std::array::from_fn(|_| Voice::new()),
            sinks: Vec::new(),
            errors: Vec::new(),
            clock: Clock::Wall,
            elapsed: 0,
            started: false,
            wall_origin: Instant::now(),
            wall_base: 0,
            scratch: vec![0; CHUNK],
            lead: RATE * DEFAULT_LEAD_MS as u64 / 1000,
            pcm: VecDeque::new(),
            pcm_playing: false,
            pcm_underruns: 0,
        }
    }

    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
        self.wall_origin = Instant::now();
        self.wall_base = self.elapsed as i64;
    }

    pub fn clock(&self) -> Clock {
        self.clock
    }

    pub fn add_sink(&mut self, sink: Box<dyn AudioSink>) {
        self.sinks.push(sink);
        self.set_lead();
    }

    /// The lead is the smallest one any sink asks for.
    fn set_lead(&mut self) {
        let ms = self.sinks.iter().filter_map(|s| s.lead_ms()).min().unwrap_or(DEFAULT_LEAD_MS);
        self.lead = RATE * ms as u64 / 1000;
    }

    /// Descriptions of the sinks that are still attached.
    pub fn outputs(&self) -> Vec<String> {
        self.sinks.iter().map(|s| s.describe()).filter(|d| !d.is_empty()).collect()
    }

    /// Gaps and dropped samples the sinks have had so far.
    pub fn glitches(&self) -> u64 {
        self.sinks.iter().map(|s| s.glitches()).sum()
    }

    /// Milliseconds of sound between the clock and what the sinks have been given.
    pub fn lead_ms(&self) -> u64 {
        (self.lead * 1000 + RATE / 2) / RATE
    }

    /// Problems the sinks had (a player that quit, a full disk). A sink that fails is dropped.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Free note slots in channel `ch`'s ring.
    pub fn free(&self, ch: usize) -> usize {
        RING - self.rings[ch].len
    }

    /// Notes waiting in channel `ch`'s ring (not counting the one sounding).
    pub fn queued(&self, ch: usize) -> usize {
        self.rings[ch].len
    }

    /// Bit `c` is set while channel `c` is sounding or has notes queued; bit 4 while streamed
    /// samples are waiting to be played.
    pub fn busy_mask(&self) -> u64 {
        let notes = (0..CHANNELS).filter(|&c| self.channel_busy(c)).fold(0, |m, c| m | 1 << c);
        notes | (!self.pcm.is_empty() as u64) << CHANNELS
    }

    fn channel_busy(&self, c: usize) -> bool {
        self.rings[c].len > 0 || self.voices[c].remaining > 0
    }

    fn idle(&self) -> bool {
        self.busy_mask() == 0
    }

    /// Append notes (see [`note`]) to channel `ch`'s ring. The caller has checked there is room.
    pub fn queue(&mut self, ch: usize, notes: impl IntoIterator<Item = u32>) {
        for n in notes {
            assert!(self.rings[ch].len < RING, "ring overflow");
            self.rings[ch].push(n);
        }
        self.started = true;
    }

    /// Free room in the stream, in samples.
    pub fn pcm_free(&self) -> usize {
        PCM_CAPACITY as usize - self.pcm.len()
    }

    /// Streamed samples waiting to be played.
    pub fn pcm_queued(&self) -> usize {
        self.pcm.len()
    }

    /// How many times the stream ran dry while it was playing.
    pub fn pcm_underruns(&self) -> u64 {
        self.pcm_underruns
    }

    /// Append streamed samples (16-bit little-endian, mono, 44.1 kHz) and return how many fit.
    pub fn pcm_push(&mut self, bytes: &[u8]) -> usize {
        let n = (bytes.len() / 2).min(self.pcm_free());
        self.pcm.extend(bytes.as_chunks::<2>().0.iter().take(n).map(|b| i16::from_le_bytes(*b)));
        if n > 0 {
            self.pcm_playing = true;
            self.started = true;
        }
        n
    }

    /// Drop the streamed samples that have not been played.
    pub fn pcm_flush(&mut self) {
        self.pcm.clear();
        self.pcm_playing = false;
    }

    /// How long until the stream holds `water` samples or fewer (zero if it already does).
    pub fn until_pcm_at_most(&self, water: usize) -> Duration {
        let frames = self.pcm.len().saturating_sub(water) as u64;
        Duration::from_micros(frames * 1_000_000 / RATE)
    }

    /// Whether time passes by itself (the wall clock) rather than with the instruction count.
    pub fn is_wall_clock(&self) -> bool {
        self.clock == Clock::Wall
    }

    /// Back to power-on: silence, empty rings, empty stream, counters at zero.
    pub fn reset(&mut self) {
        self.stop();
        self.pcm_flush();
        self.pcm_underruns = 0;
    }

    /// Silence the notes now and empty the rings. (The stream is separate: see `pcm_flush`.)
    pub fn stop(&mut self) {
        for r in &mut self.rings {
            r.len = 0;
            r.head = 0;
        }
        for v in &mut self.voices {
            v.remaining = 0;
        }
    }

    /// Mix the next `frames` samples, ignoring the clock and the sinks.
    pub fn render(&mut self, frames: usize) -> Vec<i16> {
        let mut out = vec![0i16; frames];
        self.render_into(&mut out);
        out
    }

    /// Mix `out.len()` samples. Returns how many of them are needed to hear everything: the
    /// samples after that are all silence because every channel had finished.
    fn render_into(&mut self, out: &mut [i16]) -> usize {
        let mut used = 0;
        for (i, s) in out.iter_mut().enumerate() {
            if !self.idle() {
                used = i + 1;
            }
            let mut sum = 0i32;
            for c in 0..CHANNELS {
                sum += self.voices[c].sample(&mut self.rings[c]);
            }
            // each channel at 3/16 of full scale (-14 dB), so four at their peaks cannot clip
            let notes = (sum * 3) >> 4;
            // the stream is added at full scale; the sum is clipped, like any mixer
            *s = (notes + self.next_pcm()).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        used
    }

    /// The next streamed sample, or silence (counting an underrun if the stream was playing).
    fn next_pcm(&mut self) -> i32 {
        match self.pcm.pop_front() {
            Some(v) => v as i32,
            None => {
                if std::mem::replace(&mut self.pcm_playing, false) {
                    self.pcm_underruns += 1;
                }
                0
            }
        }
    }

    /// Play whatever time has passed. `steps` is the CPU's step count (for [`Clock::Steps`]).
    pub fn sync(&mut self, steps: u64) {
        // nothing sounding and nobody listening yet: the time just goes by
        let listening = self.started && !self.sinks.is_empty();
        if self.idle() && !listening {
            self.elapsed = self.elapsed.max(self.target(steps));
            return;
        }
        let target = self.target(steps);
        if target > self.elapsed {
            self.advance(target - self.elapsed);
        }
    }

    /// The machine time, in samples, that ought to have been played by now.
    fn target(&mut self, steps: u64) -> u64 {
        match self.clock {
            Clock::Steps(n) => steps / n.max(1),
            Clock::Wall => {
                let nanos = self.wall_origin.elapsed().as_nanos();
                let real = (nanos * RATE as u128 / 1_000_000_000) as i64;
                // with nobody listening there is nothing to keep fed, so no head start
                let lead = if self.sinks.is_empty() { 0 } else { self.lead as i64 };
                let mut target = self.wall_base + real + lead;
                let behind = target - self.elapsed as i64;
                if behind > lead + MAX_CATCH_UP as i64 {
                    // the host stalled: the machine did not run, so its time did not pass
                    self.wall_base -= behind - lead;
                    target = self.elapsed as i64 + lead;
                }
                target.max(0) as u64
            }
        }
    }

    /// Play `frames` samples of machine time, sending them to the sinks if anyone is listening.
    fn advance(&mut self, mut frames: u64) {
        let listening = self.started && !self.sinks.is_empty();
        while frames > 0 {
            if self.idle() && !listening {
                self.elapsed += frames;
                return;
            }
            let n = frames.min(CHUNK as u64) as usize;
            let mut buf = std::mem::take(&mut self.scratch);
            buf.resize(CHUNK, 0);
            self.render_into(&mut buf[..n]);
            self.send(&buf[..n]);
            self.scratch = buf;
            self.elapsed += n as u64;
            frames -= n as u64;
        }
    }

    fn send(&mut self, samples: &[i16]) {
        let mut i = 0;
        while i < self.sinks.len() {
            match self.sinks[i].write(samples) {
                Ok(()) => i += 1,
                Err(e) => {
                    self.errors.push(format!("audio output stopped: {e}"));
                    self.sinks.remove(i);
                }
            }
        }
    }

    /// Play everything still queued as fast as the sinks take it (without waiting for the clock).
    pub fn drain(&mut self) {
        if self.sinks.is_empty() {
            return; // nobody to play it to
        }
        while !self.idle() {
            let mut buf = std::mem::take(&mut self.scratch);
            buf.resize(CHUNK, 0);
            let used = self.render_into(&mut buf);
            self.send(&buf[..used]);
            self.scratch = buf;
            self.elapsed += used as u64;
        }
    }

    /// Drain, then tell the sinks they are done (a WAV file gets its header, a player is waited
    /// for). Returns any problems the sinks reported.
    pub fn finish(&mut self) -> Vec<String> {
        self.drain();
        for mut s in std::mem::take(&mut self.sinks) {
            if let Err(e) = s.finish() {
                self.errors.push(format!("audio output: {e}"));
            }
        }
        self.take_errors()
    }
}

/// Build a note word: `tone` is the 16-bit tone (frequency, plus an instrument bit pattern such as
/// `AUDIO_SQUARE`), `samples` the duration.
pub fn note(tone: u16, samples: u16) -> u32 {
    tone as u32 | (samples as u32) << 16
}

/// A tone word from a frequency in Hz (0..=4095) and an instrument (`AUDIO_TRIANGLE`, `AUDIO_SQUARE`, ...).
pub fn tone(hz: u16, instrument: u64) -> u16 {
    (hz & AUDIO_FREQ_MASK as u16) | instrument as u16
}

// ---------------------------------------------------------------- rings and voices

struct Ring {
    notes: Box<[u32; RING]>,
    head: usize,
    len: usize,
}

impl Ring {
    fn new() -> Ring {
        Ring { notes: Box::new([0; RING]), head: 0, len: 0 }
    }

    fn push(&mut self, n: u32) {
        let at = (self.head + self.len) % RING;
        self.notes[at] = n;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let n = self.notes[self.head];
        self.head = (self.head + 1) % RING;
        self.len -= 1;
        Some(n)
    }
}

/// One channel's oscillator. The phase carries over from note to note, so a held tone queued as
/// several notes is seamless.
struct Voice {
    /// Samples left in the current note.
    remaining: u32,
    freq: u32,
    wave: u64,
    phase: u32,
    /// The noise instrument's shift register.
    lfsr: u16,
}

impl Voice {
    fn new() -> Voice {
        Voice { remaining: 0, freq: 0, wave: AUDIO_TRIANGLE, phase: 0, lfsr: 0xACE1 }
    }

    /// The next sample, from -32768 to 32767, taking the next note from `ring` if this one is over.
    fn sample(&mut self, ring: &mut Ring) -> i32 {
        while self.remaining == 0 {
            let Some(n) = ring.pop() else { return 0 };
            let tone = n & 0xffff;
            self.remaining = n >> 16;
            self.freq = tone & AUDIO_FREQ_MASK as u32;
            self.wave = (tone & 0xc000) as u64;
        }
        self.remaining -= 1;
        if self.freq == 0 {
            return 0; // a rest
        }
        let p = self.phase;
        let (next, wrapped) = p.overflowing_add(((self.freq as u64) << 32).wrapping_div(RATE) as u32);
        self.phase = next;
        match self.wave {
            AUDIO_TRIANGLE => {
                let t = if p < 0x8000_0000 { p >> 15 } else { !p >> 15 };
                t as i32 - 32768
            }
            AUDIO_SQUARE => {
                if p < 0x8000_0000 {
                    32767
                } else {
                    -32767
                }
            }
            AUDIO_SAW => (p >> 16) as i32 - 32768,
            _ => {
                // noise: a 16-bit shift register stepped `freq` times a second
                let out = if self.lfsr & 1 != 0 { 32767 } else { -32767 };
                if wrapped {
                    self.lfsr = (self.lfsr >> 1) ^ (0u16.wrapping_sub(self.lfsr & 1) & 0xB400);
                }
                out
            }
        }
    }
}

// ---------------------------------------------------------------- sinks

/// Collects samples in memory (shared, so a test can look at them while the CPU owns the sink).
pub struct VecSink(pub std::rc::Rc<std::cell::RefCell<Vec<i16>>>);

impl AudioSink for VecSink {
    fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        self.0.borrow_mut().extend_from_slice(samples);
        Ok(())
    }
}

/// A 16-bit mono PCM WAV file. The header's sizes are filled in by `finish` (or when it is dropped).
pub struct WavSink<W: Write + Seek> {
    w: W,
    bytes: u64,
    done: bool,
}

impl WavSink<BufWriter<std::fs::File>> {
    pub fn create(path: &str) -> io::Result<Self> {
        WavSink::new(BufWriter::new(std::fs::File::create(path)?))
    }
}

impl<W: Write + Seek> WavSink<W> {
    pub fn new(mut w: W) -> io::Result<Self> {
        w.write_all(&wav_header(0))?;
        Ok(WavSink { w, bytes: 0, done: false })
    }

    fn close(&mut self) -> io::Result<()> {
        if std::mem::replace(&mut self.done, true) {
            return Ok(());
        }
        self.w.seek(SeekFrom::Start(0))?;
        self.w.write_all(&wav_header(self.bytes.min(u32::MAX as u64 - 36) as u32))?;
        self.w.seek(SeekFrom::End(0))?;
        self.w.flush()
    }
}

impl<W: Write + Seek> AudioSink for WavSink<W> {
    fn describe(&self) -> String {
        "WAV file".to_string()
    }

    fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        self.w.write_all(&bytes)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.close()
    }
}

impl<W: Write + Seek> Drop for WavSink<W> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// The 44-byte header of a mono 16-bit 44.1 kHz WAV file with `data` bytes of samples.
pub fn wav_header(data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&(RATE as u32).to_le_bytes());
    h[28..32].copy_from_slice(&(RATE as u32 * 2).to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes()); // bytes per frame
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// Pipes raw samples (16-bit little-endian, mono, 44100 Hz) into another program's stdin.
pub struct PipeSink {
    program: String,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl PipeSink {
    pub fn spawn(program: &str, args: &[&str]) -> io::Result<PipeSink> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        Ok(PipeSink { program: program.to_string(), child, stdin })
    }

    /// Start whichever of the usual Linux players is installed.
    pub fn player() -> Result<PipeSink, String> {
        const PLAYERS: &[(&str, &[&str])] = &[
            ("paplay", &["--raw", "--rate=44100", "--channels=1", "--format=s16le"]),
            ("pw-cat", &["--playback", "--rate", "44100", "--channels", "1", "--format", "s16", "-"]),
            ("aplay", &["-q", "-t", "raw", "-f", "S16_LE", "-r", "44100", "-c", "1"]),
            ("ffplay", &["-nodisp", "-autoexit", "-loglevel", "quiet", "-f", "s16le", "-ar", "44100", "-ac", "1", "-i", "-"]),
        ];
        for (program, args) in PLAYERS {
            match PipeSink::spawn(program, args) {
                Ok(p) => return Ok(p),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{program}: {e}")),
            }
        }
        Err("--audio needs a player: install one of paplay, pw-cat, aplay or ffplay (or use --wav FILE)".to_string())
    }

    fn close(&mut self) -> io::Result<()> {
        drop(self.stdin.take()); // end of input: the player plays what it has and exits
        self.child.wait().map(|_| ())
    }
}

impl AudioSink for PipeSink {
    fn describe(&self) -> String {
        format!("{} (player)", self.program)
    }

    fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the player has finished"));
        };
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        stdin.write_all(&bytes)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.close()
    }
}

impl Drop for PipeSink {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Where the command line wants sound to go.
#[derive(Clone, Debug)]
pub struct AudioOpts {
    /// `--audio`: play through the host's sound system.
    pub play: bool,
    /// `--wav FILE`: also (or instead) write a WAV file.
    pub wav: Option<String>,
    /// How loud the live output is. Cloning the options shares it.
    pub volume: Volume,
}

impl Default for AudioOpts {
    fn default() -> AudioOpts {
        AudioOpts { play: false, wav: None, volume: full_volume() }
    }
}

impl AudioOpts {
    /// Open the sinks these options ask for.
    pub fn sinks(&self) -> Result<Vec<Box<dyn AudioSink>>, String> {
        let mut v: Vec<Box<dyn AudioSink>> = Vec::new();
        if let Some(path) = &self.wav {
            v.push(Box::new(WavSink::create(path).map_err(|e| format!("{path}: {e}"))?));
        }
        if self.play {
            v.push(self.live()?);
        }
        Ok(v)
    }

    /// The live output: ALSA directly, which has the least delay, else whichever player program
    /// is installed. `PEBBLE_AUDIO=alsa` or `=player` insists on one of them.
    fn live(&self) -> Result<Box<dyn AudioSink>, String> {
        let want = std::env::var("PEBBLE_AUDIO").unwrap_or_default();
        let alsa = want != "player";
        let player = want != "alsa";
        let mut why = String::new();
        if alsa {
            match crate::alsa::LiveSink::open(self.volume.clone()) {
                Ok(s) => return Ok(Box::new(s)),
                Err(e) => why = e,
            }
        }
        if player {
            match PipeSink::player() {
                Ok(p) => return Ok(Box::new(VolumeSink { inner: p, volume: self.volume.clone() })),
                Err(e) if why.is_empty() => return Err(e),
                Err(e) => return Err(format!("{why}; {e}")),
            }
        }
        Err(why)
    }
}

/// Scales what goes to another sink by a volume that can change.
struct VolumeSink<S: AudioSink> {
    inner: S,
    volume: Volume,
}

impl<S: AudioSink> AudioSink for VolumeSink<S> {
    fn write(&mut self, samples: &[i16]) -> io::Result<()> {
        let gain = self.volume.load(std::sync::atomic::Ordering::Relaxed).min(100) as i32;
        if gain == 100 {
            return self.inner.write(samples);
        }
        let scaled: Vec<i16> = samples.iter().map(|&s| (s as i32 * gain / 100) as i16).collect();
        self.inner.write(&scaled)
    }

    fn lead_ms(&self) -> Option<u32> {
        self.inner.lead_ms()
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }

    fn glitches(&self) -> u64 {
        self.inner.glitches()
    }

    fn finish(&mut self) -> io::Result<()> {
        self.inner.finish()
    }
}
