mod midi_out;
mod output;
mod schedule;
mod sounds;
mod tick_source;
mod trainer;
mod voices;
mod wav;

pub use midi_out::{DrumMidi, DrumNotes, MIDI_LATENCY_S};
pub use sounds::Sound;
pub use trainer::{GapClick, GapMode, GapMute, RampEnd, RampUnit, TempoRamp};

use crate::output::Output;
use crate::tick_source::{CountInPlan, TickSource};
use crate::trainer::GapDecider;
use crate::voices::VoiceMixer;
use grooph_measure::chord::ChordProgression;
use grooph_measure::click::ClickBars;
use grooph_measure::generator::Subdivision;
use grooph_measure::grid::DEFAULT_GRID;
use grooph_measure::head::MixerGroup;
use grooph_measure::strum::{ChordStyle, StrokeDirection};
use grooph_measure::swing::Swing;
use grooph_measure::tempo::ScoreTiming;
use grooph_measure::{BarRange, Instrument, Score};
use grooph_midi::TimedMidiSink;
use log::{debug, error, info, trace, warn};
use midi_out::{ChordMidi, MidiRing};
use rodio::source::Function as RodioFunction;
use schedule::{Schedule, SoundType};
use serde::{Deserialize, Serialize};
use std::fmt::{Debug, Formatter};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Waveform {
    Sine,
    Triangle,
    Square,
    Sawtooth,
}

impl Waveform {
    pub(crate) fn to_rodio(self) -> RodioFunction {
        match self {
            Waveform::Sine => RodioFunction::Sine,
            Waveform::Triangle => RodioFunction::Triangle,
            Waveform::Square => RodioFunction::Square,
            Waveform::Sawtooth => RodioFunction::Sawtooth,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub downbeat: f32,
    pub primary: f32,
    pub accent: f32,
    pub beat: f32,
    pub base_frequency: f32,
    pub decay: f32,
    pub waveform: Waveform,
    pub noise_hpf_hz: f32, // High-pass cutoff for the noise (2-6 kHz)
    pub noise_mix: f32,    // Share [0..1] of noise mixed into the tone
    pub noise_decay: f32,  // Separate decay for the noise only
    /// Volume of ghost notes. Defaulted so older persisted settings still load.
    #[serde(default = "default_ghost_gain")]
    pub ghost: f32,
    /// Sound of notes, accents and ghost notes.
    #[serde(default = "default_rhythm_sound")]
    pub rhythm_sound: Sound,
    /// Sound of downbeat, primary beats and count-in.
    #[serde(default = "default_metronome_sound")]
    pub metronome_sound: Sound,
    /// Volume of the count-in bar.
    #[serde(default = "default_count_in_gain")]
    pub count_in: f32,
    /// Volume of the beat groups a click pattern sets to soft.
    #[serde(default = "default_soft_gain")]
    pub soft: f32,
    /// Silence downbeat, primary beats, soft clicks and the counter rhythm
    /// (the count-in still sounds).
    #[serde(default)]
    pub metronome_muted: bool,
    /// Silence notes, accents and ghost notes.
    #[serde(default)]
    pub rhythm_muted: bool,
    /// Sound of the counter rhythm.
    #[serde(default = "default_counter_sound")]
    pub counter_sound: Sound,
    /// Volume of the counter rhythm's medium clicks.
    #[serde(default = "default_counter_gain")]
    pub counter: f32,
    /// Volumes of the drum kit's instruments.
    #[serde(default)]
    pub kit: KitVolumes,
    /// Silence the drum kit.
    #[serde(default)]
    pub kit_muted: bool,
}

/// Volumes of the drum kit in the mixer, by instrument group; an accent or
/// a ghost note plays louder or quieter than this.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KitVolumes {
    pub kick: f32,
    pub snare: f32,
    /// The hi-hat, played by stick or by foot.
    pub hihat: f32,
    pub toms: f32,
    /// Ride and crash.
    pub cymbals: f32,
}

impl Default for KitVolumes {
    fn default() -> Self {
        Self { kick: 1.0, snare: 1.0, hihat: 0.8, toms: 1.0, cymbals: 0.7 }
    }
}

impl KitVolumes {
    /// The volume `instrument` plays at.
    pub fn of(&self, instrument: Instrument) -> f32 {
        match instrument.spec().mixer {
            MixerGroup::Kick => self.kick,
            MixerGroup::Snare => self.snare,
            MixerGroup::HiHat => self.hihat,
            MixerGroup::Toms => self.toms,
            MixerGroup::Cymbals => self.cymbals,
        }
    }

    fn clamped(self) -> Self {
        let c = |v: f32| v.clamp(0.0, 1.0);
        Self {
            kick: c(self.kick),
            snare: c(self.snare),
            hihat: c(self.hihat),
            toms: c(self.toms),
            cymbals: c(self.cymbals),
        }
    }
}

fn default_rhythm_sound() -> Sound {
    Sound::RHYTHM_DEFAULT
}

fn default_metronome_sound() -> Sound {
    Sound::METRONOME_DEFAULT
}

fn default_counter_sound() -> Sound {
    Sound::COUNTER_DEFAULT
}

fn default_ghost_gain() -> f32 {
    0.15
}

fn default_count_in_gain() -> f32 {
    1.0
}

fn default_soft_gain() -> f32 {
    0.15
}

fn default_counter_gain() -> f32 {
    1.0
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            downbeat: 1.0,
            primary: 0.7,
            accent: 1.0,
            beat: 1.0,
            base_frequency: 440.0,
            decay: 0.042,
            waveform: Waveform::Triangle,
            noise_hpf_hz: 4200.0,
            noise_mix: 0.05,
            noise_decay: 0.017,
            ghost: default_ghost_gain(),
            rhythm_sound: Sound::RHYTHM_DEFAULT,
            metronome_sound: Sound::METRONOME_DEFAULT,
            count_in: default_count_in_gain(),
            soft: default_soft_gain(),
            metronome_muted: false,
            rhythm_muted: false,
            counter_sound: Sound::COUNTER_DEFAULT,
            counter: default_counter_gain(),
            kit: KitVolumes::default(),
            kit_muted: false,
        }
    }
}

impl AudioSettings {
    pub fn new(
        downbeat: f32,
        primary: f32,
        accent: f32,
        beat: f32,
        base_frequency: f32,
        decay: f32,
    ) -> Self {
        let result = Self {
            downbeat,
            primary,
            accent,
            beat,
            base_frequency,
            decay,
            waveform: Waveform::Sine,
            noise_hpf_hz: 4000.0,
            noise_mix: 0.0,
            noise_decay: 0.05,
            ghost: default_ghost_gain(),
            rhythm_sound: Sound::RHYTHM_DEFAULT,
            metronome_sound: Sound::METRONOME_DEFAULT,
            count_in: default_count_in_gain(),
            soft: default_soft_gain(),
            metronome_muted: false,
            rhythm_muted: false,
            counter_sound: Sound::COUNTER_DEFAULT,
            counter: default_counter_gain(),
            kit: KitVolumes::default(),
            kit_muted: false,
        };
        result.clamped()
    }

    pub fn clamped(mut self) -> Self {
        self.downbeat = self.downbeat.clamp(0.0, 1.0);
        self.primary = self.primary.clamp(0.0, 1.0);
        self.accent = self.accent.clamp(0.0, 1.0);
        self.beat = self.beat.clamp(0.0, 1.0);
        self.base_frequency = self.base_frequency.clamp(20.0, 3000.0);
        self.decay = self.decay.clamp(0.005, 1.0);
        self.noise_hpf_hz = self.noise_hpf_hz.clamp(2000.0, 8000.0);
        self.noise_mix = self.noise_mix.clamp(0.0, 1.0);
        self.noise_decay = self.noise_decay.clamp(0.005, 1.0);
        self.ghost = self.ghost.clamp(0.0, 1.0);
        self.count_in = self.count_in.clamp(0.0, 1.0);
        self.soft = self.soft.clamp(0.0, 1.0);
        self.counter = self.counter.clamp(0.0, 1.0);
        self.kit = self.kit.clamped();
        self
    }
}

/// Playback extras that are not part of the click sound design.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackOptions {
    /// Play one bar of clicks before the score starts.
    pub count_in: bool,
    /// Fill free slots of this grid with quiet ghost notes.
    pub ghost_notes: Option<Subdivision>,
    /// Swing feel for notes and ghost notes.
    pub swing: Swing,
    /// Muted bars.
    pub gap: GapClick,
    /// Stepwise tempo change, starting at the score tempo.
    pub ramp: TempoRamp,
    /// What the metronome clicks in each meter, over a score. Only
    /// [`Played::Score`] reads it; [`Played::Clicks`] takes its clicks from
    /// the score itself.
    pub click: ClickBars,
    /// The chords sounding under the score: each bar's chords split it
    /// evenly, and the progression loops over its bars on its own. None: no chords.
    pub chords: Option<ChordProgression>,
    /// Whether the chord pad, the chords the click sounds, plays. False
    /// silences the pad only: chord MIDI out is unaffected.
    pub chord_pad: bool,
    /// How the chords sound: as blocks, or stroke by stroke following a
    /// strum pattern. Only matters with `chords`.
    pub chord_style: ChordStyle,
    /// What the played score is.
    pub played: Played,
    /// The bars that play and loop (the loop range); `None` plays and loops
    /// the whole score. Playback starts at its first bar, counts in in that
    /// bar's meter and, when it changes while playing, takes the new range
    /// over at the next barline (see [`BarRange::next_bar`]).
    pub range: Option<BarRange>,
}

impl Default for PlaybackOptions {
    fn default() -> Self {
        Self {
            count_in: false,
            ghost_notes: None,
            swing: Swing::default(),
            gap: GapClick::default(),
            ramp: TempoRamp::default(),
            click: ClickBars::default(),
            chords: None,
            chord_pad: true,
            chord_style: ChordStyle::Block,
            played: Played::default(),
            range: None,
        }
    }
}

/// The voice of a click bar that holds its counter rhythm, in
/// [`Played::Clicks`]; the first voice holds the clicks.
pub const COUNTER_VOICE: usize = 1;

/// What the score [`Audio::update`] plays is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Played {
    /// A rhythm, with the click bar of each measure's meter (`click`).
    #[default]
    Score,
    /// A rhythm alone, without clicks; `click` does not apply.
    Rhythm,
    /// Clicks only, as the metronome plays them: each measure is a click
    /// bar, its first voice the clicks and a second voice, if any, the
    /// counter rhythm ([`COUNTER_VOICE`]).
    /// Ghost notes and `click` do not apply.
    Clicks,
}

/// The bar the audio engine is playing, as counted since playback started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarState {
    /// Bars played since the first downbeat (0 = first bar), across loops
    /// of the loop range.
    pub bar: u64,
    /// The gap click silences this bar.
    pub muted: bool,
    /// Bars of one loop as of this bar (the loop range's, a new range's from
    /// the barline it took over at): what a tempo ramp in loops counts.
    pub loop_len: usize,
}

pub struct Audio {
    output: Option<Output>,
    shared_state: Arc<Mutex<PlaybackState>>,
    options: PlaybackOptions,
    /// The plan and player state last handed to the audio thread; updates
    /// are compared against these without taking the lock.
    sent_plan: Arc<PlaybackPlan>,
    sent_state: PlayerState,
    /// The inputs of the last built plan and that plan, so a frame with the
    /// same score, tempo and options reuses it instead of building it again.
    built: Option<(PlanInputs, Arc<PlaybackPlan>)>,
    /// Plans the audio thread may still hold. They are dropped here, on the
    /// UI thread, once the audio thread has let go of them.
    retired: Vec<Arc<PlaybackPlan>>,
    /// Last bar read from the audio thread, kept while its lock is busy.
    last_bar: Option<BarState>,
    /// Ticks dropped from the front of the score since the last update, see
    /// [`Audio::drop_leading_ticks`].
    pending_shift: f64,
    /// A play started since the last update, see [`Audio::restart`].
    pending_start: bool,
    /// [`PlaybackState::start_pending`].
    start_pending: Arc<AtomicBool>,
    /// A cursor position to move to at the next update, see [`Audio::seek`].
    pending_seek: Option<SeekTo>,
    /// [`PlaybackState::sync_tempo`].
    sync_tempo: Arc<SyncTempo>,
    /// Updates left before the output device is tried again after it could
    /// not be opened.
    reopen_wait: u32,
    /// Notices when the output stops rendering.
    watchdog: Watchdog,
    /// The output stopped on its own, see [`Audio::take_output_lost`].
    output_lost: bool,
    /// Tests drive the source themselves: no device is opened, so no second
    /// source writes the MIDI ring.
    #[cfg(test)]
    pub(crate) skip_output: bool,
    /// Closes the output after a while stopped.
    idle: IdleTimer,
    /// Chord notes as MIDI, see [`Audio::set_chord_midi`].
    midi_ring: Arc<MidiRing>,
    chord_midi: Option<ChordMidi>,
}

/// Updates to wait before opening the output device again once it failed:
/// about a second of frames, so a missing device is not tried, and logged,
/// every frame.
const REOPEN_AFTER_UPDATES: u32 = 60;

/// Seconds an open output may render nothing new before it counts as lost.
/// Once it plays, a stop this long is no hiccup (a busy frame on the web,
/// where the audio callbacks run on the UI thread, takes far less).
const STALL_TIMEOUT_S: f64 = 2.0;
/// The same before it plays: waking up a device (Bluetooth) takes a while.
const START_TIMEOUT_S: f64 = 5.0;
/// Seconds the output stays open after playback stopped: a play within that
/// time sounds right away, a longer break lets the device sleep (battery,
/// Bluetooth) and the next play wakes it up again.
const IDLE_CLOSE_S: f64 = 60.0;
/// Seconds between looks at the idle output: no frames run while idle, and
/// the watchdog has to see a device that went away before the next play.
const IDLE_WATCH_S: f64 = 1.0;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PlayerState {
    Playing,
    Stopped,
}

/// The tempo the external transport sync sets: the cursor runs at this ratio
/// to the score's tempo while it is set. Read by the audio thread every
/// sample, written by the app; atomics, so no lock.
#[derive(Default)]
pub(crate) struct SyncTempo {
    set: AtomicBool,
    ratio: AtomicU64,
}

impl SyncTempo {
    fn store(&self, ratio: Option<f64>) {
        match ratio {
            Some(ratio) => {
                self.ratio.store(ratio.to_bits(), Ordering::Relaxed);
                self.set.store(true, Ordering::Relaxed);
            }
            None => self.set.store(false, Ordering::Relaxed),
        }
    }

    fn get(&self) -> Option<f64> {
        self.set.load(Ordering::Relaxed).then(|| f64::from_bits(self.ratio.load(Ordering::Relaxed)))
    }
}

struct PlaybackState {
    params: PlaybackParams,
    is_dirty: bool,
    // Live playback cursor in global ticks across the whole score loop.
    playback_tick: f64,
    // When the published cursor's sample plays (app clock), when the output
    // says so; see `buffer_playout`.
    playback_playout: Option<f64>,
    // Controls whether new tones are triggered and cursor advances
    playing_state: PlayerState,
    // Bar being played; `None` before the score starts (stopped, count-in).
    bar: Option<BarState>,
    // Ticks to move the cursor back when the new params are picked up: the
    // score lost that much from its front (endless mode).
    shift: f64,
    // Plays started; the audio thread starts the score over when it sees a
    // new one, also when it missed the stop in between.
    starts: u64,
    // A start the audio thread has not taken over yet. Set and cleared under
    // the lock with `starts`; read without it.
    start_pending: Arc<AtomicBool>,
    // Chord MIDI: the ring the audio thread writes, and whether it is on.
    midi_ring: Arc<MidiRing>,
    midi_on: bool,
    // A cursor position to move to, see [`Audio::seek`]; taken by the audio thread.
    seek: Option<SeekTo>,
    // Seeks handed over, and seeks the audio thread has applied, as of the
    // published cursor. A seek is in flight while they differ.
    seeks_requested: u64,
    seeks_applied: u64,
    // The external tempo, see [`Audio::set_sync_tempo`].
    sync_tempo: Arc<SyncTempo>,
    // Drum hits as MIDI too (see `Audio::set_chord_midi`); only with chord MIDI on.
    drum_midi_on: bool,
}

impl Debug for PlaybackState {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_fmt(format_args!(
            "PlaybackState {{ is_dirty: {}, playing_state: {:?}, playback_tick: {}}}",
            self.is_dirty, self.playing_state, self.playback_tick
        ))
    }
}

/// What the audio thread plays. Cloning it only bumps reference counts, so
/// the audio thread can take it over without allocating.
#[derive(Debug, Clone)]
struct PlaybackParams {
    plan: Arc<PlaybackPlan>,
    audio_settings: AudioSettings,
    /// Seed for random gap bars.
    seed: u64,
}

/// The part of [`PlaybackParams`] that is built from the score. It is never
/// changed in place: the UI builds a new one outside the lock and swaps it in.
#[derive(Debug, PartialEq)]
struct PlaybackPlan {
    bpm: u32,
    timing: ScoreTiming,
    schedule: Schedule,
    count_in: Option<Arc<CountInPlan>>,
    gap: GapClick,
    ramp: TempoRamp,
    chord_pad: bool,
}

/// Everything a [`PlaybackPlan`] is built from.
struct PlanInputs {
    bpm: u32,
    options: PlaybackOptions,
    score: Score,
}

impl PlanInputs {
    fn matches(&self, bpm: u32, options: &PlaybackOptions, score: &Score) -> bool {
        self.bpm == bpm && self.options == *options && self.score.same_beats(score)
    }
}

impl PlaybackPlan {
    /// Whether anyone besides the holder of `self` still uses the plan or its
    /// count-in bar (the audio thread keeps the count-in during a count-in).
    fn is_shared(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) > 1
            || self.count_in.as_ref().is_some_and(|c| Arc::strong_count(c) > 1)
    }
}

impl Audio {
    pub fn new(bpm: u32) -> Option<Self> {
        let plan = Arc::new(PlaybackPlan {
            bpm,
            timing: ScoreTiming::default(),
            schedule: Schedule::default(),
            count_in: None,
            gap: GapClick::default(),
            ramp: TempoRamp::default(),
            chord_pad: true,
        });
        let params = PlaybackParams {
            plan: Arc::clone(&plan),
            audio_settings: AudioSettings::default(),
            seed: 1,
        };

        let start_pending = Arc::new(AtomicBool::new(false));
        let midi_ring = Arc::new(MidiRing::new());
        let sync_tempo = Arc::new(SyncTempo::default());
        let shared_state = Arc::new(Mutex::new(PlaybackState {
            params,
            is_dirty: false,
            playback_tick: 0.0,
            playback_playout: None,
            playing_state: PlayerState::Stopped,
            bar: None,
            shift: 0.0,
            starts: 0,
            start_pending: Arc::clone(&start_pending),
            midi_ring: Arc::clone(&midi_ring),
            midi_on: false,
            seek: None,
            seeks_requested: 0,
            seeks_applied: 0,
            sync_tempo: Arc::clone(&sync_tempo),
            drum_midi_on: false,
        }));

        Some(Self {
            output: None,
            shared_state,
            options: PlaybackOptions::default(),
            sent_plan: plan,
            sent_state: PlayerState::Stopped,
            built: None,
            retired: Vec::new(),
            last_bar: None,
            pending_shift: 0.0,
            pending_start: false,
            start_pending,
            pending_seek: None,
            sync_tempo,
            reopen_wait: 0,
            watchdog: Watchdog::default(),
            output_lost: false,
            #[cfg(test)]
            skip_output: false,
            idle: IdleTimer::default(),
            midi_ring,
            chord_midi: None,
        })
    }

    /// Returns when the UI should call this again even without input: right
    /// away when the output was lost, and while the output is idle, so the
    /// watchdog keeps watching it and it is closed in time. `now` is a clock
    /// in seconds.
    ///
    /// The output stays open for [`IDLE_CLOSE_S`] after playback stops,
    /// rendering silence, so a play within that time sounds right away
    /// instead of waking up the device again.
    pub fn update(
        &mut self,
        player_state: &PlayerState,
        bpm: u32,
        score: &Score,
        now: f64,
    ) -> Option<Duration> {
        let was_playing = self.sent_state == PlayerState::Playing;
        let plan = self.plan(bpm, score);
        self.publish(player_state, plan);
        if was_playing
            && *player_state != PlayerState::Playing
            && let Some(chord_midi) = &self.chord_midi
        {
            chord_midi.request_silence();
        }
        if let Some(chord_midi) = &mut self.chord_midi {
            chord_midi.drain(now);
        }
        self.drop_released_plans();
        if self.watch_output(now) && was_playing {
            // Not opened again right away: the app stops first, and on the
            // web a new output needs the tap on play.
            self.output_lost = true;
            return Some(Duration::ZERO);
        }
        // Lost while stopped (seen by the idle frames, or by this play):
        // closed quietly, and a play opens a new one.

        // Playback start: ensure sink runs
        if *player_state == PlayerState::Playing && self.output.is_none() {
            if self.reopen_wait == 0 {
                self.start_sink(now);
            } else {
                self.reopen_wait -= 1;
            }
        }
        self.close_idle_output(player_state, now)
    }

    /// Close the output once it was stopped for [`IDLE_CLOSE_S`]; until then,
    /// when to look again.
    fn close_idle_output(&mut self, player_state: &PlayerState, now: f64) -> Option<Duration> {
        let idle = *player_state != PlayerState::Playing && self.output.is_some();
        let left = self.idle.left(idle, now)?;
        if left > 0.0 {
            return Some(Duration::from_secs_f64(left.min(IDLE_WATCH_S)));
        }
        debug!("Closing the idle output.");
        self.close_output();
        self.idle = IdleTimer::default();
        None
    }

    /// Close the output; the published state reads as stopped, and a new
    /// output starts the score over.
    fn close_output(&mut self) {
        self.output = None;
        let mut shared_state = lock(&self.shared_state);
        shared_state.playback_tick = 0.0;
        shared_state.bar = None;
        shared_state.shift = 0.0;
    }

    /// Close the output when it stopped on its own: the browser took it away
    /// (see [`Output::lost`]) or it rendered nothing new for too long. It
    /// would otherwise stay open for good, and playing again would play into
    /// it. Returns whether it was closed.
    fn watch_output(&mut self, now: f64) -> bool {
        let Some(output) = &self.output else {
            return false;
        };
        let lost = output.lost();
        let stalled = self.watchdog.stalled(output.rendered(), output.started(), now);
        if !lost && !stalled {
            return false;
        }
        warn!("Audio output {}, closing it.", if lost { "lost" } else { "stalled" });
        self.close_output();
        true
    }

    /// Whether the output stopped on its own while playing since the last
    /// call; playback should stop then, as the next play opens a new output.
    pub fn take_output_lost(&mut self) -> bool {
        std::mem::take(&mut self.output_lost)
    }

    /// The plan for `score` at `bpm` with the current options. It is built
    /// only when one of them changed since the last call.
    fn plan(&mut self, bpm: u32, score: &Score) -> Arc<PlaybackPlan> {
        if let Some((inputs, plan)) = &self.built
            && inputs.matches(bpm, &self.options, score)
        {
            return Arc::clone(plan);
        }
        let options = &self.options;
        let timing =
            ScoreTiming::from_score(score, bpm).with_swing(options.swing).with_loop(options.range);
        let schedule = match options.played {
            Played::Score => {
                Schedule::build(score, &timing, options.ghost_notes, Some(&options.click))
            }
            Played::Rhythm => Schedule::build(score, &timing, options.ghost_notes, None),
            Played::Clicks => Schedule::clicks(score, &timing),
        };
        let schedule = match &options.chords {
            Some(chords) => schedule.with_chords(chords.clone()),
            None => schedule,
        };
        let schedule = schedule.with_chord_style(options.chord_style.clone());
        let count_in =
            if options.count_in { count_in_plan(score, options.range).map(Arc::new) } else { None };
        let plan = PlaybackPlan {
            bpm,
            timing,
            schedule,
            count_in,
            gap: options.gap,
            ramp: options.ramp,
            chord_pad: options.chord_pad,
        };
        // Inputs that changed back keep the plan the audio thread already has.
        let plan =
            if *self.sent_plan == plan { Arc::clone(&self.sent_plan) } else { Arc::new(plan) };
        let inputs = PlanInputs { bpm, options: options.clone(), score: score.clone() };
        self.built = Some((inputs, Arc::clone(&plan)));
        plan
    }

    /// Hand `plan` and `player_state` to the audio thread if either changed.
    /// The lock is held only to swap the plan in; the old one is retired and
    /// dropped later on this thread, see [`Audio::drop_released_plans`].
    fn publish(&mut self, player_state: &PlayerState, plan: Arc<PlaybackPlan>) {
        let same_plan = Arc::ptr_eq(&plan, &self.sent_plan) || *self.sent_plan == *plan;
        if self.pending_shift <= 0.0
            && !self.pending_start
            && self.pending_seek.is_none()
            && same_plan
            && self.sent_state == *player_state
        {
            return;
        }
        let plan = if same_plan { Arc::clone(&self.sent_plan) } else { plan };

        // A shift must reach the audio thread with the shorter score it was
        // made for, so this update waits for the lock rather than skip it.
        let state = Arc::clone(&self.shared_state);
        let shared = if self.pending_shift > 0.0 { Some(lock(&state)) } else { try_lock(&state) };
        let Some(mut shared_state) = shared else {
            return;
        };
        let old = std::mem::replace(&mut shared_state.params.plan, Arc::clone(&plan));
        let playing = *player_state == PlayerState::Playing;
        if playing && (shared_state.playing_state != *player_state || self.pending_start) {
            shared_state.starts += 1;
            shared_state.start_pending.store(true, Ordering::Relaxed);
        }
        shared_state.playing_state = player_state.clone();
        shared_state.shift += self.pending_shift;
        if let Some(seek) = self.pending_seek.take() {
            // A seek not yet taken by the audio thread is replaced, not queued.
            if shared_state.seek.replace(seek).is_none() {
                shared_state.seeks_requested += 1;
            }
            shared_state.playback_tick = seek.tick;
        }
        // The published cursor moves with the score right away, so the
        // app never reads the old position against the new score; stopped,
        // it reads the start, as the audio thread will publish.
        shared_state.playback_tick =
            if playing { (shared_state.playback_tick - self.pending_shift).max(0.0) } else { 0.0 };
        // The tick moved, so its playout time is no longer the one it had:
        // until the audio thread publishes the pair again, there is none.
        shared_state.playback_playout = None;
        shared_state.is_dirty = true;
        debug!("Shared state changed: {:?}", shared_state);
        drop(shared_state);

        self.pending_shift = 0.0;
        self.pending_start = false;
        self.sent_plan = plan;
        self.sent_state = player_state.clone();
        if !Arc::ptr_eq(&old, &self.sent_plan) {
            self.retired.push(old);
        }
    }

    /// Drop the retired plans the audio thread no longer holds, so their
    /// memory is freed here and never on the audio thread.
    fn drop_released_plans(&mut self) {
        self.retired.retain(PlaybackPlan::is_shared);
    }

    fn start_sink(&mut self, now: f64) {
        #[cfg(test)]
        if self.skip_output {
            return;
        }
        debug!("Starting sink.");
        match Output::open(Arc::clone(&self.shared_state)) {
            Ok(output) => {
                self.output = Some(output);
                self.watchdog = Watchdog { rendered: 0, since: now };
            }
            Err(e) => {
                error!("Failed to init audio: {}", e);
                self.reopen_wait = REOPEN_AFTER_UPDATES;
            }
        }
    }

    pub fn set_audio_settings(&mut self, settings: AudioSettings) {
        let mut shared_state = lock(&self.shared_state);
        let s = settings.clamped();
        if shared_state.params.audio_settings != s {
            shared_state.params.audio_settings = s;
            shared_state.is_dirty = true;
        }
    }

    /// Seed for randomly muted bars (gap click in random mode).
    pub fn set_seed(&mut self, seed: u64) {
        lock(&self.shared_state).params.seed = seed;
    }

    pub fn set_playback_options(&mut self, options: PlaybackOptions) {
        self.options = options;
    }

    /// Send the chord notes as MIDI to `sink` (None: no MIDI) on `channel`
    /// (0-15) at `velocity`. A note goes out at the time its chord sounds,
    /// sent ahead by the output's latency (see the `midi_out` module). A sink
    /// that is replaced or removed is silenced: its sounding notes end.
    ///
    /// With `drums`, the kit's hits go out too, on the drums' channel and
    /// at their notes (see [`DrumMidi`]); a kit hit is sent when the click
    /// plays it, and a note's gate is short and fixed. Its own port, if it
    /// has one, gets the hits and the turn-offs of the drum channel; the
    /// chords and the hits share one timing either way.
    pub fn set_chord_midi(
        &mut self,
        sink: Option<Box<dyn TimedMidiSink>>,
        channel: u8,
        velocity: u8,
        drums: Option<DrumMidi>,
    ) {
        {
            let mut shared = lock(&self.shared_state);
            shared.midi_on = false;
            shared.drum_midi_on = false;
        }
        // Dropped first: the old sink's notes end before the new one plays.
        self.chord_midi = None;
        let Some(sink) = sink else {
            lock(&self.shared_state).is_dirty = true;
            return;
        };
        // Natively a thread pumps the notes; the web (and the tests) call
        // `pump_chord_midi` from the frame.
        let threaded = !cfg!(any(target_arch = "wasm32", test));
        let velocity = velocity.clamp(1, 127);
        let drum_on = drums.is_some();
        self.chord_midi = Some(ChordMidi::new(
            Arc::clone(&self.midi_ring),
            sink,
            channel & 0x0F,
            velocity,
            drums,
            threaded,
        ));
        let mut shared = lock(&self.shared_state);
        shared.midi_on = true;
        shared.drum_midi_on = drum_on;
        shared.is_dirty = true;
    }

    /// Sets the drum MIDI while the chord MIDI plays (None: no drum MIDI).
    /// Only the drums change: the chord notes keep sounding. With no chord
    /// MIDI there is nothing to send the drums by, so this does nothing.
    pub fn set_drum_midi(&mut self, drums: Option<DrumMidi>) {
        let on = drums.is_some() && self.chord_midi.is_some();
        if let Some(chord_midi) = &self.chord_midi {
            chord_midi.set_drums(drums);
        }
        let mut shared = lock(&self.shared_state);
        shared.drum_midi_on = on;
        shared.is_dirty = true;
    }

    /// A correction (s) added to every chord MIDI time, for a synth that
    /// sounds later or earlier than the output says. Defaults to 0: the native
    /// output times its notes by when its buffer plays.
    pub fn set_midi_trim(&mut self, seconds: f64) {
        self.midi_ring.set_trim(seconds);
    }

    /// Send the chord MIDI that is due, at app-clock time `now`. Only a sink
    /// that the app's frame pumps needs this (on the web); a native sink's
    /// thread does it itself, and this does nothing for it.
    pub fn pump_chord_midi(&mut self, now: f64) {
        if let Some(chord_midi) = &mut self.chord_midi {
            chord_midi.drain(now);
        }
    }

    /// A play started: the next [`Audio::update`] starts the score over,
    /// also when the stop before it came within the same frame and never
    /// reached the audio thread.
    pub fn restart(&mut self) {
        self.pending_start = true;
    }

    /// Moves the cursor to `tick` (a tick of the score inside its loop) at
    /// the next update, after a [`Audio::restart`] that comes with it: a play
    /// that continues from a position starts there.
    pub fn seek(&mut self, tick: f64) {
        self.pending_seek = Some(SeekTo { tick, at: None });
    }

    /// Moves the cursor to where the score is at app time `at`, at the next
    /// update (as [`Audio::seek`]): `tick` is the score's tick at `at`. Where
    /// the output gives playout times, the cursor lands on the tick at the
    /// playout of the block the seek applies at, so the score stays on the
    /// clock across the block lag. See [`Audio::playback_timed`].
    pub fn seek_at(&mut self, tick: f64, at: f64) {
        self.pending_seek = Some(SeekTo { tick, at: Some(at) });
    }

    /// The tempo the external transport sets: `Some(ratio)` runs the cursor at
    /// `ratio` times the score's tempo, pausing the tempo ramp; `None` ends
    /// it. The change takes effect on the next sample.
    pub fn set_sync_tempo(&mut self, ratio: Option<f64>) {
        self.sync_tempo.store(ratio);
    }

    /// The score lost `ticks` from its front (endless mode dropped a played
    /// measure): the next [`Audio::update`] moves the cursor back by as much,
    /// together with the shorter score, so playback goes on without a skip.
    pub fn drop_leading_ticks(&mut self, ticks: u64) {
        self.pending_shift += ticks as f64;
    }

    /// Whether an output stream is open; while playing, `playback_position`
    /// advances.
    pub fn is_running(&self) -> bool {
        self.output.is_some()
    }

    /// Whether the output is open but does not play yet: a device waking up
    /// (a new `AudioContext`, Bluetooth) makes the first click wait, and on
    /// an open output a play waits for the audio thread to start the score
    /// over (up to one block).
    pub fn is_starting(&self) -> bool {
        self.output.as_ref().is_some_and(|output| !output.started() || self.start_pending())
    }

    /// A play the audio thread has not started the score over for yet,
    /// from [`Audio::restart`] on, so no frame in between misses it.
    fn start_pending(&self) -> bool {
        self.pending_start
            || (self.sent_state == PlayerState::Playing
                && self.start_pending.load(Ordering::Relaxed))
    }

    /// Bar the engine is playing; `None` while stopped or counting in. While
    /// the audio thread holds its lock, the last known bar is returned.
    pub fn bar_state(&mut self) -> Option<BarState> {
        // Stopped, the open output may not have published the stop yet.
        if !self.is_running() || self.sent_state != PlayerState::Playing {
            self.last_bar = None;
        } else if let Some(shared_state) = try_lock(&self.shared_state) {
            self.last_bar = shared_state.bar;
        }
        self.last_bar
    }

    /// Returns `(global_tick, total_loop_ticks)` where `global_tick` is the
    /// current audio cursor in the score's ticks, inside the loop. While the
    /// count-in bar plays it is negative instead, the ticks still to count
    /// in, and reaches 0 when the count-in ends, on the downbeat of the
    /// loop's first bar (where the cursor then is).
    pub fn playback_position(&self) -> Option<(f64, u64)> {
        // Non-blocking try to avoid UI stalls; fall back to None if busy
        try_lock(&self.shared_state)
            .map(|state| (state.playback_tick, state.params.plan.timing.total_loop_ticks()))
    }

    /// The published cursor with the app-clock times its sample plays, read
    /// together so that the tick and its times are from the same block.
    pub fn playback_timed(&self) -> Option<TimedPosition> {
        try_lock(&self.shared_state).map(|state| TimedPosition {
            tick: state.playback_tick,
            loop_ticks: state.params.plan.timing.total_loop_ticks(),
            playout: state.playback_playout,
            seek_pending: state.seeks_requested > state.seeks_applied,
        })
    }
}

/// A cursor position to move to: `tick`, and the app-clock time it is the
/// position at, when known (see [`Audio::seek_at`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct SeekTo {
    tick: f64,
    at: Option<f64>,
}

/// The published cursor and the app-clock time at which it plays (see
/// [`Audio::playback_timed`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimedPosition {
    /// The cursor, in global ticks across the score loop.
    pub tick: f64,
    /// The loop's length in ticks.
    pub loop_ticks: u64,
    /// When the cursor's sample plays; `None` where the output gives no playout times.
    pub playout: Option<f64>,
    /// Whether a seek is handed over but not applied yet: the cursor then
    /// still moves on from where it was.
    pub seek_pending: bool,
}

/// Notices an output that stopped asking for samples.
#[derive(Default)]
struct Watchdog {
    /// Samples rendered when last looked at.
    rendered: u64,
    /// When (as passed to [`Audio::update`]) they last moved.
    since: f64,
}

impl Watchdog {
    /// Whether `rendered` did not move for longer than an output that is
    /// `started` (or not yet) may stay quiet.
    fn stalled(&mut self, rendered: u64, started: bool, now: f64) -> bool {
        if rendered != self.rendered {
            *self = Self { rendered, since: now };
        }
        let timeout = if started { STALL_TIMEOUT_S } else { START_TIMEOUT_S };
        now - self.since > timeout
    }
}

/// Counts the time the output stays open after playback stopped, see
/// [`IDLE_CLOSE_S`].
#[derive(Default)]
struct IdleTimer {
    /// When (as passed to [`Audio::update`]) the output became idle.
    since: Option<f64>,
}

impl IdleTimer {
    /// Seconds left until an `idle` output is closed (zero or less: due);
    /// `None` while it is not idle, which starts the time over.
    fn left(&mut self, idle: bool, now: f64) -> Option<f64> {
        if !idle {
            self.since = None;
            return None;
        }
        Some(IDLE_CLOSE_S - (now - *self.since.get_or_insert(now)))
    }
}

/// Locks `state`, recovering it when a panic elsewhere poisoned the lock:
/// the state is plain data and stays usable, so one panic must not turn
/// every later access into another.
fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Like [`lock`], but `None` instead of waiting while the lock is held.
fn try_lock<T>(state: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match state.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Count-in bar for `score` played from the first bar of `range` (the
/// score's first without one): that measure's length with a click on the
/// downbeat and each primary beat, and a softer one on every other beat unit
/// (so 7/8 clicks all seven eighths, the group starts louder).
fn count_in_plan(score: &Score, range: Option<BarRange>) -> Option<CountInPlan> {
    let first = range.map_or(0, |r| r.clamped(score.len()).first());
    let ts = score.measures().get(first)?.time_signature();
    let ticks = DEFAULT_GRID.ticks_per_measure(&ts);
    let primaries = DEFAULT_GRID.primary_boundaries(&ts);
    let unit = DEFAULT_GRID.ticks_per_beat(&ts).max(1);
    let clicks = (0..ticks)
        .step_by(unit as usize)
        .map(|t| {
            let start = t == 0 || primaries.contains(&t);
            (t, if start { SoundType::CountIn } else { SoundType::CountInSoft })
        })
        .collect();
    Some(CountInPlan { ticks, clicks })
}

/// Audio source that drives the metronome: a small orchestrator wiring a
/// [`TickSource`] (timing) and a [`VoiceMixer`] (synthesis) together with
/// the shared `PlaybackState` for cross-thread communication with the app.
/// Most notes a chord sounds as MIDI at once.
const MAX_HELD: usize = 16;
/// Most strummed notes queued at once: one stroke's notes, the queue being
/// cleared at each stroke.
const MAX_PENDING: usize = 16;
/// How much louder an accented stroke sounds, pad and MIDI alike.
const ACCENT_GAIN: f32 = 1.25;

/// A note of a stroke waiting for its spread time.
#[derive(Clone, Copy)]
struct PendingNote {
    /// The sample it sounds at.
    due: u64,
    note: u8,
    accent: bool,
    /// Whether the pad sounds it (false: MIDI only, with the pad silenced).
    pad: bool,
    gain: f32,
}

const EMPTY_PENDING: PendingNote =
    PendingNote { due: 0, note: 0, accent: false, pad: false, gain: 0.0 };

struct MetronomeSource {
    shared_state: Arc<Mutex<PlaybackState>>,
    local_params: PlaybackParams,
    player_state: PlayerState,
    /// The [`PlaybackState::starts`] this source started the score for.
    starts: u64,

    tick_source: TickSource,
    gap: GapDecider,
    voices: VoiceMixer,
    /// Sounds triggered by the current sample, reused so that rendering a
    /// sample does not allocate.
    triggered: Vec<SoundType>,
    sample_rate: u32,
    samples_processed: usize,
    /// `samples_processed` for the UI thread, updated every 1024 samples.
    rendered: Arc<AtomicU64>,
    /// The chord MIDI ring, and whether chord notes go out as MIDI.
    midi_ring: Arc<MidiRing>,
    midi_on: bool,
    /// The external tempo, see [`Audio::set_sync_tempo`].
    sync_tempo: Arc<SyncTempo>,
    /// Whether kit hits go out as MIDI too (see `Audio::set_chord_midi`).
    drum_midi_on: bool,
    /// The sample the buffer being rendered starts at, and the time it plays
    /// (app clock), when the output says so: see [`MetronomeSource::buffer_playout`].
    playout: Option<(u64, f64)>,
    /// Seeks applied so far (see [`PlaybackState::seeks_applied`]).
    seeks_applied: u64,
    /// The notes of the chord sounding as MIDI, for their note-offs.
    held: [u8; MAX_HELD],
    held_len: usize,
    /// The strummed notes not sounded yet, in the order they sound (see
    /// [`MetronomeSource::stroke_event`]).
    pending: [PendingNote; MAX_PENDING],
    pending_len: usize,
    /// Every sound started, with the bar it sounded in (`None` in the
    /// count-in), for the tests.
    #[cfg(test)]
    heard: Vec<(Option<u64>, SoundType)>,
}

impl MetronomeSource {
    /// Tells the source that the buffer it renders next, from its first
    /// sample, plays at `playout` on the app clock. Its chord MIDI anchors
    /// then carry exact times. Called by the output's callback, before it
    /// asks for the buffer's frames.
    #[cfg_attr(
        not(all(not(target_arch = "wasm32"), feature = "playback")),
        allow(dead_code, reason = "only the native output has playout times")
    )]
    pub(crate) fn buffer_playout(&mut self, playout: f64) {
        self.playout = Some((self.samples_processed as u64, playout));
    }

    #[cfg_attr(
        all(not(target_arch = "wasm32"), not(feature = "playback")),
        allow(dead_code, reason = "only an output device makes a source")
    )]
    fn with_sample_rate(shared: Arc<Mutex<PlaybackState>>, sample_rate: u32) -> Self {
        let (local_params, is_playing, starts, midi_ring, midi_on, sync_tempo, drum_midi_on) = {
            let state = lock(&shared);
            (
                state.params.clone(),
                state.playing_state.clone(),
                state.starts,
                Arc::clone(&state.midi_ring),
                state.midi_on,
                Arc::clone(&state.sync_tempo),
                state.drum_midi_on,
            )
        };

        let seed = local_params.seed;
        let mut tick_source = TickSource::new(sample_rate);
        if is_playing == PlayerState::Playing {
            tick_source.restart(&local_params.plan.timing, local_params.plan.count_in.as_ref());
        }
        Self {
            shared_state: shared,
            local_params,
            player_state: is_playing,
            starts,
            tick_source,
            gap: GapDecider::new(seed),
            voices: VoiceMixer::new(sample_rate),
            // Room for many more sounds per sample than can sound at once.
            triggered: Vec::with_capacity(4 * VoiceMixer::MAX_VOICES),
            sample_rate,
            samples_processed: 0,
            rendered: Arc::default(),
            midi_ring,
            midi_on,
            sync_tempo,
            drum_midi_on,
            playout: None,
            seeks_applied: 0,
            held: [0; MAX_HELD],
            held_len: 0,
            pending: [EMPTY_PENDING; MAX_PENDING],
            pending_len: 0,
            #[cfg(test)]
            heard: Vec::new(),
        }
    }

    /// Counter of the samples rendered, see [`Output::rendered`].
    #[cfg_attr(
        all(not(target_arch = "wasm32"), not(feature = "playback")),
        allow(dead_code, reason = "only an output device makes a source")
    )]
    fn rendered(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.rendered)
    }

    fn update_shared_state(&mut self) {
        // Try to publish playback cursor to shared state (periodically, to avoid contention)
        if !self.samples_processed.is_multiple_of(1024) {
            return;
        }
        let bar = self.current_bar();
        if let Some(mut shared_state) = try_lock(&self.shared_state)
            // Not yet in step with new params: a pending shift already moved
            // the published cursor.
            && !shared_state.is_dirty
        {
            // Stopped, the cursor reads the start, as the next play begins
            // there; the output stays open.
            shared_state.playback_tick = if self.player_state == PlayerState::Playing {
                self.tick_source.cursor()
            } else {
                0.0
            };
            // The sample about to render is the one the cursor is for: its
            // playout time, and the next block's, when the output gives them.
            let now_sample = self.samples_processed as u64;
            shared_state.playback_playout = self.playout_at(now_sample);
            shared_state.seeks_applied = self.seeks_applied;
            shared_state.bar = bar;

            trace!("Updating shared state. playback_tick={:?}", shared_state.playback_tick);
        }
    }

    fn update_local_state(&mut self) {
        let mut seek_to: Option<SeekTo> = None;
        // Periodic check for updates (~20ms)
        if self.samples_processed.is_multiple_of(1024)
            && let Some(mut shared_state) = try_lock(&self.shared_state)
            && shared_state.is_dirty
        {
            debug!(
                "samples={} cursor={}. Updating local state from {:?}",
                self.samples_processed,
                self.tick_source.cursor(),
                shared_state
            );

            let starting = self.starts != shared_state.starts
                && shared_state.playing_state == PlayerState::Playing;
            self.starts = shared_state.starts;

            self.player_state = shared_state.playing_state.clone();
            self.midi_on = shared_state.midi_on;
            self.drum_midi_on = shared_state.drum_midi_on;
            // Only reference counts change: the UI keeps the old plan alive
            // and frees it, see `Audio::drop_released_plans`.
            self.local_params = shared_state.params.clone();
            shared_state.is_dirty = false;
            let shift = std::mem::take(&mut shared_state.shift);
            if !starting && shift > 0.0 {
                self.tick_source.shift_back(shift);
            }

            if starting {
                info!("Starting playback.");
                self.tick_source.restart(
                    &self.local_params.plan.timing,
                    self.local_params.plan.count_in.as_ref(),
                );
                self.gap.reset(self.local_params.seed ^ self.samples_processed as u64);
            }
            seek_to = shared_state.seek.take();
            // Only once the score started over, so a frame that sees the flag
            // cleared sees the new start.
            shared_state.start_pending.store(false, Ordering::Relaxed);
        }
        // Once the score has started over (see above), a play that continues
        // from a position moves there.
        if let Some(seek) = seek_to {
            self.release_held();
            let tick = self.landing_tick(seek);
            self.tick_source.seek(tick);
            self.seeks_applied += 1;
        }
    }

    /// Where a seek lands when it applies at the block starting now: its tick,
    /// moved on by the time from its anchor to the playout of this block, at the
    /// cursor's rate there. Without playout times, the tick itself.
    fn landing_tick(&self, seek: SeekTo) -> f64 {
        let (Some(at), Some(playout)) = (seek.at, self.playout_at(self.samples_processed as u64))
        else {
            return seek.tick;
        };
        let timing = &self.local_params.plan.timing;
        // The rate of the seek's own bar: under the sync that bar's (see
        // `sync_bar_scale`), not the cursor's bar's as `tempo_scale` gives.
        let bar = timing.measure_at_global_tick(seek.tick);
        let scale = match self.sync_tempo.get() {
            Some(ratio) => {
                sync_bar_scale(self.local_params.plan.bpm, timing.bpm_in_measure(bar), ratio)
            }
            None => self.tempo_scale(),
        };
        let tps = timing.ticks_per_sec_in_measure(bar) * scale;
        let tick = seek.tick + (playout - at) * tps;
        // Past the loop's end it wraps to the loop's start, as the cursor does.
        let loop_start = TickSource::loop_start(timing);
        let loop_end = loop_start + timing.total_loop_ticks() as f64;
        if tick >= loop_end { tick - timing.total_loop_ticks() as f64 } else { tick }
    }
}

/// The factor a bar's written tempo (`written_bpm`) is scaled by while the
/// external tempo `ratio` (the device's tempo over the page's `page_bpm`) is
/// set: every bar plays at the page's tempo times the ratio, so the written
/// tempos of a score are paused under the sync, as the ramp is. The audio and
/// the playback cursor both use this rule.
pub fn sync_bar_scale(page_bpm: u32, written_bpm: u32, ratio: f64) -> f64 {
    if page_bpm == 0 || written_bpm == 0 {
        return ratio;
    }
    ratio * f64::from(page_bpm) / f64::from(written_bpm)
}

impl MetronomeSource {
    /// Chord MIDI at the start of a chord: the note-offs of the chord before,
    /// then the note-ons of this one, unless `silenced` (a gap bar).
    fn chord_event(&mut self, chord_bar: u64, slot: u8, silenced: bool) {
        if !self.midi_on {
            return;
        }
        self.release_held();
        if silenced {
            return;
        }
        let Some(notes) = self.local_params.plan.schedule.voicing_at(chord_bar, slot) else {
            return;
        };
        let sample = self.samples_processed as u64;
        for &note in notes {
            if self.held_len == MAX_HELD {
                break;
            }
            self.midi_ring.push(midi_out::note_record(true, note, sample));
            self.held[self.held_len] = note;
            self.held_len += 1;
        }
    }

    /// A stroke of the strum pattern over the chord in `slot` of global bar
    /// `bar`: the previous stroke's notes end, and this one's notes are queued
    /// to sound `spread_ms` apart, low to high (down) or high to low (up).
    /// A note of the previous stroke not yet sounded is dropped.
    fn stroke_event(&mut self, bar: u64, slot: u8, index: u16, silenced: bool) {
        self.pending_len = 0;
        self.release_held();
        if silenced {
            return;
        }
        let schedule = &self.local_params.plan.schedule;
        let (Some(stroke), Some(spread_ms), Some(notes)) =
            (schedule.stroke_at(index), schedule.spread_ms(), schedule.voicing_at(bar, slot))
        else {
            return;
        };
        let n = notes.len();
        if n == 0 {
            return;
        }
        let spread = u64::from(spread_ms) * u64::from(self.sample_rate) / 1000;
        let level = sounds::CHORD_GAIN / n as f32;
        let gain = if stroke.accent { level * ACCENT_GAIN } else { level };
        let pad = self.local_params.plan.chord_pad;
        let now = self.samples_processed as u64;
        for k in 0..n.min(MAX_PENDING) {
            let note = match stroke.direction {
                StrokeDirection::Down => notes[k],
                StrokeDirection::Up => notes[n - 1 - k],
            };
            self.pending[k] = PendingNote {
                due: now + k as u64 * spread,
                note,
                accent: stroke.accent,
                pad,
                gain,
            };
            self.pending_len = k + 1;
        }
    }

    /// Sounds the queued strummed notes that are due: their MIDI note-on, and
    /// their pad note.
    fn play_due_notes(&mut self) {
        let now = self.samples_processed as u64;
        let mut i = 0;
        while i < self.pending_len {
            let p = self.pending[i];
            if p.due > now {
                i += 1;
                continue;
            }
            self.pending_len -= 1;
            self.pending[i] = self.pending[self.pending_len];
            if self.midi_on {
                let record = if p.accent {
                    midi_out::accent_note_record(p.note, now)
                } else {
                    midi_out::note_record(true, p.note, now)
                };
                self.midi_ring.push(record);
                if self.held_len < MAX_HELD {
                    self.held[self.held_len] = p.note;
                    self.held_len += 1;
                }
            }
            if p.pad {
                let hz = sounds::midi_hz(p.note);
                self.voices.trigger(sounds::Patch::Pad { hz: vec![hz], gain: p.gain });
            }
        }
    }

    /// Note-offs for the notes of the chord that sounds as MIDI.
    fn release_held(&mut self) {
        let sample = self.samples_processed as u64;
        for &note in &self.held[..self.held_len] {
            self.midi_ring.push(midi_out::note_record(false, note, sample));
        }
        self.held_len = 0;
    }

    /// Bar being played, with the gap click decision for it.
    fn current_bar(&mut self) -> Option<BarState> {
        if self.player_state != PlayerState::Playing || self.tick_source.in_count_in() {
            return None;
        }
        let bar = self.tick_source.bars();
        let muted = self.gap.muted(&self.local_params.plan.gap, bar);
        Some(BarState { bar, muted, loop_len: self.tick_source.loop_len() })
    }

    /// Ratio of the tempo the cursor runs at to the score's timing (which
    /// carries each bar's written tempo). The external tempo, while set, is
    /// the whole answer: the ramp and the written tempos are paused under it,
    /// so every bar runs at the page's tempo times the external ratio.
    fn tempo_scale(&self) -> f64 {
        let params = &self.local_params.plan;
        if let Some(ratio) = self.sync_tempo.get() {
            let bar = params.timing.measure_at_global_tick(self.tick_source.cursor());
            let written = params.timing.bpm_in_measure(bar);
            return sync_bar_scale(params.bpm, written, ratio);
        }
        if !params.ramp.enabled || params.bpm == 0 || self.tick_source.in_count_in() {
            return 1.0;
        }
        // Bars from the first tempo change on play their written tempo
        // (#385); the ramp speeds up the bars before it.
        let bar = params.timing.measure_at_global_tick(self.tick_source.cursor());
        if !params.timing.follows_start(bar) {
            return 1.0;
        }
        // A loop is one pass through the loop range; a new range's from
        // the barline it takes over at.
        let bars = self.tick_source.loop_len();
        params.ramp.bpm_for_bar(params.bpm, self.tick_source.bars(), bars) as f64
            / params.bpm as f64
    }
}

impl Iterator for MetronomeSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        // The rate and the first anchor are written when the first sample
        // renders, not when the source is built: the device may start later,
        // and a built source must not change the ring the pump is reading.
        if self.samples_processed == 0 {
            self.midi_ring.set_rate(self.sample_rate);
        }
        self.update_local_state();
        // An anchor for the sample about to render, before its notes, so that
        // a note on this sample is timed from it.
        if self.midi_on && self.samples_processed.is_multiple_of(midi_out::ANCHOR_EVERY) {
            self.push_anchor();
        }
        self.update_shared_state();
        // Playback stopped or the score has no chords any more: no note stays on.
        if (self.held_len > 0 || self.pending_len > 0)
            && (self.player_state != PlayerState::Playing
                || !self.local_params.plan.schedule.has_chords())
        {
            self.pending_len = 0;
            self.release_held();
        }

        if self.player_state == PlayerState::Playing {
            self.triggered.clear();
            let tempo_scale = self.tempo_scale();
            self.tick_source.advance_one_sample(
                &self.local_params.plan.timing,
                &self.local_params.plan.schedule,
                tempo_scale,
                &mut self.triggered,
            );
            let bar = self.current_bar();
            let muted = bar.is_some_and(|b| b.muted);
            let mute = self.local_params.plan.gap.mute;
            for i in 0..self.triggered.len() {
                let sound = self.triggered[i];
                if let SoundType::Stroke { bar: stroke_bar, slot, index } = sound {
                    let silenced = muted && sound.muted_by(mute);
                    #[cfg(test)]
                    self.heard.push((bar.map(|b| b.bar), sound));
                    self.stroke_event(stroke_bar, slot, index, silenced);
                    continue;
                }
                if let SoundType::Chord { bar: chord_bar, slot } = sound {
                    let silenced = muted && sound.muted_by(mute);
                    #[cfg(test)]
                    self.heard.push((bar.map(|b| b.bar), sound));
                    self.chord_event(chord_bar, slot, silenced);
                    if !silenced
                        && self.local_params.plan.chord_pad
                        && let Some(chord) =
                            self.local_params.plan.schedule.chord_at(chord_bar, slot)
                    {
                        self.voices.trigger(sounds::chord_patch(&chord));
                    }
                    continue;
                }
                // A kit hit goes out as MIDI when the click plays it, gap bars
                // aside; the kit's volume is the internal sound's, not the MIDI's.
                if let SoundType::Kit(hit) = sound
                    && self.midi_on
                    && self.drum_midi_on
                    && !(muted && sound.muted_by(mute))
                {
                    let record = midi_out::drum_record(
                        hit.level,
                        hit.instrument,
                        hit.technique,
                        self.samples_processed as u64,
                    );
                    self.midi_ring.push(record);
                }
                let settings = &self.local_params.audio_settings;
                if (muted && sound.muted_by(mute)) || sound.profile(settings).gain <= 0.0 {
                    continue;
                }
                #[cfg(test)]
                self.heard.push((bar.map(|b| b.bar), sound));
                let patch = sound.patch(&self.local_params.audio_settings);
                self.voices.trigger(patch);
            }
        }

        self.play_due_notes();
        self.samples_processed += 1;
        if self.samples_processed.is_multiple_of(1024) {
            self.rendered.store(self.samples_processed as u64, Ordering::Relaxed);
        }
        Some(self.voices.next_sample())
    }
}

impl MetronomeSource {
    /// Writes the anchor of the sample about to render: its playout time when
    /// the buffer has one, else a plain anchor the pump times by its read.
    fn push_anchor(&self) {
        let sample = self.samples_processed as u64;
        match self.playout_at(sample) {
            Some(at) => self.midi_ring.push_playout(sample, at),
            None => self.midi_ring.push(midi_out::anchor_record(sample)),
        }
    }

    /// When sample `sample` plays on the app clock, once the output has said
    /// when its buffer plays (natively; `None` before, and on the web).
    fn playout_at(&self, sample: u64) -> Option<f64> {
        let (base, time) = self.playout?;
        (sample >= base).then(|| time + (sample - base) as f64 / self.sample_rate as f64)
    }
}

/// `rate` as rodio takes it; a device never reports 0 Hz.
pub(crate) fn rodio_rate(rate: u32) -> rodio::SampleRate {
    rodio::SampleRate::new(rate).unwrap_or(rodio::SampleRate::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use grooph_measure::{Measure, TimeSignature};
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    fn count_in_of(ts: TimeSignature) -> Vec<SoundType> {
        let score = Score::new(vec![Measure::new(ts)]);
        count_in_plan(&score, None).unwrap().clicks.into_iter().map(|(_, s)| s).collect()
    }

    /// Counts the allocations and deallocations of the current thread while
    /// it is armed, see [`count_allocations`].
    struct CountingAllocator;

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    }

    fn count_if_armed() {
        let _ = ARMED.try_with(|armed| {
            if armed.get() {
                let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            }
        });
    }

    #[expect(unsafe_code, reason = "a counting allocator wraps `System`")]
    // SAFETY: every method forwards to `System` with the caller's arguments
    // unchanged; counting only touches const thread-locals through `try_with`,
    // so it neither allocates nor reenters the allocator.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count_if_armed();
            // SAFETY: the caller's `layout` is passed on as is.
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            count_if_armed();
            // SAFETY: `ptr` came from `System` with this `layout`, see `alloc`.
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            count_if_armed();
            // SAFETY: as for `dealloc`; `new_size` is the caller's, unchanged.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    /// Allocations and deallocations `f` makes on this thread.
    fn count_allocations(f: impl FnOnce()) -> usize {
        ALLOCATIONS.with(|n| n.set(0));
        ARMED.with(|a| a.set(true));
        f();
        ARMED.with(|a| a.set(false));
        ALLOCATIONS.with(|n| n.get())
    }

    fn score_of(ts: TimeSignature, bars: usize) -> Score {
        Score::new((0..bars).map(|_| Measure::new(ts)).collect())
    }

    /// Everything audible is set to zero, so no voice is started: starting a
    /// voice builds its signal, which is not part of this check.
    fn silent_settings() -> AudioSettings {
        AudioSettings {
            downbeat: 0.0,
            primary: 0.0,
            accent: 0.0,
            beat: 0.0,
            ghost: 0.0,
            count_in: 0.0,
            soft: 0.0,
            counter: 0.0,
            ..AudioSettings::default()
        }
    }

    fn plan_for(audio: &Audio, bpm: u32, score: &Score) -> Arc<PlaybackPlan> {
        let timing = ScoreTiming::from_score(score, bpm);
        let schedule = Schedule::build(score, &timing, None, Some(&audio.options.click));
        let count_in = count_in_plan(score, None).map(Arc::new);
        Arc::new(PlaybackPlan {
            bpm,
            timing,
            schedule,
            count_in,
            gap: GapClick::default(),
            ramp: TempoRamp::default(),
            chord_pad: true,
        })
    }

    #[test]
    fn audio_survives_a_poisoned_lock() {
        let mut audio = Audio::new(120).unwrap();
        let state = Arc::clone(&audio.shared_state);
        let _ = std::thread::spawn(move || {
            let _guard = state.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(audio.shared_state.is_poisoned());
        audio.set_seed(7);
        assert_eq!(lock(&audio.shared_state).params.seed, 7);
        assert!(audio.playback_position().is_some());
    }

    /// A sink for the strum allocation test: it takes what it is sent.
    struct QuietSink;

    impl TimedMidiSink for QuietSink {
        fn send_at(&mut self, _at_seconds: f64, _bytes: &[u8]) {}
        fn all_notes_off(&mut self, _channel: u8) {}
    }

    /// Strummed chord MIDI sounds without allocating on the audio thread. The
    /// pad is off here: a pad note still allocates its voice (see the note on
    /// [`VoiceMixer::trigger`]), which is not the MIDI path.
    #[test]
    fn strummed_chord_midi_does_not_allocate() {
        use grooph_measure::grid::DEFAULT_GRID;
        use grooph_measure::strum::{ChordStyle, Stroke, StrokeDirection, StrumPattern};

        let ts = TimeSignature::FOUR_FOUR;
        let q = DEFAULT_GRID.ticks_per_beat(&ts);
        let pattern = StrumPattern::new(
            DEFAULT_GRID.ticks_per_measure(&ts),
            vec![
                Stroke { offset_ticks: 0, direction: StrokeDirection::Down, accent: true },
                Stroke { offset_ticks: q, direction: StrokeDirection::Up, accent: false },
                Stroke { offset_ticks: 2 * q, direction: StrokeDirection::Down, accent: false },
                Stroke { offset_ticks: 3 * q, direction: StrokeDirection::Up, accent: false },
            ],
        )
        .unwrap();

        let mut audio = Audio::new(100).unwrap();
        audio.set_audio_settings(silent_settings());
        audio.skip_output = true;
        audio.set_chord_midi(Some(Box::new(QuietSink)), 0, 100, None);
        audio.set_playback_options(PlaybackOptions {
            chords: Some(ChordProgression::parse("Am|F").unwrap()),
            chord_pad: false,
            chord_style: ChordStyle::Strum { pattern, spread_ms: 20 },
            ..Default::default()
        });
        let score = score_of(ts, 2);
        audio.update(&PlayerState::Playing, 100, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);

        // Pick up the plan and the first strokes before counting. The sounds
        // the tests log (`heard`) grow their buffer here, not while counting.
        source.heard.reserve(100_000);
        for _ in 0..(48_000 / 2) {
            source.next();
        }
        let n = count_allocations(|| {
            for _ in 0..(48_000 * 5) {
                source.next();
            }
        });
        assert_eq!(n, 0, "allocations while strumming MIDI");
    }

    #[test]
    fn rendering_does_not_allocate() {
        // The counter sees allocations at all.
        let n = count_allocations(|| drop(std::hint::black_box(Vec::<u8>::with_capacity(8))));
        assert_eq!(n, 2);

        let mut audio = Audio::new(120).unwrap();
        audio.set_audio_settings(silent_settings());
        let score = score_of(TimeSignature::FOUR_FOUR, 2);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);

        // Pick up the plan, play through the count-in and loop the score.
        let n = count_allocations(|| {
            for _ in 0..(48_000 * 7) {
                source.next();
            }
        });
        assert_eq!(n, 0, "allocations while playing");

        // A new plan while playing: the audio thread takes it over and lets
        // go of the old one without allocating or freeing.
        audio.publish(
            &PlayerState::Playing,
            plan_for(&audio, 90, &score_of(TimeSignature::SIX_EIGHT, 3)),
        );
        audio.drop_leading_ticks(1);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 100, &score));
        let n = count_allocations(|| {
            for _ in 0..(48_000 * 2) {
                source.next();
            }
        });
        assert_eq!(n, 0, "allocations after a plan change");
        assert_eq!(source.local_params.plan.bpm, 100);

        // Stopping and starting again restarts the count-in.
        audio.publish(&PlayerState::Stopped, plan_for(&audio, 100, &score));
        let n = count_allocations(|| {
            for _ in 0..4096 {
                source.next();
            }
        });
        assert_eq!(n, 0, "allocations when stopping");
        audio.publish(&PlayerState::Playing, plan_for(&audio, 100, &score));
        let n = count_allocations(|| {
            for _ in 0..(48_000 * 3) {
                source.next();
            }
        });
        assert_eq!(n, 0, "allocations when starting again");
    }

    #[test]
    fn a_failed_device_is_not_tried_again_every_update() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 1);
        // As after a failed open: the next updates wait instead of opening.
        audio.reopen_wait = 3;
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        assert_eq!(audio.reopen_wait, 1);
        assert!(audio.output.is_none());
    }

    #[test]
    fn watchdog_notices_an_output_that_stops_rendering() {
        let mut dog = Watchdog { rendered: 0, since: 10.0 };
        // Waking up the device takes its time.
        assert!(!dog.stalled(0, false, 10.0 + START_TIMEOUT_S - 0.1));
        assert!(dog.stalled(0, false, 10.0 + START_TIMEOUT_S + 0.1));

        let mut dog = Watchdog { rendered: 0, since: 10.0 };
        assert!(!dog.stalled(1024, true, 11.0));
        assert!(!dog.stalled(4096, true, 12.0));
        // Each move starts the wait over; once playing, it is shorter.
        assert!(!dog.stalled(4096, true, 12.0 + STALL_TIMEOUT_S - 0.1));
        assert!(dog.stalled(4096, true, 12.0 + STALL_TIMEOUT_S + 0.1));
    }

    #[test]
    fn rendered_samples_are_counted_for_the_watchdog() {
        let audio = Audio::new(120).unwrap();
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        let rendered = source.rendered();
        for _ in 0..1023 {
            source.next();
        }
        assert_eq!(rendered.load(Ordering::Relaxed), 0);
        source.next();
        assert_eq!(rendered.load(Ordering::Relaxed), 1024);
    }

    #[test]
    fn a_buffer_with_a_playout_time_gives_its_anchors_exact_times() {
        // 500 samples go by before the output says when its buffer plays
        // (7 s); the anchor at sample 1024 is then 524 samples into it.
        let audio = Audio::new(120).unwrap();
        audio.shared_state.lock().unwrap().midi_on = true;
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        let ring = Arc::clone(&audio.shared_state.lock().unwrap().midi_ring);
        for _ in 0..500 {
            source.next();
        }
        source.buffer_playout(7.0);
        for _ in 0..1024 {
            source.next();
        }
        assert_eq!(ring.playout_anchors(), vec![(1024, 7.0 + 524.0 / 48_000.0)]);
    }

    #[test]
    fn a_source_without_playout_times_writes_estimated_anchors_only() {
        let audio = Audio::new(120).unwrap();
        audio.shared_state.lock().unwrap().midi_on = true;
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        let ring = Arc::clone(&audio.shared_state.lock().unwrap().midi_ring);
        for _ in 0..2048 {
            source.next();
        }
        assert!(ring.playout_anchors().is_empty());
    }

    #[test]
    fn an_idle_output_is_closed_after_a_while() {
        let mut idle = IdleTimer::default();
        assert_eq!(idle.left(false, 0.0), None);
        assert_eq!(idle.left(true, 10.0), Some(IDLE_CLOSE_S));
        assert_eq!(idle.left(true, 40.0), Some(IDLE_CLOSE_S - 30.0));
        assert!(idle.left(true, 10.0 + IDLE_CLOSE_S).is_some_and(|left| left <= 0.0));
        // Playing in between starts the time over.
        assert_eq!(idle.left(false, 50.0), None);
        assert_eq!(idle.left(true, 100.0), Some(IDLE_CLOSE_S));
    }

    #[test]
    fn a_quick_stop_and_play_starts_the_score_over() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 2);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        // Past the count-in bar (2 s at 120 bpm).
        for _ in 0..(48_000 * 3) {
            source.next();
        }
        assert!(!source.tick_source.in_count_in());

        // Stop and play again before the audio thread looks. Until it does,
        // the play counts as pending.
        audio.publish(&PlayerState::Stopped, plan_for(&audio, 120, &score));
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        assert!(audio.start_pending());
        for _ in 0..1024 {
            source.next();
        }
        assert!(source.tick_source.in_count_in());
        assert!(!audio.start_pending());

        // Stop and play within one frame: only the play reaches `update`.
        for _ in 0..(48_000 * 3) {
            source.next();
        }
        assert!(!source.tick_source.in_count_in());
        // Pending from the play on, before it is even handed over (the
        // stop in the same frame never was).
        audio.sent_state = PlayerState::Stopped;
        audio.restart();
        assert!(audio.start_pending());
        audio.sent_state = PlayerState::Playing;
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        assert!(audio.start_pending());
        for _ in 0..1024 {
            source.next();
        }
        assert!(source.tick_source.in_count_in());
        assert!(!audio.start_pending());
    }

    #[test]
    fn a_stopped_source_reads_the_start() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 2);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        // Past the count-in bar (2 s at 120 bpm).
        for _ in 0..(48_000 * 3) {
            source.next();
        }
        assert!(audio.playback_position().unwrap().0 > 0.0);
        assert!(lock(&audio.shared_state).bar.is_some());

        // The output stays open, the next play starts over. The position
        // reads the start right away, before the audio thread looks.
        audio.publish(&PlayerState::Stopped, plan_for(&audio, 120, &score));
        assert_eq!(audio.playback_position().unwrap().0, 0.0);
        for _ in 0..4096 {
            source.next();
        }
        assert_eq!(audio.playback_position().unwrap().0, 0.0);
        assert!(lock(&audio.shared_state).bar.is_none());
    }

    #[test]
    fn retired_plans_are_freed_once_the_audio_thread_lets_go() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 1);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 48_000);
        source.next();
        let first = Arc::clone(&source.local_params.plan);

        audio.publish(&PlayerState::Playing, plan_for(&audio, 90, &score));
        audio.drop_released_plans();
        // The source has not picked up the new plan yet.
        assert_eq!(audio.retired.len(), 1);
        assert!(Arc::ptr_eq(&audio.retired[0], &first));

        for _ in 0..2048 {
            source.next();
        }
        assert_eq!(source.local_params.plan.bpm, 90);
        drop(first);
        // The count-in that started with the first plan is still playing.
        audio.drop_released_plans();
        assert_eq!(audio.retired.len(), 1);

        for _ in 0..(48_000 * 4) {
            source.next();
        }
        assert!(!source.tick_source.in_count_in());
        audio.drop_released_plans();
        assert!(audio.retired.is_empty());
    }

    #[test]
    fn unchanged_plan_is_not_sent_again() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 1);
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        audio.shared_state.lock().unwrap().is_dirty = false;
        audio.publish(&PlayerState::Playing, plan_for(&audio, 120, &score));
        assert!(!audio.shared_state.lock().unwrap().is_dirty);
        audio.publish(&PlayerState::Stopped, plan_for(&audio, 120, &score));
        assert!(audio.shared_state.lock().unwrap().is_dirty);
        // Only the plan from `Audio::new` was replaced.
        assert_eq!(audio.retired.len(), 1);
    }

    #[test]
    fn clicks_play_the_click_bar_and_its_counter_rhythm_alone() {
        use grooph_measure::click::{ClickLevel, meter_click_bar};
        use grooph_measure::counter::{Ratio, counter_bar};
        use schedule::SoundType::*;

        // The metronome's bar: its clicks, the second soft, and 3:4 against
        // them, the clicks of a score's meter being ignored.
        let ts = TimeSignature::FOUR_FOUR;
        let mut bar = meter_click_bar(ts);
        bar.first_voice_mut().set_click_level(1, ClickLevel::Soft);
        bar.push_voices(&counter_bar(ts, Ratio { n: 3, span: 4 }).unwrap()).unwrap();
        let score = Score::single(bar);
        let sounds = |played| {
            let mut audio = Audio::new(120).unwrap();
            let mut click = ClickBars::default();
            click.set(Measure::new(ts));
            audio.set_playback_options(PlaybackOptions { played, click, ..Default::default() });
            audio.update(&PlayerState::Stopped, 120, &score, 0.0);
            let plan = Arc::clone(&audio.built.as_ref().unwrap().1);
            let mut sounds = Vec::new();
            plan.schedule.collect_in_range(0, plan.timing.total_loop_ticks() as f64, &mut sounds);
            sounds
        };
        let clicks = sounds(Played::Clicks);
        let count = |sound| clicks.iter().filter(|&&s| s == sound).count();
        assert_eq!((count(Downbeat), count(SoftBeat), count(PrimaryBeat)), (1, 1, 2));
        assert_eq!(count(CounterMedium) + count(CounterStrong), 3, "{clicks:?}");
        assert!(clicks.iter().all(|s| !matches!(s, Beat | AccentedBeat | Ghost)), "{clicks:?}");
        // Played as a score, its notes sound as a rhythm and no counter.
        let rhythm = sounds(Played::Score);
        assert!(rhythm.iter().any(|s| matches!(s, Beat | AccentedBeat)), "{rhythm:?}");
        assert!(rhythm.iter().all(|s| !s.is_counter()), "{rhythm:?}");
    }

    #[test]
    fn plan_is_built_only_when_its_inputs_change() {
        let mut audio = Audio::new(120).unwrap();
        let mut score = score_of(TimeSignature::FOUR_FOUR, 2);
        let built = |audio: &Audio| Arc::clone(&audio.built.as_ref().unwrap().1);

        audio.update(&PlayerState::Stopped, 120, &score, 0.0);
        let first = built(&audio);
        assert!(Arc::ptr_eq(&first, &audio.sent_plan));
        audio.shared_state.lock().unwrap().is_dirty = false;
        // Same inputs, also from a fresh copy of the score: nothing is built
        // or sent.
        audio.update(&PlayerState::Stopped, 120, &score.clone(), 0.0);
        assert!(Arc::ptr_eq(&built(&audio), &first));
        assert!(!audio.shared_state.lock().unwrap().is_dirty);

        // A new tempo builds and sends a new plan.
        audio.update(&PlayerState::Stopped, 90, &score, 0.0);
        let slower = built(&audio);
        assert!(!Arc::ptr_eq(&slower, &first));
        assert_eq!(audio.sent_plan.bpm, 90);

        // So does an edited beat.
        score.measures_mut()[1]
            .first_voice_mut()
            .toggle_beat_kind(0, grooph_measure::Instrument::Rhythm);
        audio.update(&PlayerState::Stopped, 90, &score, 0.0);
        let edited = built(&audio);
        assert!(!Arc::ptr_eq(&edited, &slower));
        assert!(Arc::ptr_eq(&edited, &audio.sent_plan));

        // And a new meter with the same number of bars.
        score.measures_mut()[0] = Measure::new(TimeSignature::THREE_FOUR);
        audio.update(&PlayerState::Stopped, 90, &score, 0.0);
        let remetered = built(&audio);
        assert!(!Arc::ptr_eq(&remetered, &edited));
        assert!(Arc::ptr_eq(&remetered, &audio.sent_plan));

        // And a changed option.
        audio
            .set_playback_options(PlaybackOptions { count_in: true, ..PlaybackOptions::default() });
        audio.update(&PlayerState::Stopped, 90, &score, 0.0);
        assert!(!Arc::ptr_eq(&built(&audio), &remetered));
        assert!(audio.sent_plan.count_in.is_some());
    }

    #[test]
    fn inputs_changed_back_reuse_the_sent_plan() {
        let mut audio = Audio::new(120).unwrap();
        let score = score_of(TimeSignature::FOUR_FOUR, 1);
        audio.update(&PlayerState::Stopped, 120, &score, 0.0);
        let sent = Arc::clone(&audio.sent_plan);
        audio.shared_state.lock().unwrap().is_dirty = false;

        // A new tempo is built while the audio thread holds the lock, so it
        // is not sent; then the tempo goes back.
        let state = Arc::clone(&audio.shared_state);
        let guard = state.lock().unwrap();
        audio.update(&PlayerState::Stopped, 90, &score, 0.0);
        drop(guard);
        assert!(Arc::ptr_eq(&audio.sent_plan, &sent));
        audio.update(&PlayerState::Stopped, 120, &score, 0.0);
        assert!(Arc::ptr_eq(&audio.built.as_ref().unwrap().1, &sent));
        assert!(!audio.shared_state.lock().unwrap().is_dirty);
    }

    /// The sounds heard over the count-in and the first `bars` bars of the
    /// metronome's 4/4 click bar with 3:4 against it, with silent bars `gap`.
    fn heard_with_gap(gap: GapClick, bars: u64) -> Vec<(Option<u64>, SoundType)> {
        use grooph_measure::click::meter_click_bar;
        use grooph_measure::counter::{Ratio, counter_bar};
        let ts = TimeSignature::FOUR_FOUR;
        let mut bar = meter_click_bar(ts);
        bar.push_voices(&counter_bar(ts, Ratio { n: 3, span: 4 }).unwrap()).unwrap();
        let score = Score::single(bar);
        let mut audio = Audio::new(120).unwrap();
        audio.set_seed(42);
        audio.set_playback_options(PlaybackOptions {
            played: Played::Clicks,
            count_in: true,
            gap,
            ..Default::default()
        });
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 8_000);
        // A bar of 4/4 at 120 bpm is 2 s; the count-in one more.
        for _ in 0..(8_000 * 2 * (bars + 1)) {
            source.next();
        }
        source.heard.retain(|(bar, _)| bar.is_none_or(|b| b < bars));
        source.heard
    }

    /// Of `heard`, the bars in which a sound of the click bar, and those in
    /// which one of the counter rhythm sounded; and whether the count-in did.
    fn layers_heard(heard: &[(Option<u64>, SoundType)]) -> (Vec<u64>, Vec<u64>, bool) {
        let bars = |counter: bool| {
            let mut bars: Vec<u64> = heard
                .iter()
                .filter(|(_, s)| !matches!(s, SoundType::CountIn | SoundType::CountInSoft))
                .filter(|(_, s)| s.is_counter() == counter)
                .filter_map(|(bar, _)| *bar)
                .collect();
            bars.dedup();
            bars
        };
        let count_in = heard.iter().any(|(bar, s)| bar.is_none() && *s == SoundType::CountIn);
        (bars(false), bars(true), count_in)
    }

    #[test]
    fn silent_bars_can_silence_one_layer_of_the_metronome() {
        let pattern = |mute| GapClick {
            enabled: true,
            mode: GapMode::Pattern,
            on_bars: 4,
            off_bars: 4,
            mute,
            ..GapClick::default()
        };
        let all: Vec<u64> = (0..16).collect();
        let on: Vec<u64> = all.iter().copied().filter(|b| b % 8 < 4).collect();

        let (clicks, counter, count_in) =
            layers_heard(&heard_with_gap(pattern(GapMute::Counter), 16));
        assert_eq!(counter, on);
        assert_eq!(clicks, all);
        assert!(count_in);

        let (clicks, counter, count_in) =
            layers_heard(&heard_with_gap(pattern(GapMute::ClickBar), 16));
        assert_eq!(clicks, on);
        assert_eq!(counter, all);
        assert!(count_in);

        // All clicks: both are silent in an off bar.
        let (clicks, counter, count_in) =
            layers_heard(&heard_with_gap(pattern(GapMute::Metronome), 16));
        assert_eq!((clicks, counter), (on.clone(), on));
        assert!(count_in);
    }

    #[test]
    fn random_silent_bars_filter_only_the_chosen_layer() {
        let random = |mute| GapClick {
            enabled: true,
            mode: GapMode::Random,
            random_percent: 50,
            mute,
            ..GapClick::default()
        };
        let all: Vec<u64> = (0..16).collect();
        let (clicks, counter, _) = layers_heard(&heard_with_gap(random(GapMute::Counter), 16));
        assert_eq!(clicks, all);
        assert!(counter.len() < all.len(), "{counter:?}");
        let (clicks, counter, _) = layers_heard(&heard_with_gap(random(GapMute::ClickBar), 16));
        assert_eq!(counter, all);
        assert!(clicks.len() < all.len(), "{clicks:?}");
    }

    #[test]
    fn the_count_in_is_in_the_meter_of_the_ranges_first_bar() {
        let score = Score::new(vec![
            Measure::new(TimeSignature::FOUR_FOUR),
            Measure::new(TimeSignature::SIX_EIGHT),
            Measure::new(TimeSignature::FOUR_FOUR),
        ]);
        let plan = count_in_plan(&score, BarRange::new(1, 2)).unwrap();
        assert_eq!(plan.ticks, DEFAULT_GRID.ticks_per_measure(&TimeSignature::SIX_EIGHT));
        assert_eq!(plan.clicks.len(), 6);
        assert_eq!(count_in_plan(&score, None).unwrap().clicks.len(), 4);
    }

    /// A source playing `score` with `options` at 120 BPM, past the count-in.
    fn playing(score: &Score, options: PlaybackOptions) -> (Audio, MetronomeSource) {
        let mut audio = Audio::new(120).unwrap();
        audio.set_audio_settings(silent_settings());
        audio.set_playback_options(options);
        audio.update(&PlayerState::Playing, 120, score, 0.0);
        let source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), 8_000);
        (audio, source)
    }

    /// The bar played (counted from 1), the bars played, whether muted, and
    /// the ramp's tempo, at the middle of each of the next `bars` bars of
    /// 2 s (4/4 at 120 BPM, tempo changes aside).
    fn per_bar(source: &mut MetronomeSource, bars: usize) -> Vec<(usize, u64, bool, u32)> {
        (0..bars)
            .map(|_| {
                for _ in 0..8_000 {
                    source.next();
                }
                let timing = &source.local_params.plan.timing;
                let bar = timing.measure_at_global_tick(source.tick_source.cursor()) + 1;
                let loop_len = timing.loop_bars().len();
                let state = source.current_bar().unwrap();
                // What the app's ramp counts, from the engine itself.
                assert_eq!(state.loop_len, loop_len);
                let bpm = (120.0 * source.tempo_scale()).round() as u32;
                for _ in 0..8_000 {
                    source.next();
                }
                (bar, state.bar, state.muted, bpm)
            })
            .collect()
    }

    #[test]
    fn gap_click_and_ramp_count_the_bars_and_passes_of_the_range() {
        let score = score_of(TimeSignature::FOUR_FOUR, 4);
        let gap = GapClick { enabled: true, on_bars: 1, off_bars: 1, ..GapClick::default() };
        let ramp = TempoRamp {
            enabled: true,
            target_bpm: 200,
            step_bpm: 10,
            every: 1,
            unit: RampUnit::Loops,
            ..TempoRamp::default()
        };
        let range = BarRange::new(1, 2);
        let (_audio, mut source) =
            playing(&score, PlaybackOptions { gap, range, ..Default::default() });
        let gaps: Vec<_> = per_bar(&mut source, 4).iter().map(|&(b, n, m, _)| (b, n, m)).collect();
        assert_eq!(gaps, [(2, 0, false), (3, 1, true), (2, 2, false), (3, 3, true)]);

        let (_audio, mut source) =
            playing(&score, PlaybackOptions { ramp, range, ..Default::default() });
        // Bars at 120 BPM last 2 s, at 130 BPM less: look at the first pass
        // only by the bars played.
        let first = per_bar(&mut source, 2);
        assert_eq!(
            first.iter().map(|&(b, n, _, t)| (b, n, t)).collect::<Vec<_>>(),
            [(2, 0, 120), (3, 1, 120)]
        );
        let next = per_bar(&mut source, 1)[0];
        assert_eq!((next.0, next.1, next.3), (2, 2, 130));
    }

    #[test]
    fn a_plan_with_a_new_range_moves_neither_the_cursor_nor_starts_over() {
        let score = score_of(TimeSignature::FOUR_FOUR, 8);
        let range = BarRange::new(2, 5);
        let (mut audio, mut source) =
            playing(&score, PlaybackOptions { range, ..Default::default() });
        // Halfway through bar 5 of 3..=6.
        for _ in 0..(8_000 * 5) {
            source.next();
        }
        let before = source.tick_source.cursor();
        let bars = source.tick_source.bars();
        audio.set_playback_options(PlaybackOptions {
            range: BarRange::new(2, 7),
            ..Default::default()
        });
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let published = audio.playback_position().unwrap().0;
        assert!((published - before).abs() < 2_000.0, "{published} {before}");
        for _ in 0..1024 {
            source.next();
        }
        assert_eq!(source.local_params.plan.timing.loop_bars(), BarRange::new(2, 7).unwrap());
        assert!(!source.tick_source.in_count_in());
        assert!(source.tick_source.cursor() > before);
        assert_eq!(source.tick_source.bars(), bars);
        let timing = &source.local_params.plan.timing;
        assert_eq!(timing.measure_at_global_tick(source.tick_source.cursor()), 4);
        // The old range's length counts for a ramp in loops until the barline.
        assert_eq!(source.tick_source.loop_len(), 4);
        for _ in 0..8_000 {
            source.next();
        }
        assert_eq!(source.tick_source.loop_len(), 6);
    }

    #[test]
    fn count_in_clicks_every_beat_unit() {
        use SoundType::{CountIn as C, CountInSoft as S};
        // 7/8 (2+3+2): all seven eighths, the group starts louder.
        assert_eq!(count_in_of(TimeSignature::new(7, 8)), [C, S, C, S, S, C, S]);
        assert_eq!(count_in_of(TimeSignature::SIX_EIGHT), [C, S, S, C, S, S]);
        assert_eq!(count_in_of(TimeSignature::FOUR_FOUR), [C, C, C, C]);
    }

    // #385: tempo changes per bar, as the engine plays them.

    const RATE: u32 = 8_000;

    /// Four bars of 4/4 at a start tempo of `start`, ♩=`change` from bar
    /// `at` (counted from 1).
    fn changing_score(start: u32, at: usize, change: u32) -> Score {
        let mut score = score_of(TimeSignature::FOUR_FOUR, 4);
        score.set_start_bpm(start);
        score.set_tempo_change(at - 1, Some(change));
        score
    }

    /// Samples of a 4/4 bar at `bpm`.
    fn bar_samples(bpm: f64) -> f64 {
        4.0 * 60.0 / bpm * f64::from(RATE)
    }

    /// A source playing `score` at its start tempo with `options`.
    fn started(score: &Score, options: PlaybackOptions) -> (Audio, MetronomeSource) {
        let bpm = score.start_bpm();
        let mut audio = Audio::new(bpm).unwrap();
        audio.set_audio_settings(silent_settings());
        audio.set_playback_options(options);
        audio.update(&PlayerState::Playing, bpm, score, 0.0);
        let source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        (audio, source)
    }

    /// Samples of the count-in, then for each of the next `bars` bars the
    /// bar played (from 1), the bars played before it and its length in
    /// samples.
    fn bars_heard(source: &mut MetronomeSource, bars: usize) -> (u64, Vec<(usize, u64, u64)>) {
        source.next();
        let mut count_in = 1;
        while source.tick_source.in_count_in() {
            source.next();
            count_in += 1;
        }
        let at = |s: &MetronomeSource| {
            s.local_params.plan.timing.measure_at_global_tick(s.tick_source.cursor()) + 1
        };
        let mut out = Vec::new();
        let (mut bar, mut played, mut start) =
            (at(source), source.tick_source.bars(), source.samples_processed as u64);
        while out.len() < bars {
            source.next();
            if source.tick_source.bars() != played {
                let now = source.samples_processed as u64;
                out.push((bar, played, now - start));
                (bar, played, start) = (at(source), source.tick_source.bars(), now);
            }
        }
        (count_in, out)
    }

    fn assert_samples(got: u64, want: f64, what: &str) {
        assert!((got as f64 - want).abs() <= 2.0, "{what}: {got} samples, want {want}");
    }

    #[test]
    fn a_loop_from_the_middle_counts_in_and_plays_each_bar_at_its_own_tempo() {
        let score = changing_score(100, 3, 120);
        let options =
            PlaybackOptions { count_in: true, range: BarRange::new(1, 2), ..Default::default() };
        let (_audio, mut source) = started(&score, options);
        let (count_in, bars) = bars_heard(&mut source, 3);
        assert_samples(count_in, bar_samples(100.0), "count-in at bar 2's tempo");
        let want = [(2, 100.0), (3, 120.0), (2, 100.0)];
        for (&(bar, _, len), (want_bar, bpm)) in bars.iter().zip(want) {
            assert_eq!(bar, want_bar);
            assert_samples(len, bar_samples(bpm), &format!("bar {bar}"));
        }
    }

    #[test]
    fn a_loop_after_the_first_change_counts_in_at_the_written_tempo() {
        let score = changing_score(100, 3, 120);
        let options =
            PlaybackOptions { count_in: true, range: BarRange::new(2, 3), ..Default::default() };
        let (_audio, mut source) = started(&score, options);
        let (count_in, bars) = bars_heard(&mut source, 3);
        assert_samples(count_in, bar_samples(120.0), "count-in at bar 3's tempo");
        for (bar, _, len) in bars {
            assert_samples(len, bar_samples(120.0), &format!("bar {bar}"));
        }
    }

    #[test]
    fn a_ramp_speeds_up_the_start_bars_on_every_pass_but_never_a_changed_bar() {
        // From 100 up by 20 a bar; bars 2-3 loop, bar 3 is ♩=120.
        let score = changing_score(100, 3, 120);
        let ramp = TempoRamp {
            enabled: true,
            target_bpm: 200,
            step_bpm: 20,
            every: 1,
            ..TempoRamp::default()
        };
        let options = PlaybackOptions {
            count_in: true,
            ramp,
            range: BarRange::new(1, 2),
            ..Default::default()
        };
        let (_audio, mut source) = started(&score, options);
        let (count_in, bars) = bars_heard(&mut source, 4);
        // The count-in plays bar 2's marking at a ramp scale of 1.0.
        assert_samples(count_in, bar_samples(100.0), "count-in");
        // After the wrap bar 2 plays its marking × the ramp's scale for the
        // bars played (100 → 140 at the third bar); bar 3 its written 120.
        let want = [(2, 0, 100.0), (3, 1, 120.0), (2, 2, 140.0), (3, 3, 120.0)];
        for (&(bar, played, len), (want_bar, want_played, bpm)) in bars.iter().zip(want) {
            assert_eq!((bar, played), (want_bar, want_played));
            assert_samples(len, bar_samples(bpm), &format!("bar {bar}, pass at {played}"));
        }
    }

    #[test]
    fn a_tempo_change_edited_while_playing_is_heard_on_the_bar_without_starting_over() {
        let mut score = score_of(TimeSignature::FOUR_FOUR, 4);
        score.set_start_bpm(120);
        let (mut audio, mut source) = started(&score, PlaybackOptions::default());
        // Halfway through bar 1.
        for _ in 0..(bar_samples(120.0) / 2.0) as usize {
            source.next();
        }
        let cursor = source.tick_source.cursor();
        score.set_tempo_change(2, Some(60));
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        source.next();
        assert!(source.tick_source.cursor() >= cursor, "the cursor went back");
        assert_eq!(source.tick_source.bars(), 0, "playback started over");
        let (_, bars) = bars_heard(&mut source, 3);
        assert_eq!(bars[1].0, 2);
        assert_samples(bars[1].2, bar_samples(120.0), "bar 2");
        assert_eq!(bars[2].0, 3);
        assert_samples(bars[2].2, bar_samples(60.0), "bar 3 at the new tempo");
    }

    /// The samples at which the next `n` chords (or strokes) start, and the
    /// samples of the MIDI note-ons sent meanwhile.
    fn chord_samples(source: &mut MetronomeSource, n: usize) -> (Vec<u64>, Vec<u64>) {
        let mut chords = Vec::new();
        let mut notes = Vec::new();
        source.heard.clear();
        while chords.len() < n {
            let before = source.heard.len();
            source.next();
            let now = source.samples_processed as u64 - 1;
            for (_, sound) in &source.heard[before..] {
                if matches!(sound, SoundType::Chord { .. } | SoundType::Stroke { .. }) {
                    chords.push(now);
                }
            }
            while let Some(record) = source.midi_ring.pop() {
                let (kind, _, sample) = midi_out::decode(record);
                if kind == 1 || kind == 3 {
                    notes.push(sample);
                }
            }
        }
        (chords, notes)
    }

    #[test]
    fn chords_and_their_midi_notes_start_at_the_barlines_of_each_bars_tempo() {
        // Bar 1 at 120 lasts 2 s, bar 2 at 60 lasts 4 s.
        let score = changing_score(120, 2, 60);
        let options = PlaybackOptions {
            chords: Some(ChordProgression::parse("C|F|G|C").unwrap()),
            chord_pad: false,
            ..Default::default()
        };
        let (mut audio, mut source) = started(&score, options);
        audio.set_chord_midi(Some(Box::new(QuietSink)), 0, 100, None);
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let (chords, notes) = chord_samples(&mut source, 3);
        let start = chords[0] as f64;
        assert_samples(chords[1], start + bar_samples(120.0), "chord of bar 2");
        assert_samples(chords[2], start + bar_samples(120.0) + bar_samples(60.0), "chord of bar 3");
        for &chord in &chords {
            assert!(
                notes.iter().any(|&n| (n as f64 - chord as f64).abs() <= 2.0),
                "no MIDI note at {chord}"
            );
        }
    }

    #[test]
    fn strokes_follow_the_bars_tempo_while_their_notes_stay_spread_ms_apart() {
        use grooph_measure::strum::{ChordStyle, Stroke, StrokeDirection, StrumPattern};
        let ts = TimeSignature::FOUR_FOUR;
        let q = DEFAULT_GRID.ticks_per_beat(&ts);
        let strokes = (0..4)
            .map(|k| Stroke {
                offset_ticks: k * q,
                direction: StrokeDirection::Down,
                accent: false,
            })
            .collect();
        let pattern = StrumPattern::new(DEFAULT_GRID.ticks_per_measure(&ts), strokes).unwrap();
        let score = changing_score(120, 2, 60);
        let options = PlaybackOptions {
            chords: Some(ChordProgression::parse("C|C").unwrap()),
            chord_pad: false,
            chord_style: ChordStyle::Strum { pattern, spread_ms: 20 },
            ..Default::default()
        };
        let (mut audio, mut source) = started(&score, options);
        audio.set_chord_midi(Some(Box::new(QuietSink)), 0, 100, None);
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let (strokes, notes) = chord_samples(&mut source, 6);
        // A quarter lasts 0.5 s in bar 1 and 1 s in bar 2.
        assert_samples(strokes[1] - strokes[0], f64::from(RATE) / 2.0, "strokes in bar 1");
        assert_samples(strokes[5] - strokes[4], f64::from(RATE), "strokes in bar 2");
        // The notes of a stroke: 20 ms apart in either bar.
        let spread = f64::from(RATE) * 0.020;
        for &stroke in [strokes[0], strokes[4]].iter() {
            let mut of: Vec<u64> =
                notes.iter().copied().filter(|&n| n >= stroke && n < stroke + 2_000).collect();
            of.sort_unstable();
            assert!(of.len() >= 2, "stroke at {stroke}: {of:?}");
            assert_samples(of[1] - of[0], spread, &format!("notes of the stroke at {stroke}"));
        }
    }

    /// A score of 2 to 5 bars of 4/4 with a random start tempo and random
    /// tempo changes, for the laws.
    fn random_changing_score(rng: &mut grooph_measure::generator::Rng) -> Score {
        let mut score = score_of(TimeSignature::FOUR_FOUR, 2 + rng.below(4));
        score.set_start_bpm(60 + 10 * rng.below(10) as u32);
        for idx in 1..score.len() {
            let tempo = [None, Some(60), Some(90), Some(150)][rng.below(4)];
            score.set_tempo_change(idx, tempo);
        }
        score
    }

    /// A random loop range of `score`.
    fn random_range(score: &Score, rng: &mut grooph_measure::generator::Rng) -> Option<BarRange> {
        let first = rng.below(score.len());
        BarRange::new(first, first + rng.below(score.len() - first))
    }

    fn random_ramp(rng: &mut grooph_measure::generator::Rng) -> TempoRamp {
        TempoRamp {
            enabled: true,
            target_bpm: [40, 200, 300][rng.below(3)],
            step_bpm: 10 + 10 * rng.below(3) as u32,
            every: 1,
            ..TempoRamp::default()
        }
    }

    #[test]
    fn law_ramp_only_before_first_change_over_random_scores_and_ramps() {
        use grooph_measure::generator::Rng;
        for seed in 0..12 {
            let mut rng = Rng::new(seed);
            let score = random_changing_score(&mut rng);
            let first_change = score.first_tempo_change();
            let ramp = random_ramp(&mut rng);
            let (_audio, mut source) =
                started(&score, PlaybackOptions { ramp, ..Default::default() });
            let (_, bars) = bars_heard(&mut source, score.len() + 2);
            for (bar, played, len) in bars {
                let bpm = 4.0 * 60.0 * f64::from(RATE) / len as f64;
                assert!((19.9..=300.1).contains(&bpm), "seed {seed}, bar {bar}: {bpm}");
                if first_change.is_some_and(|f| bar > f) {
                    let written = f64::from(score.tempo_at(bar - 1));
                    assert_samples(
                        len,
                        bar_samples(written),
                        &format!("seed {seed}, bar {bar} at {played}"),
                    );
                }
            }
        }
    }

    #[test]
    fn law_count_in_plays_first_loop_bar_over_random_loops() {
        use grooph_measure::generator::Rng;
        for seed in 0..12 {
            let mut rng = Rng::new(seed);
            let score = random_changing_score(&mut rng);
            let range = random_range(&score, &mut rng);
            let ramp = random_ramp(&mut rng);
            let options = PlaybackOptions { count_in: true, ramp, range, ..Default::default() };
            let (_audio, mut source) = started(&score, options);
            let (count_in, bars) = bars_heard(&mut source, 1);
            let first = range.map_or(0, |r| r.first());
            assert_eq!(bars[0].0, first + 1, "seed {seed}");
            let marking = f64::from(score.tempo_at(first));
            assert_samples(count_in, bar_samples(marking), &format!("seed {seed}, count-in"));
        }
    }

    #[test]
    fn law_wrap_plays_first_loop_bar_ramped_over_random_loops_and_ramps() {
        use grooph_measure::generator::Rng;
        for seed in 0..12 {
            let mut rng = Rng::new(seed);
            let score = random_changing_score(&mut rng);
            let range = random_range(&score, &mut rng);
            let ramp = random_ramp(&mut rng);
            let first = range.map_or(0, |r| r.first());
            let loop_len = range.map_or(score.len(), |r| r.len());
            let options = PlaybackOptions { ramp, range, ..Default::default() };
            let (_audio, mut source) = started(&score, options);
            let (_, bars) = bars_heard(&mut source, 3 * loop_len + 1);
            let start = score.start_bpm();
            let marking = f64::from(score.tempo_at(first));
            let ramped = score.first_tempo_change().is_none_or(|f| first < f);
            for &(bar, played, len) in bars.iter().filter(|&&(b, p, _)| b == first + 1 && p > 0) {
                let scale = if ramped {
                    f64::from(ramp.bpm_for_bar(start, played, loop_len)) / f64::from(start)
                } else {
                    1.0
                };
                assert_samples(
                    len,
                    bar_samples(marking * scale),
                    &format!("seed {seed}, bar {bar} at {played}"),
                );
            }
        }
    }

    #[test]
    fn law_chords_follow_bar_tempo_over_random_scores() {
        use grooph_measure::generator::Rng;
        for seed in 0..12 {
            let mut rng = Rng::new(seed);
            let score = random_changing_score(&mut rng);
            let options = PlaybackOptions {
                chords: Some(ChordProgression::parse("C|F").unwrap()),
                chord_pad: false,
                ..Default::default()
            };
            let (mut audio, mut source) = started(&score, options);
            audio.set_chord_midi(Some(Box::new(QuietSink)), 0, 100, None);
            audio.update(&PlayerState::Playing, score.start_bpm(), &score, 0.0);
            let (chords, notes) = chord_samples(&mut source, score.len());
            let mut want = chords[0] as f64;
            for (idx, &chord) in chords.iter().enumerate() {
                assert_samples(chord, want, &format!("seed {seed}, chord of bar {}", idx + 1));
                assert!(
                    notes.iter().any(|&n| (n as f64 - chord as f64).abs() <= 2.0),
                    "seed {seed}: no MIDI note at {chord}"
                );
                want += bar_samples(f64::from(score.tempo_at(idx)));
            }
        }
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use grooph_measure::click::meter_click_bar;
    use grooph_measure::grid::DEFAULT_GRID;
    use grooph_measure::{Score, TimeSignature};

    const RATE: u32 = 48_000;

    /// Four bars of 4/4 clicks (eight seconds at 120 bpm): no loop wrap in the tests.
    fn four_bars() -> Score {
        Score::new((0..4).map(|_| meter_click_bar(TimeSignature::FOUR_FOUR)).collect())
    }

    /// Whole blocks of samples: the published cursor is updated once per block.
    const BLOCKS: usize = 47; // 47 * 1024 samples, about one second
    const SAMPLES: usize = BLOCKS * 1024;

    /// Ticks per quarter note of the score's grid.
    fn ticks_per_quarter() -> f64 {
        f64::from(DEFAULT_GRID.ticks_per_whole) / 4.0
    }

    /// A fresh engine at `bpm` plays `options` with the external `ratio`
    /// for `samples` samples; returns the cursor afterwards.
    fn cursor_after(bpm: u32, options: PlaybackOptions, ratio: Option<f64>, samples: usize) -> f64 {
        let score = four_bars();
        let mut audio = Audio::new(bpm).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(options);
        audio.set_sync_tempo(ratio);
        audio.update(&PlayerState::Playing, bpm, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        for _ in 0..samples {
            source.next().unwrap();
        }
        // The cursor is published at the start of a sample's render: one more
        // sample puts the count of `samples` into the published position.
        source.next().unwrap();
        audio.playback_position().unwrap().0
    }

    fn clicks() -> PlaybackOptions {
        PlaybackOptions { played: Played::Clicks, ..Default::default() }
    }

    #[test]
    fn the_external_tempo_scales_the_cursor() {
        // About a second at 120 bpm is two beats; at twice the tempo, four.
        let half = cursor_after(120, clicks(), None, SAMPLES);
        let double = cursor_after(120, clicks(), Some(2.0), SAMPLES);
        let want = SAMPLES as f64 / f64::from(RATE) * 2.0 * ticks_per_quarter();
        assert!((half - want).abs() < 0.001 * want, "{half} vs {want}");
        assert!((double - 2.0 * want).abs() < 0.001 * want, "{double} vs {}", 2.0 * want);
    }

    #[test]
    fn the_external_tempo_pauses_the_ramp() {
        // A ramp that would climb to 240 bpm, bar by bar: under an external
        // tempo of 1.0 the cursor runs at the score's tempo all the time.
        let ramp = TempoRamp {
            enabled: true,
            target_bpm: 240,
            step_bpm: 120,
            every: 1,
            unit: RampUnit::Bars,
            end: RampEnd::Hold,
            keep_reached: false,
        };
        let ramped = PlaybackOptions { ramp, ..clicks() };
        let steady = cursor_after(120, clicks(), None, 4 * SAMPLES);
        let held = cursor_after(120, ramped.clone(), Some(1.0), 4 * SAMPLES);
        assert!((held - steady).abs() < 0.001 * steady, "{held} vs {steady}");
        // Without the external tempo the ramp does climb.
        let climbing = cursor_after(120, ramped, None, 4 * SAMPLES);
        assert!(climbing > 1.2 * steady, "{climbing} vs {steady}");
    }

    /// Four bars of 4/4 clicks, the first at 120 bpm (the page's tempo) and
    /// then every bar from the third at 60 bpm.
    fn two_tempos() -> Score {
        let mut score = four_bars();
        assert!(score.set_tempo_change(2, Some(60)));
        score
    }

    #[test]
    fn under_the_external_tempo_a_tempo_change_in_the_score_does_not_change_the_tempo() {
        // The clock sets the tempo: at the page's 120 bpm (ratio 1.0) the cursor
        // runs at 120 bpm through the tempo change too, not at the written 60.
        let samples = 281 * 1024; // about six seconds: into the third bar
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.set_sync_tempo(Some(1.0));
        audio.update(&PlayerState::Playing, 120, &two_tempos(), 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        for _ in 0..samples {
            source.next().unwrap();
        }
        source.next().unwrap();
        let cursor = audio.playback_position().unwrap().0;
        let want = samples as f64 / f64::from(RATE) * 2.0 * ticks_per_quarter();
        assert!((cursor - want).abs() < 0.001 * want, "{cursor} vs {want}");
    }

    #[test]
    fn a_seek_moves_the_cursor_to_its_tick() {
        let score = four_bars();
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        for _ in 0..RATE {
            source.next().unwrap();
        }
        let target = 3.0 * ticks_per_quarter();
        audio.seek(target);
        audio.update(&PlayerState::Playing, 120, &score, 1.0);
        for _ in 0..1024 {
            source.next().unwrap();
        }
        // The cursor is at the target after the seek, plus the 1024 samples rendered since.
        let per_sample = 2.0 * ticks_per_quarter() / f64::from(RATE);
        let cursor = audio.playback_position().unwrap().0;
        assert!(cursor >= target - 1.0 && cursor <= target + 1024.0 * per_sample + 1.0, "{cursor}");
    }

    #[test]
    fn a_seek_at_lands_on_the_tick_at_the_playout_of_the_block_it_applies_at() {
        let score = four_bars();
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        // The output plays sample n at 10 s + n / RATE on the app clock.
        let base = 10.0;
        source.buffer_playout(base);
        source.next().unwrap();
        // The cursor is at beat 3 at the app time the published sample plays.
        let target = 3.0 * ticks_per_quarter();
        audio.seek_at(target, base);
        audio.update(&PlayerState::Playing, 120, &score, 1.0);
        assert!(audio.playback_timed().unwrap().seek_pending);
        // The seek applies at the block starting at sample 1024: the cursor is
        // then where the clock is at that block's playout.
        for _ in 0..1024 {
            source.next().unwrap();
        }
        let applied_at = base + 1024.0 / f64::from(RATE);
        let want = target + (applied_at - base) * 2.0 * ticks_per_quarter();
        let timed = audio.playback_timed().unwrap();
        assert!(!timed.seek_pending);
        assert!((timed.tick - want).abs() < 1e-6, "{} vs {want}", timed.tick);
    }

    #[test]
    fn under_the_sync_a_seek_into_a_bar_lands_at_that_bars_tempo() {
        // The cursor starts in the 120 bpm bar; the seek goes into the third
        // bar, written at 60 bpm. Under the sync at ratio 1.0 that bar runs at
        // the page's 120, so the landing moves at 120 bpm, not at the cursor's
        // bar's scale applied to the written 60.
        let score = two_tempos();
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.set_sync_tempo(Some(1.0));
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        let base = 10.0;
        source.buffer_playout(base);
        source.next().unwrap();
        let target = 8.0 * ticks_per_quarter();
        audio.seek_at(target, base);
        audio.update(&PlayerState::Playing, 120, &score, 1.0);
        for _ in 0..1024 {
            source.next().unwrap();
        }
        let applied_at = base + 1024.0 / f64::from(RATE);
        let want = target + (applied_at - base) * 2.0 * ticks_per_quarter();
        let timed = audio.playback_timed().unwrap();
        assert!((timed.tick - want).abs() < 1e-6, "{} vs {want}", timed.tick);
    }

    #[test]
    fn a_seek_at_without_playout_times_lands_on_its_tick() {
        let score = four_bars();
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        source.next().unwrap();
        let target = 3.0 * ticks_per_quarter();
        audio.seek_at(target, 10.0);
        audio.update(&PlayerState::Playing, 120, &score, 1.0);
        for _ in 0..1024 {
            source.next().unwrap();
        }
        assert_eq!(audio.playback_timed().unwrap().tick, target);
    }

    #[test]
    fn a_play_that_continues_from_a_position_starts_there() {
        let score = four_bars();
        let mut audio = Audio::new(120).unwrap();
        audio.skip_output = true;
        audio.set_playback_options(clicks());
        audio.update(&PlayerState::Playing, 120, &score, 0.0);
        let mut source = MetronomeSource::with_sample_rate(Arc::clone(&audio.shared_state), RATE);
        for _ in 0..RATE {
            source.next().unwrap();
        }
        // Stop, then a play that restarts and seeks in the same frame.
        audio.update(&PlayerState::Stopped, 120, &score, 1.0);
        for _ in 0..1024 {
            source.next().unwrap();
        }
        let target = 5.0 * ticks_per_quarter();
        audio.restart();
        audio.seek(target);
        audio.update(&PlayerState::Playing, 120, &score, 1.1);
        source.next().unwrap();
        for _ in 0..2048 {
            source.next().unwrap();
        }
        let cursor = audio.playback_position().unwrap().0;
        assert!(
            cursor >= target
                && cursor < target + 2048.0 * 2.0 * ticks_per_quarter() / f64::from(RATE) + 1.0,
            "{cursor} vs {target}"
        );
    }
}
