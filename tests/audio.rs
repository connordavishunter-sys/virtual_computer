//! The sound device's synthesizer and sinks. (The command block is tested in tests/devices.rs.)

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use pebble::audio::{note, tone, Audio, AudioSink, PipeSink, VecSink, WavSink};
use pebble::platform::*;

/// One channel at full scale, after the mixer's gain.
const POS: i16 = ((32767 * 3) >> 4) as i16;
const NEG: i16 = ((-32767 * 3) >> 4) as i16;

fn sq(hz: u16, samples: u16) -> u32 {
    note(tone(hz, AUDIO_SQUARE), samples)
}

fn play(a: &mut Audio, ch: usize, notes: &[u32]) -> Vec<i16> {
    a.queue(ch, notes.iter().copied());
    let mut out = Vec::new();
    while a.busy_mask() != 0 {
        out.extend(a.render(64));
    }
    out
}

fn transitions(s: &[i16]) -> usize {
    s.windows(2).filter(|w| w[0] != w[1]).count()
}

// ---------------------------------------------------------------- the synthesizer

#[test]
fn a_square_wave_has_the_pitch_and_length_it_was_given() {
    let mut a = Audio::new();
    let out = play(&mut a, 0, &[sq(441, 4410)]);
    assert!(out.len() >= 4410 && out[4410..].iter().all(|&s| s == 0));
    let out = &out[..4410];
    assert!(out.iter().all(|&s| s == POS || s == NEG), "only two levels");
    let falling = out.windows(2).filter(|w| w[0] == POS && w[1] == NEG).count();
    assert!((44..=45).contains(&falling), "441 Hz for 0.1 s is 44 cycles, got {falling}");
    // half the time up, half down
    let up = out.iter().filter(|&&s| s == POS).count();
    assert!((2200..=2210).contains(&up), "{up}");
}

#[test]
fn the_pitch_is_the_low_twelve_bits_and_the_instrument_the_top_two() {
    // bits 12 and 13 are reserved and ignored
    let mut a = Audio::new();
    let plain = play(&mut a, 0, &[sq(441, 500)]);
    let mut b = Audio::new();
    let reserved = play(&mut b, 0, &[note(tone(441, AUDIO_SQUARE) | 0x3000, 500)]);
    assert_eq!(plain, reserved);
    // the highest frequency, 4095 Hz, is still a clean square wave
    let mut c = Audio::new();
    let high = play(&mut c, 0, &[sq(4095, 441)]);
    assert!(high[..441].iter().all(|&s| s == POS || s == NEG));
    let edges = transitions(&high[..441]);
    assert!((75..=85).contains(&edges), "4095 Hz is about 41 cycles in 441 samples, got {edges} edges");
}

#[test]
fn a_triangle_wave_rises_then_falls() {
    let mut a = Audio::new();
    let s = play(&mut a, 0, &[note(tone(441, AUDIO_TRIANGLE), 300)]);
    assert_eq!(s[0], -6144, "starts at the bottom");
    assert!((0..50).all(|i| s[i] <= s[i + 1]), "rising for the first half cycle");
    assert!((51..99).all(|i| s[i] >= s[i + 1]), "falling for the second");
    assert!(s[50] >= 6140, "peak {}", s[50]);
    assert!(s[..300].iter().all(|&v| (-6144..=POS).contains(&v)));
    // it is smooth: neighbouring samples are never far apart
    assert!(s[..300].windows(2).all(|w| (w[1] - w[0]).abs() < 300));
}

#[test]
fn a_sawtooth_ramps_up_and_snaps_back() {
    let mut a = Audio::new();
    let s = play(&mut a, 0, &[note(tone(441, AUDIO_SAW), 300)]);
    assert_eq!(s[0], -6144);
    assert!((0..100).all(|i| s[i] < s[i + 1]), "one long ramp");
    assert!(s[100] > 6000 && s[101] < -6000, "then the drop: {} -> {}", s[100], s[101]);
}

#[test]
fn noise_is_repeatable_and_its_frequency_sets_how_fast_it_changes() {
    let mut a = Audio::new();
    let hiss = play(&mut a, 0, &[note(tone(4000, AUDIO_NOISE), 4000)]);
    let mut b = Audio::new();
    let again = play(&mut b, 0, &[note(tone(4000, AUDIO_NOISE), 4000)]);
    assert_eq!(hiss, again, "the same notes always make the same noise");
    let mut c = Audio::new();
    let rumble = play(&mut c, 0, &[note(tone(100, AUDIO_NOISE), 4000)]);
    assert!(hiss[..4000].iter().all(|&s| s == POS || s == NEG));
    assert!(transitions(&hiss[..4000]) > 3 * transitions(&rumble[..4000]), "{} vs {}", transitions(&hiss), transitions(&rumble));
    assert!(transitions(&rumble[..4000]) > 1, "even the low one is not constant");
    // it is not just the square wave
    let mut d = Audio::new();
    let square = play(&mut d, 0, &[sq(4000, 4000)]);
    assert_ne!(hiss, square);
}

#[test]
fn a_frequency_of_zero_is_a_rest_and_durations_are_exact() {
    let mut a = Audio::new();
    let s = play(&mut a, 0, &[sq(1000, 10), sq(0, 5), sq(1000, 10), note(tone(0, AUDIO_NOISE), 7)]);
    assert!(s[..10].iter().all(|&v| v != 0));
    assert!(s[10..15].iter().all(|&v| v == 0));
    assert!(s[15..25].iter().all(|&v| v != 0));
    assert!(s[25..32].iter().all(|&v| v == 0), "a rest on any instrument is silent");
}

#[test]
fn a_note_of_zero_length_is_skipped() {
    let mut a = Audio::new();
    let with = play(&mut a, 0, &[sq(1000, 10), sq(2000, 0), sq(3000, 0), sq(1000, 10)]);
    let mut b = Audio::new();
    let without = play(&mut b, 0, &[sq(1000, 10), sq(1000, 10)]);
    assert_eq!(&with[..20], &without[..20]);
}

#[test]
fn a_held_tone_split_across_notes_is_seamless() {
    let mut a = Audio::new();
    let whole = play(&mut a, 0, &[sq(441, 3000)]);
    let mut b = Audio::new();
    let parts = play(&mut b, 0, &[sq(441, 1000), sq(441, 1000), sq(441, 1000)]);
    assert_eq!(&whole[..3000], &parts[..3000], "the phase carries over from note to note");
}

#[test]
fn channels_play_together_and_are_summed() {
    let mut one = Audio::new();
    let alone = play(&mut one, 0, &[sq(441, 1000)]);
    let mut two = Audio::new();
    two.queue(0, [sq(441, 1000)]);
    two.queue(1, [sq(441, 1000)]);
    two.queue(2, [sq(0, 1000)]);
    let both: Vec<i16> = two.render(1000);
    assert_eq!(&alone[..1000].iter().map(|&s| if s > 0 { 1 } else { -1 }).collect::<Vec<i32>>(),
               &both.iter().map(|&s| if s > 0 { 1 } else { -1 }).collect::<Vec<i32>>());
    assert!(both.iter().all(|&s| s == 12287 || s == -12288), "two channels at full scale, summed");
    // different pitches on different channels really are different sounds
    let mut m = Audio::new();
    m.queue(0, [sq(441, 2000)]);
    m.queue(3, [note(tone(220, AUDIO_TRIANGLE), 2000)]);
    let mixed = m.render(2000);
    assert!(mixed.iter().any(|&s| s != POS && s != NEG && s != 0));
}

#[test]
fn four_loud_channels_cannot_clip() {
    let mut a = Audio::new();
    for ch in 0..4 {
        a.queue(ch, [sq(441, 5000)]);
    }
    let s = a.render(5000);
    assert!(s.iter().all(|&v| v == 24575 || v == -24576), "{:?}", &s[..4]);
}

#[test]
fn the_rings_hold_2048_notes_and_report_free_space_and_busy_channels() {
    let mut a = Audio::new();
    assert_eq!((a.free(0), a.free(3), a.busy_mask()), (2048, 2048, 0));
    a.queue(1, vec![sq(500, 10); 100]);
    assert_eq!((a.free(1), a.queued(1), a.free(0)), (1948, 100, 2048));
    assert_eq!(a.busy_mask(), 0b0010);
    a.queue(3, vec![sq(500, 10); 2048]);
    assert_eq!((a.free(3), a.busy_mask()), (0, 0b1010));
    a.render(1);
    assert_eq!(a.free(3), 1, "the first note is now sounding, so it has left the ring");
    assert_eq!(a.busy_mask(), 0b1010, "and the channel is still busy");
    a.render(5000);
    assert_eq!(a.busy_mask(), 0b1000, "channel 1's 1000 samples are over; channel 3 has 20480");
    a.stop();
    assert_eq!((a.busy_mask(), a.free(3)), (0, 2048));
    assert!(a.render(100).iter().all(|&s| s == 0));
}

#[test]
fn a_ring_wraps_round_without_losing_or_reordering_notes() {
    // note i lasts 1 + (7 i mod 13) samples; odd notes are rests, even ones sound. Feed 5000 of
    // them through a 2048-slot ring, topping it up as it drains.
    let n = 5000usize;
    let dur = |i: usize| (1 + (i * 7) % 13) as u16;
    let notes: Vec<u32> = (0..n).map(|i| if i % 2 == 0 { sq(1000, dur(i)) } else { sq(0, dur(i)) }).collect();
    let mut a = Audio::new();
    let (mut sent, mut out) = (0, Vec::new());
    while sent < n || a.busy_mask() != 0 {
        let room = a.free(0).min(n - sent);
        a.queue(0, notes[sent..sent + room].iter().copied());
        sent += room;
        out.extend(a.render(777));
    }
    let mut expect = Vec::new();
    for i in 0..n {
        expect.extend(std::iter::repeat_n(i % 2 == 0, dur(i) as usize));
    }
    assert!(out.len() >= expect.len());
    for (t, &sounding) in expect.iter().enumerate() {
        assert_eq!(out[t] != 0, sounding, "sample {t}");
    }
    assert!(out[expect.len()..].iter().all(|&s| s == 0));
}

// ---------------------------------------------------------------- sinks

/// A cursor a test can read after the sink that owns it is done.
#[derive(Clone, Default)]
struct SharedCursor(Rc<RefCell<Cursor<Vec<u8>>>>);

impl Write for SharedCursor {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Seek for SharedCursor {
    fn seek(&mut self, p: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.borrow_mut().seek(p)
    }
}

#[test]
fn a_wav_sink_writes_the_header_then_the_samples_little_endian() {
    let cur = SharedCursor::default();
    let mut sink = WavSink::new(cur.clone()).unwrap();
    sink.write(&[1, -2, 300]).unwrap();
    sink.write(&[i16::MIN]).unwrap();
    sink.finish().unwrap();
    let b = cur.0.borrow().get_ref().clone();
    assert_eq!(b.len(), 44 + 8);
    assert_eq!(&b[..44], &pebble::audio::wav_header(8)[..]);
    assert_eq!(&b[44..], &[1, 0, 0xfe, 0xff, 0x2c, 0x01, 0x00, 0x80]);
}

#[test]
fn wav_bytes() {
    let h = pebble::audio::wav_header(1000);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 1036);
    assert_eq!(&h[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes(h[20..22].try_into().unwrap()), 1, "PCM");
    assert_eq!(u16::from_le_bytes(h[22..24].try_into().unwrap()), 1, "mono");
    assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 44100);
    assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 88200);
    assert_eq!(u16::from_le_bytes(h[34..36].try_into().unwrap()), 16);
    assert_eq!(&h[36..40], b"data");
    assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 1000);
}

/// A file in the scratch area that is removed when the test ends.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(name: &str) -> TempFile {
        TempFile(std::env::temp_dir().join(format!("pebble-audio-{}-{name}", std::process::id())))
    }
    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn a_wav_sink_writes_a_file_with_its_sizes_filled_in() {
    let f = TempFile::new("sink.wav");
    {
        let mut a = Audio::new();
        a.add_sink(Box::new(WavSink::create(f.path()).unwrap()));
        a.queue(0, [sq(441, 1000)]);
        assert!(a.finish().is_empty());
    }
    let b = std::fs::read(f.path()).unwrap();
    assert_eq!(b.len(), 44 + 2000);
    assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()), 2000);
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 2036);
    let first = i16::from_le_bytes([b[44], b[45]]);
    assert_eq!(first, POS);
}

#[test]
fn a_pipe_sink_feeds_raw_samples_to_a_program() {
    let f = TempFile::new("pipe.raw");
    let script = format!("cat > '{}'", f.path());
    let mut sink = PipeSink::spawn("sh", &["-c", &script]).unwrap();
    sink.write(&[1, 2, -3]).unwrap();
    sink.finish().unwrap(); // waits for the program, so the file is complete
    assert_eq!(std::fs::read(f.path()).unwrap(), vec![1, 0, 2, 0, 0xfd, 0xff]);
    assert!(PipeSink::spawn("/nonexistent/player", &[]).is_err());
}

#[test]
fn a_sink_that_fails_is_dropped_and_reported() {
    struct Broken;
    impl AudioSink for Broken {
        fn write(&mut self, _: &[i16]) -> std::io::Result<()> {
            Err(std::io::Error::other("the speaker caught fire"))
        }
    }
    let good = Rc::new(RefCell::new(Vec::new()));
    let mut a = Audio::new();
    a.add_sink(Box::new(Broken));
    a.add_sink(Box::new(VecSink(good.clone())));
    a.queue(0, [sq(441, 500)]);
    let problems = a.finish();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("speaker caught fire"));
    assert_eq!(good.borrow().len(), 500, "the other sink got everything");
}

