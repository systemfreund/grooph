use grooph_measure::chord::{Chord, ChordProgression};
use grooph_measure::click::{ClickBars, ClickLevel};
use grooph_measure::generator::Subdivision;
use grooph_measure::ghost::ghost_onsets;
use grooph_measure::grid::DEFAULT_GRID;
use grooph_measure::onsets::HeadOnset;
use grooph_measure::strum::{ChordStyle, Stroke};
use grooph_measure::tempo::ScoreTiming;
use grooph_measure::{Instrument, Score, Technique, VoiceBar};
use std::collections::BTreeMap;

use crate::AudioSettings;
use crate::sounds::{CHORD_GAIN, Level};
use crate::trainer::GapMute;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SoundType {
    Downbeat,
    PrimaryBeat,
    /// Primary beat that the click pattern sets to [`ClickLevel::Soft`].
    SoftBeat,
    AccentedBeat,
    Beat,
    /// Quiet rhythm hit: a soft (ghost) note written on the line, or a
    /// generated one on a free subdivision slot.
    Ghost,
    /// Click of the count-in bar before playback starts.
    CountIn,
    /// Count-in click on a beat unit inside a beat group (the eighths
    /// between the group starts of 7/8), quieter than [`SoundType::CountIn`].
    CountInSoft,
    /// Clicks of the counter rhythm (see [`grooph_measure::counter`]), at
    /// the levels of its notes.
    CounterStrong,
    CounterMedium,
    CounterSoft,
    /// A head of a drum kit score, played on the kit.
    Kit(KitHit),
    /// A chord of the progression (see [`Schedule::with_chords`]): the
    /// `slot`th chord of global bar `bar`, bars counted across score loops.
    Chord {
        bar: u64,
        slot: u8,
    },
    /// Stroke `index` of the strum pattern (see [`ChordStyle::Strum`]) over
    /// the chord in `slot` of global bar `bar`.
    Stroke {
        bar: u64,
        slot: u8,
        index: u16,
    },
}

/// One head of the drum kit: what is hit, how and how hard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct KitHit {
    pub(crate) instrument: Instrument,
    pub(crate) technique: Technique,
    pub(crate) level: Level,
}

impl SoundType {
    /// What `onset` plays: the rhythm voice's note, accented, plain or soft,
    /// for a head on the one line, the kit for the others. A soft head on
    /// the line is a written ghost note: it plays like the generated ones,
    /// with the soft recording and the ghost volume of the mixer.
    fn of_head(onset: &HeadOnset) -> Self {
        let head = onset.head;
        match head.instrument() {
            Instrument::Rhythm if head.accented() => SoundType::AccentedBeat,
            Instrument::Rhythm if head.soft() => SoundType::Ghost,
            Instrument::Rhythm => SoundType::Beat,
            instrument => {
                let level = if head.accented() {
                    Level::Strong
                } else if head.soft() {
                    Level::Soft
                } else {
                    Level::Normal
                };
                SoundType::Kit(KitHit { instrument, technique: head.technique(), level })
            }
        }
    }
}

/// Volume of [`SoundType::CountInSoft`] relative to the count-in volume.
const COUNT_IN_SOFT_GAIN: f32 = 0.6;
/// Volume of the strong and soft counter clicks relative to the counter
/// volume of the mixer, which is the medium click's.
const COUNTER_STRONG_GAIN: f32 = 1.4;
pub(crate) const COUNTER_SOFT_GAIN: f32 = 0.5;

pub(crate) struct SoundProfile {
    pub(crate) freq_mult: f32,
    pub(crate) gain: f32,
}

impl SoundType {
    /// Whether a muted bar with `mute` silences this sound.
    pub(crate) fn muted_by(self, mute: GapMute) -> bool {
        match self {
            SoundType::CountIn | SoundType::CountInSoft => false,
            SoundType::Downbeat | SoundType::PrimaryBeat | SoundType::SoftBeat => {
                mute != GapMute::Counter
            }
            SoundType::CounterStrong | SoundType::CounterMedium | SoundType::CounterSoft => {
                mute != GapMute::ClickBar
            }
            SoundType::AccentedBeat
            | SoundType::Beat
            | SoundType::Ghost
            | SoundType::Kit(_)
            | SoundType::Chord { .. }
            | SoundType::Stroke { .. } => mute == GapMute::Everything,
        }
    }

    pub(crate) fn profile(self, settings: &AudioSettings) -> SoundProfile {
        let muted = match self {
            SoundType::Downbeat
            | SoundType::PrimaryBeat
            | SoundType::SoftBeat
            | SoundType::CounterStrong
            | SoundType::CounterMedium
            | SoundType::CounterSoft => settings.metronome_muted,
            SoundType::AccentedBeat | SoundType::Beat | SoundType::Ghost => settings.rhythm_muted,
            SoundType::CountIn
            | SoundType::CountInSoft
            | SoundType::Chord { .. }
            | SoundType::Stroke { .. } => false,
            SoundType::Kit(_) => settings.kit_muted,
        };
        let profile = match self {
            SoundType::Downbeat => SoundProfile { freq_mult: 3.375, gain: settings.downbeat },
            SoundType::PrimaryBeat => SoundProfile { freq_mult: 1.0, gain: settings.primary },
            SoundType::SoftBeat => SoundProfile { freq_mult: 1.0, gain: settings.soft },
            SoundType::AccentedBeat => SoundProfile { freq_mult: 2.25, gain: settings.accent },
            SoundType::Beat => SoundProfile { freq_mult: 1.5, gain: settings.beat },
            SoundType::Ghost => SoundProfile { freq_mult: 1.5, gain: settings.ghost },
            SoundType::CountIn => SoundProfile { freq_mult: 2.25, gain: settings.count_in },
            SoundType::CountInSoft => {
                SoundProfile { freq_mult: 1.0, gain: COUNT_IN_SOFT_GAIN * settings.count_in }
            }
            SoundType::CounterStrong => SoundProfile {
                freq_mult: 5.0,
                gain: (COUNTER_STRONG_GAIN * settings.counter).min(1.0),
            },
            SoundType::CounterMedium => SoundProfile { freq_mult: 4.0, gain: settings.counter },
            SoundType::CounterSoft => {
                SoundProfile { freq_mult: 4.0, gain: COUNTER_SOFT_GAIN * settings.counter }
            }
            SoundType::Chord { .. } | SoundType::Stroke { .. } => {
                SoundProfile { freq_mult: 1.0, gain: CHORD_GAIN }
            }
            SoundType::Kit(hit) => SoundProfile {
                freq_mult: 1.0,
                gain: hit.level_gain() * settings.kit.of(hit.instrument),
            },
        };
        if muted { SoundProfile { gain: 0.0, ..profile } } else { profile }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct Schedule {
    map: BTreeMap<u64, Vec<SoundType>>,
    /// The chords sounding over the score, see [`Schedule::with_chords`].
    chords: Option<ChordProgression>,
    /// The MIDI notes of each chord of each bar, voiced when the progression is set.
    voicings: Vec<Vec<Vec<u8>>>,
    /// How the chords sound: as blocks, or stroke by stroke.
    style: ChordStyle,
}

impl Schedule {
    /// Build a schedule covering the entire score. Keys are global ticks across
    /// the score loop; per-measure offsets come from `timing.measure_start_tick`.
    /// `ghost_notes` adds [`SoundType::Ghost`] on the free slots of that grid.
    /// Notes and ghost notes sound at their swung position (see
    /// [`ScoreTiming::performed_global_tick`]). `click` holds the click bar
    /// of each meter, or is `None` for no clicks: its notes click at their level (accented is the
    /// downbeat click, plain the primary beat click, soft the soft click),
    /// swung like the notes.
    pub(crate) fn build(
        score: &Score,
        timing: &ScoreTiming,
        ghost_notes: Option<Subdivision>,
        click: Option<&ClickBars>,
    ) -> Self {
        let mut map: BTreeMap<u64, Vec<SoundType>> = BTreeMap::new();

        for (idx, measure) in score.measures().iter().enumerate() {
            let ts = measure.time_signature();

            if let Some(click) = click {
                add_clicks(&mut map, timing, idx, click.for_meter(ts).first_voice());
            }

            // The heads of every voice, the one line's as before.
            for onset in measure.head_onsets() {
                map.entry(timing.performed_global_tick(idx, onset.tick))
                    .or_default()
                    .push(SoundType::of_head(&onset));
            }

            if let Some(subdivision) = ghost_notes {
                for t in ghost_onsets(measure, subdivision) {
                    map.entry(timing.performed_global_tick(idx, t))
                        .or_default()
                        .push(SoundType::Ghost);
                }
            }
        }

        Self { map, chords: None, voicings: Vec::new(), style: ChordStyle::Block }
    }

    /// A schedule of clicks only ([`Played::Clicks`](crate::Played)): each
    /// measure of `score` is a click bar, its first voice clicking at its
    /// levels like [`Self::build`]'s click bars, and a second voice, if any,
    /// its counter rhythm. The counter clicks sound where they are written:
    /// a counter rhythm does not swing.
    pub(crate) fn clicks(score: &Score, timing: &ScoreTiming) -> Self {
        let mut map: BTreeMap<u64, Vec<SoundType>> = BTreeMap::new();
        for (idx, measure) in score.measures().iter().enumerate() {
            add_clicks(&mut map, timing, idx, measure.first_voice());
            let Some(counter) = measure.voice(crate::COUNTER_VOICE) else {
                continue;
            };
            let onsets = DEFAULT_GRID.compute_onset_ticks(counter.beats());
            for (beat, &t) in counter.beats().iter().zip(&onsets) {
                let sound = match ClickLevel::of(beat) {
                    ClickLevel::Strong => SoundType::CounterStrong,
                    ClickLevel::Medium => SoundType::CounterMedium,
                    ClickLevel::Soft => SoundType::CounterSoft,
                    ClickLevel::Off => continue,
                };
                map.entry(timing.to_global_tick(idx, t)).or_default().push(sound);
            }
        }
        Self { map, chords: None, voicings: Vec::new(), style: ChordStyle::Block }
    }

    /// The schedule with `chords` sounding over it: each bar's chords split
    /// the bar evenly (chord `k` of `n` starts at `k / n` of its ticks), and
    /// the progression loops over its bars whatever the score's length.
    pub(crate) fn with_chords(mut self, chords: ChordProgression) -> Self {
        self.voicings = chords
            .bars()
            .iter()
            .map(|bar| bar.iter().map(crate::sounds::voicing).collect())
            .collect();
        self.chords = Some(chords);
        self
    }

    /// The schedule with its chords sounding in `style`: strumming replaces
    /// each chord's block with the pattern's strokes.
    pub(crate) fn with_chord_style(mut self, style: ChordStyle) -> Self {
        self.style = style;
        self
    }

    /// Stroke `index` of the strum pattern, if the chords strum.
    pub(crate) fn stroke_at(&self, index: u16) -> Option<Stroke> {
        match &self.style {
            ChordStyle::Strum { pattern, .. } => pattern.strokes().get(usize::from(index)).copied(),
            ChordStyle::Block => None,
        }
    }

    /// Milliseconds between the notes of a stroke, if the chords strum.
    pub(crate) fn spread_ms(&self) -> Option<u16> {
        match &self.style {
            ChordStyle::Strum { spread_ms, .. } => Some(*spread_ms),
            ChordStyle::Block => None,
        }
    }

    /// Whether the schedule has a chord progression.
    pub(crate) fn has_chords(&self) -> bool {
        self.chords.is_some()
    }

    /// The MIDI notes of the chord in `slot` of global bar `bar`.
    pub(crate) fn voicing_at(&self, bar: u64, slot: u8) -> Option<&[u8]> {
        let bars = self.voicings.len() as u64;
        if bars == 0 {
            return None;
        }
        let notes = self.voicings.get((bar % bars) as usize)?.get(usize::from(slot))?;
        Some(notes.as_slice())
    }

    /// The chord in `slot` of global bar `bar`, if the schedule has chords.
    pub(crate) fn chord_at(&self, bar: u64, slot: u8) -> Option<Chord> {
        let chords = self.chords.as_ref().filter(|c| !c.is_empty())?;
        let bars = chords.len() as u64;
        chords.chords_at((bar % bars) as usize).get(usize::from(slot)).copied()
    }

    /// Collect the sounds of the half-open tick interval `[start, end)`, which
    /// lies in one bar: the triggers, and the chords starting in it. `bar` is
    /// that bar's number, counted from 0 over the bars played (across loops).
    pub(crate) fn collect(
        &self,
        timing: &ScoreTiming,
        start: u64,
        end: f64,
        bar: u64,
        out: &mut Vec<SoundType>,
    ) {
        self.collect_in_range(start, end, out);
        self.collect_chords(timing, start, end, bar, out);
    }

    fn collect_chords(
        &self,
        timing: &ScoreTiming,
        start: u64,
        end: f64,
        bar: u64,
        out: &mut Vec<SoundType>,
    ) {
        let Some(chords) = self.chords.as_ref().filter(|c| !c.is_empty()) else {
            return;
        };
        if timing.measure_count() == 0 {
            return;
        }
        let idx = timing.measure_at_global_tick(start as f64);
        let measure_start = timing.measure_start_tick(idx);
        let ticks = u64::from(timing.ticks_per_measure(idx));
        let chords_of_bar = chords.chords_at((bar % chords.len() as u64) as usize);
        let n = chords_of_bar.len() as u64;
        let ChordStyle::Strum { pattern, .. } = &self.style else {
            for slot in 0..n {
                let at = measure_start + slot * ticks / n;
                if at >= start && (at as f64) < end {
                    out.push(SoundType::Chord { bar, slot: slot as u8 });
                }
            }
            return;
        };
        // The pattern restarts at each measure's start; its strokes are in
        // order, so the first one past the measure ends the list.
        for (index, stroke) in pattern.strokes().iter().enumerate() {
            let o = u64::from(stroke.offset_ticks);
            if o >= ticks {
                break;
            }
            let at = measure_start + o;
            if at >= start && (at as f64) < end {
                let slot = chord_slot(o, ticks, n);
                out.push(SoundType::Stroke { bar, slot, index: index as u16 });
            }
        }
    }

    /// Collect all sounds in the half-open tick interval `[start, end)`.
    /// `end` is `f64` because the audio cursor advances in sub-tick steps.
    pub(crate) fn collect_in_range(&self, start: u64, end: f64, out: &mut Vec<SoundType>) {
        let mut k = start;
        while (k as f64) < end {
            if let Some(sounds) = self.map.get(&k) {
                out.extend_from_slice(sounds);
            }
            k += 1;
        }
    }
}

/// The clicks of `bar` in measure `idx` at their levels (accented is the
/// downbeat click, plain the primary beat click, soft the soft click), swung
/// like the notes.
fn add_clicks(
    map: &mut BTreeMap<u64, Vec<SoundType>>,
    timing: &ScoreTiming,
    idx: usize,
    bar: &VoiceBar,
) {
    let onsets = DEFAULT_GRID.compute_onset_ticks(bar.beats());
    for (beat, &t) in bar.beats().iter().zip(&onsets) {
        let sound = match ClickLevel::of(beat) {
            ClickLevel::Strong => SoundType::Downbeat,
            ClickLevel::Medium => SoundType::PrimaryBeat,
            ClickLevel::Soft => SoundType::SoftBeat,
            ClickLevel::Off => continue,
        };
        map.entry(timing.performed_global_tick(idx, t)).or_default().push(sound);
    }
}

/// The chord of the `n` that sounds at tick `o` of a bar of `ticks`: the
/// last one that starts at or before it (chord `k` starts at `k * ticks / n`).
fn chord_slot(o: u64, ticks: u64, n: u64) -> u8 {
    (0..n).rev().find(|&k| k * ticks / n <= o).unwrap_or(0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use grooph_measure::duration::q;
    use grooph_measure::{Beat, Measure, Score, TimeSignature};

    fn score_of_quarters(ts_list: &[TimeSignature]) -> Score {
        Score::new(
            ts_list
                .iter()
                .map(|ts| {
                    let mut m = Measure::new(*ts);
                    for i in 0..(ts.beats as usize) {
                        m.first_voice_mut().set_beat(i, Beat::note(q())).unwrap();
                    }
                    m
                })
                .collect(),
        )
    }

    #[test]
    fn voice_mutes_silence_their_sounds_but_not_the_count_in() {
        let settings = AudioSettings {
            metronome_muted: true,
            rhythm_muted: true,
            count_in: 0.8,
            ..AudioSettings::default()
        };
        for sound in [
            SoundType::Downbeat,
            SoundType::PrimaryBeat,
            SoundType::SoftBeat,
            SoundType::AccentedBeat,
            SoundType::Beat,
            SoundType::Ghost,
        ] {
            assert_eq!(sound.profile(&settings).gain, 0.0, "{sound:?}");
        }
        assert_eq!(SoundType::CountIn.profile(&settings).gain, 0.8);
        let only_rhythm = AudioSettings { rhythm_muted: true, ..AudioSettings::default() };
        assert_eq!(SoundType::Downbeat.profile(&only_rhythm).gain, only_rhythm.downbeat);
        assert_eq!(SoundType::Beat.profile(&only_rhythm).gain, 0.0);
    }

    /// Metronome sounds of the first bar of a one-measure `ts` score with
    /// `pattern`, as (tick in the bar, sound).
    fn clicks(ts: TimeSignature, bar: &str) -> Vec<(u64, SoundType)> {
        let score = Score::new(vec![Measure::new(ts)]);
        let timing = ScoreTiming::from_score(&score, 120);
        let mut bars = ClickBars::default();
        let bar = grooph_measure::notation::parse_score(&format!("{ts} {bar}")).unwrap();
        bars.set(bar.measures()[0].clone());
        let s = Schedule::build(&score, &timing, None, Some(&bars));
        s.map
            .iter()
            .flat_map(|(&t, sounds)| sounds.iter().map(move |&x| (t, x)))
            .filter(|(_, x)| {
                matches!(x, SoundType::Downbeat | SoundType::PrimaryBeat | SoundType::SoftBeat)
            })
            .collect()
    }

    #[test]
    fn default_click_pattern_is_downbeat_and_primary_beats() {
        let eighth = DEFAULT_GRID.ticks_per_beat(&TimeSignature::SEVEN_EIGHT) as u64;
        // 7/8 as 2+3+2.
        assert_eq!(
            clicks(TimeSignature::SEVEN_EIGHT, ">q q. q"),
            [
                (0, SoundType::Downbeat),
                (2 * eighth, SoundType::PrimaryBeat),
                (5 * eighth, SoundType::PrimaryBeat)
            ]
        );
    }

    #[test]
    fn meters_never_set_click_their_beat_unit() {
        // 4/4 then 5/8, no click bar set: quarters, then every eighth.
        let four = TimeSignature::FOUR_FOUR;
        let five = TimeSignature::FIVE_EIGHT;
        let score = Score::new(vec![Measure::new(four), Measure::new(five)]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        let quarter = DEFAULT_GRID.ticks_per_beat(&four) as u64;
        let eighth = DEFAULT_GRID.ticks_per_beat(&five) as u64;
        let bar_two = 4 * quarter;
        let click_ticks: Vec<u64> = s
            .map
            .iter()
            .filter(|(_, sounds)| {
                sounds.iter().any(|x| {
                    matches!(x, SoundType::Downbeat | SoundType::PrimaryBeat | SoundType::SoftBeat)
                })
            })
            .map(|(&t, _)| t)
            .collect();
        let expected: Vec<u64> =
            (0..4).map(|i| i * quarter).chain((0..5).map(|i| bar_two + i * eighth)).collect();
        assert_eq!(click_ticks, expected);
    }

    #[test]
    fn click_pattern_sets_the_sound_of_each_group() {
        let eighth = DEFAULT_GRID.ticks_per_beat(&TimeSignature::SEVEN_EIGHT) as u64;
        assert_eq!(
            clicks(TimeSignature::SEVEN_EIGHT, "q r:q. >q"),
            [(0, SoundType::PrimaryBeat), (5 * eighth, SoundType::Downbeat)]
        );
        let quarter = DEFAULT_GRID.ticks_per_beat(&TimeSignature::FOUR_FOUR) as u64;
        assert_eq!(
            clicks(TimeSignature::FOUR_FOUR, ">q (q) q (q)"),
            [
                (0, SoundType::Downbeat),
                (quarter, SoundType::SoftBeat),
                (2 * quarter, SoundType::PrimaryBeat),
                (3 * quarter, SoundType::SoftBeat)
            ]
        );
    }

    #[test]
    fn click_bars_play_every_note_and_skip_rests() {
        let quarter = DEFAULT_GRID.ticks_per_beat(&TimeSignature::FOUR_FOUR) as u64;
        let third = quarter / 3;
        // Triplets with the middle one silent, on one beat.
        let c = clicks(TimeSignature::FOUR_FOUR, ">t8 r:t8 (t8) q q q");
        assert_eq!(
            c,
            [
                (0, SoundType::Downbeat),
                (2 * third, SoundType::SoftBeat),
                (quarter, SoundType::PrimaryBeat),
                (2 * quarter, SoundType::PrimaryBeat),
                (3 * quarter, SoundType::PrimaryBeat)
            ]
        );
    }

    #[test]
    fn a_rhythm_without_click_bars_plays_only_its_notes() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, None);
        let clicks = [SoundType::Downbeat, SoundType::PrimaryBeat, SoundType::SoftBeat];
        assert!(!s.map.is_empty());
        assert!(s.map.values().flatten().all(|sound| !clicks.contains(sound)));
    }

    #[test]
    fn soft_beats_play_at_their_own_volume() {
        let settings = AudioSettings { soft: 0.3, ..AudioSettings::default() };
        assert_eq!(SoundType::SoftBeat.profile(&settings).gain, 0.3);
        assert!(SoundType::SoftBeat.muted_by(GapMute::Metronome));
    }

    #[test]
    fn each_mute_silences_its_sounds() {
        use GapMute::*;
        let kit = SoundType::Kit(KitHit {
            instrument: Instrument::Snare,
            technique: Technique::Normal,
            level: Level::Normal,
        });
        let clicks = [SoundType::Downbeat, SoundType::PrimaryBeat, SoundType::SoftBeat];
        let counter = [SoundType::CounterStrong, SoundType::CounterMedium, SoundType::CounterSoft];
        let notes = [SoundType::AccentedBeat, SoundType::Beat, SoundType::Ghost, kit];
        let count_in = [SoundType::CountIn, SoundType::CountInSoft];
        // (mute, clicks, counter, notes)
        for (mute, c, k, n) in [
            (Metronome, true, true, false),
            (Everything, true, true, true),
            (ClickBar, true, false, false),
            (Counter, false, true, false),
        ] {
            for s in clicks {
                assert_eq!(s.muted_by(mute), c, "{s:?} by {mute:?}");
            }
            for s in counter {
                assert_eq!(s.muted_by(mute), k, "{s:?} by {mute:?}");
            }
            for s in notes {
                assert_eq!(s.muted_by(mute), n, "{s:?} by {mute:?}");
            }
            for s in count_in {
                assert!(!s.muted_by(mute), "{s:?} by {mute:?}");
            }
        }
    }

    #[test]
    fn single_measure_score_has_downbeat_at_zero() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        assert!(s.map.contains_key(&0));
        assert!(s.map[&0].contains(&SoundType::Downbeat));
    }

    #[test]
    fn multi_measure_downbeats_at_measure_starts() {
        let score = score_of_quarters(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::FOUR_FOUR,
        ]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        for i in 0..score.len() {
            let start = timing.measure_start_tick(i);
            let sounds = s.map.get(&start).expect("downbeat key");
            assert!(sounds.contains(&SoundType::Downbeat), "no downbeat at idx {i}");
        }
    }

    #[test]
    fn counter_bars_click_unswung_at_their_levels() {
        use grooph_measure::counter::{Ratio, counter_bar};
        use grooph_measure::swing::{Swing, SwingUnit};
        let ts = TimeSignature::FOUR_FOUR;
        let mut counter = counter_bar(ts, Ratio { n: 3, span: 2 }).unwrap();
        counter.first_voice_mut().set_click_level(1, ClickLevel::Strong);
        counter.first_voice_mut().set_click_level(2, ClickLevel::Off);
        counter.first_voice_mut().set_click_level(3, ClickLevel::Soft);
        // Two click bars with the counter rhythm as their second voice.
        let bar = |ts: TimeSignature| {
            let mut bar = ClickBars::default().for_meter(ts);
            bar.push_voices(&counter).unwrap();
            bar
        };
        let score = Score::new(vec![bar(ts), bar(ts)]);
        let swing = Swing { unit: SwingUnit::Eighths, percent: 75 };
        let timing = ScoreTiming::from_score(&score, 120).with_swing(swing);
        let s = Schedule::clicks(&score, &timing);
        let counter_clicks: Vec<_> = s
            .map
            .iter()
            .flat_map(|(&t, sounds)| sounds.iter().map(move |&x| (t, x)))
            .filter(|(_, x)| x.is_counter())
            .collect();
        // Quarter triplets: a click every 2/3 of a beat, in both bars, where
        // they are written although the eighths swing.
        let third = DEFAULT_GRID.ticks_per_beat(&ts) as u64 * 2 / 3;
        let bar_ticks = timing.measure_start_tick(1);
        assert_eq!(counter_clicks.len(), 10);
        assert_eq!(counter_clicks[0], (0, SoundType::CounterMedium));
        assert_eq!(counter_clicks[1], (third, SoundType::CounterStrong));
        assert_eq!(counter_clicks[2], (3 * third, SoundType::CounterSoft));
        assert_eq!(counter_clicks[5], (bar_ticks, SoundType::CounterMedium));
    }

    #[test]
    fn counter_clicks_follow_the_metronome_mute_and_muted_bars() {
        let metronome_muted = AudioSettings { metronome_muted: true, ..AudioSettings::default() };
        assert_eq!(SoundType::CounterMedium.profile(&metronome_muted).gain, 0.0);
        let rhythm_muted = AudioSettings { rhythm_muted: true, ..AudioSettings::default() };
        assert!(SoundType::CounterMedium.profile(&rhythm_muted).gain > 0.0);
        assert!(SoundType::CounterSoft.muted_by(GapMute::Metronome));
    }

    #[test]
    fn multi_measure_notes_offset_by_measure_start() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR, TimeSignature::FOUR_FOUR]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));

        let m1_start = timing.measure_start_tick(1);
        let onsets = DEFAULT_GRID.compute_onset_ticks(score.measures()[1].first_voice().beats());
        for &local in &onsets {
            let key = m1_start + local as u64;
            assert!(s.map.contains_key(&key), "missing key {key} for measure 1 note");
        }
    }

    #[test]
    fn ghost_notes_fill_free_sixteenths_only_when_enabled() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR]);
        let timing = ScoreTiming::from_score(&score, 120);
        let ghosts =
            |s: &Schedule| s.map.values().flatten().filter(|&&x| x == SoundType::Ghost).count();
        assert_eq!(ghosts(&Schedule::build(&score, &timing, None, Some(&ClickBars::default()))), 0);
        let with = Schedule::build(
            &score,
            &timing,
            Some(Subdivision::Sixteenths),
            Some(&ClickBars::default()),
        );
        // 16 sixteenth slots minus 4 quarter-note onsets.
        assert_eq!(ghosts(&with), 12);
        assert!(!with.map[&0].contains(&SoundType::Ghost));
    }

    #[test]
    fn swing_delays_offbeat_notes_and_ghosts() {
        use grooph_measure::duration::e;
        use grooph_measure::swing::{Swing, SwingUnit};
        let mut m = Measure::new(TimeSignature::FOUR_FOUR);
        for i in 0..8 {
            m.first_voice_mut().set_beat(i, Beat::note(e())).unwrap();
        }
        let score = Score::new(vec![m]);
        let swing = Swing { unit: SwingUnit::Eighths, percent: 75 };
        let timing = ScoreTiming::from_score(&score, 120).with_swing(swing);
        let s = Schedule::build(
            &score,
            &timing,
            Some(Subdivision::Sixteenths),
            Some(&ClickBars::default()),
        );

        let tpq = DEFAULT_GRID.ticks_of(&q()).unwrap() as u64;
        let tpe = tpq / 2;
        let tps = tpq / 4;
        for beat in 0..4 {
            let on = beat * tpq;
            assert!(s.map[&on].contains(&SoundType::Beat));
            // The "&" moves to the fourth sixteenth; nothing is left straight.
            assert!(s.map[&(on + 3 * tps)].contains(&SoundType::Beat));
            assert!(!s.map.contains_key(&(on + tpe)));
            // Ghost "e" is stretched along with the first half of the pair.
            assert!(s.map[&(on + tps * 3 / 2)].contains(&SoundType::Ghost));
        }
    }

    #[test]
    fn collect_in_range_picks_up_boundary_inclusive_start_exclusive_end() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR]);
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        // Downbeat is at tick 0.
        let mut out = vec![];
        s.collect_in_range(0, 1.0, &mut out);
        assert!(out.contains(&SoundType::Downbeat));
        // Half-open: starting *after* the downbeat should not collect it.
        let mut out2 = vec![];
        s.collect_in_range(1, 2.0, &mut out2);
        assert!(!out2.contains(&SoundType::Downbeat));
    }

    /// The chord sounds of `schedule` in bar `bar` (the measure it is in,
    /// counted from 0 over the score's measures), as (tick, bar, slot).
    fn chord_sounds(schedule: &Schedule, timing: &ScoreTiming, bar: u64) -> Vec<(u64, u64, u8)> {
        let idx = bar as usize % timing.measure_count();
        let start = timing.measure_start_tick(idx);
        let end = start + u64::from(timing.ticks_per_measure(idx));
        let mut found = Vec::new();
        for tick in start..end {
            let mut out = Vec::new();
            schedule.collect(timing, tick, (tick + 1) as f64, bar, &mut out);
            for sound in out {
                if let SoundType::Chord { bar, slot } = sound {
                    found.push((tick, bar, slot));
                }
            }
        }
        found
    }

    fn two_bars_with_chords(progression: &str) -> (ScoreTiming, Schedule, u64) {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR; 2]);
        let timing = ScoreTiming::from_score(&score, 120);
        let chords = ChordProgression::parse(progression).unwrap();
        let schedule = Schedule::build(&score, &timing, None, None).with_chords(chords);
        let bar = timing.ticks_per_measure(0) as u64;
        (timing, schedule, bar)
    }

    #[test]
    fn one_chord_per_bar_sounds_on_the_downbeat_of_each_bar() {
        let (timing, schedule, bar) = two_bars_with_chords("Am|F");
        assert_eq!(chord_sounds(&schedule, &timing, 0), vec![(0, 0, 0)]);
        assert_eq!(chord_sounds(&schedule, &timing, 1), vec![(bar, 1, 0)]);
    }

    #[test]
    fn two_chords_in_a_bar_split_it_evenly() {
        let (timing, schedule, bar) = two_bars_with_chords("Am F|C G");
        assert_eq!(chord_sounds(&schedule, &timing, 0), vec![(0, 0, 0), (bar / 2, 0, 1)]);
        assert_eq!(chord_sounds(&schedule, &timing, 1), vec![(bar, 1, 0), (bar + bar / 2, 1, 1)]);
    }

    #[test]
    fn the_progression_loops_over_its_bars_across_score_loops() {
        // Three bars against a two-bar score: bar 2 is the first measure
        // again, with the progression's third chord, and bar 3 the second.
        let (timing, schedule, bar) = two_bars_with_chords("Am|F|C");
        assert_eq!(chord_sounds(&schedule, &timing, 2), vec![(0, 2, 0)]);
        assert_eq!(chord_sounds(&schedule, &timing, 3), vec![(bar, 3, 0)]);
        let root = |bar| schedule.chord_at(bar, 0).map(|c| c.root);
        assert_eq!((root(2), root(3), root(4)), (Some(0), Some(9), Some(5)));
    }

    #[test]
    fn without_chords_the_schedule_has_no_chord_sounds() {
        let score = score_of_quarters(&[TimeSignature::FOUR_FOUR; 2]);
        let timing = ScoreTiming::from_score(&score, 120);
        let schedule = Schedule::build(&score, &timing, None, None);
        assert!(chord_sounds(&schedule, &timing, 0).is_empty());
        assert!(chord_sounds(&schedule, &timing, 1).is_empty());
        assert!(schedule.chord_at(0, 0).is_none());
    }

    /// The kit hits of a one-measure score, as (tick, instrument,
    /// technique, level).
    fn kit_hits(notation: &str) -> Vec<(u64, Instrument, Technique, Level)> {
        let score = grooph_measure::notation::parse_score(notation).unwrap();
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        s.map
            .iter()
            .flat_map(|(&t, sounds)| sounds.iter().map(move |&x| (t, x)))
            .filter_map(|(t, x)| match x {
                SoundType::Kit(h) => Some((t, h.instrument, h.technique, h.level)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_rock_groove_plays_every_head_of_both_voices() {
        use Instrument::{HiHat, Kick, Snare};
        use Technique::{Closed, Normal, Open};
        let hits = kit_hits("4/4 H:e S-H:e H:e >S-H:e H:e (S)-H:e Ho:e Hc:e ; K:q r:q K:q r:q");
        let e = DEFAULT_GRID.ticks_per_measure(&TimeSignature::FOUR_FOUR) as u64 / 8;
        let (n, strong, soft) = (Level::Normal, Level::Strong, Level::Soft);
        assert_eq!(
            hits,
            [
                (0, HiHat, Normal, n),
                (0, Kick, Normal, n),
                (e, Snare, Normal, n),
                (e, HiHat, Normal, n),
                (2 * e, HiHat, Normal, n),
                (3 * e, Snare, Normal, strong),
                (3 * e, HiHat, Normal, n),
                (4 * e, HiHat, Normal, n),
                (4 * e, Kick, Normal, n),
                (5 * e, Snare, Normal, soft),
                (5 * e, HiHat, Normal, n),
                (6 * e, HiHat, Open, n),
                (7 * e, HiHat, Closed, n),
            ]
        );
    }

    #[test]
    fn a_line_score_plays_its_notes_at_their_level() {
        let score = grooph_measure::notation::parse_score("4/4 q >e (e) r:q q").unwrap();
        let timing = ScoreTiming::from_score(&score, 120);
        let s = Schedule::build(&score, &timing, None, Some(&ClickBars::default()));
        let notes: Vec<(u64, SoundType)> = s
            .map
            .iter()
            .flat_map(|(&t, sounds)| sounds.iter().map(move |&x| (t, x)))
            .filter(|(_, x)| x.is_rhythm() || matches!(x, SoundType::Kit(_)))
            .collect();
        let q = DEFAULT_GRID.ticks_per_beat(&TimeSignature::FOUR_FOUR) as u64;
        assert_eq!(
            notes,
            [
                (0, SoundType::Beat),
                (q, SoundType::AccentedBeat),
                // A written ghost note on the line plays as a ghost note.
                (q + q / 2, SoundType::Ghost),
                (3 * q, SoundType::Beat),
            ]
        );
    }

    #[test]
    fn the_kit_has_its_own_mute_and_volumes() {
        let hit = |instrument, level| {
            SoundType::Kit(KitHit { instrument, technique: Technique::Normal, level })
        };
        let settings = AudioSettings::default();
        let kick = hit(Instrument::Kick, Level::Normal);
        assert!(kick.profile(&settings).gain > 0.0);
        let accent = hit(Instrument::Kick, Level::Strong).profile(&settings).gain;
        let ghost = hit(Instrument::Kick, Level::Soft).profile(&settings).gain;
        assert!(ghost < kick.profile(&settings).gain && kick.profile(&settings).gain < accent);
        // The rhythm's mute leaves the kit; the kit's silences it.
        let rhythm_muted = AudioSettings { rhythm_muted: true, ..settings };
        assert!(kick.profile(&rhythm_muted).gain > 0.0);
        let kit_muted = AudioSettings { kit_muted: true, ..settings };
        assert_eq!(kick.profile(&kit_muted).gain, 0.0);
        assert!(SoundType::Beat.profile(&kit_muted).gain > 0.0);
        let mut quiet_hats = settings;
        quiet_hats.kit.hihat = 0.0;
        assert_eq!(hit(Instrument::HiHat, Level::Normal).profile(&quiet_hats).gain, 0.0);
        assert_eq!(hit(Instrument::HiHatFoot, Level::Normal).profile(&quiet_hats).gain, 0.0);
        assert!(kick.profile(&quiet_hats).gain > 0.0);
        // Muted bars of the gap trainer silence the kit with the notes.
        assert!(kick.muted_by(GapMute::Everything) && !kick.muted_by(GapMute::Metronome));
    }
}
