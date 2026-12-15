//! Strum patterns: the strokes a strummed chord plays bar by bar, down or up,
//! some accented.
//!
//! A pattern is one bar in grooph's rhythm notation: each note is a stroke,
//! `r:` a rest (no stroke), `>` an accent, and `@D` or `@U` the direction
//! (down when absent). The `@` suffix does not clash with the notation's
//! stickings (`@R`, `@L`, `@RL`), which a strum pattern does not take.
//!
//! ```text
//! q@D e@D e@U r:e e@U e@D e@U      the folk pattern: down, down-up, ...
//! >q@D e@U e@D e@U                 an accent on the first stroke
//! ```
//!
//! A stroke is an offset from the bar's start in [`DEFAULT_GRID`] ticks. The
//! offsets are multiples of the thirty-second note, and so are the durations
//! a pattern is written with (straight notes and rests, no tuplets), so a
//! pattern always has a text form.

use crate::duration::{Duration, e, h, q, s, th, w};
use crate::grid::DEFAULT_GRID;
use crate::notation::duration_of_code;
use std::fmt::{self, Display, Formatter};

/// The direction of a stroke: `Down` (`@D`) or `Up` (`@U`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StrokeDirection {
    Down,
    Up,
}

/// One stroke: its offset from the bar's start in [`DEFAULT_GRID`] ticks,
/// its direction and whether it is accented (`>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub offset_ticks: u32,
    pub direction: StrokeDirection,
    pub accent: bool,
}

/// The strokes of one bar, restarted at every measure. `strokes` are in
/// order, each inside the bar, and there is at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StrumPattern {
    strokes: Vec<Stroke>,
    bar_ticks: u32,
}

/// Why a strum pattern did not build or parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrumError {
    /// No stroke: a pattern that plays nothing is written as [`ChordStyle::Block`].
    NoStrokes,
    /// The bar has no length.
    EmptyBar,
    /// A stroke starts at or after the end of the bar.
    StrokeOutsideBar { offset_ticks: u32 },
    /// Strokes are not in order, or two start at the same tick.
    StrokesOutOfOrder,
    /// A stroke or the bar length is not a multiple of a thirty-second note.
    OffGrid { ticks: u32 },
    /// A token that is not a note, rest, accent or direction in the notation.
    InvalidToken { token: String },
}

impl Display for StrumError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            StrumError::NoStrokes => {
                write!(f, "no stroke: a strum pattern has a note, such as q@D")
            }
            StrumError::EmptyBar => write!(f, "the bar has no length"),
            StrumError::StrokeOutsideBar { offset_ticks } => {
                write!(f, "a stroke at tick {offset_ticks} is past the end of the bar")
            }
            StrumError::StrokesOutOfOrder => {
                write!(f, "the strokes must follow each other, each at its own time")
            }
            StrumError::OffGrid { ticks } => {
                write!(f, "{ticks} ticks are not a whole number of thirty-second notes")
            }
            StrumError::InvalidToken { token } => write!(
                f,
                "'{token}' is not a note (q, e, s, h, w), a rest (r:), an accent (>) or a direction (@D, @U)"
            ),
        }
    }
}

impl std::error::Error for StrumError {}

/// How a chord sounds when it starts. `Block` plays all its tones at once and
/// holds them, as before; `Strum` plays the pattern's strokes, each stroke
/// sounding the chord active at its tick. `spread_ms` is the time between
/// the first and last tone of a stroke (0 for all at once).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ChordStyle {
    #[default]
    Block,
    Strum {
        pattern: StrumPattern,
        spread_ms: u16,
    },
}

/// The shortest duration a pattern is written with: a thirty-second note.
fn unit_ticks() -> u32 {
    DEFAULT_GRID.ticks_of(&th()).expect("the thirty-second is on the grid")
}

/// Durations a pattern is written with, longest first.
fn durations() -> [(Duration, u32); 6] {
    [w(), h(), q(), e(), s(), th()].map(|d| {
        let ticks = DEFAULT_GRID.ticks_of(&d).expect("straight notes are on the grid");
        (d, ticks)
    })
}

/// The longest straight duration that fits in `ticks`, with its ticks.
fn longest_within(ticks: u32) -> (Duration, u32) {
    durations()
        .into_iter()
        .find(|&(_, t)| t <= ticks)
        .expect("a multiple of a thirty-second fits a thirty-second")
}

impl StrumPattern {
    /// A pattern of `strokes` in a bar of `bar_ticks`. The strokes must be
    /// in order, inside the bar, and on the thirty-second grid.
    pub fn new(bar_ticks: u32, strokes: Vec<Stroke>) -> Result<Self, StrumError> {
        let unit = unit_ticks();
        if bar_ticks == 0 {
            return Err(StrumError::EmptyBar);
        }
        if !bar_ticks.is_multiple_of(unit) {
            return Err(StrumError::OffGrid { ticks: bar_ticks });
        }
        if strokes.is_empty() {
            return Err(StrumError::NoStrokes);
        }
        let mut previous: Option<u32> = None;
        for stroke in &strokes {
            let offset = stroke.offset_ticks;
            if offset >= bar_ticks {
                return Err(StrumError::StrokeOutsideBar { offset_ticks: offset });
            }
            if !offset.is_multiple_of(unit) {
                return Err(StrumError::OffGrid { ticks: offset });
            }
            if previous.is_some_and(|p| offset <= p) {
                return Err(StrumError::StrokesOutOfOrder);
            }
            previous = Some(offset);
        }
        Ok(StrumPattern { strokes, bar_ticks })
    }

    /// The strokes, in order.
    pub fn strokes(&self) -> &[Stroke] {
        &self.strokes
    }

    /// The bar's length in [`DEFAULT_GRID`] ticks.
    pub fn bar_ticks(&self) -> u32 {
        self.bar_ticks
    }

    /// Parse one bar in the rhythm notation: `q@D e@D e@U r:e e@U e@D e@U`.
    /// The durations add up to the bar's length; a note is a stroke, `r:` a
    /// rest, `>` an accent, `@D` (the default) or `@U` the direction.
    pub fn parse(text: &str) -> Result<Self, StrumError> {
        let mut strokes = Vec::new();
        let mut offset = 0u32;
        let tokens: Vec<&str> = text.split_whitespace().collect();
        if tokens.is_empty() {
            return Err(StrumError::NoStrokes);
        }
        for token in tokens {
            let invalid = || StrumError::InvalidToken { token: token.to_string() };
            let (accent, rest_of) = match token.strip_prefix('>') {
                Some(rest) => (true, rest),
                None => (false, token),
            };
            let (is_rest, rest_of) = match rest_of.strip_prefix("r:") {
                Some(rest) => (true, rest),
                None => (false, rest_of),
            };
            let (code, direction) = match rest_of.split_once('@') {
                Some((code, "D")) => (code, Some(StrokeDirection::Down)),
                Some((code, "U")) => (code, Some(StrokeDirection::Up)),
                Some(_) => return Err(invalid()),
                None => (rest_of, None),
            };
            if is_rest && (accent || direction.is_some()) {
                return Err(invalid());
            }
            let duration = duration_of_code(code).ok_or_else(invalid)?;
            let ticks = durations()
                .into_iter()
                .find(|(d, _)| *d == duration)
                .map(|(_, t)| t)
                .ok_or_else(invalid)?;
            if !is_rest {
                strokes.push(Stroke {
                    offset_ticks: offset,
                    direction: direction.unwrap_or(StrokeDirection::Down),
                    accent,
                });
            }
            offset += ticks;
        }
        StrumPattern::new(offset, strokes)
    }
}

/// Writes the pattern in the notation, each stroke with the longest note that
/// fits before the next stroke (or the bar's end), and the gaps as rests. So
/// the text is canonical: parsing it gives back the same strokes.
impl Display for StrumPattern {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        let mut position = 0u32;
        for (index, stroke) in self.strokes.iter().enumerate() {
            let mut gap = stroke.offset_ticks - position;
            while gap > 0 {
                let (duration, ticks) = longest_within(gap);
                parts.push(format!("r:{}", code(duration)));
                gap -= ticks;
            }
            let next = self.strokes.get(index + 1).map_or(self.bar_ticks, |s| s.offset_ticks);
            let (duration, ticks) = longest_within(next - stroke.offset_ticks);
            let accent = if stroke.accent { ">" } else { "" };
            let direction = match stroke.direction {
                StrokeDirection::Down => "D",
                StrokeDirection::Up => "U",
            };
            parts.push(format!("{accent}{}@{direction}", code(duration)));
            position = stroke.offset_ticks + ticks;
        }
        let mut gap = self.bar_ticks - position;
        while gap > 0 {
            let (duration, ticks) = longest_within(gap);
            parts.push(format!("r:{}", code(duration)));
            gap -= ticks;
        }
        f.write_str(&parts.join(" "))
    }
}

/// The notation code of a straight duration.
fn code(duration: Duration) -> &'static str {
    if duration == w() {
        "w"
    } else if duration == h() {
        "h"
    } else if duration == q() {
        "q"
    } else if duration == e() {
        "e"
    } else if duration == s() {
        "s"
    } else {
        "th"
    }
}

#[cfg(test)]
mod tests {
    use super::StrokeDirection::{Down, Up};
    use super::*;

    /// A quarter note in ticks, for readable offsets.
    fn beat() -> u32 {
        DEFAULT_GRID.ticks_of(&q()).unwrap()
    }

    fn stroke(beats: f64, direction: StrokeDirection, accent: bool) -> Stroke {
        Stroke { offset_ticks: (beats * f64::from(beat())) as u32, direction, accent }
    }

    const FOLK: &str = "q@D e@D e@U r:e e@U e@D e@U";

    #[test]
    fn the_folk_pattern_has_its_six_strokes_at_their_offsets() {
        let p = StrumPattern::parse(FOLK).unwrap();
        assert_eq!(p.bar_ticks(), 4 * beat());
        assert_eq!(
            p.strokes(),
            &[
                stroke(0.0, Down, false),
                stroke(1.0, Down, false),
                stroke(1.5, Up, false),
                stroke(2.5, Up, false),
                stroke(3.0, Down, false),
                stroke(3.5, Up, false),
            ]
        );
    }

    #[test]
    fn directions_default_to_down_and_accents_are_marked() {
        let p = StrumPattern::parse(">q e@U e e@U").unwrap();
        assert_eq!(p.strokes()[0], stroke(0.0, Down, true));
        assert_eq!(p.strokes()[1], stroke(1.0, Up, false));
        assert_eq!(p.strokes()[2], stroke(1.5, Down, false));
        assert_eq!(p.strokes()[3], stroke(2.0, Up, false));
        // A quarter and three eighths: two and a half beats.
        assert_eq!(p.bar_ticks(), beat() * 5 / 2);
    }

    #[test]
    fn rests_are_not_strokes_but_take_their_time() {
        let p = StrumPattern::parse("r:q q@U r:h").unwrap();
        assert_eq!(p.strokes(), &[stroke(1.0, Up, false)]);
        assert_eq!(p.bar_ticks(), 4 * beat());
    }

    #[test]
    fn display_round_trips_the_model() {
        for text in [FOLK, "q@D e@U e@D e@U", ">q@D r:h q@U", "w@D", "r:q e@U q@D r:e s@U s@D"] {
            let p = StrumPattern::parse(text).unwrap();
            assert_eq!(StrumPattern::parse(&p.to_string()), Ok(p.clone()), "{text}");
        }
    }

    #[test]
    fn display_is_canonical() {
        let p = StrumPattern::parse(FOLK).unwrap();
        let text = p.to_string();
        assert_eq!(StrumPattern::parse(&text).unwrap().to_string(), text);
        // Strokes end where the next begins, so the first is a quarter here.
        assert!(text.starts_with("q@D "), "{text}");
    }

    #[test]
    fn the_rhythm_notation_stickings_are_not_strum_directions() {
        for text in ["q@R", "q@L", "q@RL", "q@X", "r:q@D", "r:>q", ">r:q"] {
            assert!(
                matches!(StrumPattern::parse(text), Err(StrumError::InvalidToken { .. })),
                "{text}"
            );
        }
    }

    #[test]
    fn tuplets_and_unknown_durations_are_rejected() {
        for text in ["t8@D t8@U t8@D", "q.@D", "qt8@D", "x@D", "q@", ""] {
            assert!(StrumPattern::parse(text).is_err(), "{text:?}");
        }
        assert_eq!(StrumPattern::parse(""), Err(StrumError::NoStrokes));
        assert_eq!(StrumPattern::parse("r:q r:q"), Err(StrumError::NoStrokes));
    }

    #[test]
    fn new_checks_order_bounds_and_grid() {
        let bar = 4 * beat();
        let s0 = stroke(0.0, Down, false);
        let s1 = stroke(1.0, Up, false);
        assert_eq!(StrumPattern::new(bar, vec![]), Err(StrumError::NoStrokes));
        assert_eq!(StrumPattern::new(0, vec![s0]), Err(StrumError::EmptyBar));
        assert_eq!(StrumPattern::new(bar, vec![s1, s0]), Err(StrumError::StrokesOutOfOrder));
        assert_eq!(StrumPattern::new(bar, vec![s0, s0]), Err(StrumError::StrokesOutOfOrder));
        assert_eq!(
            StrumPattern::new(bar, vec![stroke(4.0, Down, false)]),
            Err(StrumError::StrokeOutsideBar { offset_ticks: bar })
        );
        let off = Stroke { offset_ticks: 1, direction: Down, accent: false };
        assert!(matches!(StrumPattern::new(bar, vec![off]), Err(StrumError::OffGrid { .. })));
        assert!(StrumPattern::new(bar, vec![s0, s1]).is_ok());
    }

    #[test]
    fn a_hand_made_pattern_displays_and_parses_back() {
        let bar = 4 * beat();
        let p = StrumPattern::new(
            bar,
            vec![
                Stroke { offset_ticks: 0, direction: Down, accent: true },
                stroke(0.5, Up, false),
                stroke(2.25, Down, false),
            ],
        )
        .unwrap();
        assert_eq!(StrumPattern::parse(&p.to_string()), Ok(p));
    }

    /// Y's checks of `new`, on thirty-second-grid ticks: a bar, strokes
    /// inside it in increasing order.
    #[test]
    fn a_pattern_keeps_its_strokes_and_bar() {
        let beat = beat();
        let s = |offset_ticks| Stroke { offset_ticks, direction: Down, accent: false };
        let p = StrumPattern::new(4 * beat, vec![s(0), s(beat / 2)]).unwrap();
        assert_eq!(p.bar_ticks(), 4 * beat);
        assert_eq!(p.strokes(), &[s(0), s(beat / 2)]);
    }

    #[test]
    fn invalid_patterns_are_refused() {
        let beat = beat();
        let s = |offset_ticks| Stroke { offset_ticks, direction: Down, accent: false };
        let bar = 4 * beat;
        assert_eq!(StrumPattern::new(0, vec![s(0)]), Err(StrumError::EmptyBar));
        assert_eq!(StrumPattern::new(bar, vec![]), Err(StrumError::NoStrokes));
        assert_eq!(
            StrumPattern::new(bar, vec![s(bar)]),
            Err(StrumError::StrokeOutsideBar { offset_ticks: bar })
        );
        assert_eq!(
            StrumPattern::new(bar, vec![s(beat), s(beat)]),
            Err(StrumError::StrokesOutOfOrder)
        );
        assert_eq!(StrumPattern::new(bar, vec![s(beat), s(0)]), Err(StrumError::StrokesOutOfOrder));
    }

    #[test]
    fn chord_style_defaults_to_block() {
        assert_eq!(ChordStyle::default(), ChordStyle::Block);
    }
}
