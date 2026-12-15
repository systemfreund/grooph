//! Rhythmic strumming: a pattern of strokes that sounds each bar's chords
//! as separate strokes instead of one block.

use std::fmt;

/// Which way a stroke runs over the chord's notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeDirection {
    /// Low to high.
    Down,
    /// High to low.
    Up,
}

/// One stroke of a [`StrumPattern`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    /// Where the stroke starts, in ticks from the start of the bar
    /// (see [`crate::grid::DEFAULT_GRID`]).
    pub offset_ticks: u32,
    pub direction: StrokeDirection,
    /// Sounds louder than the other strokes.
    pub accent: bool,
}

/// The strokes of one bar, restarted at every measure's start. A rest is a
/// gap between strokes, not a stroke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrumPattern {
    strokes: Vec<Stroke>,
    bar_ticks: u32,
}

/// Why a strum pattern is not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrumError {
    /// The pattern has no bar length.
    ZeroBarTicks,
    /// The pattern has no strokes.
    NoStrokes,
    /// A stroke starts at or after the end of the pattern's bar; names the offset.
    OffsetPastBar(u32),
    /// Strokes do not start in increasing order; names the offset that is not after the one before.
    NotIncreasing(u32),
}

impl fmt::Display for StrumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StrumError::ZeroBarTicks => write!(f, "the strum pattern has no bar length"),
            StrumError::NoStrokes => write!(f, "the strum pattern has no strokes"),
            StrumError::OffsetPastBar(o) => {
                write!(f, "the stroke at tick {o} is past the end of the pattern's bar")
            }
            StrumError::NotIncreasing(o) => {
                write!(f, "the stroke at tick {o} does not come after the stroke before it")
            }
        }
    }
}

impl std::error::Error for StrumError {}

impl StrumPattern {
    /// A pattern of `strokes` in a bar of `bar_ticks`. The strokes start in
    /// increasing order, inside the bar.
    pub fn new(bar_ticks: u32, strokes: Vec<Stroke>) -> Result<Self, StrumError> {
        if bar_ticks == 0 {
            return Err(StrumError::ZeroBarTicks);
        }
        if strokes.is_empty() {
            return Err(StrumError::NoStrokes);
        }
        let mut previous = None;
        for stroke in &strokes {
            let o = stroke.offset_ticks;
            if o >= bar_ticks {
                return Err(StrumError::OffsetPastBar(o));
            }
            if previous.is_some_and(|p| o <= p) {
                return Err(StrumError::NotIncreasing(o));
            }
            previous = Some(o);
        }
        Ok(Self { strokes, bar_ticks })
    }

    /// The strokes, in the order they start.
    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes
    }

    /// The length of the pattern's bar, in ticks.
    pub fn bar_ticks(&self) -> u32 {
        self.bar_ticks
    }
}

/// How the chords of a score sound.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ChordStyle {
    /// Every note of a chord at the chord's start.
    #[default]
    Block,
    /// The chord's notes stroke by stroke, following `pattern`; successive
    /// notes of a stroke start `spread_ms` apart.
    Strum { pattern: StrumPattern, spread_ms: u16 },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(offset_ticks: u32) -> Stroke {
        Stroke { offset_ticks, direction: StrokeDirection::Down, accent: false }
    }

    #[test]
    fn a_pattern_keeps_its_strokes_and_bar() {
        let p = StrumPattern::new(96, vec![stroke(0), stroke(24)]).unwrap();
        assert_eq!(p.bar_ticks(), 96);
        assert_eq!(p.strokes(), &[stroke(0), stroke(24)]);
    }

    #[test]
    fn invalid_patterns_are_refused() {
        assert_eq!(StrumPattern::new(0, vec![stroke(0)]), Err(StrumError::ZeroBarTicks));
        assert_eq!(StrumPattern::new(96, vec![]), Err(StrumError::NoStrokes));
        assert_eq!(StrumPattern::new(96, vec![stroke(96)]), Err(StrumError::OffsetPastBar(96)));
        assert_eq!(
            StrumPattern::new(96, vec![stroke(24), stroke(24)]),
            Err(StrumError::NotIncreasing(24))
        );
        assert_eq!(
            StrumPattern::new(96, vec![stroke(24), stroke(0)]),
            Err(StrumError::NotIncreasing(0))
        );
    }

    #[test]
    fn the_default_style_is_block() {
        assert_eq!(ChordStyle::default(), ChordStyle::Block);
    }
}
