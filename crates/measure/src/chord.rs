//! Chord symbols and chord progressions: `Am7`, `F#m7b5`, `G7/B`, and
//! progressions such as `Am|F|C|G` (bars separated by `|`, chords inside a
//! bar by whitespace).
//!
//! A bar's chords split the bar evenly: in a bar of two chords each lasts
//! half the bar, in a bar of three a third. [`ChordProgression::chords_at`]
//! loops over the bars, so a progression is independent of the score's or
//! the metronome's length.

use std::fmt::{self, Display, Formatter};

/// A chord: its root as a pitch class (C = 0 ... B = 11), its quality and
/// an optional bass note (a slash chord's `/bass`), also a pitch class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub root: u8,
    pub quality: ChordQuality,
    pub bass: Option<u8>,
}

/// The quality of a chord. Symbols of the qualities that sound as their
/// seventh chord (`7b9`, `7#9`, `7#5`, `7b5`, `11`, `13`) are kept, but
/// their [`Chord::pitch_classes`] are the seventh chord's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChordQuality {
    Major,
    Minor,
    Dominant7,
    Major7,
    Minor7,
    Sixth,
    MinorSixth,
    Ninth,
    Diminished,
    Diminished7,
    Augmented,
    Suspended2,
    Suspended4,
    Dominant7Suspended4,
    HalfDiminished,
    MinorMajor7,
    Dominant7Flat9,
    Dominant7Sharp9,
    Dominant7Sharp5,
    Dominant7Flat5,
    Thirteenth,
    Eleventh,
}

/// Why a chord or progression did not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChordError {
    /// No chord in the text.
    Empty,
    /// The root (or the bass) is not a note name A-G with an optional `#` or `b`.
    InvalidRoot(String),
    /// The suffix after the root is not a chord quality; names the symbol.
    UnknownQuality(String),
    /// The bass after the `/` is not a note name; names the symbol.
    InvalidBass(String),
    /// A bar of a progression has no chord (1-based bar number).
    EmptyBar(usize),
}

/// Chords in bars: `bars()[i]` are the chords of bar `i`, each bar at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChordProgression {
    bars: Vec<Vec<Chord>>,
}

/// Sharp spellings of the pitch classes, as [`Display`] writes them.
const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

impl ChordQuality {
    pub const ALL: [ChordQuality; 22] = [
        ChordQuality::Major,
        ChordQuality::Minor,
        ChordQuality::Dominant7,
        ChordQuality::Major7,
        ChordQuality::Minor7,
        ChordQuality::Sixth,
        ChordQuality::MinorSixth,
        ChordQuality::Ninth,
        ChordQuality::Diminished,
        ChordQuality::Diminished7,
        ChordQuality::Augmented,
        ChordQuality::Suspended2,
        ChordQuality::Suspended4,
        ChordQuality::Dominant7Suspended4,
        ChordQuality::HalfDiminished,
        ChordQuality::MinorMajor7,
        ChordQuality::Dominant7Flat9,
        ChordQuality::Dominant7Sharp9,
        ChordQuality::Dominant7Sharp5,
        ChordQuality::Dominant7Flat5,
        ChordQuality::Thirteenth,
        ChordQuality::Eleventh,
    ];

    /// The symbol after the root, as [`Display`] writes it.
    pub fn symbol(self) -> &'static str {
        match self {
            ChordQuality::Major => "",
            ChordQuality::Minor => "m",
            ChordQuality::Dominant7 => "7",
            ChordQuality::Major7 => "maj7",
            ChordQuality::Minor7 => "m7",
            ChordQuality::Sixth => "6",
            ChordQuality::MinorSixth => "m6",
            ChordQuality::Ninth => "9",
            ChordQuality::Diminished => "dim",
            ChordQuality::Diminished7 => "dim7",
            ChordQuality::Augmented => "+",
            ChordQuality::Suspended2 => "sus2",
            ChordQuality::Suspended4 => "sus4",
            ChordQuality::Dominant7Suspended4 => "7sus4",
            ChordQuality::HalfDiminished => "m7b5",
            ChordQuality::MinorMajor7 => "mmaj7",
            ChordQuality::Dominant7Flat9 => "7b9",
            ChordQuality::Dominant7Sharp9 => "7#9",
            ChordQuality::Dominant7Sharp5 => "7#5",
            ChordQuality::Dominant7Flat5 => "7b5",
            ChordQuality::Thirteenth => "13",
            ChordQuality::Eleventh => "11",
        }
    }

    /// Semitones above the root of the chord tones (the root's 0 included),
    /// extensions above the octave as their own number (a ninth is 14).
    fn intervals(self) -> &'static [u8] {
        match self {
            ChordQuality::Major => &[0, 4, 7],
            ChordQuality::Minor => &[0, 3, 7],
            ChordQuality::Dominant7
            | ChordQuality::Dominant7Flat9
            | ChordQuality::Dominant7Sharp9
            | ChordQuality::Dominant7Sharp5
            | ChordQuality::Dominant7Flat5
            | ChordQuality::Thirteenth
            | ChordQuality::Eleventh => &[0, 4, 7, 10],
            ChordQuality::Major7 => &[0, 4, 7, 11],
            ChordQuality::Minor7 => &[0, 3, 7, 10],
            ChordQuality::Sixth => &[0, 4, 7, 9],
            ChordQuality::MinorSixth => &[0, 3, 7, 9],
            ChordQuality::Ninth => &[0, 4, 7, 10, 14],
            ChordQuality::Diminished => &[0, 3, 6],
            ChordQuality::Diminished7 => &[0, 3, 6, 9],
            ChordQuality::Augmented => &[0, 4, 8],
            ChordQuality::Suspended2 => &[0, 2, 7],
            ChordQuality::Suspended4 => &[0, 5, 7],
            ChordQuality::Dominant7Suspended4 => &[0, 5, 7, 10],
            ChordQuality::HalfDiminished => &[0, 3, 6, 10],
            ChordQuality::MinorMajor7 => &[0, 3, 7, 11],
        }
    }

    /// The quality a symbol names, also the spellings the symbol has on input.
    fn from_symbol(symbol: &str) -> Option<ChordQuality> {
        if let Some(quality) = ChordQuality::ALL.into_iter().find(|q| q.symbol() == symbol) {
            return Some(quality);
        }
        // Other spellings: half-diminished as ø or h7; the names of the
        // Chord Joystick app (`aug`, `m(maj7)`, `7(b9)`), which name the same notes.
        match symbol {
            "ø" | "ø7" | "h7" => Some(ChordQuality::HalfDiminished),
            "aug" => Some(ChordQuality::Augmented),
            "aug7" | "7(#5)" => Some(ChordQuality::Dominant7Sharp5),
            "m(maj7)" => Some(ChordQuality::MinorMajor7),
            "7(b9)" => Some(ChordQuality::Dominant7Flat9),
            "7(#9)" => Some(ChordQuality::Dominant7Sharp9),
            "7(b5)" => Some(ChordQuality::Dominant7Flat5),
            _ => None,
        }
    }
}

/// Pitch class of a note name (`C`, `F#`, `Bb`): the letter A-G and at most
/// one `#` or `b`.
fn parse_note(text: &str) -> Option<u8> {
    let mut chars = text.chars();
    let base: i32 = match chars.next()? {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let shift = match chars.as_str() {
        "" => 0,
        "#" => 1,
        "b" => -1,
        _ => return None,
    };
    Some((base + shift).rem_euclid(12) as u8)
}

impl Chord {
    /// The chord's pitch classes: the root first, then the chord tones in
    /// order of their interval above the root (3rd, 5th, 7th, ...). A bass
    /// that is not a chord tone is put in that order too.
    pub fn pitch_classes(&self) -> Vec<u8> {
        // (interval above the root within the octave, pitch class)
        let mut tones: Vec<(u8, u8)> = self
            .quality
            .intervals()
            .iter()
            .map(|&interval| (interval % 12, (self.root + interval) % 12))
            .collect();
        if let Some(bass) = self.bass
            && !tones.iter().any(|&(_, pc)| pc == bass)
        {
            tones.push(((bass + 12 - self.root) % 12, bass));
        }
        tones.sort_by_key(|&(interval, _)| interval);
        tones.into_iter().map(|(_, pc)| pc).collect()
    }

    /// Parse a chord symbol such as `C`, `Am7`, `F#m7b5` or `G7/B`.
    pub fn parse(text: &str) -> Result<Chord, ChordError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ChordError::Empty);
        }
        let (symbol, bass) = match text.split_once('/') {
            Some((symbol, bass)) => {
                let pc = parse_note(bass.trim())
                    .ok_or_else(|| ChordError::InvalidBass(text.to_owned()))?;
                (symbol, Some(pc))
            }
            None => (text, None),
        };
        // The root is one letter (ASCII) and at most one accidental.
        let first_len = symbol.chars().next().map_or(0, char::len_utf8);
        let root_len = match symbol.as_bytes().get(1) {
            Some(b'#' | b'b') if first_len == 1 => 2,
            _ => first_len,
        };
        let (root_text, suffix) = symbol.split_at(root_len);
        let root = parse_note(root_text).ok_or_else(|| ChordError::InvalidRoot(text.to_owned()))?;
        let quality = ChordQuality::from_symbol(suffix)
            .ok_or_else(|| ChordError::UnknownQuality(text.to_owned()))?;
        Ok(Chord { root, quality, bass })
    }
}

impl Display for Chord {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", NAMES[usize::from(self.root % 12)], self.quality.symbol())?;
        if let Some(bass) = self.bass {
            write!(f, "/{}", NAMES[usize::from(bass % 12)])?;
        }
        Ok(())
    }
}

impl ChordProgression {
    /// Parse a progression such as `Am|F|C|G` or `Am F|C|G` (a leading and a
    /// trailing `|` are allowed).
    pub fn parse(text: &str) -> Result<ChordProgression, ChordError> {
        let text = text.trim();
        if text.chars().all(|c| c == '|' || c.is_whitespace()) {
            return Err(ChordError::Empty);
        }
        let mut segments: Vec<&str> = text.split('|').collect();
        if segments.len() > 1 && segments[0].trim().is_empty() {
            segments.remove(0);
        }
        if segments.len() > 1 && segments[segments.len() - 1].trim().is_empty() {
            segments.pop();
        }
        let mut bars = Vec::with_capacity(segments.len());
        for (index, segment) in segments.into_iter().enumerate() {
            let chords =
                segment.split_whitespace().map(Chord::parse).collect::<Result<Vec<_>, _>>()?;
            if chords.is_empty() {
                return Err(ChordError::EmptyBar(index + 1));
            }
            bars.push(chords);
        }
        Ok(ChordProgression { bars })
    }

    /// The chords of each bar.
    pub fn bars(&self) -> &[Vec<Chord>] {
        &self.bars
    }

    /// Number of bars.
    pub fn len(&self) -> usize {
        self.bars.len()
    }

    /// Whether there are no bars; a parsed progression always has one.
    pub fn is_empty(&self) -> bool {
        self.bars.is_empty()
    }

    /// The chords of bar `bar_index`, looping over the progression's bars.
    pub fn chords_at(&self, bar_index: usize) -> &[Chord] {
        &self.bars[bar_index % self.bars.len()]
    }
}

impl Display for ChordProgression {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for (index, bar) in self.bars.iter().enumerate() {
            if index > 0 {
                f.write_str("|")?;
            }
            for (chord_index, chord) in bar.iter().enumerate() {
                if chord_index > 0 {
                    f.write_str(" ")?;
                }
                write!(f, "{chord}")?;
            }
        }
        Ok(())
    }
}

impl Display for ChordError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            ChordError::Empty => {
                write!(f, "no chord: write a chord such as Am7, or bars such as Am|F|C|G")
            }
            ChordError::InvalidRoot(symbol) => {
                write!(f, "chord '{symbol}': the root must be a note A-G with an optional # or b")
            }
            ChordError::UnknownQuality(symbol) => {
                write!(f, "chord '{symbol}': unknown chord quality")
            }
            ChordError::InvalidBass(symbol) => {
                write!(
                    f,
                    "chord '{symbol}': the bass after / must be a note A-G with an optional # or b"
                )
            }
            ChordError::EmptyBar(bar) => write!(f, "bar {bar} of the progression has no chord"),
        }
    }
}

impl std::error::Error for ChordError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    fn progression(text: &str) -> ChordProgression {
        ChordProgression::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    #[test]
    fn every_quality_round_trips_with_every_root_and_bass() {
        for quality in ChordQuality::ALL {
            for root in 0..12 {
                for bass in [None, Some(0), Some(6), Some(11)] {
                    let c = Chord { root, quality, bass };
                    let text = c.to_string();
                    assert_eq!(Chord::parse(&text), Ok(c), "{text}");
                }
            }
        }
    }

    #[test]
    fn display_writes_the_canonical_symbol() {
        assert_eq!(chord("C").to_string(), "C");
        assert_eq!(chord("Am7").to_string(), "Am7");
        assert_eq!(chord("F#m7b5").to_string(), "F#m7b5");
        assert_eq!(chord("G7/B").to_string(), "G7/B");
        assert_eq!(chord("Bb").to_string(), "A#");
        assert_eq!(chord("Db").to_string(), "C#");
    }

    #[test]
    fn roots_with_accidentals_parse_to_pitch_classes() {
        assert_eq!(chord("C").root, 0);
        assert_eq!(chord("F#").root, 6);
        assert_eq!(chord("Bb").root, 10);
        assert_eq!(chord("Cb").root, 11);
        assert_eq!(chord("E#").root, 5);
    }

    #[test]
    fn the_seventh_qualities_round_trip_their_symbol() {
        for symbol in
            ["7b9", "7#9", "7#5", "7b5", "11", "13", "m7b5", "mmaj7", "dim7", "7sus4", "+"]
        {
            assert_eq!(chord(&format!("G{symbol}")).to_string(), format!("G{symbol}"));
        }
    }

    #[test]
    fn half_diminished_accepts_its_other_symbols() {
        assert_eq!(chord("Bø"), chord("Bm7b5"));
        assert_eq!(chord("Bø7"), chord("Bm7b5"));
        assert_eq!(chord("Bh7"), chord("Bm7b5"));
    }

    #[test]
    fn spellings_of_chord_joystick_parse_to_the_same_chords() {
        // Its names for the qualities we write differently: the same notes.
        let pairs = [
            ("Caug", "C+"),
            ("Caug7", "C7#5"),
            ("Cm(maj7)", "Cmmaj7"),
            ("C7(b9)", "C7b9"),
            ("C7(#9)", "C7#9"),
            ("C7(#5)", "C7#5"),
            ("C7(b5)", "C7b5"),
        ];
        for (theirs, ours) in pairs {
            assert_eq!(chord(theirs), chord(ours), "{theirs}");
            assert_eq!(chord(theirs).pitch_classes(), chord(ours).pitch_classes(), "{theirs}");
        }
    }

    #[test]
    fn unknown_quality_error_names_the_symbol() {
        let err = Chord::parse("Cxyz").unwrap_err();
        assert_eq!(err, ChordError::UnknownQuality("Cxyz".into()));
        assert!(err.to_string().contains("Cxyz"), "{err}");
        assert!(Chord::parse("C/Q").is_err());
        assert_eq!(Chord::parse("C/Q").unwrap_err(), ChordError::InvalidBass("C/Q".into()));
    }

    #[test]
    fn invalid_roots_and_empty_chords_are_errors() {
        assert_eq!(Chord::parse(""), Err(ChordError::Empty));
        assert_eq!(Chord::parse("  "), Err(ChordError::Empty));
        assert!(matches!(Chord::parse("H"), Err(ChordError::InvalidRoot(_))));
        assert!(matches!(Chord::parse("c"), Err(ChordError::InvalidRoot(_))));
        assert!(matches!(Chord::parse("/G"), Err(ChordError::InvalidRoot(_))));
        assert!(matches!(Chord::parse("øm"), Err(ChordError::InvalidRoot(_))));
    }

    #[test]
    fn slash_chords_carry_their_bass() {
        assert_eq!(chord("C/G").bass, Some(7));
        assert_eq!(chord("C").bass, None);
        assert_eq!(chord("G7/B").bass, Some(11));
    }

    #[test]
    fn pitch_classes_of_a_major_chord() {
        assert_eq!(chord("C").pitch_classes(), vec![0, 4, 7]);
    }

    #[test]
    fn pitch_classes_of_a_minor_seventh() {
        assert_eq!(chord("Am7").pitch_classes(), vec![9, 0, 4, 7]);
    }

    #[test]
    fn pitch_classes_of_a_half_diminished_chord() {
        assert_eq!(chord("F#m7b5").pitch_classes(), vec![6, 9, 0, 4]);
    }

    #[test]
    fn a_slash_chord_keeps_its_bass_in_the_chord() {
        assert_eq!(chord("G7/B").pitch_classes(), vec![7, 11, 2, 5]);
    }

    #[test]
    fn a_bass_outside_the_chord_is_added_in_order() {
        assert_eq!(chord("C/D").pitch_classes(), vec![0, 2, 4, 7]);
    }

    #[test]
    fn sounding_qualities_use_their_seventh_chord() {
        assert_eq!(chord("G7b9").pitch_classes(), chord("G7").pitch_classes());
        assert_eq!(chord("G13").pitch_classes(), chord("G7").pitch_classes());
    }

    #[test]
    fn ninth_chord_orders_the_ninth_after_the_root() {
        assert_eq!(chord("C9").pitch_classes(), vec![0, 2, 4, 7, 10]);
    }

    #[test]
    fn progression_splits_bars_and_chords() {
        let p = progression("Am|F|C|G");
        assert_eq!(p.len(), 4);
        assert_eq!(
            p.bars(),
            &[vec![chord("Am")], vec![chord("F")], vec![chord("C")], vec![chord("G")]]
        );
        let p = progression("Am F|C");
        assert_eq!(p.bars(), &[vec![chord("Am"), chord("F")], vec![chord("C")]]);
    }

    #[test]
    fn progression_takes_a_leading_and_trailing_bar_line() {
        assert_eq!(progression("| Am | F |"), progression("Am|F"));
        assert_eq!(progression("|Am|F|"), progression("Am|F"));
    }

    #[test]
    fn empty_progressions_and_empty_bars_are_errors() {
        assert_eq!(ChordProgression::parse(""), Err(ChordError::Empty));
        assert_eq!(ChordProgression::parse("  "), Err(ChordError::Empty));
        assert_eq!(ChordProgression::parse("|"), Err(ChordError::Empty));
        assert_eq!(ChordProgression::parse("Am||F"), Err(ChordError::EmptyBar(2)));
    }

    #[test]
    fn a_bad_chord_in_a_progression_is_reported() {
        assert_eq!(
            ChordProgression::parse("Am|Fxx|C"),
            Err(ChordError::UnknownQuality("Fxx".into()))
        );
    }

    #[test]
    fn chords_at_loops_over_the_bars() {
        let p = progression("Am|F C");
        assert_eq!(p.chords_at(0), &[chord("Am")]);
        assert_eq!(p.chords_at(1), &[chord("F"), chord("C")]);
        assert_eq!(p.chords_at(2), p.chords_at(0));
        assert_eq!(p.chords_at(5), p.chords_at(1));
    }

    #[test]
    fn progression_display_round_trips() {
        for text in ["Am|F|C|G", "Am F|C|G7/B", "C"] {
            let p = progression(text);
            assert_eq!(ChordProgression::parse(&p.to_string()), Ok(p), "{text}");
        }
    }
}
