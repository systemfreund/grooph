use crate::annotation::{Annotation, Annotations, MarkError, SavedAnnotation, SectionSpan};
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
    /// The annotations (#401): see [`Score::annotations`].
    #[serde(default, skip_serializing_if = "Annotations::is_empty")]
    annotations: Annotations,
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
    /// Missing in a score saved before #401: none.
    #[serde(default)]
    annotations: Vec<SavedAnnotation>,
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
            // Cleaned, not refused: a score with bad marks still loads.
            annotations: Annotations::load(raw.annotations, raw.measures.len()),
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
            annotations: Annotations::default(),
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

    /// The score's annotations this build knows, sorted by bar, at most one
    /// section mark per bar, each inside the score.
    pub fn annotations(&self) -> &[Annotation] {
        self.annotations.known()
    }

    /// Mark bar `bar` as the start of the section `text` (trimmed), in place
    /// of a mark it has.
    pub fn set_section(&mut self, bar: MeasureIdx, text: &str) -> Result<(), MarkError> {
        if bar >= self.len() {
            return Err(MarkError::NoSuchBar);
        }
        self.annotations.set_section(bar, text)
    }

    /// Take the section mark off bar `bar`; its text, if it had one.
    pub fn clear_section(&mut self, bar: MeasureIdx) -> Option<String> {
        self.annotations.clear_section(bar)
    }

    /// The section mark on exactly bar `bar`.
    pub fn section_mark(&self, bar: MeasureIdx) -> Option<&str> {
        self.annotations.mark(bar)
    }

    /// The section bar `bar` is in: the last mark at or before it, running
    /// to the bar before the next mark or to the end of the score. `None`
    /// before the first mark and past the end.
    pub fn section_at(&self, bar: MeasureIdx) -> Option<SectionSpan<'_>> {
        self.annotations.section_at(bar, self.len())
    }

    /// The measures, taken out of the score: at least one.
    pub fn into_measures(self) -> Vec<Measure> {
        self.measures
    }

    /// Add `measure` at the end.
    pub fn push(&mut self, measure: Measure) {
        // An insert at the end: no mark is at or after it.
        self.annotations.after_insert(self.measures.len());
        self.measures.push(measure);
        self.keep_tempo_rule();
    }

    /// Add `measure` at `idx`, shifting the ones after it. Panics if `idx`
    /// is past the end, like [`Vec::insert`].
    pub fn insert(&mut self, idx: MeasureIdx, measure: Measure) {
        self.measures.insert(idx, measure);
        // Marks shift by index; a tempo change moves with its measure.
        self.annotations.after_insert(idx);
        self.keep_tempo_rule();
    }

    /// Take out measure `idx`; `None`, and no change, if it is the only one
    /// or there is no such measure.
    pub fn remove(&mut self, idx: MeasureIdx) -> Option<Measure> {
        let removed = (self.measures.len() > 1 && idx < self.measures.len())
            .then(|| self.measures.remove(idx));
        if removed.is_some() {
            self.annotations.after_remove(idx, self.measures.len());
        }
        self.keep_tempo_rule();
        removed
    }

    /// Keep the first `len` measures, and always the first one.
    pub fn truncate(&mut self, len: usize) {
        self.measures.truncate(len.max(1));
        self.annotations.truncate(self.measures.len());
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
            annotations: Annotations::default(),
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
            annotations: Annotations::default(),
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

    // #401: annotations, section marks at the start of a bar.

    use crate::BarRange;
    use crate::annotation::{Address, Payload};

    /// The section marks of `score` as (bar, text), in the score's order.
    fn marks(score: &Score) -> Vec<(MeasureIdx, String)> {
        score
            .annotations()
            .iter()
            .map(|a| {
                let Address::Bar(bar) = a.at;
                let Payload::Section(text) = &a.payload;
                (bar, text.clone())
            })
            .collect()
    }

    /// `want` as owned marks, to compare with [`marks`].
    fn owned(want: &[(MeasureIdx, &str)]) -> Vec<(MeasureIdx, String)> {
        want.iter().map(|&(bar, text)| (bar, text.to_owned())).collect()
    }

    /// `n` bars of quarters with the section marks `want`.
    fn marked(n: usize, want: &[(MeasureIdx, &str)]) -> Score {
        let mut score = quarter_bars(n);
        for &(bar, text) in want {
            score.set_section(bar, text).unwrap();
        }
        score
    }

    /// `score` as saved, with `entries` (RON annotations, comma separated)
    /// written into it as its `annotations`.
    fn saved_with_annotations(score: &Score, entries: &str) -> String {
        let saved = ron::to_string(score).unwrap();
        assert!(saved.starts_with('(') && !saved.contains("annotations"), "{saved}");
        format!("(annotations:[{entries}],{}", &saved[1..])
    }

    /// A section mark at `bar` written as saved.
    fn saved_mark(bar: MeasureIdx, text: &str) -> String {
        let annotation =
            Annotation { at: Address::Bar(bar), payload: Payload::Section(text.to_owned()) };
        ron::to_string(&annotation).unwrap()
    }

    /// A random score of 1 to 8 bars, its tempo rule kept, with section
    /// marks on about a third of its bars.
    fn random_marked_score(rng: &mut crate::generator::Rng) -> Score {
        let mut score = random_unruly_score(rng);
        score.keep_tempo_rule();
        for bar in 0..score.len() {
            if rng.below(3) == 0 {
                score.set_section(bar, ["A", "B", "Verse", "Fill"][rng.below(4)]).unwrap();
            }
        }
        score
    }

    /// Panics unless every mark lies in the score and the marks are sorted
    /// with at most one per bar.
    fn assert_marks_in_order(score: &Score, context: &str) {
        let bars: Vec<MeasureIdx> = marks(score).into_iter().map(|(bar, _)| bar).collect();
        assert!(bars.iter().all(|&bar| bar < score.len()), "a mark past the end: {context}");
        assert!(bars.windows(2).all(|w| w[0] < w[1]), "marks {bars:?} out of order: {context}");
    }

    /// The marks after inserting a bar at `idx`, as the rule says.
    fn model_insert(marks: &mut [(MeasureIdx, String)], idx: MeasureIdx) {
        for (bar, _) in marks.iter_mut().filter(|(bar, _)| *bar >= idx) {
            *bar += 1;
        }
    }

    /// The marks after removing bar `idx`, leaving `len` bars, as the rule
    /// says: the removed bar's mark moves onto the bar taking its place,
    /// unless there is none or it has its own.
    fn model_remove(marks: &mut Vec<(MeasureIdx, String)>, idx: MeasureIdx, len: usize) {
        let mut orphan = None;
        let mut kept = Vec::new();
        for (bar, text) in marks.drain(..) {
            match bar.cmp(&idx) {
                std::cmp::Ordering::Less => kept.push((bar, text)),
                std::cmp::Ordering::Equal => orphan = Some(text),
                std::cmp::Ordering::Greater => kept.push((bar - 1, text)),
            }
        }
        if let Some(text) = orphan
            && idx < len
            && !kept.iter().any(|(bar, _)| *bar == idx)
        {
            kept.push((idx, text));
            kept.sort_by_key(|(bar, _)| *bar);
        }
        *marks = kept;
    }

    #[test]
    fn a_score_without_marks_saves_no_annotations_and_an_old_save_loads_without_marks() {
        let plain = quarter_bars(3);
        let saved = ron::to_string(&plain).unwrap();
        assert!(!saved.contains("annotations"), "{saved}");
        assert!(plain.annotations().is_empty());
        let old: Score = ron::from_str(SAVED_BEFORE_TEMPOS).unwrap();
        assert!(old.annotations().is_empty());
    }

    #[test]
    fn section_marks_are_saved_and_load_back_on_their_bars() {
        let mut score = marked(4, &[(0, "Intro"), (2, "Verse")]);
        score.set_tempo_change(1, Some(120));
        let saved = ron::to_string(&score).unwrap();
        assert!(saved.contains("Bar(2)") && saved.contains("Section(\"Verse\")"), "{saved}");
        let back: Score = ron::from_str(&saved).unwrap();
        assert_eq!(back, score);
        assert_eq!(marks(&back), owned(&[(0, "Intro"), (2, "Verse")]));
    }

    #[test]
    fn marks_past_the_end_and_blank_marks_are_dropped_on_load_and_the_score_still_loads() {
        let entries = [saved_mark(7, "Coda"), saved_mark(1, "   "), saved_mark(0, "")].join(",");
        let saved = saved_with_annotations(&quarter_bars(2), &entries);
        let score: Score = ron::from_str(&saved).unwrap();
        assert_eq!(score.len(), 2);
        assert!(score.annotations().is_empty());
    }

    #[test]
    fn a_loaded_mark_is_trimmed_sorted_and_kept_whole_however_long() {
        let long = "A very long name for a section of this song".repeat(2);
        let entries = [saved_mark(2, &format!("  {long} ")), saved_mark(0, " A ")].join(",");
        let score: Score =
            ron::from_str(&saved_with_annotations(&quarter_bars(3), &entries)).unwrap();
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, &long)]));
    }

    #[test]
    fn of_two_saved_marks_on_one_bar_the_first_is_kept() {
        let entries = [saved_mark(1, "B"), saved_mark(1, "C")].join(",");
        let score: Score =
            ron::from_str(&saved_with_annotations(&quarter_bars(3), &entries)).unwrap();
        assert_eq!(marks(&score), owned(&[(1, "B")]));
    }

    #[test]
    fn unknown_annotations_load_beside_known_ones_and_are_written_back_unchanged() {
        let note = r#"(at:Note(measure:1,tick:0,instrument:Snare),payload:Section("B"))"#;
        let label = r#"(at:Bar(1),payload:Label("x"))"#;
        let entries = [saved_mark(0, "A"), note.to_owned(), label.to_owned(), saved_mark(1, "B")];
        let saved = saved_with_annotations(&quarter_bars(3), &entries.join(","));
        let score: Score = ron::from_str(&saved).unwrap();
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "B")]));
        let again = ron::to_string(&score).unwrap();
        assert!(again.contains(note) && again.contains(label), "{again}");
        let back: Score = ron::from_str(&again).unwrap();
        assert_eq!(back, score);
        // Bar edits leave them as they were saved.
        let mut edited = score.clone();
        edited.insert(0, edited.measures()[0].clone());
        edited.remove(2);
        let edited = ron::to_string(&edited).unwrap();
        assert!(edited.contains(note) && edited.contains(label), "{edited}");
    }

    #[test]
    fn setting_a_section_refuses_a_bar_past_the_end_and_a_blank_name() {
        let mut score = quarter_bars(2);
        assert_eq!(score.set_section(2, "A"), Err(MarkError::NoSuchBar));
        assert_eq!(score.set_section(0, ""), Err(MarkError::Empty));
        assert_eq!(score.set_section(0, "  \t "), Err(MarkError::Empty));
        assert!(score.annotations().is_empty());
        let long = "x".repeat(60);
        assert_eq!(score.set_section(1, &format!(" {long} ")), Ok(()));
        assert_eq!(score.section_mark(1), Some(long.as_str()));
    }

    #[test]
    fn setting_a_section_on_a_marked_bar_replaces_its_mark_and_clearing_takes_it_off() {
        let mut score = marked(3, &[(2, "B"), (0, "A")]);
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "B")]));
        score.set_section(2, "Chorus").unwrap();
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "Chorus")]));
        assert_eq!(score.clear_section(0), Some("A".to_owned()));
        assert_eq!(score.clear_section(1), None);
        assert_eq!(score.section_mark(0), None);
        assert_eq!(marks(&score), owned(&[(2, "Chorus")]));
    }

    #[test]
    fn a_score_without_marks_has_no_sections() {
        let score = quarter_bars(4);
        assert!((0..5).all(|bar| score.section_at(bar).is_none()));
    }

    #[test]
    fn a_bar_before_the_first_mark_is_in_no_section_and_one_mark_runs_to_the_end() {
        let score = marked(4, &[(1, "A")]);
        assert_eq!(score.section_at(0), None);
        for bar in 1..4 {
            let section = score.section_at(bar).unwrap();
            assert_eq!((section.mark, section.bars), ("A", BarRange::new(1, 3).unwrap()));
        }
        assert_eq!(score.section_at(4), None);
    }

    #[test]
    fn a_section_runs_from_its_mark_to_the_bar_before_the_next_mark() {
        let score = marked(5, &[(0, "A"), (2, "B"), (3, "C")]);
        let at = |bar| score.section_at(bar).map(|s| (s.mark, s.bars.first(), s.bars.last()));
        assert_eq!(at(1), Some(("A", 0, 1)));
        assert_eq!(at(2), Some(("B", 2, 2)));
        assert_eq!(at(4), Some(("C", 3, 4)));
        assert_eq!(at(5), None);
    }

    #[test]
    fn inserting_a_bar_moves_the_marks_at_and_after_it_back() {
        let mut score = marked(4, &[(0, "A"), (1, "B"), (3, "C")]);
        let bar = score.measures()[0].clone();
        score.insert(1, bar);
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "B"), (4, "C")]));
    }

    #[test]
    fn a_duplicated_bar_has_no_mark_and_its_section_runs_on_over_it() {
        let mut score = marked(3, &[(0, "A"), (1, "B")]);
        let copy = score.measures()[1].clone();
        score.insert(2, copy);
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "B")]));
        let section = score.section_at(2).unwrap();
        assert_eq!((section.mark, section.bars), ("B", BarRange::new(1, 3).unwrap()));
    }

    #[test]
    fn pushing_a_bar_moves_no_mark() {
        let mut score = marked(2, &[(0, "A"), (1, "B")]);
        let bar = score.measures()[1].clone();
        score.push(bar);
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "B")]));
    }

    #[test]
    fn removing_a_bar_moves_the_marks_after_it_forward() {
        let mut score = marked(5, &[(0, "A"), (3, "B"), (4, "C")]);
        score.remove(1);
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "B"), (3, "C")]));
    }

    #[test]
    fn the_mark_of_a_removed_bar_moves_onto_the_bar_that_takes_its_place() {
        let mut score = marked(4, &[(0, "A"), (1, "B")]);
        score.remove(1);
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "B")]));
        // Bar 0 too, when the bar after it has no mark of its own.
        let mut score = marked(3, &[(0, "A"), (2, "C")]);
        score.remove(0);
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "C")]));
    }

    #[test]
    fn the_mark_of_a_one_bar_section_is_dropped_when_the_next_bar_has_its_own() {
        let mut score = marked(4, &[(0, "A"), (1, "B"), (2, "C")]);
        score.remove(1);
        assert_eq!(marks(&score), owned(&[(0, "A"), (1, "C")]));
    }

    #[test]
    fn the_mark_of_the_removed_last_bar_is_dropped() {
        let mut score = marked(3, &[(0, "A"), (2, "Coda")]);
        score.remove(2);
        assert_eq!(marks(&score), owned(&[(0, "A")]));
    }

    #[test]
    fn a_refused_remove_changes_no_mark() {
        let mut one = marked(1, &[(0, "A")]);
        assert!(one.remove(0).is_none());
        assert_eq!(marks(&one), owned(&[(0, "A")]));
        let mut two = marked(2, &[(1, "B")]);
        assert!(two.remove(5).is_none());
        assert_eq!(marks(&two), owned(&[(1, "B")]));
    }

    #[test]
    fn truncating_drops_the_marks_past_the_end() {
        let mut score = marked(5, &[(0, "A"), (2, "B"), (4, "C")]);
        score.truncate(3);
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "B")]));
        score.truncate(0);
        assert_eq!(marks(&score), owned(&[(0, "A")]));
    }

    #[test]
    fn tempo_changes_stay_on_their_measures_while_the_marks_follow_their_bars() {
        let mut score =
            crate::notation::parse_score("4/4 q q q q | h h | w | q q h | h q q").unwrap();
        score.set_start_bpm(90);
        score.set_tempo_change(1, Some(100));
        score.set_tempo_change(2, Some(120));
        score.set_tempo_change(3, Some(100));
        score.set_section(0, "A").unwrap();
        score.set_section(2, "B").unwrap();
        let original: Vec<Measure> =
            score.measures().iter().map(|m| m.clone().without_tempo_change()).collect();
        let content = |s: &Score| -> Vec<Measure> {
            s.measures().iter().map(|m| m.clone().without_tempo_change()).collect()
        };

        let plain =
            crate::notation::parse_score("4/4 e e e e e e e e").unwrap().measures()[0].clone();
        score.insert(2, plain.clone());
        assert_eq!(changes(&score), [None, Some(100), None, Some(120), Some(100), None]);
        assert_eq!(content(&score)[3], original[2], "the 120 stays on its measure");
        assert_eq!(marks(&score), owned(&[(0, "A"), (3, "B")]));
        assert_tempo_rule(&score, "after insert");

        // The 100 after it now repeats the 100 before: the rule clears it.
        score.remove(3);
        assert_eq!(changes(&score), [None, Some(100), None, None, None]);
        assert_eq!(content(&score)[3], original[3]);
        assert_eq!(marks(&score), owned(&[(0, "A"), (3, "B")]));
        assert_tempo_rule(&score, "after removing the 120");

        // The bar with the 100 becomes the first: bar 1 has no change.
        score.remove(0);
        assert_eq!(changes(&score), [None, None, None, None]);
        assert_eq!(content(&score)[0], original[1]);
        assert_eq!(marks(&score), owned(&[(0, "A"), (2, "B")]));
        assert_tempo_rule(&score, "after removing bar 1");

        score.truncate(2);
        assert_eq!(content(&score), [original[1].clone(), plain]);
        assert_eq!(marks(&score), owned(&[(0, "A")]));
        assert_tempo_rule(&score, "after truncate");
    }

    /// A random bar edit of `score`: insert, remove, truncate or push. The
    /// expected marks follow in `want` by the rule.
    fn random_bar_edit(
        score: &mut Score,
        want: &mut Vec<(MeasureIdx, String)>,
        rng: &mut crate::generator::Rng,
    ) {
        let n = score.len();
        match rng.below(4) {
            0 => {
                let idx = rng.below(n + 1);
                let copy = score.measures()[rng.below(n)].clone().without_tempo_change();
                score.insert(idx, copy);
                model_insert(want, idx);
            }
            1 => {
                // Sometimes past the end, or the only bar: refused.
                let idx = rng.below(n + 1);
                if score.remove(idx).is_some() {
                    model_remove(want, idx, score.len());
                }
            }
            2 => {
                let len = rng.below(n + 1);
                score.truncate(len);
                want.retain(|(bar, _)| *bar < len.max(1));
            }
            _ => {
                let last = &score.measures()[n - 1];
                let empty = last.empty_like(last.time_signature()).without_tempo_change();
                score.push(empty);
            }
        }
    }

    #[test]
    fn law_marks_stay_in_score_after_random_bar_edits() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_marked_score(&mut rng);
            let mut want = marks(&score);
            for step in 0..30 {
                random_bar_edit(&mut score, &mut want, &mut rng);
                assert_marks_in_order(&score, &format!("seed {seed}, step {step}"));
            }
        }
    }

    #[test]
    fn law_one_mark_per_bar_after_loading_and_random_bar_edits() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let plain = random_marked_score(&mut rng);
            // A save with several marks on the same bars.
            let entries: Vec<String> = (0..2 * plain.len())
                .map(|i| saved_mark(rng.below(plain.len()), &format!("M{i}")))
                .collect();
            let mut bare = plain.clone();
            for bar in 0..bare.len() {
                bare.clear_section(bar);
            }
            let saved = saved_with_annotations(&bare, &entries.join(","));
            let mut score: Score = ron::from_str(&saved).unwrap();
            assert_marks_in_order(&score, &format!("seed {seed}, loaded"));
            let mut want = marks(&score);
            for step in 0..30 {
                random_bar_edit(&mut score, &mut want, &mut rng);
                assert_marks_in_order(&score, &format!("seed {seed}, step {step}"));
                assert_eq!(marks(&score), want, "seed {seed}, step {step}");
            }
        }
    }

    #[test]
    fn law_insert_then_remove_restores_the_marks_for_every_index() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let score = random_marked_score(&mut rng);
            for idx in 0..=score.len() {
                let mut edited = score.clone();
                let bar = edited.measures()[0].clone().without_tempo_change();
                edited.insert(idx, bar);
                assert!(edited.remove(idx).is_some());
                assert_eq!(edited.annotations(), score.annotations(), "seed {seed}, idx {idx}");
            }
        }
    }

    #[test]
    fn law_serde_round_trip_keeps_the_marks_and_writes_none_without_them() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let score = random_marked_score(&mut rng);
            let saved = ron::to_string(&score).unwrap();
            let back: Score = ron::from_str(&saved).unwrap();
            assert_eq!(back, score, "seed {seed}");
            assert_eq!(back.annotations(), score.annotations(), "seed {seed}");
            assert_eq!(saved.contains("annotations"), !score.annotations().is_empty());
            let mut bare = score.clone();
            for bar in 0..bare.len() {
                bare.clear_section(bar);
            }
            let saved = ron::to_string(&bare).unwrap();
            assert!(!saved.contains("annotations"), "seed {seed}: {saved}");
            assert!(ron::from_str::<Score>(&saved).unwrap().annotations().is_empty());
        }
    }

    #[test]
    fn law_edits_in_a_bar_keep_bar_marks_over_random_scores() {
        use crate::generator::Rng;
        let kit = crate::notation::parse_score(
            "kit 4/4 S-H:q H:q H:h ; S:q K:q K:h | H:e H:e S-H:q H:h ; K:h K:h",
        )
        .unwrap();
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = if seed % 2 == 0 { random_marked_score(&mut rng) } else { kit.clone() };
            if score.annotations().is_empty() {
                score.set_section(0, "A").unwrap();
            }
            let before = score.annotations().to_vec();
            for bar in 0..score.len() {
                score.measures_mut()[bar].clean_up();
                for voicing in Voicing::PRESETS {
                    if let Some(revoiced) = score.measures()[bar].revoiced(&voicing) {
                        score.measures_mut()[bar] = revoiced;
                    }
                }
                let _ = score
                    .current_mut(bar)
                    .first_voice_mut()
                    .set_beat(0, crate::Beat::rest(crate::duration::q()));
            }
            score.undouble_instruments();
            assert_eq!(score.annotations(), before, "seed {seed}");
        }
    }

    #[test]
    fn law_unknown_annotations_are_kept_over_random_scores() {
        use crate::generator::Rng;
        let foreign = [
            r#"(at:Note(measure:0,tick:0,instrument:Snare),payload:Section("N"))"#,
            r#"(at:Bar(0),payload:Simile)"#,
            r#"(at:Span(from:0,to:2),payload:Label("x"))"#,
        ];
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let score = random_marked_score(&mut rng);
            let mut bare = score.clone();
            for bar in 0..bare.len() {
                bare.clear_section(bar);
            }
            let mut entries: Vec<String> =
                marks(&score).into_iter().map(|(bar, text)| saved_mark(bar, &text)).collect();
            let unknown: Vec<&str> =
                foreign.iter().copied().filter(|_| rng.below(2) == 0).collect();
            for &entry in &unknown {
                entries.insert(rng.below(entries.len() + 1), entry.to_owned());
            }
            let loaded: Score = ron::from_str(&saved_with_annotations(&bare, &entries.join(",")))
                .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            assert_eq!(loaded.annotations(), score.annotations(), "seed {seed}");
            let again = ron::to_string(&loaded).unwrap();
            for entry in &unknown {
                assert!(again.contains(entry), "seed {seed}: {entry} lost in {again}");
            }
            assert_eq!(ron::from_str::<Score>(&again).unwrap(), loaded, "seed {seed}");
        }
    }

    #[test]
    fn law_load_cleans_not_refuses_over_random_saves() {
        use crate::generator::Rng;
        let long = "Bridge to the last chorus, slower".repeat(2);
        let texts = ["A", " B ", "   ", "", "Verse  ", long.as_str()];
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut bare = random_unruly_score(&mut rng);
            bare.keep_tempo_rule();
            let len = bare.len();
            let saved: Vec<(MeasureIdx, &str)> = (0..rng.below(8))
                .map(|_| (rng.below(len + 3), texts[rng.below(texts.len())]))
                .collect();
            let entries: Vec<String> =
                saved.iter().map(|&(bar, text)| saved_mark(bar, text)).collect();
            let score: Score = ron::from_str(&saved_with_annotations(&bare, &entries.join(",")))
                .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            let mut want: Vec<(MeasureIdx, String)> = Vec::new();
            for &(bar, text) in &saved {
                let text = text.trim();
                if bar < len && !text.is_empty() && !want.iter().any(|(b, _)| *b == bar) {
                    want.push((bar, text.to_owned()));
                }
            }
            want.sort_by_key(|(bar, _)| *bar);
            assert_eq!(marks(&score), want, "seed {seed}");
            assert!(score.same_beats(&bare), "seed {seed}");
        }
    }

    #[test]
    fn law_tempo_rule_beside_marks_after_random_bar_edits() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_marked_score(&mut rng);
            let mut want = marks(&score);
            for step in 0..30 {
                // Each measure tagged by its tempo change before the edit:
                // a surviving change is the one its measure had.
                let before: Vec<(Measure, Option<u32>)> = score
                    .measures()
                    .iter()
                    .map(|m| (m.clone().without_tempo_change(), m.tempo_change()))
                    .collect();
                random_bar_edit(&mut score, &mut want, &mut rng);
                let context = format!("seed {seed}, step {step}");
                assert_tempo_rule(&score, &context);
                for m in score.measures() {
                    if let Some(bpm) = m.tempo_change() {
                        let plain = m.clone().without_tempo_change();
                        assert!(
                            before.iter().any(|(b, t)| *b == plain && *t == Some(bpm)),
                            "a change of {bpm} no measure had: {context}"
                        );
                    }
                }
                assert_eq!(marks(&score), want, "{context}");
            }
        }
    }
}
