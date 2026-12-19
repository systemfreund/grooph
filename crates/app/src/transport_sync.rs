//! Transport sync from a MIDI device (receive only, see
//! `grooph_midi::MidiSyncInput`). While the device runs, its Start plays the
//! score from its beginning (or the loop's first bar), its Continue plays on
//! from the position, and its Stop stops. Its clock sets the tempo and the
//! position: the audio cursor is steered to the position the pulses count, at
//! the device's tempo. The tempo setting is kept, and the tempo ramp is paused
//! while the clock sets the tempo.
//!
//! The decisions are pure functions, tested below; the glue is `impl Grooph`.

use grooph_measure::grid::DEFAULT_GRID;
use grooph_midi::Transport;
use log::warn;

use crate::Grooph;
use crate::TransportState;
use crate::playback_clock;

/// Share of a beat's error closed per beat: small, so the clock's jitter and
/// the block lag of the published cursor do not wobble the tempo.
pub(crate) const PHASE_GAIN: f64 = 0.2;
/// The largest tempo trim of the phase correction (a fraction of the tempo).
pub(crate) const MAX_TRIM: f64 = 0.01;
/// An error beyond this (in beats) jumps the cursor instead of steering it.
pub(crate) const SNAP_BEATS: f64 = 0.25;
/// After a Start or Continue, the cursor is snapped onto the device's beats
/// until its error is under this (ms), at most [`SETTLE_LIMIT_S`] long.
pub(crate) const SETTLE_MS: f64 = 2.0;
pub(crate) const SETTLE_LIMIT_S: f64 = 5.0;
/// Ratios of the device's tempo to the score's outside this are not followed.
const RATIO_RANGE: (f64, f64) = (0.25, 4.0);
/// The ports are listed again this often (s).
const LIST_EVERY_S: f64 = 1.0;
/// The tempo shown under the sync changes at most this often (s): the
/// clock's jitter would otherwise flicker the digits every pulse.
pub(crate) const SHOW_EVERY_S: f64 = 0.25;

/// The tempo the sync plays: the played tempo at the ratio the audio runs at,
/// rounded as BPM is shown.
pub(crate) fn synced_bpm(played: u32, ratio: f64) -> u32 {
    (f64::from(played) * ratio).round() as u32
}

/// The shown sync tempo after a frame at `now`: `value` once `SHOW_EVERY_S`
/// have passed since it last changed, else the shown one (with its time).
pub(crate) fn shown_sync_bpm(
    shown: Option<(f64, u32)>,
    now: f64,
    value: u32,
) -> Option<(f64, u32)> {
    match shown {
        Some((at, bpm)) if bpm == value || now - at < SHOW_EVERY_S => Some((at, bpm)),
        _ => Some((now, value)),
    }
}

/// The tempo the sync shows, and whether the device's port is lost (the
/// audio then goes on at the last tempo).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyncShown {
    pub(crate) bpm: u32,
    pub(crate) lost: bool,
}

/// Ticks per quarter note of the score's grid.
pub(crate) fn ticks_per_quarter() -> f64 {
    f64::from(DEFAULT_GRID.ticks_per_whole) / 4.0
}

/// The cursor's place for `quarters` counted from `loop_start`, wrapped in
/// a loop of `loop_ticks` ticks.
pub(crate) fn target_tick(loop_start: f64, quarters: f64, loop_ticks: f64) -> f64 {
    loop_start + (quarters * ticks_per_quarter()).rem_euclid(loop_ticks)
}

/// The signed distance from `cursor` to `target` the short way round a loop
/// of `loop_ticks` ticks: positive when the cursor is behind.
pub(crate) fn loop_error(target: f64, cursor: f64, loop_ticks: f64) -> f64 {
    let d = (target - cursor).rem_euclid(loop_ticks);
    if d > loop_ticks / 2.0 { d - loop_ticks } else { d }
}

/// The beat of the grid from `origin` at or before `tick`.
fn beat_at_or_before(tick: f64, origin: f64) -> f64 {
    let tpq = ticks_per_quarter();
    origin + ((tick - origin) / tpq + 1e-9).floor() * tpq
}

/// Whether a click (a beat of the grid from `origin`) lies in `[lo, hi)`.
/// A seek over a click skips it (forward) or plays it again (backward), so
/// the settle phase seeks only where none lies.
fn click_between(lo: f64, hi: f64, origin: f64) -> bool {
    let tpq = ticks_per_quarter();
    // A tick a hair under a beat counts as on it: the grid is exact in ticks.
    let next = origin + ((lo - origin) / tpq - 1e-9).ceil() * tpq;
    next < hi
}

/// The settle phase's decision for one frame.
#[derive(Debug, PartialEq)]
pub(crate) enum Settle {
    /// Within [`SETTLE_MS`] of the device's beat: the phase is over.
    Done,
    /// Seek the cursor to the target.
    Seek(f64),
    /// Not yet: the move would skip or repeat a click. The trim goes on meanwhile.
    Hold,
}

/// One frame of the settle phase: snap the cursor to `target` once its error
/// is above [`SETTLE_MS`], unless the seek would skip or repeat a click (then
/// it waits: the cursor passes the click first). An error beyond
/// [`SNAP_BEATS`] is a seek whatever clicks it crosses, as in [`follow`].
pub(crate) fn settle_step(
    target: f64,
    cursor: f64,
    loop_start: f64,
    loop_ticks: f64,
    clock_bpm: f64,
) -> Settle {
    let err = loop_error(target, cursor, loop_ticks);
    let ticks_per_ms = ticks_per_quarter() * clock_bpm / 60_000.0;
    if err.abs() < SETTLE_MS * ticks_per_ms {
        return Settle::Done;
    }
    if err.abs() > SNAP_BEATS * ticks_per_quarter() {
        return Settle::Seek(target);
    }
    let (lo, hi) = if err > 0.0 { (cursor, cursor + err) } else { (cursor + err, cursor) };
    if click_between(lo, hi, loop_start) { Settle::Hold } else { Settle::Seek(target) }
}

/// Where the cursor is, where the clock says it should be, and the loop.
pub(crate) struct Steer {
    pub(crate) target: f64,
    pub(crate) cursor: f64,
    pub(crate) loop_start: f64,
    pub(crate) loop_ticks: f64,
    pub(crate) clock_bpm: f64,
}

/// The seek a frame asks for, and whether the settle phase ends with it.
///
/// A Continue seeks whatever is in flight. Otherwise a seek waits until the one
/// before has been applied (`pending`): the cursor read now is not yet moved.
/// While settling, [`settle_step`] decides; after it, `follow_seek` (the
/// snap of [`follow`]) does.
pub(crate) fn steer_seek(
    seek_now: bool,
    pending: bool,
    settling: bool,
    at: &Steer,
    follow_seek: Option<f64>,
) -> (Option<f64>, bool) {
    if seek_now {
        // The play restarted at the loop's start, and the clock's beat may be
        // just behind the position: a seek past it would skip its click. The
        // seek lands on the beat (its click plays at the landing); the settle
        // phase then closes the rest of the offset.
        return (Some(beat_at_or_before(at.target, at.loop_start)), false);
    }
    if pending {
        return (None, false);
    }
    if !settling {
        return (follow_seek, false);
    }
    match settle_step(at.target, at.cursor, at.loop_start, at.loop_ticks, at.clock_bpm) {
        Settle::Done => (None, true),
        Settle::Seek(to) => (Some(to), false),
        Settle::Hold => (None, false),
    }
}

/// What the audio does for one frame of following.
#[derive(Debug, PartialEq)]
pub(crate) struct Follow {
    /// Jump the cursor here first (an error beyond [`SNAP_BEATS`]).
    pub(crate) seek: Option<f64>,
    /// The tempo the cursor runs at, as a ratio to the score's tempo.
    pub(crate) ratio: f64,
}

/// One frame of following: the device's tempo (`clock_bpm`) with a small trim
/// that closes the cursor's error to `target`. `plan_bpm` is the score's.
pub(crate) fn follow(
    target: f64,
    cursor: f64,
    loop_ticks: f64,
    clock_bpm: f64,
    plan_bpm: f64,
) -> Follow {
    let base = (clock_bpm / plan_bpm).clamp(RATIO_RANGE.0, RATIO_RANGE.1);
    let beats = loop_error(target, cursor, loop_ticks) / ticks_per_quarter();
    if beats.abs() > SNAP_BEATS {
        return Follow { seek: Some(target), ratio: base };
    }
    let trim = (PHASE_GAIN * beats).clamp(-MAX_TRIM, MAX_TRIM);
    Follow { seek: None, ratio: (base * (1.0 + trim)).clamp(RATIO_RANGE.0, RATIO_RANGE.1) }
}

/// What a device's transport message does to the playback.
#[derive(Debug, PartialEq)]
pub(crate) struct EventPlan {
    /// Stop the playback first (it runs, and a Start plays again from the beginning).
    pub(crate) stop: bool,
    /// Start the playback.
    pub(crate) start: bool,
    /// Move the cursor to the device's position at the next frame (a Continue).
    pub(crate) seek_now: bool,
}

/// The playback's part of a device's transport message, given whether the
/// playback `playing`. Start plays from the beginning; Continue plays on from
/// the device's position, starting only when stopped; Stop stops when it runs.
pub(crate) fn event_plan(event: Transport, playing: bool) -> EventPlan {
    match event {
        Transport::Start => EventPlan { stop: playing, start: true, seek_now: false },
        Transport::Continue => EventPlan { stop: false, start: !playing, seek_now: true },
        Transport::Stop => EventPlan { stop: playing, start: false, seek_now: false },
    }
}

/// What the saved sync port asks for, given whether a port is connected and
/// where the saved one is in the listing (`None`: not there).
#[derive(Debug, PartialEq)]
pub(crate) enum PortStep {
    /// Connect the port at this index.
    Connect(usize),
    /// Sync is Off: disconnect.
    Off,
    /// The saved port is gone: disconnect, and the transport goes on at its last tempo.
    Lost,
    /// Nothing to do.
    Keep,
}

pub(crate) fn port_step(saved: Option<&str>, connected: bool, index: Option<usize>) -> PortStep {
    match (saved, connected, index) {
        (None, true, _) => PortStep::Off,
        (None, false, _) => PortStep::Keep,
        (Some(_), false, Some(i)) => PortStep::Connect(i),
        (Some(_), false, None) => PortStep::Keep,
        (Some(_), true, Some(_)) => PortStep::Keep,
        (Some(_), true, None) => PortStep::Lost,
    }
}

impl Grooph {
    /// The More menu's row: the sync's port, or "Off", "Lost" or "Unavailable".
    pub(crate) fn sync_label(&self) -> String {
        let midi = &self.playback_ctl.midi;
        let Some(input) = midi.sync_input.as_ref() else {
            return "Unavailable".to_owned();
        };
        let Some(saved) = self.playback_ctl.devices.sync_port_id.as_deref() else {
            return "Off".to_owned();
        };
        if !input.is_connected() {
            return if midi.sync_lost { "Lost" } else { "Off" }.to_owned();
        }
        midi.sync_ports
            .iter()
            .find(|(id, _)| id == saved)
            .map_or("Connected".to_owned(), |(_, name)| name.clone())
    }

    /// Lists the ports and does what the saved port asks; see [`port_step`].
    pub(crate) fn sync_refresh(&mut self, now: f64) {
        let midi = &mut self.playback_ctl.midi;
        let saved = self.playback_ctl.devices.sync_port_id.as_deref();
        let Some(input) = midi.sync_input.as_mut() else {
            return;
        };
        midi.sync_listed_at = now;
        let names = match input.available_ports() {
            Ok(names) => names,
            Err(e) => {
                warn!("Failed to list the MIDI sync ports: {e}");
                return;
            }
        };
        midi.sync_ports = names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| input.port_id(i).map(|id| (id, name.clone())))
            .collect();
        let index = saved.and_then(|id| input.find_port_index_by_id(id));
        match port_step(saved, input.is_connected(), index) {
            PortStep::Connect(i) => match input.connect(i) {
                Ok(()) => {
                    midi.sync_lost = false;
                    midi.sync_error = None;
                }
                Err(e) => {
                    warn!("Failed to connect the MIDI sync port: {e}");
                    let name = names.get(i).cloned().unwrap_or_default();
                    midi.sync_error =
                        Some(format!("Could not connect to {name}. Is it still plugged in?"));
                }
            },
            PortStep::Off => {
                let _ = input.disconnect();
                midi.sync_lost = false;
                midi.sync_following = false;
            }
            PortStep::Lost => {
                let _ = input.disconnect();
                midi.sync_lost = true;
            }
            PortStep::Keep => {}
        }
    }

    /// Once a frame, before the playback reads its state: steers the playback
    /// (see [`Self::sync_steer`]) and shows the tempo it sets.
    pub(crate) fn sync_frame(&mut self, now: f64) {
        self.sync_steer(now);
        self.sync_show(now);
    }

    /// The tempo the sync sets, while it does: the tempo every display shows
    /// and the tempo controls are read-only under.
    pub(crate) fn sync_tempo(&self) -> Option<SyncShown> {
        let midi = &self.playback_ctl.midi;
        midi.sync_shown.map(|(_, bpm)| SyncShown { bpm, lost: midi.sync_lost })
    }

    /// Whether the sync sets the tempo, so the tempo controls cannot change it.
    pub(crate) fn tempo_locked(&self) -> bool {
        self.sync_tempo().is_some()
    }

    /// Shows the tempo the audio plays under the sync: the played tempo at the
    /// ratio the audio runs at, changed a few times a second at most.
    fn sync_show(&mut self, now: f64) {
        let midi = &self.playback_ctl.midi;
        let ratio = midi.sync_ratio.filter(|_| midi.sync_following);
        let shown = ratio.and_then(|ratio| {
            let value = synced_bpm(self.played_bpm(), ratio);
            shown_sync_bpm(self.playback_ctl.midi.sync_shown, now, value)
        });
        self.playback_ctl.midi.sync_shown = shown;
    }

    /// Sets the page's tempo, unless the sync sets it.
    pub(crate) fn set_tempo(&mut self, bpm: u32) {
        if self.tempo_locked() {
            return;
        }
        // The page's tempo, in the score tab the start tempo or the open
        // picker's bar, one undo step per opening of the picker (#385).
        self.pick_tempo(bpm);
    }

    /// The tempo as the cards and the transport show it, with its label: the
    /// sync's tempo with a marker while the sync sets it, else the ramp's tempo
    /// while a ramp runs, else the setting.
    pub(crate) fn tempo_text(&self) -> (&'static str, String) {
        if let Some(shown) = self.sync_tempo() {
            let marker = if shown.lost { "Lost" } else { "Sync" };
            return ("BPM", format!("{} {marker}", shown.bpm));
        }
        // The page's tempo (the score's start tempo in the score tab); while
        // playing, the tempo of the bar being played, ramp included, wherever
        // it differs from it (#385).
        let page = self.page_bpm(self.document());
        match self.played_bar_bpm().filter(|&bpm| bpm != page) {
            Some(bpm) => ("BPM now", bpm.to_string()),
            None => ("BPM", page.to_string()),
        }
    }

    /// Lists the ports and steers the playback; see [`Self::sync_frame`].
    fn sync_steer(&mut self, now: f64) {
        if self.playback_ctl.midi.sync_input.is_none() {
            return;
        }
        if now - self.playback_ctl.midi.sync_listed_at >= LIST_EVERY_S {
            self.sync_refresh(now);
        }
        let Some(input) = self.playback_ctl.midi.sync_input.as_ref() else {
            return;
        };
        let events = input.drain_transport();
        let running = input.running();
        let clock_bpm = f64::from(input.bpm());

        for event in events {
            let playing = self.playback_ctl.transport_state == TransportState::Playing;
            let plan = event_plan(event, playing);
            if plan.stop {
                // The device stopped, not the user's play button: as every
                // other caller (#385).
                self.stop_transport(crate::StopReason::Other);
            }
            // Only a Stop ends following; a Start or Continue begins it.
            self.playback_ctl.midi.sync_following = event != Transport::Stop;
            if plan.start {
                self.start_playback();
            }
            self.playback_ctl.midi.sync_seek_now = match event {
                Transport::Start => false,
                _ => plan.seek_now,
            };
            self.playback_ctl.midi.sync_settle_until = match event {
                Transport::Stop => None,
                _ => Some(now + SETTLE_LIMIT_S),
            };
            // A play can be refused (a drum map is open): then nothing follows.
            if self.playback_ctl.transport_state != TransportState::Playing {
                self.playback_ctl.midi.sync_following = false;
            }
        }
        // Playback stopped from the app: the sync stops following too.
        if self.playback_ctl.transport_state != TransportState::Playing {
            self.playback_ctl.midi.sync_following = false;
        }

        let Some(input) = self.playback_ctl.midi.sync_input.as_ref() else {
            return;
        };
        let following = self.playback_ctl.midi.sync_following;
        let lost = self.playback_ctl.midi.sync_lost;
        let plan_bpm = f64::from(self.played_bpm());
        let loop_start = playback_clock::loop_start(&self.score_timing());
        let seek_now = self.playback_ctl.midi.sync_seek_now;
        let driven = following && !lost && running;
        if !following {
            // Off the sync's tempo: the ramp and the score's tempo apply again.
            self.playback_ctl.midi.sync_ratio = None;
            if let Some(audio) = self.playback_ctl.audio.as_mut() {
                audio.set_sync_tempo(None);
            }
            return;
        }
        let Some(audio) = self.playback_ctl.audio.as_mut() else {
            return;
        };
        // Lost or not running: the last tempo goes on, and nothing is steered.
        if !driven {
            return;
        }
        // A Continue's position is not known until the first pulse after it: the
        // seek waits for that pulse, and the cursor keeps its last tempo until then.
        if seek_now && !input.has_pulse() {
            return;
        }
        let Some(timed) = audio.playback_timed() else {
            return;
        };
        let loop_ticks = timed.loop_ticks as f64;
        if loop_ticks <= 0.0 {
            return;
        }
        // The cursor is compared with the clock at the time its sample plays,
        // so a click lands on the clock's beat; without the output's playout
        // times, the clock is read at this frame.
        let at = timed.playout.unwrap_or(now);
        let Some(q) = input.quarters_at(at) else {
            return;
        };
        let target = target_tick(loop_start, q, loop_ticks);
        let step = follow(target, timed.tick, loop_ticks, clock_bpm, plan_bpm);
        let settling = self.playback_ctl.midi.sync_settle_until.is_some_and(|until| now < until);
        let steer = Steer { target, cursor: timed.tick, loop_start, loop_ticks, clock_bpm };
        let (seek, settled) = steer_seek(seek_now, timed.seek_pending, settling, &steer, step.seek);
        if settled {
            self.playback_ctl.midi.sync_settle_until = None;
        }
        if let Some(to) = seek {
            // A Continue's seek lands on its tick as it is (a beat, see `steer_seek`),
            // so the beat's click plays at the landing; the others are anchored.
            if seek_now {
                audio.seek(to);
            } else {
                audio.seek_at(to, at);
            }
            self.playback_ctl.midi.sync_seek_now = false;
        }
        audio.set_sync_tempo(Some(step.ratio));
        self.playback_ctl.midi.sync_ratio = Some(step.ratio);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks of one 4/4 bar of the score's grid: four quarter notes.
    fn bar_ticks() -> f64 {
        4.0 * ticks_per_quarter()
    }

    #[test]
    fn the_target_wraps_inside_the_loop() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 8.0 * tpq;
        let start = 100.0;
        // Two quarters after the start.
        assert!((target_tick(start, 2.0, loop_ticks) - (start + 2.0 * tpq)).abs() < 1e-6);
        // Ten quarters: the loop is eight, so two are left.
        assert!((target_tick(start, 10.0, loop_ticks) - (start + 2.0 * tpq)).abs() < 1e-6);
    }

    #[test]
    fn the_loop_error_takes_the_short_way_round() {
        let loop_ticks = 1000.0;
        assert_eq!(loop_error(10.0, 990.0, loop_ticks), 20.0);
        assert_eq!(loop_error(990.0, 10.0, loop_ticks), -20.0);
        assert_eq!(loop_error(500.0, 0.0, loop_ticks), 500.0);
    }

    #[test]
    fn at_the_clock_tempo_and_position_the_ratio_is_the_tempo_ratio() {
        let f = follow(1000.0, 1000.0, 8.0 * ticks_per_quarter(), 90.0, 120.0);
        assert_eq!(f.seek, None);
        assert!((f.ratio - 0.75).abs() < 1e-12, "{}", f.ratio);
    }

    #[test]
    fn a_cursor_behind_the_clock_is_hurried_by_a_bounded_trim() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 8.0 * tpq;
        // Three hundredths of a beat behind: the trim closes PHASE_GAIN of it
        // per beat, unclamped at this size.
        let behind = follow(tpq, tpq - 0.03 * tpq, loop_ticks, 120.0, 120.0);
        assert_eq!(behind.seek, None);
        assert!((behind.ratio - (1.0 + PHASE_GAIN * 0.03)).abs() < 1e-9, "{}", behind.ratio);
        // Ahead of the clock: slowed by the same amount.
        let ahead = follow(tpq, tpq + 0.03 * tpq, loop_ticks, 120.0, 120.0);
        assert!((ahead.ratio - (1.0 - PHASE_GAIN * 0.03)).abs() < 1e-9);
        // A small error at most the trim: never more than MAX_TRIM away from the tempo.
        let limit = follow(tpq, tpq - 0.2 * tpq, loop_ticks, 120.0, 120.0);
        assert!((limit.ratio - 1.0).abs() <= MAX_TRIM + 1e-12, "{}", limit.ratio);
    }

    #[test]
    fn a_large_error_jumps_the_cursor_to_the_clock() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 8.0 * tpq;
        let f = follow(3.0 * tpq, 0.0, loop_ticks, 120.0, 120.0);
        assert_eq!(f.seek, Some(3.0 * tpq));
        assert!((f.ratio - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_error_is_taken_round_the_loop_for_the_snap_too() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 8.0 * tpq;
        // The clock is at the loop's start, the cursor a tenth of a beat
        // before it round the loop: a steer, not a jump across the loop.
        let f = follow(0.0, 7.9 * tpq, loop_ticks, 120.0, 120.0);
        assert_eq!(f.seek, None);
        assert!(f.ratio > 1.0, "{}", f.ratio);
    }

    #[test]
    fn the_tempo_ratio_is_kept_in_range() {
        let f = follow(0.0, 0.0, 8.0 * ticks_per_quarter(), 1000.0, 60.0);
        assert_eq!(f.ratio, RATIO_RANGE.1);
        let f = follow(0.0, 0.0, 8.0 * ticks_per_quarter(), 1.0, 120.0);
        assert_eq!(f.ratio, RATIO_RANGE.0);
    }

    #[test]
    fn a_bar_is_four_quarters_of_the_grid() {
        assert_eq!(bar_ticks(), 4.0 * ticks_per_quarter());
    }

    #[test]
    fn start_plays_from_the_beginning_and_restarts_a_running_play() {
        assert_eq!(
            event_plan(Transport::Start, false),
            EventPlan { stop: false, start: true, seek_now: false }
        );
        assert_eq!(
            event_plan(Transport::Start, true),
            EventPlan { stop: true, start: true, seek_now: false }
        );
    }

    #[test]
    fn continue_plays_on_from_the_position_and_leaves_a_running_play_running() {
        assert_eq!(
            event_plan(Transport::Continue, false),
            EventPlan { stop: false, start: true, seek_now: true }
        );
        assert_eq!(
            event_plan(Transport::Continue, true),
            EventPlan { stop: false, start: false, seek_now: true }
        );
    }

    #[test]
    fn stop_stops_a_running_play_and_does_nothing_else() {
        assert_eq!(
            event_plan(Transport::Stop, true),
            EventPlan { stop: true, start: false, seek_now: false }
        );
        assert_eq!(
            event_plan(Transport::Stop, false),
            EventPlan { stop: false, start: false, seek_now: false }
        );
    }

    #[test]
    fn the_saved_port_is_connected_when_it_is_listed_and_not_connected() {
        assert_eq!(port_step(Some("p"), false, Some(2)), PortStep::Connect(2));
        assert_eq!(port_step(Some("p"), true, Some(2)), PortStep::Keep);
    }

    #[test]
    fn a_saved_port_that_is_not_listed_is_lost_while_connected_and_kept_while_away() {
        assert_eq!(port_step(Some("p"), true, None), PortStep::Lost);
        assert_eq!(port_step(Some("p"), false, None), PortStep::Keep);
    }

    #[test]
    fn off_disconnects_and_nothing_saved_keeps_nothing_to_do() {
        assert_eq!(port_step(None, true, None), PortStep::Off);
        assert_eq!(port_step(None, false, None), PortStep::Keep);
    }

    #[test]
    fn a_settle_seek_lands_on_the_clock_when_it_skips_and_repeats_no_click() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 64.0 * tpq;
        // Eighty-five milliseconds behind at 120 bpm: the clock's beat 1 is
        // ahead of the cursor, and no click lies between them.
        let cursor = tpq * 0.83;
        let target = tpq;
        assert_eq!(settle_step(target, cursor, 0.0, loop_ticks, 120.0), Settle::Seek(target));
        // A move back over no click (both past beat 1, none between): seeks.
        assert_eq!(
            settle_step(tpq * 1.2, tpq * 1.5, 0.0, loop_ticks, 120.0),
            Settle::Seek(tpq * 1.2)
        );
    }

    #[test]
    fn a_settle_is_done_within_the_threshold_and_holds_over_a_click() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 64.0 * tpq;
        // 1.5 ms behind at 120 bpm (2 ms is 0.004 beats): done, no seek.
        let near = settle_step(tpq, tpq - 0.003 * tpq, 0.0, loop_ticks, 120.0);
        assert_eq!(near, Settle::Done);
        // The target lies past beat 1 from a cursor before it: that click
        // would be skipped, so the seek waits for the cursor to pass it.
        let skip = settle_step(tpq * 1.1, tpq * 0.9, 0.0, loop_ticks, 120.0);
        assert_eq!(skip, Settle::Hold);
        // A move back to before beat 1, from past it: that click would play twice.
        let repeat = settle_step(tpq * 1.0, tpq * 1.1, 0.0, loop_ticks, 120.0);
        assert_eq!(repeat, Settle::Hold);
    }

    #[test]
    fn a_settle_error_beyond_a_snap_seeks_whatever_clicks_it_crosses() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 64.0 * tpq;
        assert_eq!(settle_step(0.3 * tpq, 0.0, 0.0, loop_ticks, 120.0), Settle::Seek(0.3 * tpq));
    }

    #[test]
    fn a_seek_is_held_while_one_is_in_flight_and_a_continue_always_seeks() {
        let tpq = ticks_per_quarter();
        let loop_ticks = 64.0 * tpq;
        let behind = |pending, settling| {
            let at = Steer {
                target: tpq,
                cursor: tpq * 0.83,
                loop_start: 0.0,
                loop_ticks,
                clock_bpm: 120.0,
            };
            steer_seek(false, pending, settling, &at, None)
        };
        assert_eq!(behind(true, true), (None, false));
        assert_eq!(behind(false, true), (Some(tpq), false));
        // Settled: the steady snap decides, and nothing else.
        assert_eq!(behind(false, false), (None, false));
        let at = |target, cursor| Steer {
            target,
            cursor,
            loop_start: 0.0,
            loop_ticks,
            clock_bpm: 120.0,
        };
        let snap = steer_seek(false, false, false, &at(tpq, 0.0), Some(tpq));
        assert_eq!(snap, (Some(tpq), false));
        // A Continue seeks even with one in flight, to the beat at or before the target.
        let cont = steer_seek(true, true, true, &at(tpq, 0.0), None);
        assert_eq!(cont, (Some(tpq), false));
        let just_after = steer_seek(true, false, false, &at(1.055 * tpq, 0.0), None);
        assert_eq!(just_after, (Some(tpq), false));
        // Within the threshold while settling: the phase is over.
        let done = steer_seek(false, false, true, &at(tpq, tpq), None);
        assert_eq!(done, (None, true));
    }

    /// The late stream start, simulated at block granularity: the audio renders
    /// `BLOCK` samples per block from wall time 0 (the Start), its output plays
    /// each sample `latency` later, the clock is at beat k at wall time k / 2
    /// (120 bpm), and a frame runs every 16 ms with the same decisions as
    /// `sync_frame`. The seek lands as `Audio::seek_at` makes it land: at the
    /// playout of the block it applies at.
    mod sim {
        use super::*;

        const RATE: f64 = 48_000.0;
        const BLOCK: usize = 1024;
        const BPM: f64 = 120.0;
        const FRAME_S: f64 = 0.016;

        struct Run {
            /// The playout times of the clicks of beats 0..=BEATS, one per fire.
            fires: Vec<Vec<f64>>,
            /// Seeks made in all, and after the phase was over.
            seeks: usize,
            seeks_after_done: usize,
            /// When the settle phase was over (wall time).
            done_at: Option<f64>,
        }

        const BEATS: usize = 10;

        fn simulate(latency: f64, seconds: f64) -> Run {
            let tpq = ticks_per_quarter();
            let loop_ticks = 64.0 * tpq;
            let loop_start = 0.0;
            let playout = |sample: usize| latency + sample as f64 / RATE;
            let ticks_per_sec = |ratio: f64| tpq * BPM / 60.0 * ratio;

            let blocks = (seconds * RATE / BLOCK as f64).ceil() as usize;
            let mut cursor = loop_start;
            let mut ratio = 1.0;
            let mut settle_until = Some(SETTLE_LIMIT_S);
            let mut requested = 0u64;
            let mut applied = 0u64;
            // The seek in flight: its target and the time it is for.
            let mut in_flight: Option<(f64, f64)> = None;
            // The published cursor and its playout time.
            let mut fires = vec![Vec::new(); BEATS + 1];
            let (mut seeks, mut seeks_after_done, mut done_at) = (0, 0, None);
            let mut next_frame = 0.0;

            for b in 0..blocks {
                let first = b * BLOCK;
                // The audio applies a seek at the block's start.
                let mut c = cursor;
                if let Some((target, at)) = in_flight.take() {
                    c = target + (playout(first) - at) * ticks_per_sec(ratio);
                    applied += 1;
                }
                // The published cursor: its playout, and the sample's.
                let published = (c, playout(first));
                for j in 0..BLOCK {
                    let sample = first + j;
                    let next = c + ticks_per_sec(ratio) / RATE;
                    // The clicks of the beats the cursor crosses in this sample.
                    let mut k = (c / tpq - 1e-9).ceil();
                    while k * tpq < next {
                        if (k as usize) <= BEATS {
                            fires[k as usize].push(playout(sample));
                        }
                        k += 1.0;
                    }
                    c = next;
                }
                cursor = c;

                // The frames until the next block read the published cursor.
                let next_block = (first + BLOCK) as f64 / RATE;
                while next_frame < next_block {
                    let (cursor_pub, at) = published;
                    let clock_beats = at * BPM / 60.0;
                    let target = target_tick(loop_start, clock_beats, loop_ticks);
                    let step = follow(target, cursor_pub, loop_ticks, BPM, BPM);
                    let settling = settle_until.is_some_and(|until| next_frame < until);
                    let steer = Steer {
                        target,
                        cursor: cursor_pub,
                        loop_start,
                        loop_ticks,
                        clock_bpm: BPM,
                    };
                    let (seek, settled) =
                        steer_seek(false, requested > applied, settling, &steer, step.seek);
                    if settled {
                        settle_until = None;
                        done_at = Some(next_frame);
                    }
                    if let Some(to) = seek {
                        requested += 1;
                        in_flight = Some((to, at));
                        seeks += 1;
                        if done_at.is_some() {
                            seeks_after_done += 1;
                        }
                    }
                    ratio = step.ratio;
                    next_frame += FRAME_S;
                }
            }
            Run { fires, seeks, seeks_after_done, done_at }
        }

        fn check(latency: f64) {
            let run = simulate(latency, 6.0);
            // Beat k's click is due at wall time k / 2 (120 bpm); beat 0's is
            // late by the output latency, and no beat plays twice or not at all.
            let mut errors_ms = Vec::new();
            for (k, fires) in run.fires.iter().enumerate().skip(1) {
                assert_eq!(fires.len(), 1, "beat {k} fired {} times", fires.len());
                errors_ms.push((fires[0] - k as f64 / 2.0) * 1000.0);
            }
            println!(
                "latency {} ms: beat 0 at {:.1} ms, errors (ms) {:?}, seeks {}, done at {:?}",
                latency * 1000.0,
                run.fires[0][0] * 1000.0,
                errors_ms.iter().map(|e| (e * 10.0).round() / 10.0).collect::<Vec<_>>(),
                run.seeks,
                run.done_at,
            );
            assert!(errors_ms[0].abs() < 5.0 && errors_ms[1].abs() < 5.0, "{errors_ms:?}");
            assert!(errors_ms.iter().all(|e| e.abs() < 5.0), "{errors_ms:?}");
            assert!(run.seeks >= 1 && run.seeks <= 2, "{} seeks", run.seeks);
            assert_eq!(run.seeks_after_done, 0);
            assert!(run.done_at.is_some_and(|t| t < SETTLE_LIMIT_S));
        }

        #[test]
        fn a_late_stream_start_at_40_ms_snaps_onto_the_clock_once() {
            check(0.040);
        }

        #[test]
        fn a_late_stream_start_at_90_ms_snaps_onto_the_clock_once() {
            check(0.090);
        }
    }

    #[test]
    fn the_synced_tempo_is_the_played_tempo_at_the_ratio_rounded_as_bpm_is() {
        assert_eq!(synced_bpm(120, 1.25), 150);
        assert_eq!(synced_bpm(100, 1.004), 100);
        assert_eq!(synced_bpm(101, 0.5), 51);
    }

    #[test]
    fn the_shown_tempo_changes_at_most_every_quarter_second() {
        let first = shown_sync_bpm(None, 10.0, 120);
        assert_eq!(first, Some((10.0, 120)));
        // A flicker within the quarter second is not shown.
        assert_eq!(shown_sync_bpm(first, 10.1, 121), Some((10.0, 120)));
        assert_eq!(shown_sync_bpm(first, 10.1, 120), Some((10.0, 120)));
        // After it, the new value is.
        assert_eq!(shown_sync_bpm(first, 10.25, 121), Some((10.25, 121)));
    }

    fn app_at(bpm: u32) -> Grooph {
        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.tab_playback_mut().bpm = bpm;
        app
    }

    /// The clock drives the tempo at `ratio`, as `sync_frame` leaves it.
    fn drive(app: &mut Grooph, ratio: f64, lost: bool) {
        app.playback_ctl.midi.sync_following = true;
        app.playback_ctl.midi.sync_ratio = Some(ratio);
        app.playback_ctl.midi.sync_lost = lost;
        app.sync_show(0.0);
    }

    #[test]
    fn without_sync_the_stored_tempo_is_shown_and_the_controls_change_it() {
        let mut app = app_at(120);
        app.sync_show(0.0);
        assert_eq!(app.tempo_text(), ("BPM", "120".to_owned()));
        assert!(!app.tempo_locked());
        app.set_tempo(130);
        assert_eq!(app.tab_playback().bpm, 130);
        // The metronome's transport steps its own setting (the tab's, here).
        app.step_bpm(1);
        assert_eq!(app.playback_ctl.settings.metronome.bpm, 131);
    }

    #[test]
    fn while_the_clock_drives_the_clock_tempo_is_shown_and_the_controls_are_read_only() {
        let mut app = app_at(120);
        drive(&mut app, 1.25, false);
        assert_eq!(app.tempo_text(), ("BPM", "150 Sync".to_owned()));
        assert!(app.tempo_locked());
        // Neither the picker nor the transport changes the stored tempo.
        app.set_tempo(90);
        assert_eq!(app.tab_playback().bpm, 120);
        let stored = app.playback_ctl.settings.metronome.bpm;
        app.step_bpm(1);
        assert_eq!(app.playback_ctl.settings.metronome.bpm, stored);
    }

    #[test]
    fn after_the_port_is_lost_the_last_tempo_is_shown_as_lost_and_stays_read_only() {
        let mut app = app_at(120);
        drive(&mut app, 1.25, true);
        assert_eq!(app.tempo_text(), ("BPM", "150 Lost".to_owned()));
        assert!(app.tempo_locked());
        app.set_tempo(90);
        assert_eq!(app.tab_playback().bpm, 120);
    }

    #[test]
    fn when_the_sync_ends_the_stored_tempo_is_shown_again() {
        let mut app = app_at(120);
        drive(&mut app, 1.25, false);
        app.playback_ctl.midi.sync_following = false;
        app.playback_ctl.midi.sync_ratio = None;
        app.sync_show(1.0);
        assert_eq!(app.tempo_text(), ("BPM", "120".to_owned()));
        assert!(!app.tempo_locked());
    }
}
