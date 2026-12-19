//! Bidirectional tempo backbone for a [`Score`].
//!
//! Translates between global position (seconds, global ticks) and local
//! position (`measure_idx`, local ticks). BPM always counts quarter notes,
//! whatever the time signature's beat unit, so a note value lasts equally
//! long in every measure (an eighth in 7/8 as long as one in 4/4).
//!
//! Forward direction (audio, schedule): given a measure index and local tick,
//! compute the global tick or seconds. Used to build the audio schedule and
//! advance the audio cursor through the entire score.
//!
//! Backward direction (midi, ui mapping): given a global tick (e.g. from the
//! audio thread), recover `(measure_idx, local_tick)` so a UI cursor or an
//! incoming MIDI event can be attributed to the correct measure.

use crate::grid::DEFAULT_GRID;
use crate::swing::Swing;
use crate::{BarRange, Score};

/// Slowest tempo the app offers, in BPM.
pub const MIN_BPM: u32 = 20;
/// Fastest tempo the app offers, in BPM.
pub const MAX_BPM: u32 = 300;
/// The tempo the app starts at, and a link or preset without one has.
pub const DEFAULT_BPM: u32 = 120;

#[derive(Debug, Clone, PartialEq)]
pub struct ScoreTiming {
    /// The tempo played before the first tempo change.
    bpm: u32,
    /// The score's first bar with a tempo change (#385).
    first_change: Option<usize>,
    /// The tempo each measure plays.
    measure_bpm: Vec<u32>,
    /// Cumulative global tick at which each measure starts. Length =
    /// `score.len() + 1`, with the last element equal to `total_loop_ticks`.
    measure_starts: Vec<u64>,
    /// Ticks per measure, per measure.
    measure_ticks: Vec<u32>,
    /// Ticks per beat, per measure (depends on TS beat_unit).
    ticks_per_beat: Vec<u32>,
    /// Cumulative global seconds at which each measure starts. Length =
    /// `score.len() + 1`, with the last element equal to `total_loop_seconds`.
    measure_seconds_starts: Vec<f64>,
    /// Seconds per tick, per measure.
    seconds_per_tick: Vec<f64>,
    /// The bars that loop (all of them unless [`Self::with_loop`] says
    /// otherwise); ticks and measure indices stay the score's.
    loop_bars: BarRange,
    /// Ticks and seconds of the loop.
    total_loop_ticks: u64,
    total_loop_seconds: f64,
    /// Swing feel applied to performed onsets. The tick axis itself stays
    /// straight: swing only moves where notes sound.
    swing: Swing,
}

impl Default for ScoreTiming {
    /// Empty timing: zero measures, zero total ticks. Used as a placeholder
    /// before the first `from_score` call (e.g. while Audio is being
    /// constructed).
    fn default() -> Self {
        Self {
            bpm: 0,
            first_change: None,
            measure_bpm: Vec::new(),
            measure_starts: vec![0],
            measure_ticks: Vec::new(),
            ticks_per_beat: Vec::new(),
            measure_seconds_starts: vec![0.0],
            seconds_per_tick: Vec::new(),
            loop_bars: BarRange::all(1),
            total_loop_ticks: 0,
            total_loop_seconds: 0.0,
            swing: Swing::default(),
        }
    }
}

impl ScoreTiming {
    /// The timing of `score`, its bars before the first tempo change at
    /// `bpm` (the start tempo, a ramp's tempo or a page's setting), the
    /// others at their written tempo.
    pub fn from_score(score: &Score, bpm: u32) -> Self {
        let n = score.len();
        let first_change = score.first_tempo_change();
        let mut measure_bpm: Vec<u32> = Vec::with_capacity(n);
        let mut measure_starts: Vec<u64> = Vec::with_capacity(n + 1);
        let mut measure_seconds_starts: Vec<f64> = Vec::with_capacity(n + 1);
        let mut measure_ticks: Vec<u32> = Vec::with_capacity(n);
        let mut ticks_per_beat: Vec<u32> = Vec::with_capacity(n);
        let mut seconds_per_tick: Vec<f64> = Vec::with_capacity(n);

        let ticks_per_quarter = DEFAULT_GRID.ticks_per_whole / 4;
        let mut tick_acc: u64 = 0;
        let mut sec_acc: f64 = 0.0;
        measure_starts.push(0);
        measure_seconds_starts.push(0.0);

        for (idx, m) in score.measures().iter().enumerate() {
            let bpm = match first_change {
                Some(first) if idx >= first => score.tempo_at(idx),
                _ => bpm,
            };
            measure_bpm.push(bpm);
            let ts = m.time_signature();
            let tpb = DEFAULT_GRID.ticks_per_beat(&ts);
            let tpm = DEFAULT_GRID.ticks_per_measure(&ts);
            // BPM counts quarters, not the beat unit: otherwise x/8 measures
            // would play at half and x/16 at a quarter of the speed.
            let tps = (bpm as f64 / 60.0) * ticks_per_quarter as f64;
            let spt = if tps > 0.0 { 1.0 / tps } else { 0.0 };

            measure_ticks.push(tpm);
            ticks_per_beat.push(tpb);
            seconds_per_tick.push(spt);

            tick_acc += tpm as u64;
            sec_acc += tpm as f64 * spt;
            measure_starts.push(tick_acc);
            measure_seconds_starts.push(sec_acc);
        }

        Self {
            bpm,
            first_change,
            measure_bpm,
            measure_starts,
            measure_ticks,
            ticks_per_beat,
            measure_seconds_starts,
            seconds_per_tick,
            loop_bars: BarRange::all(n),
            total_loop_ticks: tick_acc,
            total_loop_seconds: sec_acc,
            swing: Swing::default(),
        }
    }

    /// The timing with `bars` looping instead of the whole score (cut to
    /// the score; `None` loops the whole score). The loop's seconds count
    /// from its first bar's downbeat: [`Self::seconds_to_global_tick`] and
    /// [`Self::global_tick_to_seconds`] go round it, the ticks staying the
    /// score's.
    pub fn with_loop(mut self, bars: Option<BarRange>) -> Self {
        let n = self.measure_count();
        if n == 0 {
            return self;
        }
        let bars = bars.map_or(BarRange::all(n), |b| b.clamped(n));
        self.loop_bars = bars;
        let end = bars.last() + 1;
        self.total_loop_ticks = self.measure_starts[end] - self.measure_starts[bars.first()];
        self.total_loop_seconds =
            self.measure_seconds_starts[end] - self.measure_seconds_starts[bars.first()];
        self
    }

    /// The bars that loop.
    pub fn loop_bars(&self) -> BarRange {
        self.loop_bars
    }

    /// Global tick where the loop starts: its first bar's downbeat.
    pub fn loop_start_tick(&self) -> u64 {
        self.measure_starts[self.loop_bars.first().min(self.measure_count())]
    }

    /// Global tick where the loop ends (after its last bar).
    pub fn loop_end_tick(&self) -> u64 {
        self.loop_start_tick() + self.total_loop_ticks
    }

    /// `global_tick` moved by whole loops into `[loop_start_tick,
    /// loop_end_tick)`.
    pub fn wrap_tick(&self, global_tick: f64) -> f64 {
        if self.total_loop_ticks == 0 {
            return global_tick;
        }
        let start = self.loop_start_tick() as f64;
        start + (global_tick - start).rem_euclid(self.total_loop_ticks as f64)
    }

    /// Ticks of the whole score, whatever loops.
    pub fn score_ticks(&self) -> u64 {
        self.measure_starts[self.measure_count()]
    }

    pub fn with_swing(mut self, swing: Swing) -> Self {
        self.swing = swing;
        self
    }

    pub fn swing(&self) -> Swing {
        self.swing
    }

    /// Global tick at which a note written at `(measure_idx, local_tick)` is
    /// heard, i.e. with swing applied.
    pub fn performed_global_tick(&self, measure_idx: usize, local_tick: u32) -> u64 {
        let local = self.swing.performed_tick(local_tick, self.measure_ticks[measure_idx]);
        self.to_global_tick(measure_idx, local)
    }

    /// Inverse of [`Self::performed_global_tick`] for a continuous audio
    /// position: the written global tick the playback cursor should show.
    pub fn written_global_tick(&self, global_tick: f64) -> f64 {
        if self.swing.is_straight() || self.total_loop_ticks == 0 {
            return global_tick;
        }
        let (idx, local) = self.to_local(global_tick);
        let written = self.swing.written_tick(local, self.measure_ticks[idx]);
        self.measure_starts[idx] as f64 + written
    }

    pub fn bpm(&self) -> u32 {
        self.bpm
    }

    /// Whether bar `idx` comes before the score's first tempo change, so it
    /// plays the start tempo (and a ramp scales it) (#385).
    pub fn follows_start(&self, idx: usize) -> bool {
        self.first_change.is_none_or(|first| idx < first)
    }

    /// The tempo bar `idx` plays: the start tempo given to
    /// [`Self::from_score`] before the first change, the written one after.
    pub fn bpm_in_measure(&self, idx: usize) -> u32 {
        self.measure_bpm.get(idx).copied().unwrap_or(self.bpm)
    }

    pub fn measure_count(&self) -> usize {
        self.measure_ticks.len()
    }
    pub fn total_loop_ticks(&self) -> u64 {
        self.total_loop_ticks
    }
    pub fn total_loop_seconds(&self) -> f64 {
        self.total_loop_seconds
    }

    pub fn ticks_per_beat_in_measure(&self, idx: usize) -> u32 {
        self.ticks_per_beat[idx]
    }
    pub fn ticks_per_measure(&self, idx: usize) -> u32 {
        self.measure_ticks[idx]
    }
    pub fn ticks_per_sec_in_measure(&self, idx: usize) -> f64 {
        let spt = self.seconds_per_tick[idx];
        if spt > 0.0 { 1.0 / spt } else { 0.0 }
    }
    pub fn seconds_per_tick_in_measure(&self, idx: usize) -> f64 {
        self.seconds_per_tick[idx]
    }
    pub fn measure_start_tick(&self, idx: usize) -> u64 {
        self.measure_starts[idx]
    }
    pub fn measure_start_seconds(&self, idx: usize) -> f64 {
        self.measure_seconds_starts[idx]
    }

    /// The measure playing `seconds` into the score, wrapped over the loop
    /// as [`Self::seconds_to_global_tick`]: how far into it that is and how
    /// long it lasts, both in seconds.
    pub fn measure_span_at(&self, seconds: f64) -> (f64, f64) {
        let (idx, local_tick) = self.to_local(self.seconds_to_global_tick(seconds));
        let spt = self.seconds_per_tick[idx];
        (local_tick * spt, self.measure_ticks[idx] as f64 * spt)
    }

    /// Forward: `(measure_idx, local_tick) → global_tick`.
    pub fn to_global_tick(&self, measure_idx: usize, local_tick: u32) -> u64 {
        self.measure_starts[measure_idx] + local_tick as u64
    }

    /// Forward: real seconds since the loop's first downbeat → global tick
    /// in the loop. Wraps over `total_loop_seconds` if the input is outside
    /// `[0, total_loop_seconds)`.
    pub fn seconds_to_global_tick(&self, seconds: f64) -> f64 {
        if self.total_loop_seconds <= 0.0 {
            return self.loop_start_tick() as f64;
        }
        let first = self.loop_bars.first();
        let s = seconds.rem_euclid(self.total_loop_seconds) + self.measure_seconds_starts[first];
        // Find the measure containing s. Linear scan is fine for realistic
        // score sizes; switch to binary search if profiling demands it.
        let mut idx = first;
        for i in self.loop_bars.bars() {
            idx = i;
            if s < self.measure_seconds_starts[i + 1] {
                break;
            }
        }
        let local_seconds = s - self.measure_seconds_starts[idx];
        let local_tick = local_seconds / self.seconds_per_tick[idx];
        self.measure_starts[idx] as f64 + local_tick
    }

    /// Backward: global tick → `(measure_idx, local_tick)`. The input is
    /// wrapped into the loop ([`Self::wrap_tick`]); the result's local_tick
    /// is in `[0, ticks_per_measure(measure_idx))`.
    pub fn to_local(&self, global_tick: f64) -> (usize, f64) {
        if self.total_loop_ticks == 0 {
            return (0, 0.0);
        }
        let g = self.wrap_tick(global_tick);
        let idx = self.measure_at_global_tick(g);
        let local = g - self.measure_starts[idx] as f64;
        (idx, local)
    }

    /// Backward: global tick (wrapped into the loop) → seconds since the
    /// loop's first downbeat.
    pub fn global_tick_to_seconds(&self, global_tick: f64) -> f64 {
        if self.total_loop_ticks == 0 {
            return 0.0;
        }
        let g = self.wrap_tick(global_tick);
        let idx = self.measure_at_global_tick(g);
        let local_tick = g - self.measure_starts[idx] as f64;
        self.measure_seconds_starts[idx] + local_tick * self.seconds_per_tick[idx]
            - self.measure_seconds_starts[self.loop_bars.first()]
    }

    /// Measure containing the given global tick. Assumes `global_tick` is in
    /// `[0, score_ticks)`; for inputs outside this range, callers should
    /// `rem_euclid` first (the public `to_local` / `global_tick_to_seconds`
    /// methods do this internally).
    pub fn measure_at_global_tick(&self, global_tick: f64) -> usize {
        // Binary search over measure_starts (excluding the sentinel).
        // Find the largest i such that measure_starts[i] <= global_tick.
        let n = self.measure_count();
        if n == 0 {
            return 0;
        }
        let target = global_tick.max(0.0);
        let mut lo = 0usize;
        let mut hi = n; // upper bound on measure index
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if (self.measure_starts[mid] as f64) <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Measure, TimeSignature};

    fn score_of(ts: &[TimeSignature]) -> Score {
        Score::new(ts.iter().map(|t| Measure::new(*t)).collect())
    }

    #[test]
    fn measure_span_at_finds_each_meter_and_wraps() {
        // 2 s of 4/4, then 1.5 s of 3/4 at 120 BPM.
        let t = ScoreTiming::from_score(
            &score_of(&[TimeSignature::FOUR_FOUR, TimeSignature::THREE_FOUR]),
            120,
        );
        let close = |(a, b): (f64, f64), (c, d): (f64, f64)| {
            assert!((a - c).abs() < 1e-9 && (b - d).abs() < 1e-9, "{a} {b}");
        };
        close(t.measure_span_at(0.5), (0.5, 2.0));
        close(t.measure_span_at(2.75), (0.75, 1.5));
        // The next loop.
        close(t.measure_span_at(4.0), (0.5, 2.0));
        close(t.measure_span_at(5.75), (0.25, 1.5));
    }

    #[test]
    fn single_measure_44_total_ticks_matches_grid() {
        let s = score_of(&[TimeSignature::FOUR_FOUR]);
        let t = ScoreTiming::from_score(&s, 120);
        let expected = DEFAULT_GRID.ticks_per_measure(&TimeSignature::FOUR_FOUR) as u64;
        assert_eq!(t.total_loop_ticks(), expected);
        assert_eq!(t.measure_count(), 1);
        assert_eq!(t.measure_start_tick(0), 0);
        assert_eq!(t.measure_start_tick(1), expected);
    }

    #[test]
    fn mixed_ts_total_ticks_is_sum() {
        let s = score_of(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::SIX_EIGHT,
        ]);
        let t = ScoreTiming::from_score(&s, 120);
        let sum: u64 = s
            .measures()
            .iter()
            .map(|m| DEFAULT_GRID.ticks_per_measure(&m.time_signature()) as u64)
            .sum();
        assert_eq!(t.total_loop_ticks(), sum);
        // Cumulative starts are monotonic.
        for i in 1..t.measure_count() {
            assert!(t.measure_start_tick(i) > t.measure_start_tick(i - 1));
        }
    }

    #[test]
    fn to_global_then_to_local_roundtrip() {
        let s = score_of(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::SIX_EIGHT,
        ]);
        let t = ScoreTiming::from_score(&s, 120);
        for m_idx in 0..t.measure_count() {
            let tpm = t.ticks_per_measure(m_idx);
            for local in [0u32, 1, tpm / 2, tpm.saturating_sub(1)] {
                let g = t.to_global_tick(m_idx, local);
                let (back_idx, back_local) = t.to_local(g as f64);
                assert_eq!(back_idx, m_idx, "measure idx mismatch at g={g}");
                assert!(
                    (back_local - local as f64).abs() < 1e-9,
                    "local mismatch: expected {local}, got {back_local}"
                );
            }
        }
    }

    #[test]
    fn seconds_roundtrip() {
        let s = score_of(&[TimeSignature::FOUR_FOUR, TimeSignature::SIX_EIGHT]);
        let t = ScoreTiming::from_score(&s, 120);
        for &g_int in &[0u64, 1, 50, t.total_loop_ticks() / 2, t.total_loop_ticks() - 1] {
            let g = g_int as f64;
            let secs = t.global_tick_to_seconds(g);
            let back = t.seconds_to_global_tick(secs);
            assert!((back - g).abs() < 1e-6, "g={g} secs={secs} back={back}");
        }
    }

    #[test]
    fn bpm_counts_quarters_in_every_time_signature() {
        // 4/4, 4/8 and 4/16 at 120 BPM: a quarter lasts 0.5 s in each, so
        // note values keep their length and the bars last 2 s, 1 s, 0.5 s.
        let s = score_of(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::FOUR_EIGHT,
            TimeSignature::new(4, 16),
        ]);
        let t = ScoreTiming::from_score(&s, 120);
        let tps0 = t.ticks_per_sec_in_measure(0);
        for i in 1..t.measure_count() {
            assert!((t.ticks_per_sec_in_measure(i) - tps0).abs() < 1e-9);
        }
        let starts: Vec<f64> = (0..=3).map(|i| t.measure_start_seconds(i)).collect();
        for (got, want) in starts.iter().zip([0.0, 2.0, 3.0, 3.5]) {
            assert!((got - want).abs() < 1e-9, "starts {starts:?}");
        }
    }

    #[test]
    fn measure_at_global_tick_at_boundaries() {
        let s = score_of(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::FOUR_FOUR,
        ]);
        let t = ScoreTiming::from_score(&s, 120);
        // First tick of each measure.
        assert_eq!(t.measure_at_global_tick(0.0), 0);
        assert_eq!(t.measure_at_global_tick(t.measure_start_tick(1) as f64), 1);
        assert_eq!(t.measure_at_global_tick(t.measure_start_tick(2) as f64), 2);
        // Just before a boundary belongs to the previous measure.
        let just_before = (t.measure_start_tick(1) - 1) as f64;
        assert_eq!(t.measure_at_global_tick(just_before), 0);
    }

    #[test]
    fn to_local_at_total_loop_ticks_wraps_to_zero() {
        let s = score_of(&[TimeSignature::FOUR_FOUR, TimeSignature::THREE_FOUR]);
        let t = ScoreTiming::from_score(&s, 120);
        let total = t.total_loop_ticks() as f64;
        let (idx, local) = t.to_local(total);
        assert_eq!(idx, 0);
        assert!(local.abs() < 1e-9);
    }

    #[test]
    fn swing_moves_performed_onsets_not_measures() {
        use crate::duration::{e, q};
        use crate::swing::{Swing, SwingUnit};
        let s = score_of(&[TimeSignature::FOUR_FOUR, TimeSignature::FOUR_FOUR]);
        let straight = ScoreTiming::from_score(&s, 120);
        let t = straight.clone().with_swing(Swing { unit: SwingUnit::Eighths, percent: 75 });
        assert_eq!(t.total_loop_ticks(), straight.total_loop_ticks());
        assert_eq!(t.measure_start_tick(1), straight.measure_start_tick(1));

        let e = DEFAULT_GRID.ticks_of(&e()).unwrap();
        let q = DEFAULT_GRID.ticks_of(&q()).unwrap();
        let performed = t.performed_global_tick(1, e);
        assert_eq!(performed, t.measure_start_tick(1) + (q * 3 / 4) as u64);
        let written = t.written_global_tick(performed as f64);
        assert!((written - t.to_global_tick(1, e) as f64).abs() < 1e-9);
    }

    #[test]
    fn seconds_to_global_wraps_over_total_seconds() {
        let s = score_of(&[TimeSignature::FOUR_FOUR]);
        let t = ScoreTiming::from_score(&s, 120);
        let one_loop = t.total_loop_seconds();
        assert_eq!(t.loop_bars(), BarRange::all(1));
        // 1.5 loops should map to 0.5 loops.
        let g_half = t.seconds_to_global_tick(0.5 * one_loop);
        let g_1_5 = t.seconds_to_global_tick(1.5 * one_loop);
        assert!((g_half - g_1_5).abs() < 1e-6);
    }

    #[test]
    fn a_loop_range_counts_its_bars_from_its_first_downbeat() {
        // 4/4 (2 s), 3/4 (1.5 s), 6/8 (1.5 s), 4/4 at 120 BPM; bars 2..=3 loop.
        let s = score_of(&[
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::SIX_EIGHT,
            TimeSignature::FOUR_FOUR,
        ]);
        let whole = ScoreTiming::from_score(&s, 120);
        let t = whole.clone().with_loop(BarRange::new(1, 2));
        assert_eq!(t.loop_start_tick(), whole.measure_start_tick(1));
        assert_eq!(t.loop_end_tick(), whole.measure_start_tick(3));
        assert_eq!(t.total_loop_ticks(), t.loop_end_tick() - t.loop_start_tick());
        assert!((t.total_loop_seconds() - 3.0).abs() < 1e-9);
        assert_eq!(t.score_ticks(), whole.total_loop_ticks());
        // Seconds count from bar 2's downbeat and go round the range.
        assert_eq!(t.seconds_to_global_tick(0.0), whole.measure_start_tick(1) as f64);
        let in_six_eight = t.seconds_to_global_tick(1.5 + 3.0);
        assert!((in_six_eight - whole.measure_start_tick(2) as f64).abs() < 1e-6);
        assert_eq!(t.to_local(whole.measure_start_tick(3) as f64), (1, 0.0));
        assert!((t.global_tick_to_seconds(whole.measure_start_tick(2) as f64) - 1.5).abs() < 1e-9);
        assert_eq!(t.wrap_tick(t.loop_end_tick() as f64), t.loop_start_tick() as f64);
        // `None`, and a range past the score, are cut to the score.
        assert_eq!(whole.clone().with_loop(None), whole);
        assert_eq!(
            whole.clone().with_loop(BarRange::new(3, 9)).loop_bars(),
            BarRange::new(3, 3).unwrap()
        );
    }

    // #385: tempo changes per bar.

    /// Four bars of 4/4 at a start tempo of 100, ♩=`change` from bar 3.
    fn changing_score(change: u32) -> Score {
        let mut score = score_of(&[TimeSignature::FOUR_FOUR; 4]);
        score.set_start_bpm(100);
        score.set_tempo_change(2, Some(change));
        score
    }

    fn assert_close(got: f64, want: f64, what: &str) {
        assert!((got - want).abs() < 1e-9, "{what}: {got} != {want}");
    }

    #[test]
    fn bars_from_a_tempo_change_on_last_as_at_the_written_tempo() {
        let score = changing_score(120);
        let t = ScoreTiming::from_score(&score, score.start_bpm());
        // A 4/4 bar lasts 2.4 s at 100 and 2 s at 120.
        for (i, want) in [0.0, 2.4, 4.8, 6.8, 8.8].into_iter().enumerate() {
            assert_close(t.measure_start_seconds(i), want, &format!("start of bar {}", i + 1));
        }
        assert_eq!((0..4).map(|i| t.bpm_in_measure(i)).collect::<Vec<_>>(), [100, 100, 120, 120]);
    }

    #[test]
    fn the_played_start_tempo_applies_only_to_bars_before_the_first_change() {
        // A ramp plays the start bars at 120; the change still plays 150.
        let score = changing_score(150);
        let t = ScoreTiming::from_score(&score, 120);
        assert_eq!((0..4).map(|i| t.bpm_in_measure(i)).collect::<Vec<_>>(), [120, 120, 150, 150]);
        assert_eq!(
            (0..4).map(|i| t.follows_start(i)).collect::<Vec<_>>(),
            [true, true, false, false]
        );
        assert_close(t.measure_start_seconds(2), 4.0, "two bars at 120");
        assert_close(t.measure_start_seconds(4), 4.0 + 3.2, "then two at 150");
    }

    #[test]
    fn a_loop_over_a_tempo_change_lasts_the_seconds_of_each_of_its_bars() {
        let score = changing_score(120);
        let t = ScoreTiming::from_score(&score, 100).with_loop(crate::BarRange::new(1, 2));
        assert_close(t.total_loop_seconds(), 2.4 + 2.0, "bar 2 at 100, bar 3 at 120");
    }

    #[test]
    fn law_timing_without_changes_unchanged_over_random_scores() {
        use crate::generator::{GeneratorSettings, Rng, generate_score};
        let meters = [
            TimeSignature::FOUR_FOUR,
            TimeSignature::THREE_FOUR,
            TimeSignature::SIX_EIGHT,
            TimeSignature::SEVEN_EIGHT,
            TimeSignature::new(5, 16),
        ];
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let measures: Vec<Measure> = (0..1 + rng.below(6))
                .map(|_| {
                    let ts = meters[rng.below(meters.len())];
                    let settings = GeneratorSettings {
                        time_signature: ts,
                        bars: 1,
                        ..GeneratorSettings::default()
                    };
                    generate_score(&settings, &mut rng).unwrap().into_measures().remove(0)
                })
                .collect();
            let score = Score::new(measures);
            let bpm = 20 + rng.below(281) as u32;
            let t = ScoreTiming::from_score(&score, bpm);
            // The constant-tempo timing before #385: every tick lasts as long.
            let spt = 60.0 / (bpm as f64 * (DEFAULT_GRID.ticks_per_whole / 4) as f64);
            let mut ticks = 0u64;
            for (i, m) in score.measures().iter().enumerate() {
                let ctx = format!("seed {seed}, bar {}", i + 1);
                assert_eq!(t.measure_start_tick(i), ticks, "{ctx}");
                assert_close(t.measure_start_seconds(i), ticks as f64 * spt, &ctx);
                assert_close(t.seconds_per_tick_in_measure(i), spt, &ctx);
                assert_close(
                    t.global_tick_to_seconds(ticks as f64 + 1.0),
                    (ticks + 1) as f64 * spt,
                    &ctx,
                );
                ticks += DEFAULT_GRID.ticks_per_measure(&m.time_signature()) as u64;
            }
            assert_eq!(t.total_loop_ticks(), ticks, "seed {seed}");
            assert_close(t.total_loop_seconds(), ticks as f64 * spt, &format!("seed {seed}"));
            assert_eq!(t.bpm(), bpm, "seed {seed}");
        }
    }
}
