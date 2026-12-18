//! MIDI transport sync, received: the clock pulses of a device (0xF8, 24 to a
//! quarter note) and its Start (0xFA), Continue (0xFB) and Stop (0xFC).
//!
//! The position is counted in pulses since Start, so it cannot drift against
//! the device: the n-th pulse since Start is position `(n - 1) / 24` quarters.
//! Between two pulses the position is extrapolated with the BPM estimate, and
//! never beyond the next pulse. The BPM estimate itself comes from [`ClockSync`].

use std::collections::VecDeque;

use crate::input::{ClockSync, ClockSyncConfig};

/// MIDI clock pulses per quarter note.
pub const PULSES_PER_QUARTER: u32 = 24;

/// How far past the last pulse (s) the position is extrapolated: the output
/// latency the caller looks ahead by, and no more, so a stalled clock stops.
const MAX_LOOKAHEAD_S: f64 = 0.25;

const MIDI_CLOCK: u8 = 0xF8;
const MIDI_START: u8 = 0xFA;
const MIDI_CONTINUE: u8 = 0xFB;
const MIDI_STOP: u8 = 0xFC;

/// A transport message of the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Play from the beginning.
    Start,
    /// Play on from the current position.
    Continue,
    /// Stop where the position is.
    Stop,
}

/// The transport the device runs, read from its clock and transport messages.
#[derive(Debug)]
pub struct TransportClock {
    sync: ClockSync,
    /// Between Start or Continue and Stop: the position moves.
    running: bool,
    /// Whether a Start or Continue came since the clock was attached.
    started: bool,
    /// Pulses received since Start, while running.
    pulses: u64,
    /// The app-clock time of the last pulse of the running transport.
    last_pulse: Option<f64>,
    /// Transport messages not drained yet, in the order received.
    events: VecDeque<Transport>,
}

impl Default for TransportClock {
    fn default() -> Self {
        Self::with_config(ClockSyncConfig::DEFAULT)
    }
}

impl TransportClock {
    pub fn with_config(cfg: ClockSyncConfig) -> Self {
        Self {
            sync: ClockSync::with_config(cfg),
            running: false,
            started: false,
            pulses: 0,
            last_pulse: None,
            events: VecDeque::new(),
        }
    }

    /// Process one message received at app-clock time `now`. Messages other
    /// than clock and transport are ignored.
    pub fn process(&mut self, message: &[u8], now: f64) {
        match message.first() {
            Some(&MIDI_CLOCK) => self.pulse(now),
            Some(&MIDI_START) => {
                self.running = true;
                self.started = true;
                self.pulses = 0;
                self.last_pulse = None;
                self.sync.reset_intervals();
                self.events.push_back(Transport::Start);
            }
            Some(&MIDI_CONTINUE) => {
                self.running = true;
                self.started = true;
                // The last pulse is from before the stop: nothing is extrapolated
                // from it. The position waits for the next pulse.
                self.last_pulse = None;
                self.events.push_back(Transport::Continue);
            }
            Some(&MIDI_STOP) => {
                self.running = false;
                self.last_pulse = None;
                self.events.push_back(Transport::Stop);
            }
            _ => {}
        }
    }

    fn pulse(&mut self, now: f64) {
        // The BPM estimate follows the pulses whether or not the transport runs.
        self.sync.on_clock(now);
        if self.running {
            self.pulses += 1;
            self.last_pulse = Some(now);
        }
    }

    /// The device's port went away or was attached: the transport is not
    /// known any more, so it does not run until the next Start or Continue.
    /// No event is queued: a lost port is not a Stop.
    pub fn detach(&mut self) {
        let config = *self.sync.config();
        *self = Self::with_config(config);
    }

    /// Whether a pulse has come since the last Start, Continue or Stop: the
    /// position is extrapolated only from such a pulse.
    pub fn has_pulse(&self) -> bool {
        self.last_pulse.is_some()
    }

    /// Whether the transport runs (between Start or Continue and Stop).
    pub fn running(&self) -> bool {
        self.running
    }

    /// The BPM estimate from the pulses.
    pub fn bpm(&self) -> f32 {
        self.sync.bpm()
    }

    /// The position in quarter notes at app-clock time `now`, counted from
    /// the Start; `None` before any Start or Continue.
    pub fn quarters_at(&self, now: f64) -> Option<f64> {
        if !self.started {
            return None;
        }
        let base = self.pulses.saturating_sub(1) as f64;
        let fraction = match self.last_pulse {
            Some(last) if self.running => {
                let period = 60.0 / (f64::from(self.bpm()) * f64::from(PULSES_PER_QUARTER));
                // A time ahead of the last pulse, not a pulse: the caller asks
                // for the position when its sound plays, the output's latency ahead.
                ((now - last).clamp(0.0, MAX_LOOKAHEAD_S)) / period
            }
            _ => 0.0,
        };
        Some((base + fraction) / f64::from(PULSES_PER_QUARTER))
    }

    /// The transport messages received since the last call, in order.
    pub fn drain_events(&mut self) -> Vec<Transport> {
        self.events.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START_AT: f64 = 10.0;

    fn tick_period(bpm: f64) -> f64 {
        60.0 / (bpm * f64::from(PULSES_PER_QUARTER))
    }

    /// Start at `START_AT`, then `n` pulses `period` apart, the first one at
    /// the start.
    fn play_pulses(clock: &mut TransportClock, n: u64, period: f64) {
        clock.process(&[MIDI_START], START_AT);
        for k in 0..n {
            clock.process(&[MIDI_CLOCK], START_AT + k as f64 * period);
        }
    }

    #[test]
    fn no_position_before_a_start() {
        let mut clock = TransportClock::default();
        clock.process(&[MIDI_CLOCK], 1.0);
        clock.process(&[MIDI_CLOCK], 1.02);
        assert_eq!(clock.quarters_at(1.03), None);
        assert!(!clock.running());
    }

    #[test]
    fn other_messages_are_ignored() {
        let mut clock = TransportClock::default();
        clock.process(&[0x90, 60, 100], 0.0);
        clock.process(&[0xB0, 123, 0], 0.0);
        clock.process(&[], 0.0);
        assert!(clock.drain_events().is_empty());
        assert_eq!(clock.quarters_at(0.0), None);
    }

    #[test]
    fn start_is_position_zero_and_its_first_pulse_is_the_first_position() {
        let mut clock = TransportClock::default();
        clock.process(&[MIDI_START], START_AT);
        assert!(clock.running());
        assert_eq!(clock.quarters_at(START_AT), Some(0.0));
        clock.process(&[MIDI_CLOCK], START_AT);
        assert_eq!(clock.quarters_at(START_AT), Some(0.0));
        clock.process(&[MIDI_CLOCK], START_AT + tick_period(120.0));
        let after = START_AT + tick_period(120.0);
        assert!((clock.quarters_at(after).unwrap() - 1.0 / 24.0).abs() < 1e-9);
    }

    #[test]
    fn stop_freezes_the_position_and_continue_resumes_it() {
        let mut clock = TransportClock::default();
        let period = tick_period(120.0);
        play_pulses(&mut clock, 25, period); // position 1 quarter at the 25th pulse
        clock.process(&[MIDI_STOP], START_AT + 30.0 * period);
        let stopped = clock.quarters_at(START_AT + 40.0 * period).unwrap();
        assert!((stopped - 24.0 / 24.0).abs() < 1e-9, "{stopped}");
        // Pulses while stopped do not move the position.
        clock.process(&[MIDI_CLOCK], START_AT + 41.0 * period);
        assert!((clock.quarters_at(START_AT + 42.0 * period).unwrap() - stopped).abs() < 1e-9);
        // Continue resumes from the frozen position: the next pulse is the next step.
        clock.process(&[MIDI_CONTINUE], START_AT + 50.0 * period);
        clock.process(&[MIDI_CLOCK], START_AT + 50.0 * period);
        assert!((clock.quarters_at(START_AT + 50.0 * period).unwrap() - 25.0 / 24.0).abs() < 1e-9);
    }

    #[test]
    fn start_restarts_the_count_from_zero() {
        let mut clock = TransportClock::default();
        let period = tick_period(120.0);
        play_pulses(&mut clock, 48, period);
        clock.process(&[MIDI_STOP], START_AT + 60.0 * period);
        clock.process(&[MIDI_START], START_AT + 70.0 * period);
        assert_eq!(clock.quarters_at(START_AT + 70.0 * period), Some(0.0));
    }

    #[test]
    fn transport_messages_are_drained_in_order() {
        let mut clock = TransportClock::default();
        clock.process(&[MIDI_START], 0.0);
        clock.process(&[MIDI_STOP], 1.0);
        clock.process(&[MIDI_CONTINUE], 2.0);
        assert_eq!(
            clock.drain_events(),
            vec![Transport::Start, Transport::Stop, Transport::Continue]
        );
        assert!(clock.drain_events().is_empty());
    }

    #[test]
    fn position_is_extrapolated_between_pulses_and_held_after_the_lookahead() {
        let mut clock = TransportClock::default();
        let period = tick_period(120.0);
        play_pulses(&mut clock, 3, period);
        let last = START_AT + 2.0 * period;
        // Half a pulse after the last one: half a step past its position.
        let half = clock.quarters_at(last + period / 2.0).unwrap();
        assert!((half - (2.5 / 24.0)).abs() < 1e-6, "{half}");
        // A stalled clock stops at the lookahead's end, it does not run on.
        let stalled = clock.quarters_at(last + 10.0).unwrap();
        let held = (2.0 + MAX_LOOKAHEAD_S / period) / 24.0;
        assert!((stalled - held).abs() < 1e-6, "{stalled} vs {held}");
    }

    #[test]
    fn a_continue_does_not_extrapolate_from_the_last_pulse_before_the_stop() {
        let mut clock = TransportClock::default();
        play_pulses(&mut clock, 3, tick_period(120.0));
        clock.process(&[MIDI_STOP], START_AT + 1.0);
        clock.process(&[MIDI_CONTINUE], START_AT + 5.0);
        // Until the next pulse the position is that of the pulses counted so far.
        let at = clock.quarters_at(START_AT + 5.1).unwrap();
        assert!((at - 2.0 / 24.0).abs() < 1e-9, "{at}");
    }

    #[test]
    fn detach_stops_the_transport_without_a_stop_event() {
        let mut clock = TransportClock::default();
        play_pulses(&mut clock, 10, tick_period(120.0));
        clock.detach();
        assert!(!clock.running());
        assert_eq!(clock.quarters_at(20.0), None);
        // The first event is the next Start, not a stop of the lost device.
        assert!(clock.drain_events().is_empty());
        clock.process(&[MIDI_CLOCK], 20.0);
        assert_eq!(clock.quarters_at(20.0), None, "pulses alone do not start the transport");
    }

    /// Deterministic jitter in [-1, 1) ms, from a small LCG.
    struct Jitter(u64);

    impl Jitter {
        fn next_ms(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        }
    }

    #[test]
    fn a_thousand_jittered_pulses_keep_the_phase_without_drift() {
        // 120 bpm, pulses every 20.83 ms, each arriving up to 1 ms late or
        // early. After 1000 pulses (about 8 bars) the position must still be
        // the count of pulses, and between pulses it must sit within the
        // jitter of the ideal grid.
        let bpm = 120.0;
        let period = tick_period(bpm);
        let mut jitter = Jitter(7);
        let mut clock = TransportClock::default();
        clock.process(&[MIDI_START], START_AT);
        let mut worst: f64 = 0.0;
        for k in 0..1000u64 {
            let ideal = START_AT + k as f64 * period;
            clock.process(&[MIDI_CLOCK], ideal + jitter.next_ms() * 1e-3);
            // Sample a point between this pulse and the next, on the ideal grid.
            let sample_at = ideal + period * 0.5;
            let want = (sample_at - START_AT) * bpm / 60.0;
            let got = clock.quarters_at(sample_at).unwrap();
            worst = worst.max((got - want).abs());
        }
        // One ms of jitter at 120 bpm is 0.002 quarters: a generous bound.
        assert!(worst < 0.005, "worst phase error {worst} quarters");
        // The count is exact: at the 1000th pulse's own time the position is
        // the 999 steps since the first pulse, with no error accumulated.
        let at_last = clock.quarters_at(START_AT + 999.0 * period).unwrap();
        assert!((at_last - 999.0 / 24.0).abs() < 0.005, "{at_last}");
    }
}
