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

use crate::sounds::Level;
use grooph_clock::now_seconds;
use grooph_measure::{Instrument, Technique};
use grooph_midi::TimedMidiSink;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
/// A drum hit of each level. Its record's note field is the hit's slot (see
/// [`drum_slot`]), and the pump sends it as the drum map's note.
const KIND_DRUM_SOFT: u64 = 5;
const KIND_DRUM_NORMAL: u64 = 6;
const KIND_DRUM_STRONG: u64 = 7;
const KIND_BITS: u32 = 3;
const NOTE_BITS: u32 = 7;
const SAMPLE_SHIFT: u32 = KIND_BITS + NOTE_BITS;

/// Drum slots: one per instrument and technique, see [`drum_slot`].
const DRUM_SLOTS: usize = 1 << NOTE_BITS;
/// Techniques a slot is numbered by (there are eight, see `Technique`).
const TECHNIQUES: usize = 8;
const _: () = assert!(Instrument::COUNT * TECHNIQUES <= DRUM_SLOTS);

/// Gate of a drum note (s): its note-off follows its note-on by this. Drum
/// sounds are one-shots, so the gate only ends the note for the receiver.
const DRUM_GATE_S: f64 = 0.03;
/// Velocity of a normal drum hit; an accent is [`accented_velocity`] of it.
const DRUM_VELOCITY: u8 = 100;
/// Velocity of a ghost (soft) drum hit.
const DRUM_SOFT_VELOCITY: u8 = 50;

/// Record for a note of `sample`: a note-on or note-off of `note`.
pub(crate) fn note_record(on: bool, note: u8, sample: u64) -> u64 {
    let kind = if on { KIND_NOTE_ON } else { KIND_NOTE_OFF };
    kind | (u64::from(note & 0x7F) << KIND_BITS) | (sample << SAMPLE_SHIFT)
}

/// The slot of a drum hit: the instrument and technique it plays.
fn drum_slot(instrument: Instrument, technique: Technique) -> u8 {
    (instrument as usize * TECHNIQUES + technique as usize) as u8
}

/// Record for a drum hit of `level` on `instrument` and `technique` at `sample`.
pub(crate) fn drum_record(
    level: Level,
    instrument: Instrument,
    technique: Technique,
    sample: u64,
) -> u64 {
    let kind = match level {
        Level::Strong => KIND_DRUM_STRONG,
        Level::Normal => KIND_DRUM_NORMAL,
        Level::Soft => KIND_DRUM_SOFT,
    };
    kind | (u64::from(drum_slot(instrument, technique)) << KIND_BITS) | (sample << SAMPLE_SHIFT)
}

/// The notes a kit is sent as: the drum channel, the channel of each
/// instrument (the drum channel unless routed, see
/// [`DrumNotes::with_instrument_channels`]), and for each instrument and
/// technique the note it is sent on (none: not sent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrumNotes {
    channel: u8,
    /// The channel of each instrument's notes, by [`Instrument`] index.
    channels: [u8; Instrument::COUNT],
    notes: [Option<u8>; DRUM_SLOTS],
}

impl DrumNotes {
    /// The notes for `entries` of a drum map, `(instrument, technique, note)`
    /// in the map's order on `channel` (0 to 15). A combination is sent on
    /// the first note listed for it.
    pub fn new(
        channel: u8,
        entries: impl IntoIterator<Item = (Instrument, Technique, u8)>,
    ) -> Self {
        let mut notes = [None; DRUM_SLOTS];
        for (instrument, technique, note) in entries {
            let slot = &mut notes[usize::from(drum_slot(instrument, technique))];
            if slot.is_none() {
                *slot = Some(note & 0x7F);
            }
        }
        let channel = channel & 0x0F;
        Self { channel, channels: [channel; Instrument::COUNT], notes }
    }

    /// The same notes, with each instrument in `channels` (0 to 15) sent on
    /// its own channel; the others stay on the drum channel.
    pub fn with_instrument_channels(
        mut self,
        channels: impl IntoIterator<Item = (Instrument, u8)>,
    ) -> Self {
        for (instrument, channel) in channels {
            self.channels[instrument as usize] = channel & 0x0F;
        }
        self
    }

    /// The channel `slot`'s instrument's notes are sent on.
    fn slot_channel(&self, slot: u8) -> u8 {
        self.channels[usize::from(slot) / TECHNIQUES]
    }

    /// The channels the drum notes go out on, one bit per channel: the drum
    /// channel always, and every instrument's channel that has a note.
    pub fn channels_used(&self) -> u16 {
        let used = self
            .notes
            .iter()
            .enumerate()
            .filter(|(_, note)| note.is_some())
            .fold(0u16, |used, (slot, _)| used | 1 << self.slot_channel(slot as u8));
        used | 1 << self.channel
    }

    /// The note `instrument` played with `technique` is sent on, if any.
    pub fn note_of(&self, instrument: Instrument, technique: Technique) -> Option<u8> {
        self.notes[usize::from(drum_slot(instrument, technique))]
    }

    /// The channel the drum notes are sent on (0 to 15).
    pub fn channel(&self) -> u8 {
        self.channel
    }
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
    /// The drum notes, when the drum score goes out as MIDI too.
    drums: Option<DrumNotes>,
    /// The sink of the drum port, when it is not the chords' (see [`DrumMidi`]).
    drum_sink: Option<Box<dyn TimedMidiSink>>,
    /// A new drum setting from the app, taken at the next drain (see
    /// [`ChordMidi::set_drums`]).
    drum_update: DrumUpdate,
    /// The records of the drain in progress, kept to reuse the buffer.
    batch: Vec<u64>,
}

/// Where the kit's hits go: their notes, and the sink of the drum port.
/// Without one (`own_port` None) they go to the chords' sink, the drum port
/// being the chords'. A sink that is lost sends nothing, and leaves the
/// other one alone.
pub struct DrumMidi {
    pub notes: DrumNotes,
    pub own_port: Option<Box<dyn TimedMidiSink>>,
}

/// All notes off on every channel of `channels` (one bit per channel).
fn all_notes_off_of(sink: &mut dyn TimedMidiSink, channels: u16) {
    for channel in 0..16u8 {
        if channels & (1 << channel) != 0 {
            sink.all_notes_off(channel);
        }
    }
}

/// The sink a drum message goes to: the drum port's, else the chords'.
fn drum_target<'a>(
    own: &'a mut Option<Box<dyn TimedMidiSink>>,
    chords: &'a mut Box<dyn TimedMidiSink>,
) -> &'a mut dyn TimedMidiSink {
    match own {
        Some(sink) => sink.as_mut(),
        None => chords.as_mut(),
    }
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
            drums: None,
            drum_sink: None,
            drum_update: Arc::default(),
            batch: Vec::with_capacity(CAPACITY),
        }
    }

    /// Send what the audio thread has written, given the app clock `now`.
    /// Records are handled in the order they were written, so each note is
    /// timed by the anchor before it.
    pub(crate) fn drain(&mut self, now: f64) {
        self.take_drum_update();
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
                KIND_DRUM_SOFT | KIND_DRUM_NORMAL | KIND_DRUM_STRONG => {
                    // Before the first anchor there is no time yet (see below).
                    let Some(anchor) = self.anchor else { continue };
                    let at = Self::time_of(anchor, sample, rate, trim);
                    self.send_drum(kind, note, at);
                }
                _ => {
                    // Notes before the first anchor have no time yet; a source
                    // always writes an anchor first.
                    let Some(anchor) = self.anchor else { continue };
                    let at = Self::time_of(anchor, sample, rate, trim);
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

    /// The app-clock time of `sample` by `anchor`, with the trim.
    fn time_of(anchor: Anchor, sample: u64, rate: f64, trim: f64) -> f64 {
        anchor.time + (sample as f64 - anchor.sample as f64) / rate + anchor.lead + trim
    }

    /// Takes a drum setting the app left for the pump, if it is free to read.
    /// It is applied at this drain: the chord notes are not touched.
    fn take_drum_update(&mut self) {
        let update = {
            let Ok(mut slot) = self.drum_update.try_lock() else { return };
            slot.take()
        };
        if let Some(drums) = update {
            self.apply_drums(drums);
        }
    }

    /// Makes `drums` the drum setting. The notes still sounding on the drum
    /// channel of the old setting's port end first.
    fn apply_drums(&mut self, drums: Option<DrumMidi>) {
        if let Some(old) = self.drums.take() {
            all_notes_off_of(drum_target(&mut self.drum_sink, &mut self.sink), old.channels_used());
        }
        self.drum_sink = None;
        if let Some(drums) = drums {
            self.drums = Some(drums.notes);
            self.drum_sink = drums.own_port;
        }
    }

    /// Sends a drum hit of `kind` on the drum slot `slot` at `at`, with its
    /// note-off a gate later. A slot the drum map does not send is dropped.
    fn send_drum(&mut self, kind: u64, slot: u8, at: f64) {
        let Some(drums) = self.drums else { return };
        let Some(note) = drums.notes[usize::from(slot)] else { return };
        let velocity = match kind {
            KIND_DRUM_STRONG => accented_velocity(DRUM_VELOCITY),
            KIND_DRUM_SOFT => DRUM_SOFT_VELOCITY,
            _ => DRUM_VELOCITY,
        };
        let sink = drum_target(&mut self.drum_sink, &mut self.sink);
        let channel = drums.slot_channel(slot);
        sink.send_at(at, &[0x90 | channel, note, velocity]);
        sink.send_at(at + DRUM_GATE_S, &[0x80 | channel, note, 0]);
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
        if let Some(drums) = self.drums {
            all_notes_off_of(
                drum_target(&mut self.drum_sink, &mut self.sink),
                drums.channels_used(),
            );
        }
    }
}

impl Drop for ChordMidiPump {
    fn drop(&mut self) {
        self.silence(now_seconds());
    }
}

/// How the pump runs: on a thread of its own, or called by the app's frame.
enum Driver {
    /// Boxed: the pump is much larger than the thread's handles.
    Frame(Box<ChordMidiPump>),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code, reason = "no threads on the web"))]
    Thread { stop: Arc<AtomicBool>, thread: Option<JoinHandle<()>> },
}

/// A pump for one sink, with its driver. Dropping it silences the sink.
pub(crate) struct ChordMidi {
    ring: Arc<MidiRing>,
    driver: Driver,
    /// The pump's drum setting (see [`ChordMidi::set_drums`]).
    drum_update: DrumUpdate,
}

/// A drum setting for the pump: `Some(setting)` once set, taken by the pump.
type DrumUpdate = Arc<Mutex<Option<Option<DrumMidi>>>>;

fn lock_update(update: &DrumUpdate) -> MutexGuard<'_, Option<Option<DrumMidi>>> {
    update.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ChordMidi {
    /// The pump for `sink`; on a thread when `threaded`, else driven by
    /// [`ChordMidi::drain`].
    pub(crate) fn new(
        ring: Arc<MidiRing>,
        sink: Box<dyn TimedMidiSink>,
        channel: u8,
        velocity: u8,
        drums: Option<DrumMidi>,
        threaded: bool,
    ) -> Self {
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), sink, channel, velocity);
        pump.apply_drums(drums);
        let drum_update = Arc::clone(&pump.drum_update);
        let driver = if threaded { spawn(pump) } else { Driver::Frame(Box::new(pump)) };
        Self { ring, driver, drum_update }
    }

    /// Sets the drum setting (None: no drum MIDI) at the pump's next drain.
    /// The chord notes are not restarted.
    pub(crate) fn set_drums(&self, drums: Option<DrumMidi>) {
        *lock_update(&self.drum_update) = Some(drums);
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
    Driver::Frame(Box::new(pump))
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
        let hit = |level| drum_record(level, Instrument::Snare, Technique::Rimshot, 5);
        let slot = u64::from(drum_slot(Instrument::Snare, Technique::Rimshot));
        assert_eq!(decode(hit(Level::Soft)), (KIND_DRUM_SOFT, slot as u8, 5));
        assert_eq!(decode(hit(Level::Normal)), (KIND_DRUM_NORMAL, slot as u8, 5));
        assert_eq!(decode(hit(Level::Strong)), (KIND_DRUM_STRONG, slot as u8, 5));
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
        audio.set_chord_midi(Some(Box::new(Fake(Arc::clone(&log)))), 0, 100, None);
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
            audio.set_chord_midi(Some(Box::new(Fake(Arc::clone(&log)))), 0, 100, None);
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

    /// The drum map the drum tests send with: channel 10, a kick, a snare,
    /// its rimshot, the closed and open hi-hats and the ride.
    fn kit_notes() -> DrumNotes {
        use Instrument::*;
        use Technique::*;
        DrumNotes::new(
            9,
            [
                (Kick, Normal, 36),
                (Snare, Normal, 38),
                (Snare, Rimshot, 40),
                (HiHat, Closed, 42),
                (HiHat, Open, 46),
                (Ride, Normal, 51),
            ],
        )
    }

    #[test]
    fn a_combination_is_sent_on_the_first_note_of_the_map_for_it() {
        use Instrument::*;
        use Technique::*;
        // 22 is listed before 42 in the map's order only if it comes first.
        let drums = DrumNotes::new(
            15,
            [(HiHat, Closed, 42), (HiHat, Closed, 22), (Kick, Normal, 36), (Kick, Normal, 35)],
        );
        assert_eq!(drums.channel(), 15);
        assert_eq!(drums.note_of(HiHat, Closed), Some(42));
        assert_eq!(drums.note_of(Kick, Normal), Some(36));
        assert_eq!(drums.note_of(Snare, Normal), None);
        assert_eq!(DrumNotes::new(16, []).channel(), 0);
    }

    #[test]
    fn every_instrument_and_technique_has_its_own_slot() {
        let mut seen = std::collections::HashSet::new();
        for instrument in Instrument::ALL {
            for technique in [
                Technique::Normal,
                Technique::Open,
                Technique::HalfOpen,
                Technique::Closed,
                Technique::CrossStick,
                Technique::Rimshot,
                Technique::Bell,
                Technique::Choke,
            ] {
                assert!(seen.insert(drum_slot(instrument, technique)));
            }
        }
        assert!(seen.iter().all(|&slot| usize::from(slot) < DRUM_SLOTS));
    }

    /// The drum note-ons and note-offs of a log (channel 10 is 9 on the wire):
    /// (time, note-on?, note, velocity).
    fn drum_events(sent: &[Sent]) -> Vec<(f64, bool, u8, u8)> {
        sent.iter()
            .filter_map(|s| match s {
                Sent::At(t, bytes) if bytes[0] & 0x0F == 9 && bytes[0] & 0xF0 == 0x90 => {
                    Some((*t, true, bytes[1], bytes[2]))
                }
                Sent::At(t, bytes) if bytes[0] & 0x0F == 9 && bytes[0] & 0xF0 == 0x80 => {
                    Some((*t, false, bytes[1], bytes[2]))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_drum_hit_is_sent_at_its_time_with_a_velocity_by_level_and_a_short_gate() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        pump.drums = Some(kit_notes());
        ring.set_rate(1000);
        ring.push(anchor_record(0));
        ring.push(drum_record(Level::Strong, Instrument::Kick, Technique::Normal, 100));
        ring.push(drum_record(Level::Normal, Instrument::Snare, Technique::Normal, 200));
        ring.push(drum_record(Level::Soft, Instrument::Snare, Technique::Normal, 300));
        // A slot the map does not send is dropped.
        ring.push(drum_record(Level::Normal, Instrument::Crash, Technique::Normal, 400));
        pump.drain(10.0);
        let sent = log.lock().unwrap();
        let ev = drum_events(&sent);
        assert_eq!(
            ev,
            [
                (10.1 + L, true, 36, accented_velocity(DRUM_VELOCITY)),
                (10.1 + L + DRUM_GATE_S, false, 36, 0),
                (10.2 + L, true, 38, DRUM_VELOCITY),
                (10.2 + L + DRUM_GATE_S, false, 38, 0),
                (10.3 + L, true, 38, DRUM_SOFT_VELOCITY),
                (10.3 + L + DRUM_GATE_S, false, 38, 0),
            ]
            .map(|(t, on, n, v)| (t, on, n, v)),
        );
        // Chord notes are untouched by drum hits.
        assert!(sent.iter().all(|s| match s {
            Sent::At(_, bytes) => bytes[0] & 0x0F == 9,
            Sent::AllOff(c) => *c == 9,
        }));
    }

    #[test]
    fn without_drum_notes_no_drum_hit_is_sent() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        ring.set_rate(1000);
        ring.push(anchor_record(0));
        ring.push(drum_record(Level::Normal, Instrument::Kick, Technique::Normal, 100));
        pump.drain(10.0);
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn silencing_also_ends_the_drum_channel() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 0, 100);
        pump.drums = Some(kit_notes());
        ring.silence.store(true, Ordering::Relaxed);
        pump.drain(1.0);
        assert_eq!(*log.lock().unwrap(), [Sent::AllOff(0), Sent::AllOff(9)]);
    }

    /// The kit of [`kit_notes`], with the kick on channel 1, the snare on 2
    /// and the hi-hat on 3 (0-based 0, 1, 2); the ride stays on channel 10.
    fn routed_kit() -> DrumNotes {
        kit_notes().with_instrument_channels([
            (Instrument::Kick, 0),
            (Instrument::Snare, 1),
            (Instrument::HiHat, 2),
        ])
    }

    #[test]
    fn each_instrument_is_sent_on_its_own_channel_and_the_rest_on_the_drum_channel() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 5, 100);
        pump.drums = Some(routed_kit());
        ring.set_rate(1000);
        ring.push(anchor_record(0));
        ring.push(drum_record(Level::Normal, Instrument::Kick, Technique::Normal, 100));
        ring.push(drum_record(Level::Normal, Instrument::Snare, Technique::Normal, 200));
        ring.push(drum_record(Level::Normal, Instrument::HiHat, Technique::Closed, 300));
        ring.push(drum_record(Level::Normal, Instrument::Ride, Technique::Normal, 400));
        pump.drain(10.0);
        let sent = log.lock().unwrap();
        // (note, channel) of each note-on.
        let ons: Vec<(u8, u8)> = sent
            .iter()
            .filter_map(|s| match s {
                Sent::At(_, b) if b[0] & 0xF0 == 0x90 => Some((b[1], b[0] & 0x0F)),
                _ => None,
            })
            .collect();
        assert_eq!(ons, [(36, 0), (38, 1), (42, 2), (51, 9)], "{sent:?}");
        // Each note-off is on the channel of its note-on.
        let offs: Vec<(u8, u8)> = sent
            .iter()
            .filter_map(|s| match s {
                Sent::At(_, b) if b[0] & 0xF0 == 0x80 => Some((b[1], b[0] & 0x0F)),
                _ => None,
            })
            .collect();
        assert_eq!(offs, ons);
    }

    #[test]
    fn routing_nothing_is_the_kit_as_before() {
        assert_eq!(kit_notes().with_instrument_channels([]), kit_notes());
        assert_eq!(kit_notes().channels_used(), 1 << 9);
        assert_eq!(routed_kit().channels_used(), (1 << 0) | (1 << 1) | (1 << 2) | (1 << 9));
    }

    #[test]
    fn silencing_ends_every_channel_the_drum_notes_use() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 5, 100);
        pump.drums = Some(routed_kit());
        ring.silence.store(true, Ordering::Relaxed);
        pump.drain(1.0);
        assert_eq!(
            *log.lock().unwrap(),
            [Sent::AllOff(5), Sent::AllOff(0), Sent::AllOff(1), Sent::AllOff(2), Sent::AllOff(9)],
        );
    }

    #[test]
    fn switching_the_drums_off_ends_every_channel_the_old_notes_used() {
        let ring = Arc::new(MidiRing::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pump = ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(log.clone())), 5, 100);
        pump.drums = Some(routed_kit());
        pump.apply_drums(None);
        assert_eq!(
            *log.lock().unwrap(),
            [Sent::AllOff(0), Sent::AllOff(1), Sent::AllOff(2), Sent::AllOff(9)],
        );
    }

    /// Plays `notation` as the score, with `options`, for `seconds`, the drum
    /// notes `drums` (none: no drum MIDI). Returns the MIDI log.
    fn kit_run(
        notation: &str,
        options: PlaybackOptions,
        seconds: f64,
        drums: Option<DrumNotes>,
    ) -> Vec<Sent> {
        kit_run_at(notation, options, seconds, drums, None)
    }

    /// [`kit_run`] with the external sync tempo `ratio` (see `Audio::set_sync_tempo`).
    fn kit_run_at(
        notation: &str,
        options: PlaybackOptions,
        seconds: f64,
        drums: Option<DrumNotes>,
        ratio: Option<f64>,
    ) -> Vec<Sent> {
        let score = grooph_measure::notation::parse_score(notation).unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut audio = Audio::new(BPM).unwrap();
        audio.skip_output = true;
        audio.set_audio_settings(AudioSettings { metronome_muted: true, ..Default::default() });
        audio.set_playback_options(options);
        let drums = drums.map(|notes| DrumMidi { notes, own_port: None });
        audio.set_chord_midi(Some(Box::new(Fake(Arc::clone(&log)))), 0, 100, drums);
        audio.set_sync_tempo(ratio);
        audio.update(&PlayerState::Playing, BPM, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        let total = (seconds * f64::from(RATE)) as usize;
        for n in 0..total {
            let now = n as f64 / f64::from(RATE);
            source.next();
            if n % 1024 == 0 {
                audio.pump_chord_midi(now);
            }
        }
        audio.pump_chord_midi(total as f64 / f64::from(RATE));
        std::mem::take(&mut *log.lock().unwrap())
    }

    #[test]
    fn kit_hits_go_out_when_the_click_plays_them_with_their_level_at_100_bpm() {
        // One bar of 4/4 at 100 bpm (a beat is 0.6 s): a strong kick, a normal
        // snare, a ghost snare and a normal snare.
        let sent =
            kit_run("4/4 >K:q S:q (S):q S:q", PlaybackOptions::default(), 2.3, Some(kit_notes()));
        let accent = accented_velocity(DRUM_VELOCITY);
        let ev = drum_events(&sent);
        let ons: Vec<(f64, u8, u8)> =
            ev.iter().filter(|e| e.1).map(|&(t, _, n, v)| (t, n, v)).collect();
        assert_eq!(
            ons.iter().map(|&(_, n, v)| (n, v)).collect::<Vec<_>>(),
            [(36, accent), (38, DRUM_VELOCITY), (38, DRUM_SOFT_VELOCITY), (38, DRUM_VELOCITY)]
        );
        for (got, want) in ons.iter().zip([0.0, 0.6, 1.2, 1.8]) {
            assert!((got.0 - (want + L)).abs() < 0.002, "{got:?} vs {want}");
        }
        // Each note ends a gate after it begins.
        for (on, off) in ev.iter().filter(|e| e.1).zip(ev.iter().filter(|e| !e.1)) {
            assert!((off.0 - on.0 - DRUM_GATE_S).abs() < 1e-9);
            assert_eq!(off.2, on.2);
        }
    }

    #[test]
    fn kit_hits_under_a_sync_tempo_stay_on_the_grid_of_the_steered_cursor() {
        // The clock sets the tempo: at a ratio of 1.25 to 100 bpm a beat is
        // 0.48 s, not 0.6 s, and the hits fall on that grid (the drum notes
        // are timed by their sample, which the steered cursor decides).
        let sent = kit_run_at(
            "4/4 >K:q S:q (S):q S:q",
            PlaybackOptions::default(),
            2.0,
            Some(kit_notes()),
            Some(1.25),
        );
        let ons: Vec<f64> = drum_events(&sent).iter().filter(|e| e.1).map(|e| e.0).collect();
        assert!(ons.len() >= 4, "{ons:?}");
        for (got, want) in ons.iter().zip([0.0, 0.48, 0.96, 1.44]) {
            assert!((got - (want + L)).abs() < 0.002, "{got} vs {want}");
        }
    }

    #[test]
    fn a_kit_score_without_drum_notes_sends_no_drum_hits() {
        let sent = kit_run("4/4 >K:q S:q K:q S:q", PlaybackOptions::default(), 2.0, None);
        assert!(drum_events(&sent).is_empty());
    }

    #[test]
    fn a_rhythm_without_kit_heads_sends_no_drum_hits() {
        // Rhythm heads play the click's rhythm voice, not a drum of the kit.
        let sent = kit_run("4/4 q q q q", PlaybackOptions::default(), 2.5, Some(kit_notes()));
        assert!(drum_events(&sent).is_empty());
    }

    #[test]
    fn a_looped_range_repeats_its_hits_at_the_range_s_times() {
        use grooph_measure::BarRange;
        // Bar 1 is a kick on every beat, bar 2 a kick on beat 4 only. Playing
        // bar 2 alone, the kick sounds on beat 4 of each pass: 1.8 s, then
        // every 2.4 s (bar 1 is never played).
        let options = PlaybackOptions { range: BarRange::new(2, 2), ..Default::default() };
        let sent =
            kit_run("4/4 K:q K:q K:q K:q | r:q r:q r:q K:q", options, 8.0, Some(kit_notes()));
        let times: Vec<f64> = drum_events(&sent).iter().filter(|e| e.1).map(|e| e.0).collect();
        let want = [1.8, 4.2, 6.6];
        assert_eq!(times.len(), want.len(), "{times:?}");
        for (got, want) in times.iter().zip(want) {
            assert!((got - (want + L)).abs() < 0.002, "{got} vs {want}");
        }
    }

    #[test]
    fn swung_eighths_are_sent_as_they_sound() {
        use grooph_measure::swing::{Swing, SwingUnit};
        // Eighths at 100 bpm: the offbeat of each beat sounds at 75 % of the
        // beat, 0.45 s, not 0.3 s.
        let options = PlaybackOptions {
            swing: Swing { unit: SwingUnit::Eighths, percent: 75 },
            ..Default::default()
        };
        let sent =
            kit_run("4/4 Hc:e Hc:e Hc:e Hc:e Hc:e Hc:e Hc:e Hc:e", options, 2.4, Some(kit_notes()));
        let times: Vec<f64> =
            drum_events(&sent).iter().filter(|e| e.1 && e.2 == 42).map(|e| e.0).collect();
        let want = [0.0, 0.45, 0.6, 1.05, 1.2, 1.65, 1.8, 2.25];
        assert_eq!(times.len(), want.len(), "{times:?}");
        for (got, want) in times.iter().zip(want) {
            assert!((got - (want + L)).abs() < 0.002, "{got} vs {want}");
        }
    }

    /// A port that is gone: it sends nothing.
    struct Lost;

    impl TimedMidiSink for Lost {
        fn send_at(&mut self, _at_seconds: f64, _bytes: &[u8]) {}
        fn all_notes_off(&mut self, _channel: u8) {}
    }

    /// The channel of each message of a log (a turn-off's channel for
    /// `AllOff`), in order.
    fn channels(sent: &[Sent]) -> Vec<u8> {
        sent.iter()
            .map(|s| match s {
                Sent::At(_, bytes) => bytes[0] & 0x0F,
                Sent::AllOff(channel) => *channel,
            })
            .collect()
    }

    /// A pump for chords on channel 0 and the kit's drum notes on channel 9,
    /// with the drum port `drum_sink` (None: the chords' port), and a ring
    /// with a chord note and a kick at sample 100.
    fn routed_pump(
        drum_sink: Option<Box<dyn TimedMidiSink>>,
        chords: &Arc<Mutex<Vec<Sent>>>,
    ) -> (Arc<MidiRing>, ChordMidiPump) {
        let ring = Arc::new(MidiRing::new());
        let mut pump =
            ChordMidiPump::new(Arc::clone(&ring), Box::new(Fake(chords.clone())), 0, 100);
        pump.drums = Some(kit_notes());
        pump.drum_sink = drum_sink;
        ring.set_rate(1000);
        ring.push(anchor_record(0));
        ring.push(note_record(true, 60, 100));
        ring.push(drum_record(Level::Normal, Instrument::Kick, Technique::Normal, 200));
        (ring, pump)
    }

    #[test]
    fn a_drum_hit_goes_to_the_drum_port_on_its_channel_and_a_chord_to_the_chord_port() {
        let chords = Arc::new(Mutex::new(Vec::new()));
        let drums = Arc::new(Mutex::new(Vec::new()));
        let (_ring, mut pump) = routed_pump(Some(Box::new(Fake(drums.clone()))), &chords);
        pump.drain(10.0);
        let chord_log = chords.lock().unwrap();
        let drum_log = drums.lock().unwrap();
        assert_eq!(chord_log.len(), 1, "{chord_log:?}");
        assert!(matches!(&chord_log[0], Sent::At(_, b) if b[..2] == [0x90, 60]));
        assert_eq!(channels(&chord_log), [0]);
        // A note-on and its note-off, on the drum channel only.
        assert_eq!(drum_log.len(), 2, "{drum_log:?}");
        assert!(matches!(&drum_log[0], Sent::At(_, b) if b[..2] == [0x99, 36]));
        assert!(matches!(&drum_log[1], Sent::At(_, b) if b[..2] == [0x89, 36]));
        assert_eq!(channels(&drum_log), [9, 9]);
    }

    #[test]
    fn without_a_drum_port_the_drum_hits_share_the_chords_connection() {
        let chords = Arc::new(Mutex::new(Vec::new()));
        let (_ring, mut pump) = routed_pump(None, &chords);
        pump.drain(10.0);
        let log = chords.lock().unwrap();
        assert_eq!(channels(&log), [0, 9, 9], "{log:?}");
    }

    #[test]
    fn silencing_ends_each_channel_on_its_own_port() {
        let chords = Arc::new(Mutex::new(Vec::new()));
        let drums = Arc::new(Mutex::new(Vec::new()));
        let (ring, mut pump) = routed_pump(Some(Box::new(Fake(drums.clone()))), &chords);
        pump.drain(10.0);
        ring.silence.store(true, Ordering::Relaxed);
        pump.drain(11.0);
        let chord_log = chords.lock().unwrap();
        let drum_log = drums.lock().unwrap();
        assert!(chord_log.contains(&Sent::AllOff(0)), "{chord_log:?}");
        assert!(!chord_log.contains(&Sent::AllOff(9)), "{chord_log:?}");
        assert!(drum_log.contains(&Sent::AllOff(9)), "{drum_log:?}");
        assert!(!drum_log.contains(&Sent::AllOff(0)), "{drum_log:?}");
    }

    #[test]
    fn a_lost_drum_port_leaves_the_chords_playing_and_their_turn_off_sent() {
        let chords = Arc::new(Mutex::new(Vec::new()));
        let (ring, mut pump) = routed_pump(Some(Box::new(Lost)), &chords);
        pump.drain(10.0);
        ring.silence.store(true, Ordering::Relaxed);
        pump.drain(11.0);
        let log = chords.lock().unwrap();
        assert!(log.iter().any(|s| matches!(s, Sent::At(_, b) if b[..2] == [0x90, 60])));
        assert!(log.contains(&Sent::At(11.0, vec![0x80, 60, 0])), "{log:?}");
        assert!(log.iter().all(|s| channels(std::slice::from_ref(s))[0] == 0), "{log:?}");
    }

    #[test]
    fn a_kit_on_its_own_port_and_chords_through_one_audio_timing() {
        // The chords of Am and a kick on each beat, with the drums on their
        // own port: the chords stay on channel 0 of the chord port, the kit
        // on channel 9 of the drum port, timed by the same playout clock.
        let score = grooph_measure::notation::parse_score("4/4 K:q K:q K:q K:q").unwrap();
        let chords = Arc::new(Mutex::new(Vec::new()));
        let drums = Arc::new(Mutex::new(Vec::new()));
        let mut audio = Audio::new(BPM).unwrap();
        audio.skip_output = true;
        audio.set_audio_settings(AudioSettings { metronome_muted: true, ..Default::default() });
        audio.set_playback_options(PlaybackOptions {
            played: Played::Score,
            chords: Some(ChordProgression::parse("Am").unwrap()),
            ..Default::default()
        });
        let own = DrumMidi { notes: kit_notes(), own_port: Some(Box::new(Fake(drums.clone()))) };
        audio.set_chord_midi(Some(Box::new(Fake(chords.clone()))), 0, 100, Some(own));
        audio.update(&PlayerState::Playing, BPM, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        for n in 0..(3.0 * f64::from(RATE)) as usize {
            source.next();
            if n % 1024 == 0 {
                audio.pump_chord_midi(n as f64 / f64::from(RATE));
            }
        }
        audio.pump_chord_midi(3.0);
        let chord_log = chords.lock().unwrap();
        let drum_log = drums.lock().unwrap();
        assert!(!drum_log.is_empty() && !chord_log.is_empty());
        assert!(channels(&chord_log).iter().all(|&c| c == 0), "{chord_log:?}");
        assert!(channels(&drum_log).iter().all(|&c| c == 9), "{drum_log:?}");
        // A kick on each beat: 0, 0.6, 1.2, 1.8 and 2.4 s.
        assert_eq!(drum_events(&drum_log).iter().filter(|e| e.1).count(), 5);
    }

    #[test]
    fn switching_the_drums_leaves_the_chord_notes_and_ends_the_old_drum_channel() {
        // A chord starts, the drums switch from port A to port B, the chord
        // ends after. The chords are sent through the switch unchanged.
        let ring = Arc::new(MidiRing::new());
        ring.set_rate(1000);
        let chords = Arc::new(Mutex::new(Vec::new()));
        let drums_a = Arc::new(Mutex::new(Vec::new()));
        let drums_b = Arc::new(Mutex::new(Vec::new()));
        let own = |log: &Arc<Mutex<Vec<Sent>>>| DrumMidi {
            notes: kit_notes(),
            own_port: Some(Box::new(Fake(log.clone()))),
        };
        let mut chord_midi = ChordMidi::new(
            Arc::clone(&ring),
            Box::new(Fake(chords.clone())),
            0,
            100,
            Some(own(&drums_a)),
            false,
        );
        ring.push(anchor_record(0));
        ring.push(note_record(true, 60, 100));
        ring.push(drum_record(Level::Normal, Instrument::Kick, Technique::Normal, 100));
        chord_midi.drain(10.0);
        chord_midi.set_drums(Some(own(&drums_b)));
        ring.push(note_record(false, 60, 2000));
        ring.push(drum_record(Level::Normal, Instrument::Snare, Technique::Normal, 2100));
        chord_midi.drain(12.0);
        let chord_log = chords.lock().unwrap();
        let (a, b) = (drums_a.lock().unwrap(), drums_b.lock().unwrap());
        // The chord's note-on, then its note-off after the switch: no turn-off
        // of the chord channel in between.
        assert_eq!(channels(&chord_log), [0, 0], "{chord_log:?}");
        assert!(matches!(&chord_log[1], Sent::At(_, b) if b[..2] == [0x80, 60]));
        // Port A: the kick, then its channel turned off when the setting changed.
        assert!(a.contains(&Sent::AllOff(9)), "{a:?}");
        assert_eq!(drum_events(&a).iter().filter(|e| e.1).count(), 1, "{a:?}");
        // Port B: the snare only.
        assert_eq!(drum_events(&b).len(), 2, "{b:?}");
        assert!(drum_events(&b).iter().all(|e| e.2 == 38), "{b:?}");
    }

    #[test]
    fn switching_the_drums_off_sends_no_more_drum_hits() {
        let ring = Arc::new(MidiRing::new());
        ring.set_rate(1000);
        let chords = Arc::new(Mutex::new(Vec::new()));
        let mut chord_midi = ChordMidi::new(
            Arc::clone(&ring),
            Box::new(Fake(chords.clone())),
            0,
            100,
            Some(DrumMidi { notes: kit_notes(), own_port: None }),
            false,
        );
        chord_midi.set_drums(None);
        ring.push(anchor_record(0));
        ring.push(drum_record(Level::Normal, Instrument::Kick, Technique::Normal, 100));
        chord_midi.drain(10.0);
        assert!(drum_events(&chords.lock().unwrap()).is_empty());
    }

    #[test]
    fn drum_midi_needs_chord_midi_to_be_switched_on() {
        let mut audio = Audio::new(BPM).unwrap();
        audio.set_drum_midi(Some(DrumMidi { notes: kit_notes(), own_port: None }));
        assert!(!audio.shared_state.lock().unwrap().drum_midi_on);
    }
}
