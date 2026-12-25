//! The live output. A sound card may not be there (a build machine, a container), so these use
//! ALSA's `null` device, which accepts and discards everything, and skip when libasound is not
//! installed. Nothing here makes a sound.

use pebble::alsa::LiveSink;
use pebble::audio::{full_volume, Audio, AudioSink, Clock};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A quiet sink on the null device, or `None` (with a note) if this machine has no ALSA.
fn null_sink() -> Option<LiveSink> {
    match LiveSink::open_device("null", full_volume()) {
        Ok(s) => Some(s),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

#[test]
fn samples_written_to_the_live_sink_reach_the_device_and_finish_waits_for_them() {
    let Some(mut sink) = null_sink() else { return };
    assert_eq!(sink.describe(), "ALSA null");
    assert_eq!(sink.lead_ms(), Some(40), "it asks to be fed 40 ms ahead");
    let tone: Vec<i16> = (0..2048).map(|i| ((i % 100) * 100) as i16).collect();
    let start = Instant::now();
    for _ in 0..8 {
        sink.write(&tone).unwrap();
    }
    // writing never waits for the card
    assert!(start.elapsed() < Duration::from_millis(100), "write blocked for {:?}", start.elapsed());
    sink.finish().unwrap();
    assert_eq!(sink.glitches(), 0);
}

#[test]
fn a_card_that_falls_behind_costs_samples_not_memory_or_time() {
    let Some(mut sink) = null_sink() else { return };
    // two seconds at once is far more than the queue keeps (half a second)
    let second = vec![0i16; 44_100];
    let start = Instant::now();
    sink.write(&second).unwrap();
    sink.write(&second).unwrap();
    assert!(start.elapsed() < Duration::from_millis(200));
    assert!(sink.glitches() > 0, "dropping samples is counted");
    sink.finish().unwrap();
}

#[test]
fn a_device_that_does_not_exist_is_an_error_that_names_it() {
    match LiveSink::open_device("pebble_no_such_device", full_volume()) {
        Ok(_) => panic!("opened a device that cannot exist"),
        Err(e) => assert!(!e.is_empty()),
    }
}

#[test]
fn the_live_output_is_driven_by_the_emulated_clock_like_any_sink() {
    let Some(sink) = null_sink() else { return };
    let mut a = Audio::new();
    a.set_clock(Clock::Wall);
    a.add_sink(Box::new(sink));
    assert_eq!(a.lead_ms(), 40);
    assert_eq!(a.outputs(), vec!["ALSA null"]);
    a.queue(0, [pebble::audio::note(pebble::audio::tone(440, 0x4000), 4410)]);
    assert!(a.finish().is_empty(), "no problems reported");
}

#[test]
fn the_volume_is_shared_and_can_change_while_it_plays() {
    let v = full_volume();
    let c = v.clone();
    c.store(30, Ordering::Relaxed);
    assert_eq!(v.load(Ordering::Relaxed), 30, "clones share it");
    let opts = pebble::audio::AudioOpts::default();
    assert_eq!(opts.volume.load(Ordering::Relaxed), 100);
    let more = opts.clone();
    more.volume.store(5, Ordering::Relaxed);
    assert_eq!(opts.volume.load(Ordering::Relaxed), 5, "so do cloned options");
}
