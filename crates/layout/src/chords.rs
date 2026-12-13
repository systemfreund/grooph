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
/// ticks: chord k of n starts at `k * bar_ticks / n`, rounded down.
pub fn chord_slots(
    progression: &ChordProgression,
    bar_index: usize,
    bar_ticks: u32,
) -> Vec<ChordSlot> {
    if progression.is_empty() {
        return Vec::new();
    }
    let chords = progression.chords_at(bar_index);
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

/// A chord symbol placed in its bar: the x of its tick.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacedChord {
    /// The x of the tick the chord starts on, from the bar's [`TickMap`].
    pub x: f32,
    pub symbol: String,
}

impl PlacedChord {
    pub(crate) fn translate(&mut self, dx: f32) {
        self.x += dx;
    }
}

/// The `slots` of a bar placed at their ticks in the bar's `ticks` map.
pub fn place_chords(slots: &[ChordSlot], ticks: &TickMap) -> Vec<PlacedChord> {
    slots
        .iter()
        .map(|slot| PlacedChord {
            x: ticks.x_at_tick(f64::from(slot.tick)),
            symbol: slot.symbol.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(text: &str, bar_index: usize, bar_ticks: u32) -> Vec<(u32, String)> {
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
}
