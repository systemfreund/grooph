//! Compact text notation for scores, meant to be written and read by people
//! and AI agents (e.g. in shareable links).
//!
//! ```text
//! 4/4 q e e >s s s s t8 t8 r:t8 | q. e r:q q
//! ```
//!
//! - Tokens are separated by whitespace; `|` separates measures (a trailing
//!   `|` is allowed).
//! - A time signature (`4/4`, `7/8`, ...) may start a measure and applies to
//!   it and all following measures. Without one, the first measure is 4/4.
//! - A tempo (`♩=96`, also read as `q=96`; quarters per minute, 20-300,
//!   whole numbers, no spaces around `=`) may start a measure, before or
//!   after its time signature: `3/4 ♩=96 q q q`. From that measure on the
//!   score plays it, until the next one. In the first measure it is the
//!   score's start tempo ([`parse_score_stated`]); [`format_score`] writes a
//!   tempo only where it changes, after the time signature, and
//!   [`format_score_with_tempo`] the start tempo in the first measure too.
//! - Durations use the names of the helpers in [`crate::duration`]:
//!   `h` `q` `e` `s` `th` (half to thirty-second), dotted with a trailing `.`
//!   (`q.` `e.` `s.`), tuplets `t2` `t4` `t8` `t16` `t32` (triplets), `qt4`
//!   `qt8` `qt16` (quintuplets), `st8` `st16` (sextuplets), `spt4` `spt8`
//!   `spt16` (septuplets) and `nt16` (nonuplet), and over a dotted quarter
//!   `qt8_3` (five eighths in the time of three) and `spt16_6` (seven
//!   sixteenths in the time of six). Tuplets of other ratios are written `n:m` and their
//!   note value (`w` `h` `q` `e` `s` `th`), e.g. `7:5e` for seven eighths in
//!   the time of five. Every note of a tuplet group is written out.
//! - A tuplet group spans `m` of its first note's value (`t8 t8 t8` a
//!   quarter). A group of another span is written in brackets and spans its
//!   notes: `[t4 t8]` is a triplet of eighths that starts with a triplet
//!   quarter, `[t8 t8 t8 t8 t8 t8]` one triplet of quarters.
//! - `r:` makes a rest (`r:q`), `>` accents a note (`>e`), parentheses make
//!   it a soft (ghost) note (`(e)`).
//! - A [`Sticking`] follows a note after `@`: `q@R` right hand, `(e)@L`
//!   left, `q@RL` both hands. Only a note played by hand takes one (not a
//!   rest, the kick or the hi-hat's foot).
//!
//! ## Drum kit
//!
//! ```text
//! 4/4 H:e S-H:e H:e H:e H:e S-H:e Ho:e Hc:e ; K:q r:q K:q r:q
//! ```
//!
//! - A note of the kit names its heads before the duration: `S:e` is a snare
//!   eighth. The instruments are `K` kick, `S` snare, `H` hi-hat, `HF` hi-hat
//!   foot, `RD` ride, `CR` crash, `T1` high tom, `T2` mid tom and `FT` floor
//!   tom (see [`Instrument`]). A note without them is the one line's
//!   ([`Instrument::Rhythm`]), as above.
//! - A chord joins its heads with `-`: `K-H:e`. They are written from the
//!   foot up; any order reads.
//! - Each head is accented with `>` or a ghost note in parentheses: `>S-H:q`,
//!   `K-(S):e`.
//! - A lowercase letter after an instrument plays it with a
//!   [`Technique`](crate::Technique): `Ho` open, `Hh` half-open, `Hc` closed
//!   hi-hat, `Sx` cross-stick, `Sr` (`T1r`, ...) rimshot, `RDb` ride bell,
//!   `CRc` choked crash.
//! - A chord takes one sticking: `S-H:e@R`.
//! - `;` separates the voices of a measure: the first with its stems up, the
//!   second below it (see [`Measure::voices`]). Every voice fills the measure;
//!   a time signature comes before the first.
//! - A score with a note of the kit is on the kit's staff. One without, such
//!   as an empty bar of the kit (`kit 4/4 r:h r:h`), starts with `kit`;
//!   [`format_score`] writes it only there.
//!
//! Parsing goes through [`Measure::set_beat`], so a parsed score obeys the
//! same invariants as an edited one. Every measure must be filled exactly;
//! errors name the measure, the voice and the token so the input can be
//! corrected.

use crate::BeatKind::{Note, Rest};
use crate::duration::NoteValue::{Eighth, Quarter, Sixteenth};
use crate::duration::{Duration, NoteValue, TupletSpec};
use crate::grid::DEFAULT_GRID;
use crate::{
    Beat, Head, Heads, Instrument, Measure, MeasureError, ParseTimeSignatureError, Score,
    StaffKind, Sticking, TimeSignature, VoiceBar,
};
use std::fmt::{Display, Formatter};

/// Upper bound for the number of measures in a parsed score.
pub const MAX_MEASURES: usize = 64;

/// Where in the input an error is: a measure and one of its voices, both
/// counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub measure: usize,
    pub voice: usize,
}

impl Place {
    /// The first voice of `measure`.
    pub const fn measure(measure: usize) -> Self {
        Place { measure, voice: 1 }
    }
}

impl Display for Place {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self.voice {
            1 => write!(f, "measure {}", self.measure),
            voice => write!(f, "measure {}, voice {voice}", self.measure),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotationError {
    /// The input contains no beats at all.
    Empty,
    /// More than [`MAX_MEASURES`] measures.
    TooManyMeasures,
    /// A token that is not a duration, rest, accent, note of the kit or time
    /// signature.
    UnknownToken { at: Place, token: String },
    /// A time signature that is malformed or not supported.
    InvalidTimeSignature { at: Place, token: String, reason: ParseTimeSignatureError },
    /// A time signature in the middle of a measure, or before a voice other
    /// than the first.
    MisplacedTimeSignature { at: Place, token: String },
    /// `>` on a rest.
    AccentedRest { at: Place, token: String },
    /// A soft note that is also a rest or accented, e.g. `(r:q)` or `>(e)`.
    InvalidSoft { at: Place, token: String },
    /// A head played with a technique its instrument has not, e.g. `Sb:e`.
    InvalidTechnique { at: Place, token: String },
    /// A chord with an instrument twice or more heads than a beat holds.
    InvalidChord { at: Place, token: String },
    /// A sticking other than `@R`, `@L` or `@RL`, or on a beat not played
    /// by hand, e.g. `r:q@R` or `K:q@L`.
    InvalidSticking { at: Place, token: String },
    /// A measure or voice without beats (e.g. `q q q q | | q q q q`).
    EmptyMeasure { at: Place },
    /// The beats exceed the measure length.
    TooLong { at: Place, token: String },
    /// The beats do not fill the measure; `missing` is a fraction of a whole note.
    TooShort { at: Place, missing: String },
    /// The beat cannot be placed here, e.g. an incomplete tuplet group or a
    /// duration that would leave an unfillable gap.
    DoesNotFit { at: Place, token: String },
    /// Brackets that do not hold exactly one tuplet group, e.g. `[t8 t8 q]`
    /// or an unclosed `[`.
    InvalidBrackets { at: Place, token: String },
    /// A tempo (`♩=96`, `q=96`) that is not a whole number from 20 to 300 (#385).
    InvalidTempo { at: Place, token: String },
    /// A tempo after a beat of the measure, or in a voice other than the
    /// first (#385).
    MisplacedTempo { at: Place, token: String },
}

impl Display for NotationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        use NotationError::*;
        match self {
            Empty => write!(f, "the rhythm is empty"),
            TooManyMeasures => write!(f, "more than {MAX_MEASURES} measures"),
            UnknownToken { at, token } => write!(
                f,
                "{at}: unknown token '{token}' (expected e.g. q, e, s, th, q., t8, qt16, r:q, >e or 4/4)"
            ),
            InvalidTimeSignature { at, token, reason } => {
                write!(f, "{at}: time signature '{token}': {reason}")
            }
            MisplacedTimeSignature { at, token } => write!(
                f,
                "{at}: time signature '{token}' must come before the first beat of the measure"
            ),
            AccentedRest { at, token } => {
                write!(f, "{at}: '{token}' - rests cannot be accented")
            }
            InvalidSoft { at, token } => write!(
                f,
                "{at}: '{token}' - a soft note is written (e) and cannot be a rest or accented"
            ),
            InvalidTechnique { at, token } => {
                write!(f, "{at}: '{token}' - the instrument is not played that way")
            }
            InvalidSticking { at, token } => {
                write!(f, "{at}: '{token}' - a sticking is @R, @L or @RL, on a note played by hand")
            }
            InvalidChord { at, token } => write!(
                f,
                "{at}: '{token}' - a chord has each instrument once and at most {} heads",
                crate::head::MAX_HEADS
            ),
            EmptyMeasure { at } => write!(f, "{at} has no beats"),
            TooLong { at, token } => {
                write!(f, "{at} is too long: '{token}' does not fit anymore")
            }
            TooShort { at, missing } => {
                write!(f, "{at} is too short: {missing} of a whole note missing")
            }
            DoesNotFit { at, token } => write!(
                f,
                "{at}: '{token}' cannot be placed here (tuplet groups must be complete, e.g. t8 t8 t8)"
            ),
            InvalidBrackets { at, token } => write!(
                f,
                "{at}: '{token}' - brackets hold one whole tuplet group of two or more notes of one ratio, e.g. [t4 t8]"
            ),
            InvalidTempo { at, token } => write!(
                f,
                "{at}: tempo '{token}' - a tempo is ♩= or q= and a whole number from {} to {}",
                crate::tempo::MIN_BPM,
                crate::tempo::MAX_BPM
            ),
            MisplacedTempo { at, token } => {
                write!(f, "{at}: tempo '{token}' must come before the first beat of the measure")
            }
        }
    }
}

impl std::error::Error for NotationError {}

/// Durations with a notation code, in the order of [`crate::duration::COMMON_DURATIONS`].
const CODES: [(&str, Duration); 26] = {
    use crate::duration::{
        e, h, nt16, q, qt4, qt8, qt8_3, qt16, s, spt4, spt8, spt16, spt16_6, st8, st16, t2, t8,
        t16, t32, th, w,
    };
    const fn dotted(base: NoteValue) -> Duration {
        Duration::Dotted { base, dots: 1 }
    }
    [
        ("q", q()),
        ("e", e()),
        ("s", s()),
        ("th", th()),
        ("q.", dotted(Quarter)),
        ("e.", dotted(Eighth)),
        ("s.", dotted(Sixteenth)),
        ("t4", Duration::Tuplet(TupletSpec { n: 3, m: 2, base: Quarter })),
        ("t8", t8()),
        ("t16", t16()),
        ("t32", t32()),
        ("qt16", qt16()),
        ("st8", st8()),
        ("st16", st16()),
        ("spt16", spt16()),
        ("nt16", nt16()),
        ("qt4", qt4()),
        ("spt4", spt4()),
        ("h", h()),
        ("t2", t2()),
        ("qt8", qt8()),
        ("spt8", spt8()),
        ("qt8_3", qt8_3()),
        ("spt16_6", spt16_6()),
        ("h.", dotted(NoteValue::Half)),
        ("w", w()),
    ]
};

/// Codes of the note values a tuplet of any ratio is written with.
const BASE_CODES: [(&str, NoteValue); 6] = [
    ("w", NoteValue::Whole),
    ("h", NoteValue::Half),
    ("q", Quarter),
    ("e", Eighth),
    ("s", Sixteenth),
    ("th", NoteValue::ThirtySecond),
];

pub(crate) fn duration_of_code(code: &str) -> Option<Duration> {
    CODES.iter().find(|(c, _)| *c == code).map(|(_, d)| *d).or_else(|| general_tuplet(code))
}

/// A tuplet written `n:m` and its note value, e.g. `7:5e` for seven eighths
/// in the time of five.
fn general_tuplet(code: &str) -> Option<Duration> {
    let (n, rest) = code.split_once(':')?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let (m, base) = rest.split_at(digits);
    let (_, base) = BASE_CODES.iter().find(|(c, _)| *c == base)?;
    let d = Duration::Tuplet(TupletSpec { n: n.parse().ok()?, m: m.parse().ok()?, base: *base });
    DEFAULT_GRID.supports(&d).then_some(d)
}

pub(crate) fn code_of(duration: &Duration) -> Option<String> {
    if let Some((c, _)) = CODES.iter().find(|(_, d)| d == duration) {
        return Some(c.to_string());
    }
    let Duration::Tuplet(TupletSpec { n, m, base }) = *duration else {
        return None;
    };
    let (code, _) = BASE_CODES.iter().find(|(_, b)| *b == base)?;
    DEFAULT_GRID.supports(duration).then(|| format!("{n}:{m}{code}"))
}

/// The kit instrument written `code` (see [`InstrumentSpec::code`]).
///
/// [`InstrumentSpec::code`]: crate::head::InstrumentSpec::code
fn instrument_of(code: &str) -> Option<Instrument> {
    Instrument::ALL.into_iter().find(|i| i.spec().code == Some(code))
}

/// Whether `token` is a note of the kit: its heads (after `>` or `(`) start
/// with an instrument's capital, where a plain note starts with a duration
/// and a rest with `r:`.
fn is_kit_token(token: &str) -> bool {
    token.trim_start_matches(['>', '(']).starts_with(|c: char| c.is_ascii_uppercase())
}

/// A head written `S`, `Ho`, `>S` or `(S)`.
fn parse_head(text: &str, token: &str, at: Place) -> Result<Head, NotationError> {
    let unknown = || NotationError::UnknownToken { at, token: token.to_string() };
    let (accented, text) = match text.strip_prefix('>') {
        Some(t) => (true, t),
        None => (false, text),
    };
    let (soft, text) = match text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(t) => (true, t),
        None => (false, text),
    };
    if accented && soft {
        return Err(NotationError::InvalidSoft { at, token: token.to_string() });
    }
    let split = text.find(|c: char| c.is_ascii_lowercase()).unwrap_or(text.len());
    let (code, letter) = text.split_at(split);
    let instrument = instrument_of(code).ok_or_else(unknown)?;
    let mut head = Head::new(instrument);
    if !letter.is_empty() {
        let mut letters = letter.chars();
        let (Some(letter), None) = (letters.next(), letters.next()) else {
            return Err(unknown());
        };
        let technique = instrument
            .spec()
            .techniques
            .iter()
            .find(|t| t.letter == Some(letter))
            .ok_or_else(|| NotationError::InvalidTechnique { at, token: token.to_string() })?;
        head =
            head.with_technique(technique.technique).expect("one of the instrument's techniques");
    }
    head.set_accented(accented);
    head.set_soft(soft);
    Ok(head)
}

/// A note of the kit: its heads, joined by `-`, a colon and the duration,
/// e.g. `K-(S):e`.
fn parse_kit_beat(token: &str, at: Place) -> Result<Beat, NotationError> {
    let unknown = || NotationError::UnknownToken { at, token: token.to_string() };
    let (heads, code) = token.split_once(':').ok_or_else(unknown)?;
    let duration = duration_of_code(code).ok_or_else(unknown)?;
    let heads =
        heads.split('-').map(|head| parse_head(head, token, at)).collect::<Result<Vec<_>, _>>()?;
    let heads = Heads::new(heads)
        .map_err(|_| NotationError::InvalidChord { at, token: token.to_string() })?;
    Ok(Beat::with_heads(duration, heads))
}

/// The code of `sticking` after `@`.
fn sticking_code(sticking: Sticking) -> &'static str {
    match sticking {
        Sticking::Right => "R",
        Sticking::Left => "L",
        Sticking::Both => "RL",
    }
}

/// A beat with its sticking, if it has one: `q@R`, `S-H:e@RL`.
fn parse_beat(token: &str, at: Place) -> Result<Beat, NotationError> {
    let Some((text, code)) = token.split_once('@') else {
        return parse_unstuck_beat(token, at);
    };
    let invalid = || NotationError::InvalidSticking { at, token: token.to_string() };
    let sticking = Sticking::ALL.into_iter().find(|&s| sticking_code(s) == code);
    let mut beat = parse_unstuck_beat(text, at)?;
    beat.set_sticking(Some(sticking.ok_or_else(invalid)?)).map_err(|_| invalid())?;
    Ok(beat)
}

/// A beat without a sticking.
fn parse_unstuck_beat(token: &str, at: Place) -> Result<Beat, NotationError> {
    if is_kit_token(token) {
        return parse_kit_beat(token, at);
    }
    if let Some(inner) = token.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        let mut beat = parse_unstuck_beat(inner, at)?;
        if beat.is_rest() || beat.accented() {
            return Err(NotationError::InvalidSoft { at, token: token.to_string() });
        }
        beat.set_soft(true);
        return Ok(beat);
    }
    let (accented, rest_of) = match token.strip_prefix('>') {
        Some(t) => (true, t),
        None => (false, token),
    };
    let (kind, code) = match rest_of.strip_prefix("r:") {
        Some(t) => (Rest, t),
        None => (Note, rest_of),
    };
    let duration = duration_of_code(code)
        .ok_or_else(|| NotationError::UnknownToken { at, token: token.to_string() })?;
    if accented && kind == Rest {
        return Err(NotationError::AccentedRest { at, token: token.to_string() });
    }
    let mut beat = Beat::new(duration, kind);
    beat.set_accented(accented);
    Ok(beat)
}

/// Format `ticks` as a reduced fraction of a whole note, e.g. "1/4".
fn ticks_as_fraction(ticks: u32) -> String {
    let whole = DEFAULT_GRID.ticks_per_whole;
    let g = crate::math::gcd(ticks, whole);
    format!("{}/{}", ticks / g, whole / g)
}

/// A beat as written, and whether it opens or closes brackets around its
/// tuplet group.
struct Token<'a> {
    text: &'a str,
    beat: Beat,
    opens: bool,
    closes: bool,
}

fn build_measure(ts: TimeSignature, tokens: &[Token], at: Place) -> Result<Measure, NotationError> {
    let mut m = Measure::new(ts);
    let mut open_group: Option<usize> = None;
    for (idx, token) in tokens.iter().enumerate() {
        let brackets = || NotationError::InvalidBrackets { at, token: token.text.to_string() };
        if idx >= m.first_voice().beats().len() {
            return Err(NotationError::TooLong { at, token: token.text.to_string() });
        }
        if token.opens {
            if open_group.is_some() {
                return Err(brackets());
            }
            // Start the group on the span of its notes, then write them in.
            let start = bracket_group_start(&tokens[idx..]).ok_or_else(brackets)?;
            set_beat(&mut m, idx, Beat::rest(start), token, at)?;
            open_group = Some(idx);
        }
        set_beat(&mut m, idx, token.beat, token, at)?;
        // `set_beat` keeps the accent and sticking of the slot it
        // overwrites; play ours.
        let voice = m.first_voice_mut();
        voice.set_heads(idx, *token.beat.heads());
        voice.set_sticking(idx, token.beat.sticking()).expect("the token's heads");
        if token.closes {
            let group = m.first_voice().tuplet_group_at(idx);
            match (open_group.take(), group) {
                (Some(start), Some(g)) if g.start_idx == start && g.end_idx == idx => {}
                _ => return Err(brackets()),
            }
        }
    }
    if let Some(start) = open_group {
        return Err(NotationError::InvalidBrackets { at, token: tokens[start].text.to_string() });
    }
    if m.first_voice().beats().len() > tokens.len() {
        let missing: u32 = m.first_voice().beats()[tokens.len()..]
            .iter()
            .map(|b| DEFAULT_GRID.ticks_of(&b.duration).unwrap_or(0))
            .sum();
        return Err(NotationError::TooShort { at, missing: ticks_as_fraction(missing) });
    }
    Ok(m)
}

fn set_beat(
    m: &mut Measure,
    idx: usize,
    beat: Beat,
    token: &Token,
    at: Place,
) -> Result<(), NotationError> {
    m.first_voice_mut().set_beat(idx, beat).map_err(|err| match err {
        MeasureError::Overflow { .. } => {
            NotationError::TooLong { at, token: token.text.to_string() }
        }
        MeasureError::Unfillable { .. } => {
            NotationError::DoesNotFit { at, token: token.text.to_string() }
        }
    })
}

/// The duration a bracketed group starting with `tokens` begins as: its
/// ratio on the base its notes span `m` of. `None` if the brackets do not
/// close on two or more tuplets of one ratio that span `m` of a note value.
fn bracket_group_start(tokens: &[Token]) -> Option<Duration> {
    let len = 1 + tokens.iter().position(|t| t.closes)?;
    let spec = tokens[0].beat.duration.as_tuplet_spec()?;
    let mut ticks = 0;
    for (i, t) in tokens[..len].iter().enumerate() {
        if (i > 0 && t.opens)
            || !t.beat.duration.as_tuplet_spec().is_some_and(|s| s.same_grid(&spec))
        {
            return None;
        }
        ticks += DEFAULT_GRID.ticks_of(&t.beat.duration)?;
    }
    if len < 2 {
        return None;
    }
    let base = crate::tuplet::base_spanning(ticks, spec.m)?;
    Some(Duration::Tuplet(TupletSpec { base, ..spec }))
}

/// Parse a score from the text notation described in the [module docs](self).
pub fn parse_score(input: &str) -> Result<Score, NotationError> {
    parse_score_stated(input).map(|(score, _)| score)
}

/// The tempo of a `♩=96` or `q=96` token, `None` if `token` is no tempo.
/// A value that is not a whole number within the tempo range is an error.
fn parse_tempo(token: &str, at: Place) -> Option<Result<u32, NotationError>> {
    let value = token.strip_prefix("♩=").or_else(|| token.strip_prefix("q="))?;
    let invalid = || NotationError::InvalidTempo { at, token: token.to_string() };
    Some(
        value
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| value.parse::<u32>().ok())
            .flatten()
            .filter(|bpm| (crate::tempo::MIN_BPM..=crate::tempo::MAX_BPM).contains(bpm))
            .ok_or_else(invalid),
    )
}

/// [`parse_score`], and the tempo bar 1 states (`♩=96` or `q=96`), if any:
/// a link tells "no tempo written" from "♩=120" by it (#385). Bar 1's
/// tempo is the start tempo, a later bar's a tempo change.
pub fn parse_score_stated(input: &str) -> Result<(Score, Option<u32>), NotationError> {
    let (marked_kit, input) = match input.trim_start().split_once(char::is_whitespace) {
        Some((KIT_MARKER, rest)) => (true, rest),
        _ if input.trim() == KIT_MARKER => (true, ""),
        _ => (false, input),
    };
    if input.trim().is_empty() {
        return Err(NotationError::Empty);
    }
    // A trailing `|` (closing bar line) is allowed.
    let input = input.trim_end();
    let input = input.strip_suffix('|').unwrap_or(input);
    let chunks: Vec<&str> = input.split('|').collect();
    if chunks.len() > MAX_MEASURES {
        return Err(NotationError::TooManyMeasures);
    }

    let mut ts = TimeSignature::FOUR_FOUR;
    let mut stated = None;
    let mut measures = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.iter().enumerate() {
        let mut measure: Option<Measure> = None;
        let mut tempo: Option<u32> = None;
        for (v, text) in chunk.split(';').enumerate() {
            let at = Place { measure: i + 1, voice: v + 1 };
            let mut beats: Vec<Token> = Vec::new();
            let mut opens = false;
            for token in text.split_whitespace() {
                // A tempo only at the start of the bar's first voice, once.
                if let Some(bpm) = parse_tempo(token, at) {
                    let bpm = bpm?;
                    if !beats.is_empty() || opens || v > 0 || tempo.is_some() {
                        return Err(NotationError::MisplacedTempo { at, token: token.to_string() });
                    }
                    tempo = Some(bpm);
                    continue;
                }
                // Duration codes never contain '/', so any token with one is a meter.
                if token.contains('/') {
                    let new_ts = token.parse::<TimeSignature>().map_err(|reason| {
                        NotationError::InvalidTimeSignature { at, token: token.to_string(), reason }
                    })?;
                    if !beats.is_empty() || v > 0 {
                        return Err(NotationError::MisplacedTimeSignature {
                            at,
                            token: token.to_string(),
                        });
                    }
                    ts = new_ts;
                    continue;
                }
                // Brackets around a tuplet group, on its first and last note
                // or on their own.
                let (open, rest) = match token.strip_prefix('[') {
                    Some(rest) => (true, rest),
                    None => (false, token),
                };
                let (close, rest) = match rest.strip_suffix(']') {
                    Some(rest) => (true, rest),
                    None => (false, rest),
                };
                if open && opens {
                    return Err(NotationError::InvalidBrackets { at, token: token.to_string() });
                }
                opens |= open;
                if rest.is_empty() {
                    match beats.last_mut() {
                        Some(last) if close && !opens => last.closes = true,
                        _ if open && !close => {}
                        _ => {
                            return Err(NotationError::InvalidBrackets {
                                at,
                                token: token.to_string(),
                            });
                        }
                    }
                    continue;
                }
                let beat = parse_beat(rest, at)?;
                beats.push(Token { text: token, beat, opens, closes: close });
                opens = false;
            }
            if opens {
                return Err(NotationError::InvalidBrackets { at, token: "[".to_string() });
            }
            if beats.is_empty() {
                return Err(NotationError::EmptyMeasure { at });
            }
            let voice = build_measure(ts, &beats, at)?;
            match &mut measure {
                None => measure = Some(voice),
                Some(m) => m.push_voices(&voice).expect("every voice in the measure's meter"),
            }
        }
        if let Some(mut m) = measure {
            if i > 0 {
                m.set_tempo_change(tempo);
            }
            measures.push(m);
        }
        if i == 0 {
            stated = tempo;
        }
    }
    // A score with an instrument of the kit is written on the kit's staff.
    // Its rule drops a change equal to the one before.
    let mut score = Score::new(measures);
    if let Some(bpm) = stated {
        score.set_start_bpm(bpm);
    }
    if marked_kit || score.has_kit_heads() {
        score.staff = StaffKind::Kit;
    }
    Ok((score, stated))
}

/// [`format_score`] with the start tempo written as `♩=` in bar 1, after its
/// time signature, as Score links carry it (#385).
pub fn format_score_with_tempo(score: &Score) -> Option<String> {
    format_score_stating(score, true)
}

/// The token that puts a score without notes of the kit on the kit's staff.
const KIT_MARKER: &str = "kit";

/// Format `score` in the text notation. The first measure always states its
/// time signature; later ones only when it changes. Returns `None` if a beat
/// has a duration without a notation code (not produced by the editor or the
/// generator), or a head no notation (the one line's in a chord).
pub fn format_score(score: &Score) -> Option<String> {
    format_score_stating(score, false)
}

/// [`format_score`], writing each tempo change as `♩=` after the bar's time
/// signature, and with `start` the start tempo in bar 1 too.
fn format_score_stating(score: &Score, start: bool) -> Option<String> {
    let mut out = String::new();
    // Its notes do not tell the kit's staff.
    if score.staff == StaffKind::Kit && !score.has_kit_heads() {
        out.push_str(KIT_MARKER);
        out.push(' ');
    }
    let mut prev_ts: Option<TimeSignature> = None;
    for (i, m) in score.measures().iter().enumerate() {
        if i > 0 {
            out.push_str(" | ");
        }
        let ts = m.time_signature();
        if prev_ts != Some(ts) {
            out.push_str(&format!("{ts} "));
            prev_ts = Some(ts);
        }
        let tempo = if i == 0 { start.then_some(score.start_bpm()) } else { m.tempo_change() };
        if let Some(bpm) = tempo {
            out.push_str(&format!("♩={bpm} "));
        }
        let voices: Option<Vec<String>> = m.voices().iter().map(format_voice).collect();
        out.push_str(&voices?.join(" ; "));
    }
    Some(out)
}

/// The beats of `voice` as tokens, a tuplet group in brackets where its
/// span is not `m` of its first note's value.
fn format_voice(voice: &VoiceBar) -> Option<String> {
    let mut tokens = voice.beats().iter().map(format_beat).collect::<Option<Vec<_>>>()?;
    for group in voice.tuplet_groups() {
        let first = voice.beats()[group.start_idx].duration.as_tuplet_spec()?;
        if first.base != group.spec.base {
            tokens[group.start_idx].insert(0, '[');
            tokens[group.end_idx].push(']');
        }
    }
    Some(tokens.join(" "))
}

/// `beat` as a token: a rest, a note of the one line, or a note of the kit,
/// with its sticking.
fn format_beat(beat: &Beat) -> Option<String> {
    let token = format_unstuck_beat(beat)?;
    Some(match beat.sticking() {
        Some(sticking) => format!("{token}@{}", sticking_code(sticking)),
        None => token,
    })
}

fn format_unstuck_beat(beat: &Beat) -> Option<String> {
    let code = code_of(&beat.duration)?;
    let heads: Vec<&Head> = beat.heads().iter().collect();
    Some(match heads[..] {
        [] => format!("r:{code}"),
        [head] if head.instrument() == Instrument::Rhythm => match (head.accented(), head.soft()) {
            (true, _) => format!(">{code}"),
            (false, true) => format!("({code})"),
            (false, false) => code,
        },
        _ => {
            let heads: Option<Vec<String>> = heads.into_iter().map(format_head).collect();
            format!("{}:{code}", heads?.join("-"))
        }
    })
}

/// `head` of the kit as written in a chord, e.g. `>S`, `(Sx)` or `Ho`.
fn format_head(head: &Head) -> Option<String> {
    let spec = head.instrument().spec();
    let code = spec.code?;
    let letter = spec.techniques.iter().find(|t| t.technique == head.technique());
    let letter = letter.and_then(|t| t.letter).map(String::from).unwrap_or_default();
    let text = format!("{code}{letter}");
    Some(match (head.accented(), head.soft()) {
        (true, _) => format!(">{text}"),
        (false, true) => format!("({text})"),
        (false, false) => text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Technique;
    use crate::duration::{e, q, qt16, s, t8};
    use crate::generator::{GeneratorSettings, Rng, Subdivision, generate_score};

    fn q_dot() -> Duration {
        Duration::Dotted { base: Quarter, dots: 1 }
    }

    fn beats_of(score: &Score, measure: usize) -> Vec<Beat> {
        score.measures()[measure].first_voice().beats().clone()
    }

    #[test]
    fn wholes_and_dotted_halves_have_codes() {
        let score = parse_score("4/4 w").unwrap();
        assert_eq!(beats_of(&score, 0), vec![Beat::note(crate::duration::w())]);
        assert_eq!(format_score(&score).unwrap(), "4/4 w");
        let score = parse_score("3/4 h.").unwrap();
        assert_eq!(format_score(&score).unwrap(), "3/4 h.");
        // A whole rest is the value of a bar of four quarters only.
        assert_eq!(format_score(&parse_score("4/4 r:w").unwrap()).unwrap(), "4/4 r:w");
        assert!(parse_score("8/8 r:w").is_err());
        assert!(parse_score("3/2 r:w").is_err());
        assert!(parse_score("3/4 w").is_err());
    }

    #[test]
    fn parses_simple_measure_with_default_time_signature() {
        let score = parse_score("q e e r:q >q").unwrap();
        assert_eq!(score.len(), 1);
        assert_eq!(score.measures()[0].time_signature(), TimeSignature::FOUR_FOUR);
        let mut accented = Beat::note(q());
        accented.set_accented(true);
        assert_eq!(
            beats_of(&score, 0),
            vec![Beat::note(q()), Beat::note(e()), Beat::note(e()), Beat::rest(q()), accented]
        );
    }

    #[test]
    fn parses_tuplets_into_one_group() {
        let score = parse_score("t8 r:t8 t8 q qt16 qt16 qt16 qt16 qt16 q").unwrap();
        let beats = beats_of(&score, 0);
        assert_eq!(beats.len(), 10);
        assert_eq!(beats[1].duration, t8());
        assert!(beats[1].is_rest());
        let groups = score.measures()[0].first_voice().tuplet_groups();
        let spans: Vec<_> = groups.iter().map(|g| (g.start_idx, g.end_idx)).collect();
        assert_eq!(spans, [(0, 2), (4, 8)]);
        assert!(beats[4..9].iter().all(|b| b.duration == qt16()));
    }

    #[test]
    fn time_signature_carries_over_and_changes() {
        let score = parse_score("3/4 q q q | q q q | 7/8 q q q e").unwrap();
        let ts: Vec<_> = score.measures().iter().map(|m| m.time_signature()).collect();
        assert_eq!(
            ts,
            vec![TimeSignature::THREE_FOUR, TimeSignature::THREE_FOUR, TimeSignature::SEVEN_EIGHT]
        );
    }

    #[test]
    fn soft_notes_are_written_in_parentheses() {
        let score = parse_score("4/4 q (q) >q (e) e").unwrap();
        let beats = beats_of(&score, 0);
        assert!(beats[1].soft() && !beats[1].accented());
        assert!(beats[2].accented() && !beats[2].soft());
        assert!(beats[3].soft());
        assert_eq!(format_score(&score).unwrap(), "4/4 q (q) >q (e) e");
        assert!(matches!(parse_score("(r:q) q q q"), Err(NotationError::InvalidSoft { .. })));
        assert!(parse_score(">(q) q q q").is_err());
    }

    #[test]
    fn dotted_and_accented_beats() {
        let score = parse_score("q. >e s s s s q").unwrap();
        let beats = beats_of(&score, 0);
        assert_eq!(beats[0].duration, Duration::Dotted { base: Quarter, dots: 1 });
        assert!(beats[1].accented());
        assert_eq!(beats[2].duration, s());
    }

    #[test]
    fn too_short_measure_reports_missing_amount() {
        assert_eq!(
            parse_score("q q q").unwrap_err(),
            NotationError::TooShort { at: Place::measure(1), missing: "1/4".into() }
        );
        assert_eq!(
            parse_score("q q q q | q q q e").unwrap_err(),
            NotationError::TooShort { at: Place::measure(2), missing: "1/8".into() }
        );
    }

    #[test]
    fn too_long_measure_is_rejected() {
        assert!(matches!(
            parse_score("q q q q e").unwrap_err(),
            NotationError::TooLong { at: Place { measure: 1, voice: 1 }, .. }
        ));
        assert!(matches!(
            parse_score("q q q e. s s").unwrap_err(),
            NotationError::TooLong { at: Place { measure: 1, voice: 1 }, .. }
        ));
    }

    #[test]
    fn incomplete_tuplet_is_rejected() {
        assert_eq!(
            parse_score("t8 t8 q q q").unwrap_err(),
            NotationError::DoesNotFit { at: Place::measure(1), token: "q".into() }
        );
    }

    #[test]
    fn a_group_of_another_span_is_written_in_brackets() {
        use crate::duration::NoteValue::Eighth as EighthValue;
        // A triplet of eighths whose first note became a quarter.
        let mut longer_first = Measure::new(TimeSignature::FOUR_FOUR);
        let voice = longer_first.first_voice_mut();
        voice
            .set_tuplet(0, TupletSpec { n: 3, m: 2, base: EighthValue }, false, Instrument::Rhythm)
            .unwrap();
        voice.modify_beat(0, Quarter, None, Instrument::Rhythm).unwrap();
        // A triplet of quarters of six eighths.
        let mut six = Measure::new(TimeSignature::FOUR_FOUR);
        let voice = six.first_voice_mut();
        voice.set_tuplet(0, TupletSpec { n: 3, m: 2, base: Quarter }, false, Instrument::Rhythm);
        for idx in [0, 2, 4] {
            voice.modify_beat(idx, EighthValue, None, Instrument::Rhythm).unwrap();
        }
        for (m, text) in [
            (longer_first, "4/4 [t4 t8] r:q r:q r:q"),
            (six, "4/4 [t8 r:t8 t8 r:t8 t8 r:t8] r:q r:q"),
        ] {
            let score = Score::new(vec![m]);
            assert_eq!(format_score(&score).unwrap(), text);
            assert!(parse_score(text).unwrap().measures() == score.measures(), "{text}");
        }
        // Brackets on their own, and a group of its first note's span.
        let spaced = parse_score("4/4 [ t4 t8 ] r:q r:q r:q").unwrap();
        assert_eq!(format_score(&spaced).unwrap(), "4/4 [t4 t8] r:q r:q r:q");
        assert_eq!(
            format_score(&parse_score("4/4 [t8 t8 t8] q h").unwrap()).unwrap(),
            "4/4 t8 t8 t8 q h"
        );
    }

    #[test]
    fn brackets_hold_one_whole_tuplet_group() {
        let brackets = |token: &str| NotationError::InvalidBrackets {
            at: Place::measure(1),
            token: token.into(),
        };
        for (text, token) in [
            ("[t8 t8 q] q q", "[t8"),
            ("[t8] t8 t8 q h", "[t8]"),
            ("[t4 t8 r:q r:q r:q", "[t4"),
            ("t4 t8] r:q r:q r:q", "t8]"),
            ("[t4 [t8] r:q r:q r:q", "[t4"),
            ("[t8 t8 t8 st16 st16 st16] h", "[t8"),
            ("[] q q q q", "[]"),
            ("[ [t4 t8] r:q r:q r:q", "[t4"),
        ] {
            assert_eq!(parse_score(text).unwrap_err(), brackets(token), "{text}");
        }
    }

    #[test]
    fn tuplets_of_any_ratio_are_written_n_m_and_their_value() {
        let score = parse_score("5/8 7:5e 7:5e r:7:5e 7:5e >7:5e 7:5e (7:5e)").unwrap();
        let beats = beats_of(&score, 0);
        let seven = Duration::Tuplet(TupletSpec { n: 7, m: 5, base: Eighth });
        assert!(beats.iter().all(|b| b.duration == seven));
        let groups = score.measures()[0].first_voice().tuplet_groups();
        assert_eq!(groups.iter().map(|g| (g.start_idx, g.end_idx)).collect::<Vec<_>>(), [(0, 6)]);
        assert_eq!(format_score(&score).unwrap(), "5/8 7:5e 7:5e r:7:5e 7:5e >7:5e 7:5e (7:5e)");
        // A listed tuplet keeps its code.
        assert_eq!(
            format_score(&parse_score("3:2e 3:2e 3:2e q q q").unwrap()).unwrap(),
            "4/4 t8 t8 t8 q q q"
        );
        // Off the grid, too many notes, or a plain value in disguise.
        for token in ["11:8th", "17:16th", "4:4q", "7:5x", "7:e", ":5e"] {
            assert!(
                matches!(parse_score(token), Err(NotationError::UnknownToken { .. })),
                "{token}"
            );
        }
    }

    #[test]
    fn invalid_tokens_are_reported() {
        assert_eq!(
            parse_score("q q x q").unwrap_err(),
            NotationError::UnknownToken { at: Place::measure(1), token: "x".into() }
        );
        assert_eq!(
            parse_score(">r:q q q q").unwrap_err(),
            NotationError::AccentedRest { at: Place::measure(1), token: ">r:q".into() }
        );
        assert!(matches!(
            parse_score("4/5 q").unwrap_err(),
            NotationError::InvalidTimeSignature { .. }
        ));
        assert!(matches!(
            parse_score("q 3/4 q q").unwrap_err(),
            NotationError::MisplacedTimeSignature { .. }
        ));
        assert_eq!(
            parse_score("q q q q | | q q q q").unwrap_err(),
            NotationError::EmptyMeasure { at: Place::measure(2) }
        );
        assert_eq!(
            parse_score("|").unwrap_err(),
            NotationError::EmptyMeasure { at: Place::measure(1) }
        );
        assert_eq!(parse_score("  ").unwrap_err(), NotationError::Empty);
    }

    #[test]
    fn trailing_bar_line_is_allowed() {
        assert_eq!(parse_score("q q q q | e e q q q |").unwrap().len(), 2);
    }

    #[test]
    fn too_many_measures_are_rejected() {
        let input = vec!["q q q q"; MAX_MEASURES + 1].join(" | ");
        assert_eq!(parse_score(&input).unwrap_err(), NotationError::TooManyMeasures);
    }

    #[test]
    fn format_states_time_signature_only_on_change() {
        let score = parse_score("3/4 q q q | q r:q q | 4/4 >q q t8 t8 t8 q").unwrap();
        assert_eq!(format_score(&score).unwrap(), "3/4 q q q | q r:q q | 4/4 >q q t8 t8 t8 q");
    }

    #[test]
    fn groupings_carry_over_and_change_like_meters() {
        let text = "7/8 q e q q | 2+2+3/8 q q e q | q q q e";
        let score = parse_score(text).unwrap();
        let ts: Vec<_> = score.measures().iter().map(|m| m.time_signature()).collect();
        let grouped = TimeSignature::SEVEN_EIGHT.with_grouping(1);
        assert_eq!(ts, [TimeSignature::SEVEN_EIGHT, grouped, grouped]);
        assert_eq!(format_score(&score).unwrap(), text);
    }

    #[test]
    fn stickings_follow_their_notes() {
        use crate::Sticking::{Both, Left, Right};
        let text = "4/4 q@R (e)@L >e@RL [t4@R t8@L] r:q | S-H:e@R K:e H:e@L r:e r:h ; K:q r:q r:h";
        let score = parse_score(text).unwrap();
        let stickings = |m: usize, v: usize| -> Vec<_> {
            score.measures()[m].voices()[v].beats().iter().map(Beat::sticking).collect()
        };
        assert_eq!(
            stickings(0, 0),
            [Some(Right), Some(Left), Some(Both), Some(Right), Some(Left), None]
        );
        assert!(score.measures()[0].first_voice().beats()[1].soft());
        assert_eq!(stickings(1, 0)[..3], [Some(Right), None, Some(Left)]);
        assert_eq!(format_score(&score).unwrap(), text);
        for wrong in [
            "4/4 r:q@R q q q",
            "4/4 K:q@L r:q r:h",
            "4/4 q@X q q q",
            "4/4 q@ q q q",
            "4/4 q@R@L q q q",
        ] {
            assert!(
                matches!(parse_score(wrong), Err(NotationError::InvalidSticking { .. })),
                "{wrong}"
            );
        }
        // A score without stickings reads and writes as before.
        let plain = "4/4 S-H:e H:e r:q r:h ; K:q r:q r:h";
        assert!(!format_score(&parse_score(plain).unwrap()).unwrap().contains('@'));
    }

    #[test]
    fn round_trip_of_generated_scores() {
        for subdivision in [
            Subdivision::Eighths,
            Subdivision::Sixteenths,
            Subdivision::Triplets,
            Subdivision::Mixed,
        ] {
            for complexity in 1..=5 {
                let settings = GeneratorSettings {
                    subdivision,
                    complexity,
                    bars: 4,
                    space: 0.3,
                    ..GeneratorSettings::default()
                };
                let score = generate_score(&settings, &mut Rng::new(complexity as u64)).unwrap();
                let text = format_score(&score).unwrap();
                let parsed = parse_score(&text).unwrap();
                assert_eq!(score.len(), parsed.len(), "{text}");
                for (a, b) in score.measures().iter().zip(parsed.measures()) {
                    assert!(a == b, "{text}");
                }
            }
        }
    }

    #[test]
    fn a_kit_groove_reads_and_writes_back() {
        use crate::Technique::{Closed, Open};
        let text = "4/4 H:e S-H:e H:e H:e H:e S-H:e Ho:e Hc:e ; K:q r:q K:q r:q";
        let score = parse_score(text).unwrap();
        let m = &score.measures()[0];
        assert_eq!(m.voices().len(), 2);
        let hands = m.voice(0).unwrap().beats();
        let heads = |b: &Beat| b.heads().iter().map(|h| h.instrument()).collect::<Vec<_>>();
        assert_eq!(heads(&hands[1]), [Instrument::Snare, Instrument::HiHat]);
        assert_eq!(hands[6].heads().get(Instrument::HiHat).unwrap().technique(), Open);
        assert_eq!(hands[7].heads().get(Instrument::HiHat).unwrap().technique(), Closed);
        let feet = m.voice(1).unwrap().beats();
        assert_eq!(heads(&feet[0]), [Instrument::Kick]);
        assert!(feet[1].is_rest());
        assert_eq!(format_score(&score).unwrap(), text);
    }

    #[test]
    fn a_kit_score_without_kit_notes_keeps_its_staff() {
        let score = parse_score("kit 4/4 r:h r:h ; r:h r:h").unwrap();
        assert_eq!(score.staff, StaffKind::Kit);
        assert_eq!(format_score(&score).unwrap(), "kit 4/4 r:h r:h ; r:h r:h");
        let empty =
            Score::single(Measure::new(TimeSignature::new(3, 4))).with_staff(StaffKind::Kit);
        let text = format_score(&empty).unwrap();
        assert!(text.starts_with("kit 3/4 "), "{text}");
        assert_eq!(parse_score(&text).unwrap().staff, StaffKind::Kit);
        // Notes of the kit tell the staff themselves; the marker reads anyway.
        assert_eq!(format_score(&parse_score("kit K:h r:h").unwrap()).unwrap(), "4/4 K:h r:h");
        // Without it a score of rests is on the one line, as before.
        assert_eq!(parse_score("4/4 r:h r:h").unwrap().staff, StaffKind::Line);
        assert_eq!(parse_score("kit").unwrap_err(), NotationError::Empty);
        assert_eq!(parse_score("  kit  ").unwrap_err(), NotationError::Empty);
    }

    #[test]
    fn kit_heads_carry_their_own_accent_ghost_and_technique() {
        // Any order reads; heads are written from the foot up.
        let score = parse_score("2/4 H-K:e >S-H:e K-(Sx):e RDb-CRc-T1r-HF:e").unwrap();
        assert_eq!(format_score(&score).unwrap(), "2/4 K-H:e >S-H:e K-(Sx):e HF-T1r-RDb-CRc:e");
        let beats = beats_of(&score, 0);
        let snare = beats[1].heads().get(Instrument::Snare).unwrap();
        assert!(snare.accented() && !beats[1].heads().get(Instrument::HiHat).unwrap().accented());
        let ghost = beats[2].heads().get(Instrument::Snare).unwrap();
        assert!(ghost.soft() && ghost.technique() == Technique::CrossStick);
        // Tuplets, dotted notes and ratios work as for any note of the line.
        let text = "2/4 S:t8 (S):t8 >S:t8 K:q | K:q. H:e | 5/8 S:7:5e (S):7:5e r:7:5e S:7:5e S:7:5e \
                    S:7:5e K:7:5e";
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let score = parse_score(&text).unwrap();
        assert_eq!(format_score(&score).unwrap(), text);
        let line =
            parse_score("2/4 t8 t8 t8 q | q. e | 5/8 7:5e 7:5e 7:5e 7:5e 7:5e 7:5e 7:5e").unwrap();
        for (kit, plain) in score.measures().iter().zip(line.measures()) {
            assert_eq!(kit.first_voice().tuplet_groups(), plain.first_voice().tuplet_groups());
        }
    }

    #[test]
    fn every_code_and_letter_reads_as_before() {
        use Instrument::*;
        use Technique::*;
        let heads = [
            ("K", Kick, Normal),
            ("S", Snare, Normal),
            ("Sx", Snare, CrossStick),
            ("Sr", Snare, Rimshot),
            ("H", HiHat, Normal),
            ("Ho", HiHat, Open),
            ("Hh", HiHat, HalfOpen),
            ("Hc", HiHat, Closed),
            ("HF", HiHatFoot, Normal),
            ("RD", Ride, Normal),
            ("RDb", Ride, Bell),
            ("CR", Crash, Normal),
            ("CRc", Crash, Choke),
            ("T1", HighTom, Normal),
            ("T1r", HighTom, Rimshot),
            ("T2", MidTom, Normal),
            ("T2r", MidTom, Rimshot),
            ("FT", FloorTom, Normal),
            ("FTr", FloorTom, Rimshot),
        ];
        for (text, instrument, technique) in heads {
            let head = Head::new(instrument).with_technique(technique).unwrap();
            let beat = Beat::with_heads(q(), Heads::one(head));
            let written = format!("1/4 {text}:q");
            assert_eq!(beats_of(&parse_score(&written).unwrap(), 0), [beat], "{text}");
            assert_eq!(format_beat(&beat).unwrap(), format!("{text}:q"));
        }
    }

    #[test]
    fn every_head_of_the_kit_reads_back_as_written() {
        let coded = Instrument::ALL.into_iter().filter(|i| i.spec().code.is_some());
        for instrument in coded {
            for technique in instrument.techniques() {
                for (accented, soft) in [(false, false), (true, false), (false, true)] {
                    let mut head = Head::new(instrument).with_technique(technique).unwrap();
                    head.set_accented(accented);
                    head.set_soft(soft);
                    let beat = Beat::with_heads(q(), Heads::one(head));
                    let text = format!("1/4 {}", format_beat(&beat).unwrap());
                    let back = parse_score(&text).unwrap();
                    assert_eq!(beats_of(&back, 0), [beat], "{text}");
                }
            }
        }
        // Every kit instrument has a code; the one line has none.
        assert!(
            Instrument::ALL.iter().all(|i| i.spec().code.is_some() == (*i != Instrument::Rhythm))
        );
    }

    #[test]
    fn voices_read_back_in_every_meter_and_measure() {
        // Simple, compound and odd meters; voices in some measures only, a
        // meter change, tuplets in a second voice.
        let text = "4/4 H:e S-H:e H:e H:e H:e S-H:e H:e H:e ; K:q r:q K:q r:q \
                    | 6/8 RD:e RD:e RD:e >RDb:e RD:e RD:e ; K:q. HF:q. \
                    | (S):e S:e S:e S:e S:e S:e \
                    | 7/8 H:e H:e H:e H:e H:e H:e H:e ; K:q r:e K:t8 K:t8 K:t8 r:e K:e";
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let score = parse_score(&text).unwrap();
        let voices: Vec<usize> = score.measures().iter().map(|m| m.voices().len()).collect();
        assert_eq!(voices, [2, 2, 1, 2]);
        assert_eq!(score.measures()[1].time_signature(), TimeSignature::SIX_EIGHT);
        // The 6/8 feet keep their meter's beats: two dotted quarters.
        let feet = score.measures()[1].voice(1).unwrap().beats();
        assert_eq!(feet.iter().map(|b| b.duration).collect::<Vec<_>>(), [q_dot(), q_dot()]);
        let feet = score.measures()[3].voice(1).unwrap();
        assert!(feet.tuplet_group_at(2).is_some());
        assert_eq!(format_score(&score).unwrap(), text);
    }

    #[test]
    fn kit_mistakes_name_measure_voice_and_token() {
        let err = |text: &str| parse_score(text).unwrap_err();
        let at = Place::measure(1);
        let token = |t: &str| t.to_string();
        assert_eq!(err("Sb:e e q h"), NotationError::InvalidTechnique { at, token: token("Sb:e") });
        assert_eq!(err("K-K:e e q h"), NotationError::InvalidChord { at, token: token("K-K:e") });
        assert_eq!(
            err("K-S-H-HF-CR:e e q h"),
            NotationError::InvalidChord { at, token: token("K-S-H-HF-CR:e") }
        );
        assert_eq!(err(">(S):e e q h"), NotationError::InvalidSoft { at, token: token(">(S):e") });
        for bad in ["X:e", "K:", "K:x", "Hoo:e", "H", "k:e", "K-:e"] {
            assert_eq!(
                err(&format!("{bad} e q h")),
                NotationError::UnknownToken { at, token: token(bad) },
                "{bad}"
            );
        }
        let second = Place { measure: 2, voice: 2 };
        let e = err("h h | h h ; h q");
        assert_eq!(e, NotationError::TooShort { at: second, missing: "1/4".into() });
        assert!(e.to_string().starts_with("measure 2, voice 2 is too short"), "{e}");
        assert_eq!(
            err("h h ;"),
            NotationError::EmptyMeasure { at: Place { measure: 1, voice: 2 } }
        );
        assert_eq!(
            err("h h ; 3/4 h h"),
            NotationError::MisplacedTimeSignature {
                at: Place { measure: 1, voice: 2 },
                token: token("3/4")
            }
        );
    }

    #[test]
    fn eighth_based_meters_start_from_eighth_rests() {
        let score = parse_score("6/8 e e e q.").unwrap();
        assert_eq!(beats_of(&score, 0).len(), 4);
        assert_eq!(format_score(&score).unwrap(), "6/8 e e e q.");
    }

    // #385: tempo changes in the text notation.

    fn tempo_changes(score: &Score) -> Vec<Option<u32>> {
        (0..score.len()).map(|i| score.tempo_change(i)).collect()
    }

    #[test]
    fn a_bar_one_tempo_before_or_after_the_meter_is_the_start_tempo_not_a_change() {
        for text in ["4/4 ♩=96 q q q q", "♩=96 4/4 q q q q"] {
            let score = parse_score(text).unwrap();
            assert_eq!(score.start_bpm(), 96, "{text}");
            assert_eq!(tempo_changes(&score), [None], "{text}");
        }
    }

    #[test]
    fn q_equals_reads_as_a_tempo_like_the_quarter_mark() {
        let score = parse_score("3/4 q=80 q q q | q=100 q q q").unwrap();
        assert_eq!(score.start_bpm(), 80);
        assert_eq!(tempo_changes(&score), [None, Some(100)]);
    }

    #[test]
    fn a_tempo_in_a_later_bar_is_a_change_written_before_or_after_its_meter() {
        let score = parse_score("4/4 q q q q | 3/4 ♩=120 q q q | ♩=90 2/4 q q").unwrap();
        assert_eq!(tempo_changes(&score), [None, Some(120), Some(90)]);
    }

    #[test]
    fn tempos_out_of_range_or_not_whole_are_errors_naming_the_bar() {
        for token in ["♩=19", "♩=301", "♩=9.5", "♩=", "q=abc"] {
            let text = format!("4/4 q q q q | {token} q q q q");
            match parse_score(&text) {
                Err(NotationError::InvalidTempo { at, token: t }) => {
                    assert_eq!(at, Place::measure(2), "{text}");
                    assert_eq!(t, token, "{text}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_tempo_after_a_beat_or_in_a_lower_voice_is_misplaced() {
        for text in ["4/4 q ♩=96 q q q", "4/4 q q q q ; ♩=96 h h"] {
            assert!(
                matches!(parse_score(text), Err(NotationError::MisplacedTempo { .. })),
                "{text}: {:?}",
                parse_score(text)
            );
        }
    }

    #[test]
    fn a_change_equal_to_the_one_before_in_the_text_is_dropped() {
        let score = parse_score("4/4 q q q q | ♩=120 q q q q | ♩=120 q q q q").unwrap();
        assert_eq!(tempo_changes(&score), [None, Some(120), None]);
    }

    #[test]
    fn parse_score_stated_tells_a_missing_bar_one_tempo_from_a_written_one() {
        assert_eq!(parse_score_stated("4/4 q q q q").unwrap().1, None);
        assert_eq!(parse_score_stated("4/4 ♩=120 q q q q").unwrap().1, Some(120));
        assert_eq!(parse_score_stated("4/4 q q q q | ♩=90 q q q q").unwrap().1, None);
    }

    #[test]
    fn format_with_tempo_states_the_start_tempo_always_and_changes_only_where_they_change() {
        let canonical = "3/4 ♩=96 q q q | ♩=120 q q q | q q q | 4/4 ♩=90 q q q q";
        assert_eq!(format_score_with_tempo(&parse_score(canonical).unwrap()).unwrap(), canonical);
        let plain = parse_score("4/4 q q q q | q q q q").unwrap();
        assert_eq!(format_score_with_tempo(&plain).unwrap(), "4/4 ♩=120 q q q q | q q q q");
    }

    #[test]
    fn format_score_writes_the_changes_but_not_the_start_tempo() {
        let score = parse_score("4/4 ♩=96 q q q q | ♩=120 q q q q").unwrap();
        assert_eq!(format_score(&score).unwrap(), "4/4 q q q q | ♩=120 q q q q");
    }

    /// A random score from the generator, in a random meter.
    fn random_score(rng: &mut crate::generator::Rng) -> Score {
        use crate::generator::{GeneratorSettings, generate_score};
        let meters =
            [TimeSignature::FOUR_FOUR, TimeSignature::THREE_FOUR, TimeSignature::SIX_EIGHT];
        let settings = GeneratorSettings {
            time_signature: meters[rng.below(meters.len())],
            bars: 1 + rng.below(6),
            ..GeneratorSettings::default()
        };
        generate_score(&settings, rng).unwrap()
    }

    #[test]
    fn law_notation_roundtrip_over_random_scores() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_score(&mut rng);
            score.set_start_bpm(20 + rng.below(281) as u32);
            for idx in 1..score.len() {
                let tempo = [None, None, Some(80), Some(120), Some(160)][rng.below(5)];
                score.set_tempo_change(idx, tempo);
            }
            let text = format_score_with_tempo(&score).unwrap();
            let back = parse_score(&text).unwrap();
            assert_eq!(back, score, "seed {seed}: {text}");
            assert_eq!(back.start_bpm(), score.start_bpm(), "seed {seed}: {text}");
            assert_eq!(format_score_with_tempo(&back).unwrap(), text, "seed {seed}");
        }
    }

    /// Departure from the plan: a second tempo in one bar is
    /// `MisplacedTempo`. The law notation-roundtrip over the texts the
    /// departure changes: the canonical text of every score has at most one
    /// tempo per bar, so it still reads back, and a bar given a second one
    /// is an error naming that bar, never a score.
    #[test]
    fn law_notation_roundtrip_with_a_second_tempo_in_a_bar() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut score = random_score(&mut rng);
            score.set_start_bpm(20 + rng.below(281) as u32);
            for idx in 1..score.len() {
                score.set_tempo_change(idx, [None, Some(80), Some(160)][rng.below(3)]);
            }
            let text = format_score_with_tempo(&score).unwrap();
            let bars: Vec<&str> = text.split(" | ").collect();
            for bar in &bars {
                assert!(bar.matches('♩').count() <= 1, "seed {seed}: {text}");
            }
            assert_eq!(parse_score(&text).unwrap(), score, "seed {seed}: {text}");
            for idx in 0..bars.len() {
                let second = ["♩=96", "q=96"][rng.below(2)];
                let mut edited = bars.clone();
                let doubled = match edited[idx].split_once(' ') {
                    // After the bar's first token: its meter or tempo.
                    Some((first, rest)) if first.contains('/') || first.contains('=') => {
                        format!("{first} {second} {rest}")
                    }
                    _ => format!("{second} {}", edited[idx]),
                };
                let has_tempo = edited[idx].contains('♩');
                edited[idx] = &doubled;
                let doubled_text = edited.join(" | ");
                match parse_score(&doubled_text) {
                    Err(NotationError::MisplacedTempo { at, .. }) => {
                        assert!(has_tempo, "seed {seed}: {doubled_text}");
                        assert_eq!(at.measure, idx + 1, "seed {seed}: {doubled_text}");
                    }
                    // A bar without a tempo takes the one given.
                    Ok(_) => assert!(!has_tempo, "seed {seed}: {doubled_text}"),
                    Err(other) => panic!("seed {seed}: {doubled_text}: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn law_format_without_changes_unchanged_over_random_scores() {
        use crate::generator::Rng;
        for seed in 0..40 {
            let score = random_score(&mut Rng::new(seed));
            let text = format_score(&score).unwrap();
            assert!(!text.contains('♩') && !text.contains("q="), "seed {seed}: {text}");
            let back = parse_score(&text).unwrap();
            assert!(back.same_beats(&score), "seed {seed}: {text}");
            assert_eq!(format_score(&back).unwrap(), text, "seed {seed}");
        }
    }
}
