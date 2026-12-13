//! Chord symbols along the bars: where each chord of a bar starts.
//!
//! A bar's chords split it evenly (chord k of n starts at k/n of the bar's
//! ticks), and the progression loops over the bars, so a bar takes its chords
//! from its index whatever the score's length. The staff draws each symbol
//! at the x of its tick (see [`crate::tick_map::TickMap`]).

use crate::tick_map::TickMap;
use grooph_measure::chord::ChordProgression;

/// A chord of a bar: its symbol, and the tick it starts on, counted from
/// the bar's start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChordSlot {
    pub tick: u32,
    pub symbol: String,
}

/// The chords of bar `bar_index` of `progression`, in a bar of `bar_ticks`
/// ticks: chord k of n starts at `k * bar_ticks / n`, rounded down. The index
/// wraps around the progression's bars, negative ones included.
pub fn chord_slots(
    progression: &ChordProgression,
    bar_index: isize,
    bar_ticks: u32,
) -> Vec<ChordSlot> {
    if progression.is_empty() {
        return Vec::new();
    }
    let index = bar_index.rem_euclid(progression.len() as isize) as usize;
    let chords = progression.chords_at(index);
    let n = chords.len() as u64;
    chords
        .iter()
        .enumerate()
        .map(|(k, chord)| ChordSlot {
            tick: (k as u64 * u64::from(bar_ticks) / n) as u32,
            symbol: chord.to_string(),
        })
        .collect()
}

/// A chord symbol placed in its bar: the x of its tick, and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedChord {
    /// The x of the tick the chord starts on, from the bar's [`TickMap`].
    pub x: f32,
    pub symbol: String,
    /// The size of the letters, in px: the chord text's size, shrunk by
    /// [`fit_chords`] where the bar is crowded.
    pub size: f32,
}

impl PlacedChord {
    pub(crate) fn translate(&mut self, dx: f32) {
        self.x += dx;
    }
}

/// The smallest share of the chord text's size that [`fit_chords`] shrinks
/// a crowded bar's chords to. Below it the symbols may overlap.
pub const MIN_CHORD_SCALE: f32 = 0.5;

/// The width of a chord symbol per character, in em of its size. An estimate
/// (the layout has no font metrics): the `m`, the digits and the sharps of
/// the usual symbols average about 0.7 em.
const CHAR_WIDTH_EM: f32 = 0.7;
/// The room kept between a chord and the next, in em of its size.
const CHORD_GAP_EM: f32 = 0.5;

/// The `slots` of a bar placed at their ticks in the bar's `ticks` map, at
/// the chord text's `size` (see [`fit_chords`]).
pub fn place_chords(slots: &[ChordSlot], ticks: &TickMap, size: f32) -> Vec<PlacedChord> {
    slots
        .iter()
        .map(|slot| PlacedChord {
            x: ticks.x_at_tick(f64::from(slot.tick)),
            symbol: slot.symbol.clone(),
            size,
        })
        .collect()
}

/// Shrinks the chords of one bar, whose last chord ends at `bar_end`, so that
/// each symbol fits before the next one starts. `base` is the chord text's
/// size; a bar with room keeps it, a crowded bar shrinks down to
/// [`MIN_CHORD_SCALE`] of it and no further.
pub fn fit_chords(chords: &mut [PlacedChord], bar_end: f32, base: f32) {
    let scale = chord_scale(chords, bar_end, base);
    chords.iter_mut().for_each(|c| c.size = base * scale);
}

/// The share of `base` the chords of a bar can be drawn at, from the room
/// each has before the next chord (or `bar_end`), clamped to
/// [`MIN_CHORD_SCALE`]..=1.
fn chord_scale(chords: &[PlacedChord], bar_end: f32, base: f32) -> f32 {
    let scale = chords
        .iter()
        .enumerate()
        .map(|(k, chord)| {
            let end = chords.get(k + 1).map_or(bar_end, |next| next.x);
            let need = (chord.symbol.chars().count() as f32 * CHAR_WIDTH_EM + CHORD_GAP_EM) * base;
            if need <= 0.0 { 1.0 } else { (end - chord.x) / need }
        })
        .fold(1.0f32, f32::min);
    scale.clamp(MIN_CHORD_SCALE, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(text: &str, bar_index: isize, bar_ticks: u32) -> Vec<(u32, String)> {
        let progression = ChordProgression::parse(text).unwrap();
        chord_slots(&progression, bar_index, bar_ticks)
            .into_iter()
            .map(|slot| (slot.tick, slot.symbol))
            .collect()
    }

    #[test]
    fn a_bar_index_past_the_progression_wraps_to_its_start() {
        // Four bars of two chords: bar 4 is bar 0 again, bar 5 is bar 1.
        let text = "Am|F|C|G";
        assert_eq!(slots(text, 0, 1920), vec![(0, "Am".to_owned())]);
        assert_eq!(slots(text, 4, 1920), vec![(0, "Am".to_owned())]);
        assert_eq!(slots(text, 5, 1920), vec![(0, "F".to_owned())]);
        assert_eq!(slots(text, 11, 1920), slots(text, 3, 1920));
    }

    #[test]
    fn the_chords_of_a_bar_split_it_evenly() {
        assert_eq!(slots("Am F", 0, 1920), vec![(0, "Am".to_owned()), (960, "F".to_owned())]);
        assert_eq!(
            slots("Am F C", 0, 1920),
            vec![(0, "Am".to_owned()), (640, "F".to_owned()), (1280, "C".to_owned())]
        );
    }

    #[test]
    fn an_uneven_split_rounds_down() {
        assert_eq!(
            slots("C Dm Em", 0, 1000),
            vec![(0, "C".to_owned()), (333, "Dm".to_owned()), (666, "Em".to_owned())]
        );
    }

    #[test]
    fn a_bar_of_one_chord_starts_on_its_first_tick() {
        assert_eq!(slots("G7/B", 0, 480), vec![(0, "G7/B".to_owned())]);
    }

    #[test]
    fn a_negative_bar_index_wraps_from_the_end() {
        // Bar -1 is the progression's last bar, bar -4 its first.
        let text = "Am|F|C|G";
        assert_eq!(slots(text, -1, 1920), slots(text, 3, 1920));
        assert_eq!(slots(text, -4, 1920), slots(text, 0, 1920));
    }

    /// The chords of `text` in a bar of 400 ticks, `px_per_tick` px to a
    /// tick, fitted to a bar ending at `bar_end` px.
    fn fitted(text: &str, px_per_tick: f32, bar_end: f32, base: f32) -> Vec<PlacedChord> {
        let progression = ChordProgression::parse(text).unwrap();
        let ticks = chord_slots(&progression, 0, 400);
        let mut placed: Vec<PlacedChord> = ticks
            .iter()
            .map(|slot| PlacedChord {
                x: slot.tick as f32 * px_per_tick,
                symbol: slot.symbol.clone(),
                size: base,
            })
            .collect();
        fit_chords(&mut placed, bar_end, base);
        placed
    }

    #[test]
    fn chords_with_room_keep_the_chord_text_size() {
        let placed = fitted("C G", 1.0, 400.0, 10.0);
        assert!(placed.iter().all(|c| (c.size - 10.0).abs() < 1e-4), "{placed:?}");
    }

    #[test]
    fn a_crowded_bar_shrinks_its_chords_to_fit_before_the_next() {
        // Two chords of 9 characters starting 2 px apart in a 10 px text:
        // each needs (9 * 0.7 + 0.5) * 10 = 68 px, the first has 2 px until
        // the second, so the bar shrinks to the minimum.
        let placed = fitted("C#m7b5/G# C#m7b5/G#", 0.01, 4.0, 10.0);
        let want = 10.0 * MIN_CHORD_SCALE;
        assert!(placed.iter().all(|c| (c.size - want).abs() < 1e-4), "{placed:?}");
    }

    #[test]
    fn the_chords_shrink_to_the_room_they_have_above_the_minimum() {
        // Chord 1 starts at x 0 and has 8 px before chord 2; a 1-char symbol
        // needs (0.7 + 0.5) * 10 = 12 px at full size: scale 8 / 12. The
        // bar's chords share the scale: the second one shrinks too.
        let mut placed = vec![
            PlacedChord { x: 0.0, symbol: "C".to_owned(), size: 10.0 },
            PlacedChord { x: 8.0, symbol: "D".to_owned(), size: 10.0 },
        ];
        fit_chords(&mut placed, 40.0, 10.0);
        let want = 10.0 * 8.0 / 12.0;
        assert!((placed[0].size - want).abs() < 1e-3, "{placed:?}");
        assert!((placed[1].size - want).abs() < 1e-3, "{placed:?}");
    }

    #[test]
    fn the_chords_of_a_bar_all_take_one_size() {
        let placed = fitted("C#m7b5/G# C#m7b5/G# C#m7b5/G# C#m7b5/G#", 0.0025, 4.0, 10.0);
        let first = placed[0].size;
        assert!(placed.iter().all(|c| c.size == first), "{placed:?}");
    }
}
