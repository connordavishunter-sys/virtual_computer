//! The sound device: the synthesizer on its own, then through the guest's command block.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::asm::{assemble, assemble_file};
use vcomp::audio::{note, tone, Audio, AudioSink, Clock, PipeSink, VecSink, WavSink};
use vcomp::cpu::{Cpu, Fault};
use vcomp::isa::*;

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
    assert_eq!(&b[..44], &vcomp::audio::wav_header(8)[..]);
    assert_eq!(&b[44..], &[1, 0, 0xfe, 0xff, 0x2c, 0x01, 0x00, 0x80]);
}

#[test]
fn wav_bytes() {
    let h = vcomp::audio::wav_header(1000);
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
        TempFile(std::env::temp_dir().join(format!("vcomp-audio-{}-{name}", std::process::id())))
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

// ---------------------------------------------------------------- through the guest

#[derive(Clone, Default)]
struct Buf(Rc<RefCell<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Run {
    cpu: Cpu,
    result: Result<i32, Fault>,
    out: String,
    heard: Rc<RefCell<Vec<i16>>>,
    symbols: std::collections::BTreeMap<String, u64>,
}

impl Run {
    fn q(&self, addr: u64) -> u64 {
        u64::from_le_bytes(self.cpu.mem()[addr as usize..addr as usize + 8].try_into().unwrap())
    }
    /// A field of the command block `blk`.
    fn blk(&self, off: u64) -> u64 {
        self.q(self.symbols["blk"] + off)
    }
}

/// Assemble and run `src` with the sound device on the machine's own clock: one sample per `spp` steps.
fn run_audio(src: &str, spp: u64) -> Run {
    let a = assemble(src).unwrap_or_else(|e| panic!("assembly failed: {e}"));
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(out.clone()));
    let heard = Rc::new(RefCell::new(Vec::new()));
    cpu.attach_audio(Box::new(VecSink(heard.clone())));
    cpu.set_audio_clock(Clock::Steps(spp));
    cpu.load_image(&a.image).unwrap();
    let result = cpu.run(50_000_000);
    let out = String::from_utf8_lossy(&out.0.borrow()).to_string();
    Run { cpu, result, out, heard, symbols: a.symbols }
}

/// A program that fills the command block for `AUDIO_PLAY` with these counts and runs it. `sections`
/// are the notes of each channel (4-byte notes written as two halves); `tail` is more code.
fn play_program(sections: [&[(u16, u16)]; 4], op: u64, tail: &str) -> String {
    let counts: Vec<String> = sections
        .iter()
        .enumerate()
        .map(|(i, s)| format!("        li r1, {}\n        st64 [r6 + AUDIO_D_COUNT + {}], r1\n", s.len(), 8 * i))
        .collect();
    let mut src = format!(
        "        li r6, blk\n        li r1, {op}\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, song\n        st64 [r6 + AUDIO_D_ADDR], r1\n{}        st64 [r0 + AUDIO_CMD], r6\n        ld64 r7, [r6 + AUDIO_D_STATUS]\n{tail}\n        halt\n        .data\nblk:    .space 96\n",
        counts.concat()
    );
    for (i, s) in sections.iter().enumerate() {
        src.push_str(&format!("        .align 8192\n{}:\n", if i == 0 { "song".to_string() } else { format!("sec{i}") }));
        for (t, d) in s.iter() {
            src.push_str(&format!("        .half {t}\n        .half {d}\n"));
        }
        if s.is_empty() {
            src.push_str("        .half 0\n        .half 0\n"); // an empty section still has to take up its 8 KiB
        }
    }
    src
}

const SQ441: u16 = 441 + AUDIO_SQUARE as u16;

#[test]
fn the_guest_queues_notes_and_the_machine_plays_them() {
    let src = play_program([&[(SQ441, 1000)], &[], &[], &[]], AUDIO_PLAY, "");
    let mut r = run_audio(&src, 8);
    assert_eq!(r.result, Ok(0));
    assert_eq!(r.cpu.regs[7], AUDIO_OK);
    assert_eq!(r.blk(AUDIO_D_STATUS), AUDIO_OK);
    assert_eq!(r.blk(AUDIO_D_FREE), 2047, "one note is sounding, none waiting");
    assert_eq!(r.blk(AUDIO_D_FREE + 8), 2048);
    assert_eq!(r.blk(AUDIO_D_BUSY), 0b0001);
    assert!(r.heard.borrow().is_empty(), "the program ended long before the notes did");
    assert!(r.cpu.audio_finish().is_empty());
    let heard = r.heard.borrow();
    assert_eq!(heard.len(), 1000, "exactly the note's length, and no silence before it");
    assert!(heard.iter().all(|&s| s == POS || s == NEG));
}

#[test]
fn all_four_channels_come_from_one_buffer_in_four_sections() {
    let src = play_program(
        [&[(SQ441, 600)], &[(SQ441, 300), (SQ441, 300)], &[(0, 100), (SQ441, 500)], &[(SQ441, 50), (0, 10), (SQ441, 50)]],
        AUDIO_PLAY,
        "",
    );
    let mut r = run_audio(&src, 8);
    assert_eq!(r.cpu.regs[7], AUDIO_OK);
    assert_eq!(r.blk(AUDIO_D_FREE + 8), 2046, "both of channel 1's notes wait in its ring: nothing has been played yet");
    r.cpu.audio_finish();
    let heard = r.heard.borrow().clone();
    assert_eq!(heard.len(), 600, "as long as the longest channel");
    // reference: the same notes on a bare device
    let mut a = Audio::new();
    a.queue(0, [sq(441, 600)]);
    a.queue(1, [sq(441, 300), sq(441, 300)]);
    a.queue(2, [sq(0, 100), sq(441, 500)]);
    a.queue(3, [sq(441, 50), sq(0, 10), sq(441, 50)]);
    assert_eq!(heard, a.render(600));
}

#[test]
fn a_command_that_is_refused_queues_nothing() {
    // a section of 2049 notes does not fit in a ring
    let src = "        li r6, blk\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, song\n        st64 [r6 + AUDIO_D_ADDR], r1\n        li r1, 5\n        st64 [r6 + AUDIO_D_COUNT], r1\n        li r1, 2049\n        st64 [r6 + AUDIO_D_COUNT + 16], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r7, [r6 + AUDIO_D_STATUS]\n        ld64 r8, [r0 + AUDIO_CMD]\n        halt\n        .data\nblk: .space 96\n        .align 8192\nsong: .space 100\n";
    let r = run_audio(src, 8);
    assert_eq!((r.cpu.regs[7], r.cpu.regs[8]), (AUDIO_E_COUNT, AUDIO_E_COUNT), "the register reads back the last status");
    assert_eq!(r.blk(AUDIO_D_FREE), 2048, "not even the legal section was queued");
    assert_eq!(r.blk(AUDIO_D_BUSY), 0);
}

#[test]
fn a_full_ring_refuses_the_whole_command() {
    // fill channel 2 with 2048 long notes, then try to add one note to channel 0 and one to channel 2
    let long = vec![(SQ441, 60000); 2048];
    let src = play_program([&[], &[], &long, &[]], AUDIO_PLAY, "");
    let r = run_audio(&src, 1_000_000);
    assert_eq!(r.cpu.regs[7], AUDIO_OK);
    assert_eq!(r.blk(AUDIO_D_FREE + 16), 0, "full");

    // one program that first fills channel 2 (as above) and then issues the second command
    let tail = "        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT], r1\n        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT + 16], r1\n        li r1, 0\n        st64 [r6 + AUDIO_D_COUNT + 24], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r8, [r6 + AUDIO_D_STATUS]";
    let src = play_program([&[], &[], &long, &[]], AUDIO_PLAY, tail);
    let r = run_audio(&src, 1_000_000);
    assert_eq!(r.cpu.regs[8], AUDIO_E_FULL);
    assert_eq!(r.blk(AUDIO_D_FREE), 2048, "channel 0 got nothing either: all or nothing");
    assert_eq!(r.blk(AUDIO_D_BUSY), 0b0100);
}

#[test]
fn a_section_outside_ram_is_refused_and_a_block_outside_ram_faults() {
    // RAM is 1 MiB: put the buffer so that section 1 starts past the end
    let src = "        li r6, blk\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, 0xFF000\n        st64 [r6 + AUDIO_D_ADDR], r1\n        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT], r1\n        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT + 8], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r7, [r6 + AUDIO_D_STATUS]\n        halt\n        .data\nblk: .space 96\n";
    let r = run_audio(src, 8);
    assert_eq!(r.cpu.regs[7], AUDIO_E_RAM, "section 0 fits (0xFF000..), section 1 (0x101000) does not");
    assert_eq!(r.blk(AUDIO_D_FREE), 2048);
    // an address that wraps round
    let wrap = "        li r6, blk\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, -4\n        st64 [r6 + AUDIO_D_ADDR], r1\n        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r7, [r6 + AUDIO_D_STATUS]\n        halt\n        .data\nblk: .space 96\n";
    assert_eq!(run_audio(wrap, 8).cpu.regs[7], AUDIO_E_RAM);
    // a section with no notes does not have to be anywhere in particular
    let none = "        li r6, blk\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, -1\n        st64 [r6 + AUDIO_D_ADDR], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r7, [r6 + AUDIO_D_STATUS]\n        halt\n        .data\nblk: .space 96\n";
    assert_eq!(run_audio(none, 8).cpu.regs[7], AUDIO_OK);
    // the block itself must be inside RAM
    let r = run_audio("li r6, 0xFFFF8\nst64 [r0 + AUDIO_CMD], r6\nhalt", 8);
    assert!(matches!(r.result, Err(Fault::MemoryAccess { .. })), "{:?}", r.result);
}

#[test]
fn an_unknown_operation_is_reported() {
    let r = run_audio(&play_program([&[], &[], &[], &[]], 7, ""), 8);
    assert_eq!(r.cpu.regs[7], AUDIO_E_OP);
}

#[test]
fn info_reports_without_changing_anything_and_stop_silences_everything() {
    let tail = "        li r1, AUDIO_INFO\n        st64 [r6 + AUDIO_D_OP], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r8, [r6 + AUDIO_D_BUSY]\n        li r1, AUDIO_STOP\n        st64 [r6 + AUDIO_D_OP], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r9, [r6 + AUDIO_D_BUSY]\n        ld64 r10, [r6 + AUDIO_D_FREE]";
    let src = play_program([&[(SQ441, 5000)], &[(SQ441, 5000)], &[], &[(SQ441, 5000)]], AUDIO_PLAY, tail);
    let mut r = run_audio(&src, 8);
    assert_eq!((r.cpu.regs[8], r.cpu.regs[9], r.cpu.regs[10]), (0b1011, 0, 2048));
    r.cpu.audio_finish();
    assert!(r.heard.borrow().len() < 5, "stopped before the first sample, so there is nothing to hear");
}

#[test]
fn the_audio_clock_follows_the_machine_so_a_polling_loop_ends_when_the_notes_do() {
    // queue 1000 samples, then poll AUDIO_INFO until nothing is busy
    let tail = "wait:   li r1, AUDIO_INFO\n        st64 [r6 + AUDIO_D_OP], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r8, [r6 + AUDIO_D_BUSY]\n        cmpi r8, 0\n        bne wait";
    let src = play_program([&[(SQ441, 1000)], &[], &[], &[]], AUDIO_PLAY, tail);
    let r = run_audio(&src, 8);
    assert_eq!(r.result, Ok(0));
    assert!((8000..8050).contains(&r.cpu.steps), "1000 samples at one per 8 steps: {} steps", r.cpu.steps);
    assert_eq!(r.heard.borrow().len(), 1000);
    // twice as fast a clock, half the steps
    let r2 = run_audio(&src, 4);
    assert!((4000..4050).contains(&r2.cpu.steps), "{}", r2.cpu.steps);
    // the same run twice is the same sound
    assert_eq!(*run_audio(&src, 8).heard.borrow(), *r.heard.borrow());
}

#[test]
fn a_ring_can_be_refilled_while_it_plays() {
    // 3000 notes of 5 samples each, through one 2048-slot ring: send 2048, wait for room, send the rest
    let first = vec![(SQ441, 5); 2000];
    let rest = vec![(SQ441, 5); 1000];
    // after the first command: wait until at least 1000 slots are free, then queue `rest` from a
    // second buffer
    let tail = "room:   li r1, AUDIO_INFO\n        st64 [r6 + AUDIO_D_OP], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r8, [r6 + AUDIO_D_FREE]\n        cmpi r8, 1000\n        blt room\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, more\n        st64 [r6 + AUDIO_D_ADDR], r1\n        li r1, 1000\n        st64 [r6 + AUDIO_D_COUNT], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r9, [r6 + AUDIO_D_STATUS]\nwait:   li r1, AUDIO_INFO\n        st64 [r6 + AUDIO_D_OP], r1\n        st64 [r0 + AUDIO_CMD], r6\n        ld64 r10, [r6 + AUDIO_D_BUSY]\n        cmpi r10, 0\n        bne wait";
    let mut src = play_program([&first, &[], &[], &[]], AUDIO_PLAY, tail);
    src.push_str("        .align 8192\nmore:\n");
    for _ in 0..rest.len() {
        src.push_str(&format!("        .half {SQ441}\n        .half 5\n"));
    }
    let r = run_audio(&src, 8);
    assert_eq!(r.result, Ok(0), "{}", r.out);
    assert_eq!(r.cpu.regs[9], AUDIO_OK);
    assert_eq!(r.heard.borrow().len(), 15_000, "all 3000 notes, in one unbroken stream");
    assert!(r.heard.borrow().iter().all(|&s| s == POS || s == NEG), "no gap while it was refilled");
}

#[test]
fn nothing_is_heard_until_the_first_note_and_silence_fills_the_gaps_after() {
    // 20000 steps of nothing, then a note, then a long wait, then another
    let src = "        li r2, 5000\nspin1:  addi r2, -1\n        bne spin1\n        li r6, blk\n        li r1, AUDIO_PLAY\n        st64 [r6 + AUDIO_D_OP], r1\n        li r1, song\n        st64 [r6 + AUDIO_D_ADDR], r1\n        li r1, 1\n        st64 [r6 + AUDIO_D_COUNT], r1\n        st64 [r0 + AUDIO_CMD], r6\n        li r2, 3000\nspin2:  addi r2, -1\n        bne spin2\n        st64 [r0 + AUDIO_CMD], r6\n        halt\n        .data\nblk: .space 96\n        .align 8192\nsong:   .half 441 + 0x4000\n        .half 100\n        .half 441 + 0x4000\n        .half 100\n";
    let mut r = run_audio(src, 4);
    assert_eq!(r.result, Ok(0));
    r.cpu.audio_finish();
    let h = r.heard.borrow();
    assert!(h[..100].iter().all(|&s| s != 0), "the stream starts with the first note");
    // 1 PLAY command and the 2nd PLAY re-queues the same two notes: that is 400 samples of notes, with
    // a stretch of silence in between where the first pair has finished and the second has not been sent
    assert!(h.len() > 400, "{}", h.len());
    assert!(h[200..].iter().take_while(|&&s| s == 0).count() > 100, "silence between");
}

#[test]
fn restoring_a_snapshot_silences_the_device() {
    let src = play_program([&[(SQ441, 60000)], &[], &[], &[]], AUDIO_PLAY, "");
    let a = assemble(&src).unwrap();
    let snap = {
        let mut c = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
        c.load_image(&a.image).unwrap();
        c.save_state()
    };
    let mut r = run_audio(&src, 8);
    assert_eq!(r.cpu.audio().busy_mask(), 1);
    r.cpu.load_state(&snap).unwrap();
    assert_eq!(r.cpu.audio().busy_mask(), 0);
}

// ---------------------------------------------------------------- the demo

#[test]
fn the_demo_program_plays_a_tune_with_all_four_channels() {
    let a = assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/audio_demo.asm")).unwrap();
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(out.clone()));
    let heard = Rc::new(RefCell::new(Vec::new()));
    cpu.attach_audio(Box::new(VecSink(heard.clone())));
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.run(1_000_000), Ok(0));
    assert_eq!(String::from_utf8_lossy(&out.0.borrow()), "queueing four channels... done\n");
    assert!(cpu.audio_finish().is_empty());
    let h = heard.borrow();
    assert_eq!(h.len(), 16 * 17640, "sixteen quarter notes");
    let rms = |s: &[i16]| (s.iter().map(|&x| (x as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
    assert!(rms(&h) > 2000.0, "it is not silent");
    assert!(h.iter().all(|&s| (-24576..=24575).contains(&s)), "four channels at their peaks are the most it can reach");
    // the drums are heard from the first sample: the kick is noise at 100 Hz for 4410 samples
    assert!(rms(&h[..4410]) > rms(&h[8820..13230]) * 0.5);
}

#[test]
fn an_assembly_program_can_use_the_note_library() {
    let src = "        .include \"lib/notes.asm\"\n        li r1, song\n        notes_count r2, song, song_end\n        li r3, 0\n        li r4, 0\n        li r5, 0\n        call audio_play\n        mov r7, r1\n        halt\n        .include \"lib/audio.asm\"\n        .data\n        .align 8192\nsong:   note A4, SQR, E\n        note REST, TRI, S\n        note C6, SAW, Q\nsong_end:\n";
    let a = assemble_file_str(src);
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.run(10_000), Ok(0));
    assert_eq!(cpu.regs[7], AUDIO_OK);
    assert_eq!(cpu.regs[2], 3, "three notes");
    assert_eq!(cpu.audio().queued(0), 3, "all three wait in the ring: nothing has been played yet");
    let song = a.symbols["song"] as usize;
    assert_eq!(&cpu.mem()[song..song + 8], &[0xb8, 0x41, 0x74, 0x22, 0x00, 0x00, 0x3a, 0x11][..], "A4 on the square wave (440 + 0x4000) for 8820 samples, then a rest (tone 0) for 4410");
}

fn assemble_file_str(src: &str) -> vcomp::asm::Assembled {
    // includes are found in examples/
    let mut res = |inc: &str, _from: Option<&str>| -> Result<vcomp::asm::Resolved, String> {
        let name = format!("{}/examples/{inc}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&name).map_err(|e| format!("{name}: {e}"))?;
        Ok(vcomp::asm::Resolved { key: name.clone(), name, text })
    };
    vcomp::asm::assemble_with(src, &mut res).unwrap_or_else(|e| panic!("{e}"))
}
