use crate::grid::DEFAULT_GRID;
use crate::tempo::{DEFAULT_BPM, MAX_BPM, MIN_BPM};
use crate::{BeatIdx, Instrument, Measure, VoiceBar, VoiceIdx, Voicing};
use serde::{Deserialize, Serialize};

pub type MeasureIdx = usize;

/// A collection of one or more measures, on its staff.
///
/// Invariant: `measures` is never empty. The field is private so that only
/// the constructors and mutators here, which uphold it, change the list;
/// deserializing checks it (see [`InvalidScore`]). Its tempo changes keep
/// the tempo rule (see [`Score::keep_tempo_rule`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawScore")]
pub struct Score {
    /// The staff the score is written on.
    #[serde(default, skip_serializing_if = "StaffKind::is_line")]
    pub staff: StaffKind,
    /// Which voice each instrument of a kit is entered in. It only says where
    /// new heads go; the heads already written stay where they are.
    #[serde(default, skip_serializing_if = "Voicing::is_default")]
    pub voicing: Voicing,
    /// Whose rests the kit's staff leaves out in bars of two voices.
    #[serde(default, skip_serializing_if = "HiddenRests::is_none")]
    pub hidden_rests: HiddenRests,
    /// The tempo of the bars before the first tempo change (#385).
    start_bpm: u32,
    measures: Vec<Measure>,
}

/// The rests a kit score leaves out in its bars of two voices, as drum
/// charts often do where the rhythm reads clearly without them. A bar of
/// one voice, and the one line, keep every rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HiddenRests {
    /// Every rest is written.
    #[default]
    None,
    /// The lower voice's rests (the feet) are left out.
    Lower,
    /// The rests of both voices are left out.
    Both,
}

impl HiddenRests {
    /// The choices, the default first.
    pub const ALL: [Self; 3] = [Self::None, Self::Lower, Self::Both];

    fn is_none(&self) -> bool {
        *self == Self::None
    }

    /// Whether the rests of `voice` are left out, in a bar of two voices.
    pub fn hides(self, voice: VoiceIdx) -> bool {
        match self {
            Self::None => false,
            Self::Lower => voice > 0,
            Self::Both => true,
        }
    }
}

/// The staff a score is written on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StaffKind {
    /// One line, for a rhythm of one sound.
    #[default]
    Line,
    /// Five lines, for a drum kit: each instrument on its own line or space
    /// ([`crate::Instrument::staff_pos`]).
    Kit,
}

impl StaffKind {
    fn is_line(&self) -> bool {
        *self == StaffKind::Line
    }
}

/// A [`Score`] as saved, before its invariant is checked.
#[derive(Deserialize)]
struct RawScore {
    #[serde(default)]
    staff: StaffKind,
    #[serde(default)]
    voicing: Voicing,
    #[serde(default)]
    hidden_rests: HiddenRests,
    /// Missing in a score saved before #385: the default tempo.
    #[serde(default = "default_bpm")]
    start_bpm: u32,
    measures: Vec<Measure>,
}

fn default_bpm() -> u32 {
    DEFAULT_BPM
}

/// A saved score that does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidScore {
    /// It has no measures.
    Empty,
    /// Its start tempo is outside the tempo range.
    TempoOutOfRange { bpm: u32 },
}

impl std::fmt::Display for InvalidScore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("a score needs at least one measure"),
            Self::TempoOutOfRange { bpm } => {
                write!(f, "start tempo {bpm} is outside {MIN_BPM}-{MAX_BPM}")
            }
        }
    }
}

impl std::error::Error for InvalidScore {}

impl TryFrom<RawScore> for Score {
    type Error = InvalidScore;

    fn try_from(raw: RawScore) -> Result<Self, Self::Error> {
        if raw.measures.is_empty() {
            return Err(InvalidScore::Empty);
        }
        if !(MIN_BPM..=MAX_BPM).contains(&raw.start_bpm) {
            return Err(InvalidScore::TempoOutOfRange { bpm: raw.start_bpm });
        }
        let mut score = Self {
            staff: raw.staff,
            voicing: raw.voicing,
            hidden_rests: raw.hidden_rests,
            start_bpm: raw.start_bpm,
            measures: raw.measures,
        };
        score.keep_tempo_rule();
        Ok(score)
    }
}

impl Score {
    /// `measures` on one line. Panics if there are none.
    pub fn new(measures: Vec<Measure>) -> Self {
        assert!(!measures.is_empty(), "a score needs at least one measure");
        let mut score = Self {
            staff: StaffKind::Line,
            voicing: Voicing::default(),
            hidden_rests: HiddenRests::None,
            start_bpm: DEFAULT_BPM,
            measures,
        };
        score.keep_tempo_rule();
        score
    }

    /// The score on `staff` instead.
    pub fn with_staff(self, staff: StaffKind) -> Self {
        Self { staff, ..self }
    }

    /// The measures, at least one.
    pub fn measures(&self) -> &[Measure] {
        &self.measures
    }

    /// The measures, to edit in place; adding or removing one goes through
    /// [`Score::push`], [`Score::insert`], [`Score::remove`] and
    /// [`Score::truncate`], which keep at least one.
    pub fn measures_mut(&mut self) -> &mut [Measure] {
        &mut self.measures
    }

    /// The score with `voicing` as the rule for new heads.
    pub fn with_voicing(self, voicing: Voicing) -> Self {
        Self { voicing, ..self }
    }

    /// Strike each drum of the kit by one voice at a time in every measure
    /// (see [`Measure::undouble_instruments`]), keeping a doubled drum in
    /// the voice of the score's [`Voicing`]. Reports whether one was
    /// doubled.
    pub fn undouble_instruments(&mut self) -> bool {
        let voicing = self.voicing;
        self.measures.iter_mut().fold(false, |any, m| m.undouble_instruments(&voicing) | any)
    }

    /// The voicing the content of this kit score shows, for a score whose
    /// rule was not stored (a link): for each instrument the voice it is in
    /// most often, counting the measures of two voices or more, as a
    /// measure of one is a fill made so on purpose (all measures, if none
    /// has two). The first of the presets (`default` before the others)
    /// that agrees with every instrument the content has a voice for is
    /// the result; if none does, those instruments in their voices and
    /// the rest as `default` has them. A score of the one line gets
    /// `default`.
    pub fn derive_voicing(&self, default: Voicing) -> Voicing {
        if self.staff != StaffKind::Kit {
            return default;
        }
        let multi = self.measures.iter().any(|m| m.voices().len() > 1);
        // Per instrument: heads in the upper voice, heads in the lower.
        let mut count = [[0usize; 2]; Instrument::ALL.len()];
        for m in self.measures.iter().filter(|m| !multi || m.voices().len() > 1) {
            for (v, voice) in m.voices().iter().enumerate() {
                let heads = voice.beats().iter().flat_map(|b| b.heads().iter());
                // The one line's rhythm is always above, in no voicing.
                for head in heads.filter(|h| h.instrument() != Instrument::Rhythm) {
                    count[head.instrument() as usize][usize::from(v > 0)] += 1;
                }
            }
        }
        // `Some(true)` for lower, `None` where the content has no hint.
        let hint = |i: Instrument| {
            let [up, down] = count[i as usize];
            (up != down).then_some(down > up)
        };
        let agrees = |v: &Voicing| {
            Instrument::ALL.into_iter().all(|i| hint(i).is_none_or(|lower| v.is_lower(i) == lower))
        };
        std::iter::once(default).chain(Voicing::PRESETS).find(agrees).unwrap_or_else(|| {
            Voicing::from_lower(
                Instrument::ALL.into_iter().filter(|&i| hint(i).unwrap_or(default.is_lower(i))),
            )
        })
    }

    /// The tempo of the bars before the first tempo change (#385).
    pub fn start_bpm(&self) -> u32 {
        self.start_bpm
    }

    /// Set the start tempo, kept within the tempo range; whether it
    /// changed. Never touches a change.
    pub fn set_start_bpm(&mut self, bpm: u32) -> bool {
        let bpm = bpm.clamp(MIN_BPM, MAX_BPM);
        let changed = bpm != self.start_bpm;
        self.start_bpm = bpm;
        changed
    }

    /// The tempo change on bar `idx`, if it has one.
    pub fn tempo_change(&self, idx: MeasureIdx) -> Option<u32> {
        self.measures.get(idx).and_then(Measure::tempo_change)
    }

    /// Set or clear the tempo change of bar `idx` (a tempo kept within the
    /// tempo range), then keep the tempo rule; whether the score changed.
    /// Bar 0 never gets one, and a change equal to the change before is
    /// none: the bar plays that one anyway.
    pub fn set_tempo_change(&mut self, idx: MeasureIdx, bpm: Option<u32>) -> bool {
        if idx == 0 || idx >= self.measures.len() {
            return false;
        }
        let before: Vec<Option<u32>> = self.measures.iter().map(Measure::tempo_change).collect();
        self.measures[idx].set_tempo_change(bpm.map(|b| b.clamp(MIN_BPM, MAX_BPM)));
        self.keep_tempo_rule();
        self.measures.iter().map(Measure::tempo_change).ne(before)
    }

    /// The written tempo in force at bar `idx`: the start tempo before the
    /// first change.
    pub fn tempo_at(&self, idx: MeasureIdx) -> u32 {
        self.measures
            .iter()
            .take(idx + 1)
            .rev()
            .find_map(Measure::tempo_change)
            .unwrap_or(self.start_bpm)
    }

    /// The first bar with a tempo change.
    pub fn first_tempo_change(&self) -> Option<MeasureIdx> {
        self.measures.iter().position(|m| m.tempo_change().is_some())
    }

    /// Whether any bar has a tempo change.
    pub fn has_tempo_changes(&self) -> bool {
        self.first_tempo_change().is_some()
    }

    /// The tempo rule: no change on bar 0, none equal to the change before.
    /// The first change is compared with no other, not even the start
    /// tempo. Idempotent.
    pub fn keep_tempo_rule(&mut self) {
        let mut last = None;
        for (idx, m) in self.measures.iter_mut().enumerate() {
            match m.tempo_change() {
                Some(_) if idx == 0 => m.set_tempo_change(None),
                Some(bpm) if last == Some(bpm) => m.set_tempo_change(None),
                Some(bpm) => last = Some(bpm),
                None => {}
            }
        }
    }

    /// The measures, taken out of the score: at least one.
    pub fn into_measures(self) -> Vec<Measure> {
        self.measures
    }

    /// Add `measure` at the end.
    pub fn push(&mut self, measure: Measure) {
        self.measures.push(measure);
        self.keep_tempo_rule();
    }

    /// Add `measure` at `idx`, shifting the ones after it. Panics if `idx`
    /// is past the end, like [`Vec::insert`].
    pub fn insert(&mut self, idx: MeasureIdx, measure: Measure) {
        self.measures.insert(idx, measure);
        self.keep_tempo_rule();
    }

    /// Take out measure `idx`; `None`, and no change, if it is the only one
    /// or there is no such measure.
    pub fn remove(&mut self, idx: MeasureIdx) -> Option<Measure> {
        let removed = (self.measures.len() > 1 && idx < self.measures.len())
            .then(|| self.measures.remove(idx));
        self.keep_tempo_rule();
        removed
    }

    /// Keep the first `len` measures, and always the first one.
    pub fn truncate(&mut self, len: usize) {
        self.measures.truncate(len.max(1));
        self.keep_tempo_rule();
    }

    pub fn single(measure: Measure) -> Self {
        Self::new(vec![measure])
    }

    pub fn current(&self, idx: MeasureIdx) -> &Measure {
        &self.measures[idx]
    }

    pub fn current_mut(&mut self, idx: MeasureIdx) -> &mut Measure {
        &mut self.measures[idx]
    }

    pub fn len(&self) -> usize {
        self.measures.len()
    }

    /// The voice `cursor` is in. Panics if `cursor` is not in the score;
    /// [`Score::clamp_cursor`] puts it there.
    pub fn voice_at(&self, cursor: Cursor) -> &VoiceBar {
        self.measures[cursor.measure_idx].voice(cursor.voice).expect("the cursor's voice")
    }

    /// The voice `cursor` is in, to edit; see [`Score::voice_at`].
    pub fn voice_at_mut(&mut self, cursor: Cursor) -> &mut VoiceBar {
        self.measures[cursor.measure_idx].voice_mut(cursor.voice).expect("the cursor's voice")
    }

    /// `cursor` moved onto the score: the last measure, voice or beat where
    /// it is past it. An empty score (only possible by building one by hand,
    /// since [`Score::new`] and loading refuse it) gives [`Cursor::start`].
    pub fn clamp_cursor(&self, cursor: Cursor) -> Cursor {
        let Some(measure_idx) = self.len().checked_sub(1).map(|last| cursor.measure_idx.min(last))
        else {
            return Cursor::start();
        };
        let measure = &self.measures[measure_idx];
        let voice = cursor.voice.min(measure.voices().len().saturating_sub(1));
        let beats = measure.voice(voice).map_or(0, |v| v.beats().len());
        Cursor { measure_idx, voice, beat_idx: cursor.beat_idx.min(beats.saturating_sub(1)) }
    }

    /// `cursor` moved to `voice` of its measure, onto the beat sounding when
    /// the cursor's beat starts; the last voice where the measure has fewer
    /// (see [`Score::clamp_cursor`]).
    pub fn cursor_in_voice(&self, cursor: Cursor, voice: VoiceIdx) -> Cursor {
        let from = self.clamp_cursor(cursor);
        let to = self.clamp_cursor(Cursor { voice, ..from });
        let onsets = |c: Cursor| DEFAULT_GRID.compute_onset_ticks(self.voice_at(c).beats());
        let tick = onsets(from).get(from.beat_idx).copied().unwrap_or(0);
        self.cursor_at_tick(to, tick)
    }

    /// Where `cursor`'s beat starts, in ticks from the start of its measure.
    pub fn tick_of(&self, cursor: Cursor) -> u32 {
        let cursor = self.clamp_cursor(cursor);
        let onsets = DEFAULT_GRID.compute_onset_ticks(self.voice_at(cursor).beats());
        onsets.get(cursor.beat_idx).copied().unwrap_or(0)
    }

    /// `cursor` moved within its voice onto the beat sounding at `tick`
    /// (ticks from the start of its measure).
    pub fn cursor_at_tick(&self, cursor: Cursor, tick: u32) -> Cursor {
        let cursor = self.clamp_cursor(cursor);
        let onsets = DEFAULT_GRID.compute_onset_ticks(self.voice_at(cursor).beats());
        let beat_idx = onsets.iter().take_while(|&&t| t <= tick).count().saturating_sub(1);
        Cursor { beat_idx, ..cursor }
    }

    /// Whether a note of any voice plays an instrument of the kit
    /// ([`Beat::is_kit`](crate::Beat::is_kit)).
    pub fn has_kit_heads(&self) -> bool {
        self.measures.iter().flat_map(|m| m.voices()).flat_map(|v| v.beats()).any(|b| b.is_kit())
    }

    pub fn is_empty(&self) -> bool {
        self.measures.is_empty()
    }

    /// Whether `other` has the same meters and beats, measure by measure:
    /// everything that decides how the score sounds. The beats' tuplet
    /// groups count too, though two groupings of the same durations sound
    /// alike: such scores differ only in how they are written.
    pub fn same_beats(&self, other: &Score) -> bool {
        self.measures == other.measures
    }
}

/// Position within a score: which measure, which of its voices, and which
/// beat of that voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub measure_idx: MeasureIdx,
    /// Cursors saved before voices are in the first.
    #[serde(default)]
    pub voice: VoiceIdx,
    pub beat_idx: BeatIdx,
}

impl Cursor {
    pub fn start() -> Self {
        Self::at(0, 0)
    }

    /// Beat `beat_idx` of the first voice of measure `measure_idx`.
    pub fn at(measure_idx: MeasureIdx, beat_idx: BeatIdx) -> Self {
        Self::in_voice(measure_idx, 0, beat_idx)
    }

    /// Beat `beat_idx` of voice `voice` in measure `measure_idx`.
    pub fn in_voice(measure_idx: MeasureIdx, voice: VoiceIdx, beat_idx: BeatIdx) -> Self {
        Self { measure_idx, voice, beat_idx }
    }
}

impl Default for Cursor {
    fn default() -> Self {
        Self::start()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TimeSignature;

    #[test]
    fn a_drum_is_struck_by_one_voice_at_a_time() {
        use crate::Instrument;
        use crate::notation::parse_score;
        let doubled = parse_score("4/4 S-H:q H:q H:h ; S:q K:q K:h").unwrap();
        assert_eq!(doubled.measures()[0].doubled_instruments(), vec![(0, Instrument::Snare)]);
        // The same drum at another time, or another drum at the same time.
        let fine = parse_score("4/4 S-H:e H:e H:q H:h ; r:e S:e K:q K:h").unwrap();
        assert!(fine.measures()[0].doubled_instruments().is_empty());
        // The metronome's click and counter rhythm sound together.
        let rhythms = parse_score("4/4 q q q q ; q q q q").unwrap();
        assert!(rhythms.measures()[0].doubled_instruments().is_empty());
    }

    #[test]
    fn a_doubled_drum_stays_in_its_voice() {
        use crate::notation::{format_score, parse_score};
        let undoubled = |text: &str| {
            let mut score = parse_score(text).unwrap();
            let changed = score.undouble_instruments();
            assert!(score.measures()[0].doubled_instruments().is_empty());
            (changed, format_score(&score).unwrap())
        };
        // The snare stays above, its accent going along; the kick below.
        assert_eq!(
            undoubled("4/4 S-H:q H:q H:h ; >S:q K:q K:h"),
            (true, "4/4 >S-H:q H:q H:h ; r:q K:q K:h".to_owned())
        );
        assert_eq!(
            undoubled("4/4 K-H:q H:q H:h ; K:q K:q K:h"),
            (true, "4/4 H:q H:q H:h ; K:q K:q K:h".to_owned())
        );
        let fine = "4/4 S-H:e H:e H:q H:h ; r:e S:e K:q K:h";
        assert_eq!(undoubled(fine), (false, format_score(&parse_score(fine).unwrap()).unwrap()));
    }

    #[test]
    fn a_cursor_moves_to_the_beat_sounding_in_another_voice() {
        let mut score = crate::notation::parse_score("4/4 e e e e e e e e ; q q h").unwrap();
        let on = |s: &Score, beat, voice| s.cursor_in_voice(Cursor::in_voice(0, 0, beat), voice);
        assert_eq!(on(&score, 0, 1), Cursor::in_voice(0, 1, 0));
        assert_eq!(on(&score, 3, 1), Cursor::in_voice(0, 1, 1));
        assert_eq!(on(&score, 7, 1), Cursor::in_voice(0, 1, 2));
        assert_eq!(score.cursor_in_voice(Cursor::in_voice(0, 1, 2), 0), Cursor::in_voice(0, 0, 4));
        // A measure of one voice stays in it, until it has the other.
        let mut one = crate::notation::parse_score("4/4 e e e e e e e e").unwrap();
        assert_eq!(on(&one, 5, 1), Cursor::in_voice(0, 0, 5));
        one.measures_mut()[0].fill_voices(2);
        assert_eq!(one.measures()[0].voices().len(), 2);
        assert_eq!(on(&one, 5, 1), Cursor::in_voice(0, 1, 2));
        score.measures_mut()[0].fill_voices(2);
        assert_eq!(score.measures()[0].voices().len(), 2);
    }

    #[test]
    fn a_voicing_derived_from_content_that_fits_no_preset_is_custom() {
        use Instrument::{FloorTom, HiHat, Kick, Snare};
        let derive = |text: &str| {
            crate::notation::parse_score(text).unwrap().derive_voicing(Voicing::default())
        };
        // Kick and floor tom below, snare and hi-hat above: no preset.
        let custom = derive("4/4 S-H:q H:q H:q H:q ; K-FT:q r:q K:q r:q");
        assert_eq!(custom, Voicing::from_lower([Kick, FloorTom, Instrument::HiHatFoot]));
        assert!(!custom.is_lower(Snare) && !custom.is_lower(HiHat));
        // The hi-hat foot has no hint and is below as the default has it.
        assert!(custom.is_lower(Instrument::HiHatFoot));
        // A rhythm head in the lower voice is no hint: still one voice.
        let mixed = derive("4/4 K-H:q H:q S-H:q H:q ; q q q q");
        assert_eq!(mixed, Voicing::ONE_VOICE);
        // The one line keeps the default.
        assert_eq!(derive("4/4 q q q q"), Voicing::default());
    }

    #[test]
    fn the_voicing_is_saved_only_when_it_is_not_the_default() {
        let score = crate::notation::parse_score("4/4 H:q H:q H:q H:q ; K:q r:q K:q r:q").unwrap();
        let plain = ron::to_string(&score).unwrap();
        assert!(!plain.contains("voicing"), "{plain}");
        // A score saved before the voicing loads as hands and feet.
        assert_eq!(ron::from_str::<Score>(&plain).unwrap().voicing, Voicing::HANDS_FEET);
        for voicing in [Voicing::ONE_VOICE, Voicing::CYMBALS_ABOVE] {
            let text = ron::to_string(&score.clone().with_voicing(voicing)).unwrap();
            assert!(text.contains("voicing"), "{text}");
            assert_eq!(ron::from_str::<Score>(&text).unwrap().voicing, voicing);
        }
    }

    #[test]
    fn the_hidden_rests_are_saved_only_when_some_are_hidden() {
        let score = crate::notation::parse_score("4/4 H:q H:q H:q H:q ; K:q r:q K:q r:q").unwrap();
        let plain = ron::to_string(&score).unwrap();
        assert!(!plain.contains("hidden_rests"), "{plain}");
        // A score saved before the setting shows every rest.
        assert_eq!(ron::from_str::<Score>(&plain).unwrap().hidden_rests, HiddenRests::None);
        for hidden in [HiddenRests::Lower, HiddenRests::Both] {
            let mut with = score.clone();
            with.hidden_rests = hidden;
            let text = ron::to_string(&with).unwrap();
            assert!(text.contains("hidden_rests"), "{text}");
            assert_eq!(ron::from_str::<Score>(&text).unwrap().hidden_rests, hidden);
        }
        assert!(!HiddenRests::None.hides(0) && !HiddenRests::None.hides(1));
        assert!(!HiddenRests::Lower.hides(0) && HiddenRests::Lower.hides(1));
        assert!(HiddenRests::Both.hides(0) && HiddenRests::Both.hides(1));
    }

    #[test]
    fn a_doubled_drum_stays_in_the_voice_of_the_voicing() {
        use crate::notation::{format_score, parse_score};
        let mut score = parse_score("4/4 S-H:q H:q H:h ; S:q K:q K:h").unwrap();
        score.voicing = Voicing::CYMBALS_ABOVE;
        assert!(score.undouble_instruments());
        assert_eq!(format_score(&score).unwrap(), "4/4 H:q H:q H:h ; S:q K:q K:h");
    }

    #[test]
    fn score_single_constructor_yields_one_measure() {
        let m = Measure::new(TimeSignature::FOUR_FOUR);
        let s = Score::single(m);
        assert_eq!(s.len(), 1);
        assert!(!s.is_empty());
    }

    #[test]
    fn same_beats_compares_meters_and_beats() {
        let four = Measure::new(TimeSignature::FOUR_FOUR);
        let score = Score::new(vec![four.clone(), four.clone()]);
        assert!(score.same_beats(&score.clone()));

        // The same beats under another meter of the same length.
        let mut other_meter = score.clone();
        other_meter.measures[1].set_time_signature(TimeSignature::new(2, 2)).unwrap();
        assert_eq!(other_meter.measures[1].first_voice().beats(), four.first_voice().beats());
        assert!(!score.same_beats(&other_meter));

        let mut other_beat = score.clone();
        other_beat.measures[1].first_voice_mut().toggle_beat_kind(0, crate::Instrument::Rhythm);
        assert!(!score.same_beats(&other_beat));

        assert!(!score.same_beats(&Score::single(four)));
    }

    #[test]
    fn deserializing_rejects_an_empty_score() {
        let score = Score::single(Measure::new(TimeSignature::SEVEN_EIGHT));
        let back: Score = ron::from_str(&ron::to_string(&score).unwrap()).unwrap();
        assert!(score.same_beats(&back));
        let err = ron::from_str::<Score>("(measures: [])").unwrap_err().to_string();
        assert!(err.contains("at least one measure"), "{err}");
    }

    #[test]
    fn a_score_saved_before_staves_is_on_one_line() {
        let line = Score::single(Measure::new(TimeSignature::FOUR_FOUR));
        let saved = ron::to_string(&line).unwrap();
        assert!(!saved.contains("staff"), "a score on one line is saved as before: {saved}");
        let back: Score = ron::from_str(&saved).unwrap();
        assert_eq!(back.staff, StaffKind::Line);
        let kit = Score { staff: StaffKind::Kit, ..line };
        let back: Score = ron::from_str(&ron::to_string(&kit).unwrap()).unwrap();
        assert_eq!(back.staff, StaffKind::Kit);
    }

    #[test]
    fn cursor_start_is_zero_zero() {
        let c = Cursor::start();
        assert_eq!(c.measure_idx, 0);
        assert_eq!(c.beat_idx, 0);
    }

    #[test]
    fn cursor_at_sets_fields() {
        let c = Cursor::at(2, 5);
        assert_eq!(c.measure_idx, 2);
        assert_eq!(c.voice, 0);
        assert_eq!(c.beat_idx, 5);
    }

    #[test]
    fn a_cursor_saved_before_voices_is_in_the_first() {
        let back: Cursor = ron::from_str("(measure_idx: 2, beat_idx: 5)").unwrap();
        assert_eq!(back, Cursor::at(2, 5));
        let lower = Cursor::in_voice(1, 1, 3);
        assert_eq!(ron::from_str::<Cursor>(&ron::to_string(&lower).unwrap()).unwrap(), lower);
    }

    #[test]
    fn remove_and_truncate_keep_a_measure() {
        use crate::TimeSignature;
        let one = || Measure::new(TimeSignature::FOUR_FOUR);
        let mut score = Score::single(one());
        assert!(score.remove(0).is_none());
        assert_eq!(score.len(), 1);
        score.push(Measure::new(TimeSignature::THREE_FOUR));
        assert!(score.remove(5).is_none());
        assert_eq!(score.remove(0).map(|m| m.time_signature()), Some(TimeSignature::FOUR_FOUR));
        assert_eq!(score.len(), 1);
        score.push(one());
        score.push(one());
        score.truncate(0);
        assert_eq!(score.len(), 1);
        assert_eq!(score.measures()[0].time_signature(), TimeSignature::THREE_FOUR);
    }

    #[test]
    fn kit_heads_are_found_in_any_voice() {
        use crate::notation::parse_score;
        assert!(!parse_score("4/4 q q q q").unwrap().has_kit_heads());
        assert!(!parse_score("kit 4/4 q q q q").unwrap().has_kit_heads());
        assert!(parse_score("4/4 q q q q ; K:h K:h").unwrap().has_kit_heads());
        let line = parse_score("4/4 q q q q").unwrap();
        assert!(!line.measures[0].first_voice().beats()[0].is_kit());
    }

    #[test]
    fn clamp_cursor_on_a_hand_built_empty_score_is_the_start() {
        let empty = Score {
            staff: StaffKind::Line,
            voicing: Voicing::default(),
            hidden_rests: HiddenRests::None,
            start_bpm: DEFAULT_BPM,
            measures: Vec::new(),
        };
        assert_eq!(empty.clamp_cursor(Cursor::in_voice(3, 1, 2)), Cursor::start());
    }

    #[test]
    fn clamp_cursor_keeps_it_on_the_score() {
        let score = crate::notation::parse_score("4/4 q q q q ; h h | 2/4 q q").unwrap();
        assert_eq!(score.clamp_cursor(Cursor::in_voice(0, 1, 9)), Cursor::in_voice(0, 1, 1));
        // The second measure has one voice.
        assert_eq!(score.clamp_cursor(Cursor::in_voice(1, 1, 1)), Cursor::in_voice(1, 0, 1));
        assert_eq!(score.clamp_cursor(Cursor::in_voice(7, 0, 0)), Cursor::at(1, 0));
        assert_eq!(score.voice_at(Cursor::in_voice(0, 1, 0)).beats().len(), 2);
    }

    // #385: tempo changes per bar and the score's start tempo.

    /// `n` bars of 4/4 quarters at a start tempo of 100.
    fn quarter_bars(n: usize) -> Score {
        let text = ["4/4 q q q q"]
            .into_iter()
            .chain(std::iter::repeat_n("q q q q", n - 1))
            .collect::<Vec<_>>()
            .join(" | ");
        let mut score = crate::notation::parse_score(&text).unwrap();
        score.set_start_bpm(100);
        score
    }

    /// The tempo change of every bar.
    fn changes(score: &Score) -> Vec<Option<u32>> {
        (0..score.len()).map(|i| score.tempo_change(i)).collect()
    }

    /// Panics unless bar 0 has no change and no change equals the one before.
    fn assert_tempo_rule(score: &Score, context: &str) {
        assert_eq!(score.tempo_change(0), None, "a change on bar 1: {context}");
        let mut last = None;
        for (i, change) in changes(score).into_iter().enumerate() {
            if let Some(bpm) = change {
                assert_ne!(Some(bpm), last, "bar {} repeats the change before: {context}", i + 1);
                last = Some(bpm);
            }
        }
    }

    #[test]
    fn setting_a_change_equal_to_the_previous_change_writes_nothing() {
        let mut score = quarter_bars(4);
        assert!(score.set_tempo_change(1, Some(120)));
        assert!(!score.set_tempo_change(3, Some(120)));
        assert_eq!(changes(&score), [None, Some(120), None, None]);
    }

    #[test]
    fn removing_the_change_between_two_equal_ones_removes_the_later_one_too() {
        let mut score = quarter_bars(5);
        score.set_tempo_change(1, Some(120));
        score.set_tempo_change(2, Some(130));
        score.set_tempo_change(3, Some(120));
        assert_eq!(changes(&score), [None, Some(120), Some(130), Some(120), None]);
        assert!(score.set_tempo_change(2, None));
        assert_eq!(changes(&score), [None, Some(120), None, None, None]);
    }

    #[test]
    fn a_first_change_equal_to_the_start_tempo_is_kept() {
        let mut score = quarter_bars(3);
        assert!(score.set_tempo_change(2, Some(100)));
        assert_eq!(changes(&score), [None, None, Some(100)]);
    }

    #[test]
    fn changing_the_start_tempo_removes_no_change() {
        let mut score = quarter_bars(3);
        score.set_tempo_change(1, Some(120));
        assert!(score.set_start_bpm(120));
        assert_eq!(score.start_bpm(), 120);
        assert_eq!(changes(&score), [None, Some(120), None]);
    }

    #[test]
    fn bar_one_never_takes_a_tempo_change() {
        let mut score = quarter_bars(2);
        assert!(!score.set_tempo_change(0, Some(90)));
        assert_eq!(changes(&score), [None, None]);
        assert_eq!(score.tempo_at(0), 100);
    }

    #[test]
    fn deleting_bar_one_drops_bar_twos_change_and_keeps_the_start_tempo() {
        let mut score = quarter_bars(3);
        score.set_tempo_change(1, Some(120));
        score.remove(0);
        assert_eq!(changes(&score), [None, None]);
        assert_eq!(score.start_bpm(), 100);
    }

    #[test]
    fn inserting_a_bar_before_a_change_moves_the_change_along() {
        let mut score = quarter_bars(3);
        score.set_tempo_change(2, Some(120));
        score.insert(1, Measure::new(TimeSignature::FOUR_FOUR));
        assert_eq!(changes(&score), [None, None, None, Some(120)]);
    }

    #[test]
    fn a_duplicated_bar_does_not_copy_the_change_but_plays_the_same_tempo() {
        let mut score = quarter_bars(3);
        score.set_tempo_change(1, Some(120));
        let copy = score.measures()[1].clone();
        score.insert(2, copy);
        assert_eq!(changes(&score), [None, Some(120), None, None]);
        assert_eq!(score.tempo_at(2), 120);
    }

    #[test]
    fn deleting_a_bar_removes_its_change_and_the_bars_after_play_the_tempo_before() {
        let mut score = quarter_bars(4);
        score.set_tempo_change(1, Some(120));
        score.set_tempo_change(2, Some(130));
        score.remove(2);
        assert_eq!(changes(&score), [None, Some(120), None]);
        assert_eq!(score.tempo_at(2), 120);
    }

    #[test]
    fn an_appended_bar_has_no_tempo_change() {
        let mut score = quarter_bars(4);
        score.set_tempo_change(3, Some(120));
        let last = score.measures()[3].empty_like(TimeSignature::FOUR_FOUR);
        score.push(last);
        assert_eq!(changes(&score), [None, None, None, Some(120), None]);
    }

    #[test]
    fn tempo_at_is_the_start_tempo_before_the_first_change_then_the_change_in_force() {
        let mut score = quarter_bars(5);
        score.set_tempo_change(2, Some(120));
        score.set_tempo_change(4, Some(90));
        let tempos: Vec<u32> = (0..5).map(|i| score.tempo_at(i)).collect();
        assert_eq!(tempos, [100, 100, 120, 120, 90]);
        assert_eq!(score.first_tempo_change(), Some(2));
        assert!(score.has_tempo_changes());
        assert!(!quarter_bars(2).has_tempo_changes());
    }

    /// Two bars of 2/4 as saved before #385, without `start_bpm` and `tempo`.
    const SAVED_BEFORE_TEMPOS: &str = r#"(measures:[{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Quarter),heads:[(instrument:Rhythm)]),(duration:Simple(Quarter),heads:[(instrument:Rhythm)])]}]},{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Eighth),heads:[(instrument:Rhythm)]),(duration:Simple(Eighth),heads:[(instrument:Rhythm)]),(duration:Simple(Quarter),heads:[(instrument:Rhythm)])]}]}])"#;

    #[test]
    fn a_score_with_a_start_tempo_and_a_change_saves_as_its_golden_ron() {
        let mut score = crate::notation::parse_score("2/4 q q | e e q").unwrap();
        score.set_start_bpm(96);
        score.set_tempo_change(1, Some(120));
        let golden = r#"(start_bpm:96,measures:[{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Quarter),heads:[(instrument:Rhythm)]),(duration:Simple(Quarter),heads:[(instrument:Rhythm)])]}]},{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Eighth),heads:[(instrument:Rhythm)]),(duration:Simple(Eighth),heads:[(instrument:Rhythm)]),(duration:Simple(Quarter),heads:[(instrument:Rhythm)])]}],"tempo":120}])"#;
        assert_eq!(ron::to_string(&score).unwrap(), golden);
        assert_eq!(ron::from_str::<Score>(golden).unwrap(), score);
    }

    #[test]
    fn a_score_saved_before_start_tempos_loads_at_120_without_changes() {
        let score: Score = ron::from_str(SAVED_BEFORE_TEMPOS).unwrap();
        assert_eq!(score.start_bpm(), crate::tempo::DEFAULT_BPM);
        assert_eq!(changes(&score), [None, None]);
    }

    #[test]
    fn a_start_tempo_out_of_range_does_not_load() {
        for bpm in [19, 301] {
            let text =
                SAVED_BEFORE_TEMPOS.replacen("(measures", &format!("(start_bpm:{bpm},measures"), 1);
            assert!(ron::from_str::<Score>(&text).is_err(), "start_bpm {bpm} loaded");
        }
    }

    #[test]
    fn loading_drops_a_change_on_bar_one_and_changes_equal_to_the_one_before() {
        // Bar 1 at 90 (never a change), bars 2 and 3 both 120 (the later is redundant).
        let bar = r#"{"time_signature":(beats:2,beat_unit:4),"voices":[{"beats":[(duration:Simple(Half),heads:[(instrument:Rhythm)])]}]"#;
        let text = format!(
            "(measures:[{bar},\"tempo\":90}},{bar},\"tempo\":120}},{bar},\"tempo\":120}}])"
        );
        let score: Score = ron::from_str(&text).unwrap();
        assert_eq!(changes(&score), [None, Some(120), None]);
    }

    /// A random score of 1 to 8 bars from the generator, with random tempo
    /// changes written on its measures without the rule.
    fn random_unruly_score(rng: &mut crate::generator::Rng) -> Score {
        use crate::generator::{GeneratorSettings, generate_score};
        let settings = GeneratorSettings { bars: 1 + rng.below(8), ..GeneratorSettings::default() };
        let mut measures = generate_score(&settings, rng).unwrap().into_measures();
        for m in &mut measures {
            let tempo = [None, None, Some(90), Some(120), Some(140)][rng.below(5)];
            m.set_tempo_change(tempo);
        }
        Score {
            staff: StaffKind::Line,
            voicing: Voicing::default(),
            hidden_rests: HiddenRests::None,
            start_bpm: 20 + rng.below(281) as u32,
            measures,
        }
    }

    #[test]
    fn law_tempo_rule_holds_after_every_score_operation() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_unruly_score(&mut rng);
            score.keep_tempo_rule();
            assert_tempo_rule(&score, &format!("seed {seed}, start"));
            for step in 0..20 {
                let n = score.len();
                let idx = rng.below(n);
                let tempo = [None, Some(90), Some(100), Some(120), Some(140)][rng.below(5)];
                match rng.below(7) {
                    0 => {
                        score.set_tempo_change(idx, tempo);
                    }
                    1 => {
                        score.set_start_bpm([90, 100, 120, 140][rng.below(4)]);
                    }
                    2 => {
                        let copy = score.measures()[idx].clone();
                        score.insert(idx + 1, copy);
                    }
                    3 => {
                        score.remove(idx);
                    }
                    4 => {
                        let last = &score.measures()[n - 1];
                        let empty = last.empty_like(last.time_signature());
                        score.push(empty);
                    }
                    5 => score.truncate(rng.below(n) + 1),
                    _ => {
                        let raw = ron::to_string(&score).unwrap();
                        score = ron::from_str(&raw).unwrap();
                    }
                }
                assert_tempo_rule(&score, &format!("seed {seed}, step {step}"));
            }
            let text = crate::notation::format_score_with_tempo(&score).unwrap();
            assert_tempo_rule(
                &crate::notation::parse_score(&text).unwrap(),
                &format!("seed {seed}, parsed"),
            );
        }
    }

    #[test]
    fn law_tempo_rule_idempotent_over_random_scores() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut once = random_unruly_score(&mut Rng::new(seed));
            once.keep_tempo_rule();
            let mut twice = once.clone();
            twice.keep_tempo_rule();
            assert_eq!(twice, once, "seed {seed}");
        }
    }

    #[test]
    fn law_start_tempo_keeps_changes_over_random_scores() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_unruly_score(&mut rng);
            score.keep_tempo_rule();
            let before = changes(&score);
            for bpm in [20, 90, 120, 140, 300] {
                score.set_start_bpm(bpm);
                assert_eq!(changes(&score), before, "seed {seed}, start {bpm}");
            }
        }
    }

    #[test]
    fn law_score_serde_roundtrip_over_random_scores() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_unruly_score(&mut rng);
            score.keep_tempo_rule();
            score.set_start_bpm(20 + rng.below(281) as u32);
            let back: Score = ron::from_str(&ron::to_string(&score).unwrap()).unwrap();
            assert_eq!(back, score, "seed {seed}");
            assert_eq!(back.start_bpm(), score.start_bpm(), "seed {seed}");
        }
        let old: Score = ron::from_str(SAVED_BEFORE_TEMPOS).unwrap();
        assert_eq!(old.start_bpm(), crate::tempo::DEFAULT_BPM);
    }
}
