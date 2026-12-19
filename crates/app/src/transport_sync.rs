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
        let at_steer = timed.playout.unwrap_or(now);
        let at_seek = timed.playout_seek.unwrap_or(now);
        let Some(q) = input.quarters_at(at_steer) else {
            return;
        };
        let target = target_tick(loop_start, q, loop_ticks);
        let step = follow(target, timed.tick, loop_ticks, clock_bpm, plan_bpm);
        if seek_now || step.seek.is_some() {
            // A seek takes effect at the next block: the clock is read at its playout.
            let q_seek = input.quarters_at(at_seek).unwrap_or(q);
            audio.seek(target_tick(loop_start, q_seek, loop_ticks));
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
