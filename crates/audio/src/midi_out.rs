//! Chord notes as MIDI out. The audio thread writes each chord's note-ons and
//! note-offs into a [`MidiRing`], with their sample positions, and an anchor
//! every [`ANCHOR_EVERY`] samples. A pump reads the ring, turns sample
//! positions into times on the app clock and calls a [`TimedMidiSink`]:
//! natively on a thread of its own, on the web from [`crate::Audio::update`]
//! (see [`crate::Audio::pump_chord_midi`]).
//!
//! # Timing
//!
//! The pump keeps an anchor `(sample, t)`: the app-clock time `t` at which
//! `sample` sounds. A note at sample `n` is sent for `t + (n - sample) / rate`
//! plus the anchor's lead and the user's trim.
//!
//! Two kinds of anchor set `t`:
//!
//! - A *playout* anchor, written by an output that knows when its buffer
//!   plays (natively, from cpal's timestamps). Its `t` is that playout time,
//!   so its lead is 0.
//! - An *estimated* anchor, the time a drain read the ring (on the web). The
//!   read is not the sound: its lead is [`MIDI_LATENCY_S`], an assumed audio
//!   buffer. A drain takes a new estimated anchor only when its clock is more
//!   than a block away from the time the kept anchor predicts, so the drains
//!   between keep the anchor and their notes stay in order.
//!
//! Anchors and notes are read in the order they were written, so a note goes
//! by the latest anchor before it. The trim ([`crate::Audio::set_midi_trim`])
//! is the user's correction for the output's delay, and defaults to 0.
//!
//! The audio thread never allocates or blocks here: it writes a preallocated
//! ring of atomics. A full ring drops the record and counts it.
//!
//! The audio thread never allocates or blocks here: it writes a preallocated
//! ring of atomics. A full ring drops the record and counts it.

use grooph_clock::now_seconds;
use grooph_midi::TimedMidiSink;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

/// Records the ring holds; a power of two. An anchor every 1024 samples
/// and a few notes per chord need far fewer while the pump runs.
const CAPACITY: usize = 1024;

/// Samples between anchors.
pub(crate) const ANCHOR_EVERY: usize = 1024;

/// Lead of an estimated anchor (s): the delay from a sample's render to its
/// sound, a typical audio buffer. A playout anchor has no lead.
pub const MIDI_LATENCY_S: f64 = 0.02;

const KIND_NOTE_OFF: u64 = 0;
const KIND_NOTE_ON: u64 = 1;
const KIND_ANCHOR: u64 = 2;
/// A note-on of an accented stroke: sent louder.
const KIND_NOTE_ON_ACCENT: u64 = 3;
/// A playout anchor: the record is followed by one raw record, the playout
/// time of the sample as `f64` bits.
const KIND_PLAYOUT: u64 = 4;
const KIND_BITS: u32 = 3;
const NOTE_BITS: u32 = 7;
const SAMPLE_SHIFT: u32 = KIND_BITS + NOTE_BITS;

/// Record for a note of `sample`: a note-on or note-off of `note`.
pub(crate) fn note_record(on: bool, note: u8, sample: u64) -> u64 {
    let kind = if on { KIND_NOTE_ON } else { KIND_NOTE_OFF };
    kind | (u64::from(note & 0x7F) << KIND_BITS) | (sample << SAMPLE_SHIFT)
}

/// Record for an accented note-on of `note` at `sample`.
pub(crate) fn accent_note_record(note: u8, sample: u64) -> u64 {
    KIND_NOTE_ON_ACCENT | (u64::from(note & 0x7F) << KIND_BITS) | (sample << SAMPLE_SHIFT)
}

/// The velocity of an accented note: a quarter louder, at most 127.
pub(crate) fn accented_velocity(velocity: u8) -> u8 {
    (u16::from(velocity) * 5 / 4).min(127) as u8
}

/// Record that sample `sample` is the anchor, its time estimated by the pump.
pub(crate) fn anchor_record(sample: u64) -> u64 {
    KIND_ANCHOR | (sample << SAMPLE_SHIFT)
}

/// Record that sample `sample` is a playout anchor. The playout time follows
/// it, see [`MidiRing::push_playout`].
fn playout_record(sample: u64) -> u64 {
    KIND_PLAYOUT | (sample << SAMPLE_SHIFT)
}

/// Where the pump times notes from: the app-clock time of a sample.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Anchor {
    /// The sample the time is for.
    sample: u64,
    /// The app-clock time at which `sample` sounds, before the lead.
    time: f64,
    /// Added to every note time the anchor gives, in seconds.
    lead: f64,
}

/// `(kind, note, sample)` of a record.
pub(crate) fn decode(record: u64) -> (u64, u8, u64) {
    let kind = record & ((1 << KIND_BITS) - 1);
    let note = ((record >> KIND_BITS) & ((1 << NOTE_BITS) - 1)) as u8;
    (kind, note, record >> SAMPLE_SHIFT)
}

/// Single-producer, single-consumer ring of records: the audio thread writes,
/// the pump reads. Shared by the two through an `Arc`.
pub(crate) struct MidiRing {
    slots: Box<[AtomicU64]>,
    /// Next record to write (audio thread).
    head: AtomicUsize,
    /// Next record to read (pump).
    tail: AtomicUsize,
    /// Records dropped because the ring was full.
    dropped: AtomicU64,
    /// Sample rate of the output, set by the source that writes.
    rate: AtomicU32,
    /// The user's trim in seconds, as `f64` bits: added to every note time.
    trim: AtomicU64,
    /// The pump should silence the notes it has sounded (set by the UI when
    /// playback stops or the sink changes).
    silence: AtomicBool,
}

impl MidiRing {
    pub(crate) fn new() -> Self {
        Self {
            slots: (0..CAPACITY).map(|_| AtomicU64::new(0)).collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            rate: AtomicU32::new(48_000),
            trim: AtomicU64::new(0.0_f64.to_bits()),
            silence: AtomicBool::new(false),
        }
    }

    /// Write `record`; dropped, and counted, when the ring is full.
    pub(crate) fn push(&self, record: u64) {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= CAPACITY {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.slots[head % CAPACITY].store(record, Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
    }

    /// Write a playout anchor: sample `sample` sounds at `time`. Both records
    /// go in together or not at all, so the pump never reads half of one.
    pub(crate) fn push_playout(&self, sample: u64, time: f64) {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) + 2 > CAPACITY {
            self.dropped.fetch_add(2, Ordering::Relaxed);
            return;
        }
        self.slots[head % CAPACITY].store(playout_record(sample), Ordering::Relaxed);
        self.slots[head.wrapping_add(1) % CAPACITY].store(time.to_bits(), Ordering::Relaxed);
        self.head.store(head.wrapping_add(2), Ordering::Release);
    }

    /// Read the oldest record, if any.
    pub(crate) fn pop(&self) -> Option<u64> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let record = self.slots[tail % CAPACITY].load(Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Some(record)
    }

    pub(crate) fn set_rate(&self, rate: u32) {
        self.rate.store(rate.max(1), Ordering::Relaxed);
    }

    /// Sets the trim; a negative trim is taken as 0.
    pub(crate) fn set_trim(&self, seconds: f64) {
        self.trim.store(seconds.max(0.0).to_bits(), Ordering::Relaxed);
    }

    fn trim(&self) -> f64 {
        f64::from_bits(self.trim.load(Ordering::Relaxed))
    }

    /// Dropped records so far.
    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Reads every record, returning the playout anchors `(sample, time)`.
    #[cfg(test)]
    pub(crate) fn playout_anchors(&self) -> Vec<(u64, f64)> {
        let mut anchors = Vec::new();
        let mut records = Vec::new();
        while let Some(record) = self.pop() {
            records.push(record);
        }
        let mut i = 0;
        while let Some(&record) = records.get(i) {
            let (kind, _, sample) = decode(record);
            if kind == KIND_PLAYOUT {
                anchors.push((sample, f64::from_bits(records[i + 1])));
                i += 2;
            } else {
                i += 1;
            }
        }
        anchors
    }
}

/// Turns ring records into sink calls. Only the pump reads the ring.
pub(crate) struct ChordMidiPump {
    ring: Arc<MidiRing>,
    sink: Box<dyn TimedMidiSink>,
    channel: u8,
    velocity: u8,
    /// The anchor the notes are timed by, the latest one read.
    anchor: Option<Anchor>,
    /// Notes this pump has sent a note-on for and no note-off yet.
    sounding: [bool; 128],
    /// The records of the drain in progress, kept to reuse the buffer.
    batch: Vec<u64>,
}

impl ChordMidiPump {
    /// A pump for `sink` on `channel`. Records written before it started
    /// belong to an earlier output and are dropped.
    pub(crate) fn new(
        ring: Arc<MidiRing>,
        sink: Box<dyn TimedMidiSink>,
        channel: u8,
        velocity: u8,
    ) -> Self {
        while ring.pop().is_some() {}
        Self {
            ring,
            sink,
            channel,
            velocity,
            anchor: None,
            sounding: [false; 128],
            batch: Vec::with_capacity(CAPACITY),
        }
    }

    /// Send what the audio thread has written, given the app clock `now`.
    /// Records are handled in the order they were written, so each note is
    /// timed by the anchor before it.
    pub(crate) fn drain(&mut self, now: f64) {
        if self.ring.silence.swap(false, Ordering::Relaxed) {
            self.silence(now);
        }
        let trim = self.ring.trim();
        let rate = f64::from(self.ring.rate.load(Ordering::Relaxed));
        self.batch.clear();
        while let Some(record) = self.ring.pop() {
            self.batch.push(record);
        }
        // The estimated anchors of a drain are all read at `now`, so only the
        // first of them may set the time: a time per anchor would send the
        // notes between two of them out of order.
        let mut estimated = false;
        let mut i = 0;
        while let Some(&record) = self.batch.get(i) {
            i += 1;
            let (kind, note, sample) = decode(record);
            match kind {
                KIND_ANCHOR => {
                    if !estimated {
                        estimated = true;
                        self.anchor = Some(self.reanchor(sample, now, rate));
                    }
                }
                KIND_PLAYOUT => {
                    // The playout time is the raw record that follows.
                    let Some(&time) = self.batch.get(i) else { break };
                    i += 1;
                    self.anchor = Some(Anchor { sample, time: f64::from_bits(time), lead: 0.0 });
                }
                _ => {
                    // Notes before the first anchor have no time yet; a source
                    // always writes an anchor first.
                    let Some(anchor) = self.anchor else { continue };
                    let at = anchor.time
                        + (sample as f64 - anchor.sample as f64) / rate
                        + anchor.lead
                        + trim;
                    let on = kind == KIND_NOTE_ON || kind == KIND_NOTE_ON_ACCENT;
                    let velocity = if kind == KIND_NOTE_ON_ACCENT {
                        accented_velocity(self.velocity)
                    } else {
                        self.velocity
                    };
                    let bytes = if on {
                        [0x90 | self.channel, note, velocity]
                    } else {
                        [0x80 | self.channel, note, 0]
                    };
                    self.sink.send_at(at, &bytes);
                    self.sounding[usize::from(note)] = on;
                }
            }
        }
    }

    /// The anchor to time by after `sample` is read at `now`: the current one,
    /// unless `now` is more than a block away from the time it predicts for
    /// `sample`. A block of drift is the most a read can be off by. A new
    /// anchor takes the read as its time, with the estimated lead.
    fn reanchor(&self, sample: u64, now: f64, rate: f64) -> Anchor {
        let block = ANCHOR_EVERY as f64 / rate;
        match self.anchor {
            Some(anchor)
                if (now - (anchor.time + (sample as f64 - anchor.sample as f64) / rate)).abs()
                    <= block =>
            {
                anchor
            }
            _ => Anchor { sample, time: now, lead: MIDI_LATENCY_S },
        }
    }

    /// Note-off for every note still sounding, then all notes off on the channel.
    fn silence(&mut self, now: f64) {
        for note in 0..128u8 {
            if self.sounding[usize::from(note)] {
                self.sounding[usize::from(note)] = false;
                self.sink.send_at(now, &[0x80 | self.channel, note, 0]);
            }
        }
        self.sink.all_notes_off(self.channel);
    }
}

impl Drop for ChordMidiPump {
    fn drop(&mut self) {
        self.silence(now_seconds());
    }
}

/// How the pump runs: on a thread of its own, or called by the app's frame.
enum Driver {
    Frame(ChordMidiPump),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code, reason = "no threads on the web"))]
    Thread {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    },
}

/// A pump for one sink, with its driver. Dropping it silences the sink.
pub(crate) struct ChordMidi {
    ring: Arc<MidiRing>,
    driver: Driver,
}

impl ChordMidi {
    /// The pump for `sink`; on a thread when `threaded`, else driven by
    /// [`ChordMidi::drain`].
    pub(crate) fn new(
        ring: Arc<MidiRing>,
        sink: Box<dyn TimedMidiSink>,
        channel: u8,
        velocity: u8,
        threaded: bool,
    ) -> Self {
        let pump = ChordMidiPump::new(Arc::clone(&ring), sink, channel, velocity);
        let driver = if threaded { spawn(pump) } else { Driver::Frame(pump) };
        Self { ring, driver }
    }

    /// Ask the pump to silence the notes it sounds, at its next drain.
    pub(crate) fn request_silence(&self) {
        self.ring.silence.store(true, Ordering::Relaxed);
    }

    /// Send what is due; only a frame-driven pump does anything here.
    pub(crate) fn drain(&mut self, now: f64) {
        if let Driver::Frame(pump) = &mut self.driver {
            pump.drain(now);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn(mut pump: ChordMidiPump) -> Driver {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new().name("chord-midi".into()).spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            pump.drain(now_seconds());
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    match thread {
        Ok(thread) => Driver::Thread { stop, thread: Some(thread) },
        Err(e) => {
            log::error!("Cannot start the chord MIDI thread: {e}");
            Driver::Thread { stop, thread: None }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn spawn(pump: ChordMidiPump) -> Driver {
    Driver::Frame(pump)
}

impl Drop for ChordMidi {
    fn drop(&mut self) {
        if let Driver::Thread { stop, thread } = &mut self.driver {
            stop.store(true, Ordering::Relaxed);
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, PartialEq)]
    enum Sent {
        At(f64, Vec<u8>),
        AllOff(u8),
    }

    /// Records what it is sent.
    struct Fake(Arc<Mutex<Vec<Sent>>>);

    impl TimedMidiSink for Fake {
        fn send_at(&mut self, at_seconds: f64, bytes: &[u8]) {
            self.0.lock().unwrap().push(Sent::At(at_seconds, bytes.to_vec()));
        }
        fn all_notes_off(&mut self, channel: u8) {
            self.0.lock().unwrap().push(Sent::AllOff(channel));
        }
    }

    #[test]
    fn records_round_trip() {
        assert_eq!(decode(note_record(true, 60, 123_456)), (KIND_NOTE_ON, 60, 123_456));
        assert_eq!(decode(note_record(false, 127, 0)), (KIND_NOTE_OFF, 127, 0));
        assert_eq!(decode(anchor_record(1 << 40)), (KIND_ANCHOR, 0, 1 << 40));
    }

    #[test]
    fn every_record_kind_decodes_to_its_own_kind() {
        // Accented note-ons (from main) and playout anchors (this branch) must
        // not share a kind, and a note keeps its sample at the top of the word.
        assert_eq!(decode(accent_note_record(60, 7)), (KIND_NOTE_ON_ACCENT, 60, 7));
        assert_eq!(decode(playout_record(9)), (KIND_PLAYOUT, 0, 9));
        assert_ne!(KIND_NOTE_ON_ACCENT, KIND_PLAYOUT);
    }

    #[test]
    fn full_ring_drops_and_counts_records() {
        let ring = MidiRing::new();
        for i in 0..CAPACITY as u64 + 3 {
            ring.push(anchor_record(i));
        }
        assert_eq!(ring.dropped(), 3);
        assert_eq!(ring.pop(), Some(anchor_record(0)));
    }

    #[test]
    fn notes_are_sent_at_their_sample_time_after_the_latest_anchor() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 2, 90);
        ring.set_rate(1000);
        ring.set_trim(0.5);
        ring.push(anchor_record(0));
        ring.push(note_record(true, 60, 100));
        pump.drain(10.0);
        ring.push(anchor_record(1000));
        ring.push(note_record(false, 60, 1500));
        pump.drain(11.0);
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                // anchor at 10 s, sample 100 is 0.1 s after it, plus the estimate and the trim.
                Sent::At(10.1 + MIDI_LATENCY_S + 0.5, vec![0x92, 60, 90]),
                // anchor at 11 s, sample 1500 is 0.5 s after it.
                Sent::At(11.5 + MIDI_LATENCY_S + 0.5, vec![0x82, 60, 0]),
            ]
        );
    }

    #[test]
    fn silence_ends_what_sounds_and_sends_all_notes_off() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.push(anchor_record(0));
        ring.push(note_record(true, 57, 0));
        pump.drain(0.0);
        ring.silence.store(true, Ordering::Relaxed);
        pump.drain(1.0);
        let sent = log.lock().unwrap();
        assert_eq!(sent[1], Sent::At(1.0, vec![0x80, 57, 0]));
        assert_eq!(sent[2], Sent::AllOff(0));
    }

    fn times_sent(log: &Mutex<Vec<Sent>>) -> Vec<f64> {
        log.lock()
            .unwrap()
            .iter()
            .filter_map(|s| match s {
                Sent::At(t, _) => Some(*t),
                Sent::AllOff(_) => None,
            })
            .collect()
    }

    #[test]
    fn anchors_read_in_one_drain_keep_the_notes_in_order() {
        // Four anchors and two notes, all read in one drain at 10 s. The notes
        // must keep their order and their sample times.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(48_000);
        for sample in [0, 1024, 2048, 3072] {
            ring.push(anchor_record(sample));
        }
        ring.push(note_record(true, 60, 1500));
        ring.push(note_record(true, 62, 3500));
        pump.drain(10.0);
        let want =
            [10.0 + 1500.0 / 48_000.0 + MIDI_LATENCY_S, 10.0 + 3500.0 / 48_000.0 + MIDI_LATENCY_S];
        let got = times_sent(&log);
        assert_eq!(got.len(), 2, "{got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-9, "got {got:?}, want {want:?}");
        }
    }

    #[test]
    fn an_anchor_within_a_block_of_its_prediction_keeps_the_old_time() {
        // Rate 1000: a block is 1.024 s. The anchor at sample 1000 is read at
        // 11.5 s, 0.5 s after the 11.0 s the first anchor predicts: within a
        // block, so the first anchor's time stays.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.set_trim(0.5);
        ring.push(anchor_record(0));
        pump.drain(10.0);
        ring.push(anchor_record(1000));
        ring.push(note_record(true, 60, 1500));
        pump.drain(11.5);
        assert_eq!(times_sent(&log), vec![10.0 + 1.5 + MIDI_LATENCY_S + 0.5]);
    }

    #[test]
    fn an_anchor_past_a_block_of_its_prediction_takes_its_time() {
        // Rate 1000: the anchor at sample 1000 is read at 13.0 s, 2 s after the
        // 11.0 s its prediction gives: drift past a block, so it takes over.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.set_trim(0.5);
        ring.push(anchor_record(0));
        pump.drain(10.0);
        ring.push(anchor_record(1000));
        ring.push(note_record(true, 60, 1500));
        pump.drain(13.0);
        assert_eq!(times_sent(&log), vec![13.5 + MIDI_LATENCY_S + 0.5]);
    }

    #[test]
    fn the_first_chord_is_timed_from_the_first_sample_rendered() {
        // The output opens at 0 s but the first sample renders at 0.2 s (the
        // device's start-up): the first chord goes out for 0.2 s, not 0 s.
        let score = Score::new(vec![meter_click_bar(TimeSignature::FOUR_FOUR)]);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut audio = Audio::new(BPM).unwrap();
        audio.skip_output = true;
        audio.set_audio_settings(AudioSettings { metronome_muted: true, ..Default::default() });
        audio.set_playback_options(PlaybackOptions {
            played: Played::Clicks,
            chords: Some(ChordProgression::parse("Am|F|C|G").unwrap()),
            chord_pad: true,
            ..Default::default()
        });
        audio.set_chord_midi(Some(Box::new(Fake(Arc::clone(&log)))), 0, 100);
        audio.update(&PlayerState::Playing, BPM, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        audio.pump_chord_midi(0.0);
        for _ in 0..512 {
            source.next().unwrap();
        }
        audio.pump_chord_midi(0.2);
        assert_events(&events(&log.lock().unwrap()), &ons(0.2 + L, &AM));
    }

    #[test]
    fn a_playout_anchor_times_the_notes_from_its_playout_time() {
        // Rate 1000: the anchor says sample 0 plays at 10 s. The note at sample
        // 1500 sounds 1.5 s later, with no estimate of the read or the output.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.push_playout(0, 10.0);
        ring.push(note_record(true, 60, 1500));
        pump.drain(42.0);
        assert_eq!(times_sent(&log), vec![11.5]);
    }

    #[test]
    fn a_playout_anchor_keeps_its_time_across_drains_and_the_trim_applies() {
        // The anchor is read in one drain, the note in the next, read much
        // later: the note still goes by the playout time. The trim shifts it.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.set_trim(0.25);
        ring.push_playout(1000, 11.0);
        pump.drain(11.0);
        ring.push(note_record(false, 60, 1500));
        pump.drain(20.0);
        assert_eq!(times_sent(&log), vec![11.5 + 0.25]);
    }

    #[test]
    fn a_playout_anchor_after_an_estimate_replaces_it_in_order() {
        // An estimated anchor, then a playout anchor in the same drain: the
        // notes after the playout anchor go by its time, the one before by the estimate.
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.push(anchor_record(0));
        ring.push(note_record(true, 60, 500));
        ring.push_playout(1000, 30.0);
        ring.push(note_record(true, 62, 1500));
        pump.drain(10.0);
        assert_eq!(times_sent(&log), vec![10.5 + MIDI_LATENCY_S, 30.5]);
    }

    #[test]
    fn playout_anchors_are_read_back_with_their_times() {
        let ring = MidiRing::new();
        ring.push(note_record(true, 60, 3));
        ring.push_playout(1024, 2.5);
        ring.push(anchor_record(2048));
        assert_eq!(ring.playout_anchors(), vec![(1024, 2.5)]);
    }

    #[test]
    fn building_a_source_leaves_the_ring_alone_until_it_renders() {
        // The pump may be timing records a ring already holds: building a
        // source must not change the rate it times them by.
        let mut audio = Audio::new(BPM).unwrap();
        audio.skip_output = true;
        let ring = Arc::clone(&audio.shared_state.lock().unwrap().midi_ring);
        let before = ring.rate.load(Ordering::Relaxed);
        let _source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 8_000);
        assert_eq!(ring.rate.load(Ordering::Relaxed), before);
    }

    use crate::{Audio, AudioSettings, MetronomeSource, PlaybackOptions, Played, PlayerState};
    use grooph_measure::chord::ChordProgression;
    use grooph_measure::click::meter_click_bar;
    use grooph_measure::grid::DEFAULT_GRID;
    use grooph_measure::strum::{ChordStyle, Stroke, StrokeDirection, StrumPattern};
    use grooph_measure::{Score, TimeSignature};

    const RATE: u32 = 48_000;
    const BPM: u32 = 100;
    /// The latency the default estimate adds to every note time.
    const L: f64 = MIDI_LATENCY_S;

    /// What the fake clock does to the playback during a run.
    #[derive(Clone, Copy)]
    enum Action {
        Stop,
        RemoveChords,
    }

    /// A playback for the tests: `progression` over `measures` bars of `ts`
    /// at 100 bpm, for `seconds`, with `actions` at their times.
    struct Run<'a> {
        progression: &'a str,
        measures: usize,
        ts: TimeSignature,
        seconds: f64,
        chord_pad: bool,
        metronome: bool,
        count_in: bool,
        style: ChordStyle,
        actions: &'a [(f64, Action)],
    }

    /// Plays `progression` over 4/4 bars with block chords (see [`Run`]).
    fn play(
        progression: &str,
        measures: usize,
        seconds: f64,
        chord_pad: bool,
        metronome: bool,
        count_in: bool,
        actions: &[(f64, Action)],
    ) -> (Vec<Sent>, Vec<f32>) {
        Run {
            progression,
            measures,
            ts: TimeSignature::FOUR_FOUR,
            seconds,
            chord_pad,
            metronome,
            count_in,
            style: ChordStyle::Block,
            actions,
        }
        .go()
    }

    impl Run<'_> {
        /// Plays the run. The pump runs every 1024 samples on the sample
        /// clock, so each sample is rendered exactly when it is due. Returns
        /// the MIDI log and the rendered samples.
        fn go(&self) -> (Vec<Sent>, Vec<f32>) {
            let Run { progression, measures, ts, seconds, chord_pad, metronome, count_in, .. } =
                *self;
            let actions = self.actions;
            let score = Score::new((0..measures).map(|_| meter_click_bar(ts)).collect());
            let mut options = PlaybackOptions {
                played: Played::Clicks,
                chords: Some(ChordProgression::parse(progression).unwrap()),
                chord_pad,
                count_in,
                chord_style: self.style.clone(),
                ..Default::default()
            };
            let log = Arc::new(Mutex::new(Vec::new()));
            let mut audio = Audio::new(BPM).unwrap();
            audio.skip_output = true;
            audio.set_audio_settings(AudioSettings {
                metronome_muted: !metronome,
                ..Default::default()
            });
            audio.set_playback_options(options.clone());
            audio.set_chord_midi(Some(Box::new(Fake(Arc::clone(&log)))), 0, 100);
            audio.update(&PlayerState::Playing, BPM, &score, 0.0);
            let mut source =
                MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
            let total = (seconds * f64::from(RATE)) as usize;
            let mut samples = Vec::with_capacity(total);
            let mut pending = actions.to_vec();
            for n in 0..total {
                let now = n as f64 / f64::from(RATE);
                while pending.first().is_some_and(|&(at, _)| now >= at) {
                    match pending.remove(0).1 {
                        Action::Stop => {
                            audio.update(&PlayerState::Stopped, BPM, &score, now);
                        }
                        Action::RemoveChords => {
                            options.chords = None;
                            audio.set_playback_options(options.clone());
                            audio.update(&PlayerState::Playing, BPM, &score, now);
                        }
                    }
                }
                samples.push(source.next().unwrap());
                // Read the anchors just after the sample they mark is rendered.
                if n % 1024 == 0 {
                    audio.pump_chord_midi(now);
                }
            }
            audio.pump_chord_midi(total as f64 / f64::from(RATE));
            let sent = std::mem::take(&mut *log.lock().unwrap());
            (sent, samples)
        }
    }

    /// The note events of a log: (time, note-on?, note).
    fn events(sent: &[Sent]) -> Vec<(f64, bool, u8)> {
        sent.iter()
            .filter_map(|s| match s {
                Sent::At(t, bytes) if bytes[0] & 0xF0 == 0x90 => Some((*t, true, bytes[1])),
                Sent::At(t, bytes) if bytes[0] & 0xF0 == 0x80 => Some((*t, false, bytes[1])),
                _ => None,
            })
            .collect()
    }

    fn shown(events: &[(f64, bool, u8)]) -> Vec<String> {
        events
            .iter()
            .map(|(t, on, n)| format!("{t:.4}{}{n}", if *on { "+" } else { "-" }))
            .collect()
    }

    /// Asserts the note events `got` are `want`: same notes and on/off in
    /// order, each time within 2 ms.
    fn assert_events(got: &[(f64, bool, u8)], want: &[(f64, bool, u8)]) {
        assert_eq!(got.len(), want.len(), "got {:?}\nwant {:?}", shown(got), shown(want));
        for (g, w) in got.iter().zip(want) {
            assert!(
                (g.0 - w.0).abs() < 0.002 && g.1 == w.1 && g.2 == w.2,
                "got {:?}\nwant {:?}",
                shown(got),
                shown(want)
            );
        }
    }

    /// Note-ons of `notes` at `at` (the chord starts).
    fn ons(at: f64, notes: &[u8]) -> Vec<(f64, bool, u8)> {
        notes.iter().map(|&n| (at, true, n)).collect()
    }

    /// Note-offs of `notes` at `at` (the chord ends).
    fn offs(at: f64, notes: &[u8]) -> Vec<(f64, bool, u8)> {
        notes.iter().map(|&n| (at, false, n)).collect()
    }

    const AM: [u8; 3] = [57, 60, 64];
    const F: [u8; 3] = [53, 57, 60];
    const C: [u8; 3] = [48, 52, 55];
    const G: [u8; 3] = [55, 59, 62];

    #[test]
    fn chords_go_out_as_midi_when_they_sound_at_100_bpm() {
        // Am|F|C|G at 100 bpm: 2.4 s a chord. Each chord's notes end where the next begins.
        let (sent, _) = play("Am|F|C|G", 1, 10.0, true, true, false, &[]);
        let mut want = ons(L, &AM);
        want.extend(offs(2.4 + L, &AM));
        want.extend(ons(2.4 + L, &F));
        want.extend(offs(4.8 + L, &F));
        want.extend(ons(4.8 + L, &C));
        want.extend(offs(7.2 + L, &C));
        want.extend(ons(7.2 + L, &G));
        want.extend(offs(9.6 + L, &G));
        want.extend(ons(9.6 + L, &AM));
        assert_events(&events(&sent), &want);
    }

    #[test]
    fn two_chords_in_a_bar_split_the_bar_evenly() {
        // Am F | C G: a chord every 1.2 s; the progression wraps at 4.8 s.
        let (sent, _) = play("Am F|C G", 2, 5.5, true, true, false, &[]);
        let mut want = ons(L, &AM);
        want.extend(offs(1.2 + L, &AM));
        want.extend(ons(1.2 + L, &F));
        want.extend(offs(2.4 + L, &F));
        want.extend(ons(2.4 + L, &C));
        want.extend(offs(3.6 + L, &C));
        want.extend(ons(3.6 + L, &G));
        want.extend(offs(4.8 + L, &G));
        want.extend(ons(4.8 + L, &AM));
        assert_events(&events(&sent), &want);
    }

    #[test]
    fn the_progression_loops_on_its_own_across_score_loops() {
        // Am|F|C over two bars (the score loops every 4.8 s): the progression
        // goes on from C to Am and F, whatever the score's length.
        let (sent, _) = play("Am|F|C", 2, 10.0, true, true, false, &[]);
        let want = [
            (0.0, AM.as_slice()),
            (2.4, F.as_slice()),
            (4.8, C.as_slice()),
            (7.2, AM.as_slice()),
            (9.6, F.as_slice()),
        ];
        let starts: Vec<(f64, u8)> = events(&sent)
            .into_iter()
            .filter(|(_, on, _)| *on)
            .scan(f64::NEG_INFINITY, |last, (t, _, n)| {
                // Only the first note-on of each chord: the notes of a chord share its start.
                let first = t - *last > 0.001;
                *last = t;
                Some(first.then_some((t, n)))
            })
            .flatten()
            .collect();
        assert_eq!(starts.len(), want.len());
        for ((t, bass), (at, notes)) in starts.iter().zip(want) {
            assert!((t - (at + L)).abs() < 0.002, "{t} for {at}");
            assert_eq!(*bass, notes[0], "the bass of the chord at {at}");
        }
    }

    #[test]
    fn stopping_ends_the_sounding_notes_and_starts_none() {
        // Stopped at 3 s, within F: its notes end then, nothing starts after.
        let (sent, _) = play("Am|F|C|G", 1, 6.0, true, true, false, &[(3.0, Action::Stop)]);
        let ev = events(&sent);
        assert!(ev.iter().all(|(t, on, _)| !on || *t < 3.0 + L), "{:?}", shown(&ev));
        let ends = offs(3.0 + L, &F);
        for want in &ends {
            assert!(
                ev.iter().any(|e| !e.1 && e.2 == want.2 && (e.0 - want.0).abs() < 0.07),
                "F note {} not ended near the stop: {:?}",
                want.2,
                shown(&ev)
            );
        }
        // No note is left on.
        let mut sounding = [false; 128];
        for (_, on, n) in &ev {
            sounding[usize::from(*n)] = *on;
        }
        assert!(sounding.iter().all(|s| !s), "stuck notes: {:?}", shown(&ev));
    }

    #[test]
    fn removing_the_chords_while_playing_ends_their_notes() {
        let (sent, _) = play("Am|F|C|G", 1, 6.0, true, true, false, &[(2.0, Action::RemoveChords)]);
        let ev = events(&sent);
        let mut sounding = [false; 128];
        for (_, on, n) in &ev {
            sounding[usize::from(*n)] = *on;
        }
        assert!(sounding.iter().all(|s| !s), "stuck notes: {:?}", shown(&ev));
        assert!(ev.iter().all(|(t, on, _)| !on || *t < 2.0 + 0.05), "{:?}", shown(&ev));
    }

    #[test]
    fn chord_pad_off_silences_the_pad_only() {
        // Metronome silent: with the pad on, the chords are heard; with it off, nothing is.
        let (with_pad, heard) = play("Am|F|C|G", 1, 4.0, true, false, false, &[]);
        let (without_pad, silent) = play("Am|F|C|G", 1, 4.0, false, false, false, &[]);
        assert!(heard.iter().any(|s| s.abs() > 0.01));
        assert!(silent.iter().all(|s| *s == 0.0));
        assert_eq!(events(&with_pad), events(&without_pad));
        assert!(!events(&without_pad).is_empty());
    }

    #[test]
    fn no_chord_is_sent_during_the_count_in() {
        // One bar of count-in (2.4 s) before the first chord.
        let (sent, _) = play("Am|F|C|G", 1, 3.0, true, true, true, &[]);
        let ev = events(&sent);
        assert!(ev.iter().all(|(t, _, _)| *t >= 2.4), "{:?}", shown(&ev));
        assert_events(&ev, &ons(2.4 + L, &AM));
    }

    // Strumming. The expectations follow the rule: a stroke ends the notes of
    // the stroke before it, then sounds its own notes `spread` apart.

    /// Seconds between the notes of a stroke in these tests.
    const SPREAD: f64 = 0.02;

    /// The folk pattern `down-q down-e up-e rest-e up-e down-e up-e` in a 4/4
    /// bar. The rest is no stroke; the first stroke is accented.
    fn folk() -> StrumPattern {
        let q = DEFAULT_GRID.ticks_per_beat(&TimeSignature::FOUR_FOUR);
        assert_eq!(q % 2, 0, "the tests need an even quarter");
        let e = q / 2;
        let stroke = |offset_ticks, direction, accent| Stroke { offset_ticks, direction, accent };
        let (down, up) = (StrokeDirection::Down, StrokeDirection::Up);
        StrumPattern::new(
            4 * q,
            vec![
                stroke(0, down, true),
                stroke(2 * e, down, false),
                stroke(3 * e, up, false),
                stroke(5 * e, up, false),
                stroke(6 * e, down, false),
                stroke(7 * e, up, false),
            ],
        )
        .unwrap()
    }

    /// A folk-strummed run of `progression`, spread 20 ms.
    fn folk_run(progression: &str, measures: usize, ts: TimeSignature, seconds: f64) -> Run<'_> {
        Run {
            progression,
            measures,
            ts,
            seconds,
            chord_pad: true,
            metronome: false,
            count_in: false,
            style: ChordStyle::Strum { pattern: folk(), spread_ms: 20 },
            actions: &[],
        }
    }

    /// The events of strokes, each `(start, notes in the order they sound)`:
    /// the notes of the stroke before end at `start`, in their order; then the
    /// stroke's notes sound `spread` apart.
    fn stroke_events(strokes: &[(f64, &[u8])], spread: f64) -> Vec<(f64, bool, u8)> {
        let mut out = Vec::new();
        let mut held: Vec<u8> = Vec::new();
        for &(start, notes) in strokes {
            for note in held.drain(..) {
                out.push((start + L, false, note));
            }
            for (k, &note) in notes.iter().enumerate() {
                out.push((start + k as f64 * spread + L, true, note));
                held.push(note);
            }
        }
        out
    }

    #[test]
    fn the_folk_pattern_strums_am_then_f_at_100_bpm() {
        let (sent, _) = folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 5.0).go();
        let am: &[u8] = &[57, 60, 64];
        let am_up: &[u8] = &[64, 60, 57];
        let f: &[u8] = &[53, 57, 60];
        let f_up: &[u8] = &[60, 57, 53];
        // Strokes at the pattern's offsets, a quarter being 0.6 s; the second
        // bar starts at 2.4 s and the progression wraps at 4.8 s.
        let strokes: [(f64, &[u8]); 13] = [
            (0.0, am),
            (0.6, am),
            (0.9, am_up),
            (1.5, am_up),
            (1.8, am),
            (2.1, am_up),
            (2.4, f),
            (3.0, f),
            (3.3, f_up),
            (3.9, f_up),
            (4.2, f),
            (4.5, f_up),
            (4.8, am),
        ];
        assert_events(&events(&sent), &stroke_events(&strokes, SPREAD));
    }

    #[test]
    fn an_accented_stroke_is_louder_in_midi() {
        let (sent, _) = folk_run("Am|F", 1, TimeSignature::FOUR_FOUR, 1.0).go();
        let velocity = |at: f64, note: u8| {
            sent.iter().find_map(|s| match s {
                Sent::At(t, b) if (t - at).abs() < 0.002 && b[0] & 0xF0 == 0x90 && b[1] == note => {
                    Some(b[2])
                }
                _ => None,
            })
        };
        // The pattern's first stroke is accented (100 * 5/4); the second is not.
        assert_eq!(velocity(L, 57), Some(125));
        assert_eq!(velocity(0.6 + L, 57), Some(100));
    }

    #[test]
    fn a_chord_change_mid_bar_is_taken_by_the_strokes_after_it() {
        let q = DEFAULT_GRID.ticks_per_beat(&TimeSignature::FOUR_FOUR);
        let down = |i: u32| Stroke {
            offset_ticks: i * q,
            direction: StrokeDirection::Down,
            accent: false,
        };
        let pattern = StrumPattern::new(4 * q, (0..4).map(down).collect()).unwrap();
        let mut run = folk_run("Am F|C G", 2, TimeSignature::FOUR_FOUR, 4.7);
        run.style = ChordStyle::Strum { pattern, spread_ms: 20 };
        let (sent, _) = run.go();
        let am: &[u8] = &[57, 60, 64];
        let f: &[u8] = &[53, 57, 60];
        let c: &[u8] = &[48, 52, 55];
        let g: &[u8] = &[55, 59, 62];
        // Quarter strokes: Am then F in the first bar, C then G in the second.
        let strokes: [(f64, &[u8]); 8] =
            [(0.0, am), (0.6, am), (1.2, f), (1.8, f), (2.4, c), (3.0, c), (3.6, g), (4.2, g)];
        assert_events(&events(&sent), &stroke_events(&strokes, SPREAD));
    }

    #[test]
    fn a_pattern_longer_than_the_measure_is_cut_at_its_end() {
        // In 3/4 (1.8 s a bar) the folk pattern's last two strokes are past the bar.
        let (sent, _) = folk_run("Am|F", 2, TimeSignature::THREE_FOUR, 3.7).go();
        let am: &[u8] = &[57, 60, 64];
        let am_up: &[u8] = &[64, 60, 57];
        let f: &[u8] = &[53, 57, 60];
        let f_up: &[u8] = &[60, 57, 53];
        let strokes: [(f64, &[u8]); 9] = [
            (0.0, am),
            (0.6, am),
            (0.9, am_up),
            (1.5, am_up),
            (1.8, f),
            (2.4, f),
            (2.7, f_up),
            (3.3, f_up),
            (3.6, am),
        ];
        assert_events(&events(&sent), &stroke_events(&strokes, SPREAD));
    }

    #[test]
    fn stopping_mid_stroke_drops_the_notes_not_yet_sounded() {
        let run = Run {
            actions: &[(0.61, Action::Stop)],
            ..folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 1.5)
        };
        let (sent, _) = run.go();
        let ev = events(&sent);
        // The second stroke's first note sounds; its 20 ms and 40 ms notes do not.
        let ons: Vec<u8> = ev.iter().filter(|e| e.1).map(|e| e.2).collect();
        assert_eq!(ons, vec![57, 60, 64, 57]);
        let mut sounding = [false; 128];
        for (_, on, n) in &ev {
            sounding[usize::from(*n)] = *on;
        }
        assert!(sounding.iter().all(|s| !s), "stuck notes: {:?}", shown(&ev));
    }

    #[test]
    fn chord_pad_off_silences_the_strummed_pad_only() {
        let (on_sent, heard) = folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 2.0).go();
        let off = Run { chord_pad: false, ..folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 2.0) };
        let (off_sent, silent) = off.go();
        assert!(heard.iter().any(|s| s.abs() > 0.01));
        assert!(silent.iter().all(|s| *s == 0.0));
        assert_eq!(events(&on_sent), events(&off_sent));
        assert!(!events(&off_sent).is_empty());
    }

    #[test]
    fn no_stroke_is_sent_during_the_count_in() {
        let run = Run { count_in: true, ..folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 2.9) };
        let (sent, _) = run.go();
        let am: &[u8] = &[57, 60, 64];
        // The first stroke is the first bar's, after the count-in's 2.4 s.
        assert_events(&events(&sent), &stroke_events(&[(2.4, am)], SPREAD));
    }

    #[test]
    fn removing_the_chords_mid_strum_ends_the_notes() {
        let run = Run {
            actions: &[(0.7, Action::RemoveChords)],
            ..folk_run("Am|F", 2, TimeSignature::FOUR_FOUR, 3.0)
        };
        let (sent, _) = run.go();
        let ev = events(&sent);
        let mut sounding = [false; 128];
        for (_, on, n) in &ev {
            sounding[usize::from(*n)] = *on;
        }
        assert!(sounding.iter().all(|s| !s), "stuck notes: {:?}", shown(&ev));
        assert!(ev.iter().all(|(t, on, _)| !on || *t < 0.7 + L + 0.05), "{:?}", shown(&ev));
    }

    /// Writes the folk pattern over Am|F|C|G, as the pad sounds it, to the file
    /// named by `GROOPH_WAV`. Run by hand:
    /// `GROOPH_WAV=/tmp/x.wav cargo test -p grooph-audio -- --ignored render_folk_wav`.
    #[test]
    #[ignore = "writes a file; run by hand"]
    fn render_folk_wav() {
        let path = std::env::var("GROOPH_WAV").expect("set GROOPH_WAV to the file to write");
        let (_, samples) = folk_run("Am|F|C|G", 4, TimeSignature::FOUR_FOUR, 9.8).go();
        let pcm: Vec<i16> =
            samples.iter().map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16).collect();
        std::fs::write(path, crate::wav::encode_pcm16(RATE, 1, &pcm)).unwrap();
    }
}
