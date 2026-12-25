use crate::accuracy::AccuracyState;
use crate::documents::{Document, Documents};
use crate::generator::GeneratorState;
use crate::guide::AnchorFlash;
use crate::library::PatternLibrary;
use crate::metronome_view::MetronomeState;
use crate::persist::StateBackup;
use crate::pickers::Picker;
use crate::platform::PlatformRuntime;
use crate::play_along::PlayAlongState;
use crate::settings::{ChordSettings, DeviceSettings, FeedbackSettings, TabPlayback, ViewSettings};
use crate::shell::ShellState;
use crate::{Host, Mode, TransportState};
use eframe::egui::TextStyle;
use eframe::egui::emath::{ease_in_ease_out, lerp};
use eframe::epaint::FontId;
use grooph_audio::GapMute;
use grooph_audio::{Audio, AudioSettings};
use grooph_link::SharedLink;
use grooph_measure::tap_tempo::TapTempo;
use grooph_measure::{Instrument, Measure};
use grooph_mic::MicInput;
use grooph_midi::MidiInput;
use std::collections::HashMap;

#[derive(Default)]
pub(crate) struct AudioConfig {
    /// Sounds and volumes (the mixer). The metronome's click bars are its
    /// document's (see [`crate::metronome_bars`]).
    pub(crate) settings: AudioSettings,
}

pub(crate) struct LayoutSettings {
    pub(crate) width_cap_factor: f32,
    pub(crate) stem_length_factor: f32,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self { width_cap_factor: 0.1, stem_length_factor: 0.9 }
    }
}

/// Whether the audio engine is playing the count-in bar, as seen by the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum CountInState {
    /// No count-in: the score is playing.
    #[default]
    Off,
    /// Playback started with count-in enabled; waiting for the audio engine to
    /// report the count-in (negative position). `since` is the UI time.
    Waiting { since: f64 },
    /// Audio reports the count-in bar.
    Active,
    /// The engine is past the count-in; its first downbeat is heard at
    /// `at` (UI time), the output latency later. Timed, not read from the
    /// engine's position, which may go round a loop shorter than the latency.
    Heard { at: f64 },
}

impl CountInState {
    /// The count-in bar is being heard: playing, or still on its way out.
    pub(crate) fn counting(self) -> bool {
        matches!(self, CountInState::Active | CountInState::Heard { .. })
    }
}

/// Give up waiting for the audio engine to report a count-in after this long
/// (no audio device, engine failed to start).
pub(crate) const COUNT_IN_WAIT_TIMEOUT_S: f64 = 0.5;

#[derive(Default)]
pub(crate) struct PlaybackState {
    /// Cursor position in **global ticks** across the entire score loop.
    pub(crate) smooth_tick: f64,
    /// Like `smooth_tick`, but not held during the count-in (which it
    /// wraps into the loop), for the metronome ring.
    pub(crate) heard_tick: f64,
    pub(crate) last_update: Option<f64>,
    /// The cursor waited for the output to start playing, see
    /// `Audio::is_starting`.
    pub(crate) waited_for_output: bool,
    pub(crate) flash_intensity: f32,
    /// Last (measure_idx, primary_beat_in_measure) playback reached; the flash
    /// fires when it changes. Tracks both axes so the flash fires once per
    /// primary beat in every measure, not only when the beat number changes.
    pub(crate) last_primary_beat: Option<(usize, u32)>,
    /// Bars played since the start, the first being 0, for the guide's
    /// "every second bar" (endless mode renumbers the measures).
    pub(crate) bars_played: u64,
    /// Measure and local tick played in the last frame, to count
    /// `bars_played`.
    pub(crate) guide_bar: Option<(usize, f64)>,
    /// Last guide anchor reached.
    pub(crate) anchor: Option<AnchorFlash>,
    pub(crate) count_in: CountInState,
    /// Tempo the ramp reached in the bar being played; `None` without a ramp.
    pub(crate) ramp_bpm: Option<u32>,
    /// The ramp tempo last heard: last played on a bar before the score's
    /// first tempo change, the only bars the ramp scales (#385). What
    /// "Keep the reached tempo" keeps once the bar being played is a later one.
    pub(crate) heard_ramp_bpm: Option<u32>,
    /// The gap click silences the bar being played.
    pub(crate) bar_muted: bool,
    /// What it silences there: all of it, or one layer of the metronome
    /// (the click bar or the counter rhythm).
    pub(crate) bar_mute: GapMute,
    /// Vertical scroll that follows the playback cursor from row to row.
    pub(crate) scroll: ScrollTween,
    /// Distance from one row of the staff to the next, as last drawn.
    pub(crate) row_pitch: f32,
    /// Rows scrolled out of view above, as last drawn (endless mode drops
    /// them).
    pub(crate) rows_above_view: usize,
    /// The rows above were removed since the last frame: the scroll area
    /// takes the shifted offset right away, or it would show the content
    /// moved up a row for a frame.
    pub(crate) rows_removed: bool,
    /// The chord progression's bar that the score's first measure plays
    /// now: the bar the audio plays, less the measure the cursor is in (see
    /// `crate::measure_panel::chords_from`). 0 when nothing plays.
    pub(crate) chords_from: isize,
}

impl PlaybackState {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// The score hasn't started yet (count-in pending or playing).
    pub(crate) fn counting_in(&self) -> bool {
        self.count_in != CountInState::Off
    }

    /// Fire the staff flash when playback reaches `beat` (measure, beat in
    /// the measure). Like the guide's anchors: nothing during the count-in,
    /// so the first flash is the score's first downbeat.
    pub(crate) fn reach_flash_beat(&mut self, beat: (usize, u32), enabled: bool) {
        if self.counting_in() || self.last_primary_beat == Some(beat) {
            return;
        }
        self.last_primary_beat = Some(beat);
        if enabled {
            self.flash_intensity = 1.0;
        }
    }

    /// The bar being played silences the click bar (alone or with the rest).
    pub(crate) fn click_bar_muted(&self) -> bool {
        self.bar_muted && self.bar_mute != GapMute::Counter
    }

    /// The bar being played silences the counter rhythm (alone or with the
    /// rest).
    pub(crate) fn counter_muted(&self) -> bool {
        self.bar_muted && self.bar_mute != GapMute::ClickBar
    }

    /// How strongly the staff flash shows now. Dark in a bar whose click bar
    /// is silent, like the anchors; it flashes on while only the counter
    /// rhythm is. Checked when drawn, not when the beat is reached, as
    /// `bar_muted` can trail the cursor into the next bar by a frame.
    pub(crate) fn flash_shown(&self) -> f32 {
        if self.click_bar_muted() { 0.0 } else { self.flash_intensity }
    }
}

/// How long the score takes to scroll one row further while playing; a
/// longer jump (back to the top on a loop) takes up to [`SCROLL_TWEEN_MAX_S`].
const SCROLL_TWEEN_MIN_S: f64 = 0.35;
const SCROLL_TWEEN_MAX_S: f64 = 0.6;
/// Scroll speed (points per second) past which a jump takes longer than the
/// minimum.
const SCROLL_TWEEN_POINTS_PER_S: f32 = 1000.0;

/// Eases the scroll offset toward the playing row instead of jumping there,
/// so the rows glide up when the cursor wraps to the next one.
#[derive(Default)]
pub(crate) struct ScrollTween {
    /// `None` until playback first scrolls: the first offset is taken as is.
    state: Option<TweenState>,
}

#[derive(Clone, Copy)]
struct TweenState {
    from: f32,
    to: f32,
    start: f64,
    duration: f64,
}

impl TweenState {
    fn value_at(&self, now: f64) -> f32 {
        if self.duration <= 0.0 {
            return self.to;
        }
        let t = ((now - self.start) / self.duration).clamp(0.0, 1.0) as f32;
        lerp(self.from..=self.to, ease_in_ease_out(t))
    }
}

impl ScrollTween {
    /// The offset to show at `now` while heading for `target`. A new target
    /// starts a fresh tween from wherever the scroll is right now.
    pub(crate) fn update(&mut self, target: f32, now: f64) -> f32 {
        let Some(state) = &mut self.state else {
            self.state = Some(TweenState { from: target, to: target, start: now, duration: 0.0 });
            return target;
        };
        if (state.to - target).abs() > 0.5 {
            let from = state.value_at(now);
            let duration = f64::from((target - from).abs() / SCROLL_TWEEN_POINTS_PER_S)
                .clamp(SCROLL_TWEEN_MIN_S, SCROLL_TWEEN_MAX_S);
            *state = TweenState { from, to: target, start: now, duration };
        }
        state.value_at(now)
    }

    /// The offset at `now`, without a new target.
    pub(crate) fn value_at(&self, now: f64) -> Option<f32> {
        self.state.map(|state| state.value_at(now))
    }

    /// Move the whole tween by `delta`, e.g. when rows above it were removed
    /// and the content moved up by as much: the view stays where it was.
    pub(crate) fn shift(&mut self, delta: f32) {
        if let Some(state) = &mut self.state {
            state.from += delta;
            state.to += delta;
        }
    }
}

#[derive(Default)]
pub(crate) struct MidiState {
    pub(crate) input: Option<MidiInput>,
    pub(crate) available_ports: Vec<String>,
    /// MIDI out (see `crate::midi_out`): the output the chords go to, shared
    /// with the audio's chord sink. `None` where there is no output.
    pub(crate) output: Option<crate::midi_out::SharedOutput>,
    /// The output's ports as last listed.
    pub(crate) output_ports: Vec<grooph_midi::MidiOutPort>,
    /// The chord sink the audio has: its channel and velocity as sent, `None`
    /// while it has none. Reset when the audio is made anew.
    pub(crate) output_applied: Option<(u8, u8)>,
    /// The drum setting the audio has (see [`crate::midi_out::DrumKey`]).
    pub(crate) drum_applied: Option<crate::midi_out::DrumKey>,
    /// The output the drum notes go to, when they have a port of their own
    /// (see `MidiOutSettings::drum_port`). `None` where there is no output.
    pub(crate) drum_output: Option<crate::midi_out::SharedOutput>,
    /// Why the last drum port connect failed, shown in the picker.
    pub(crate) drum_output_error: Option<String>,
    /// The saved port is to be connected once ports can be listed (on the web,
    /// after access is granted).
    pub(crate) output_pending: bool,
    /// Why the last connect failed, shown in the picker.
    pub(crate) output_error: Option<String>,
    /// The port the transport sync is received from (see `crate::transport_sync`),
    /// `None` where there is no MIDI at all.
    pub(crate) sync_input: Option<grooph_midi::MidiSyncInput>,
    /// The sync ports as last listed: id and name.
    pub(crate) sync_ports: Vec<(String, String)>,
    /// When the sync ports were last listed, on the app clock.
    pub(crate) sync_listed_at: f64,
    /// The saved sync port is not there: the transport goes on at its last tempo.
    pub(crate) sync_lost: bool,
    /// Started by the device's transport, and not stopped since: the device
    /// sets the playback (no count-in, the clock steers the cursor).
    pub(crate) sync_following: bool,
    /// A Continue came: the cursor moves to the device's position at the next frame.
    pub(crate) sync_seek_now: bool,
    /// Until when the cursor is settled onto the device's beats after a Start
    /// or Continue (see `transport_sync::settle_step`); `None` once settled.
    pub(crate) sync_settle_until: Option<f64>,
    /// The tempo ratio the audio runs at under the sync, if it is set.
    pub(crate) sync_ratio: Option<f64>,
    /// The tempo shown under the sync, and when it last changed (app clock).
    pub(crate) sync_shown: Option<(f64, u32)>,
    /// Why the last sync connect failed, shown in the picker.
    pub(crate) sync_error: Option<String>,
}

/// Microphone hit input. Open only while it is needed: in use, the
/// microphone changes how phones route and play audio.
#[derive(Default)]
pub(crate) struct MicState {
    pub(crate) input: Option<MicInput>,
    /// The settings show the level meter: keep listening until then (clock
    /// seconds).
    pub(crate) monitor_until: f64,
    /// Level shown by the meter (dBFS); falls back slowly after a peak.
    pub(crate) level_db: f32,
    /// The host was asked for microphone access since the microphone was
    /// last wanted, so it is not asked again until then.
    pub(crate) permission_asked: bool,
}

/// Score editing surface: the three pages' documents, the one being edited,
/// the library and pre-built button thumbnails. Mutated by tools and the
/// time-signature dialog; read by the rendering pipeline.
pub(crate) struct EditorState {
    /// The page whose document is shown, edited and played (also behind
    /// the More screen); see [`crate::documents`].
    pub(crate) document: Document,
    /// The metronome's, Practice's and the score tab's documents.
    pub(crate) docs: Documents,
    /// Prebuilt measures for note/rest/tuplet tool buttons to avoid per-frame
    /// reconstruction.
    pub(crate) button_measures: HashMap<crate::tools::ToolId, Measure>,
    /// The instrument picked in the kit's palette or by a tap on its head:
    /// the tools write and change its heads (see `Grooph::edit_instrument`).
    pub(crate) instrument: Instrument,
    /// How the editors write: the voicing of a new drum groove. Persisted.
    pub(crate) settings: crate::settings::EditorSettings,
    /// User-saved, named patterns (score + tempo), the score tab's.
    /// Persisted across sessions.
    pub(crate) library: PatternLibrary,
    /// Rhythm generator settings and endless-mode state.
    pub(crate) generator: GeneratorState,
    /// The metronome tab's meter and what the pointer is on.
    pub(crate) metronome: MetronomeState,
    /// Saved state that did not restore completely, kept under a backup key
    /// at the next save.
    pub(crate) state_backup: Option<StateBackup>,
}

/// Realtime playback subsystem: transport, tempo, audio engine, MIDI input,
/// microphone and tap input, and the accuracy tracker that ties hits to score onsets.
pub(crate) struct PlaybackController {
    pub(crate) transport_state: TransportState,
    /// Tempo, count-in, swing, the metronome trainer and the click, of
    /// each page (see [`crate::Grooph::tab_playback`]).
    pub(crate) settings: TabPlayback,
    pub(crate) audio: Option<Audio>,
    pub(crate) audio_cfg: AudioConfig,
    /// Output latency and the MIDI input port.
    pub(crate) devices: DeviceSettings,
    /// How the chord progression sounds (the picker's, saved).
    pub(crate) chords: ChordSettings,
    /// Timing feedback, beat flash and play-along input.
    pub(crate) feedback: FeedbackSettings,
    pub(crate) playback: PlaybackState,
    pub(crate) accuracy: AccuracyState,
    pub(crate) midi: MidiState,
    pub(crate) mic: MicState,
    pub(crate) play_along: PlayAlongState,
    /// The loop range still played after the document's changed.
    pub(crate) loop_play: crate::loop_range::LoopPlayback,
}

/// UI shell state, one group per feature besides the mode and the platform
/// glue. A new field goes into its feature's group, or a new group.
pub(crate) struct UiShell {
    pub(crate) mode: Mode,
    pub(crate) platform: PlatformRuntime,
    pub(crate) fonts: Fonts,
    pub(crate) layout: LayoutSettings,
    /// Counting, sticking, guide and the score tab switch.
    pub(crate) view: ViewSettings,
    pub(crate) staff: StaffView,
    pub(crate) library: LibraryUi,
    pub(crate) dialogs: Dialogs,
    pub(crate) shell: ShellState,
    /// Share sheet and permissions of the app around this one (Android).
    pub(crate) host: Option<Box<dyn Host>>,
    /// `Some` when the app runs embedded in a chat (see [`crate::embed`]).
    pub(crate) embed: Option<crate::embed::Embed>,
}

/// The music font and the text sizes the style scales.
pub(crate) struct Fonts {
    pub(crate) music_font_id: FontId,
    pub(crate) font_bump: f32,
    pub(crate) baseline_dark: Option<Vec<(TextStyle, f32)>>,
    pub(crate) baseline_light: Option<Vec<(TextStyle, f32)>>,
}

/// The staff on screen: its size, what it follows and how it is touched.
pub(crate) struct StaffView {
    /// The window is phone-sized: the staff packs its notes tighter. Set
    /// every frame.
    pub(crate) narrow_screen: bool,
    /// Em the staff was last drawn at, so the metronome ring's hand is as
    /// wide as the playback cursor.
    pub(crate) em: f32,
    /// The edit cursor the staff last followed, and the view's height then
    /// (see `measure_panel::edit_cursor_target`).
    pub(crate) followed: crate::measure_panel::EditFollow,
    /// A finger has touched the screen: the staff leaves its drags to the
    /// scroll area from then on (see `staff_sense`).
    pub(crate) touch_seen: bool,
    /// A finger is on the screen now.
    pub(crate) touching: bool,
    /// A loop range's flag being dragged (see [`crate::loop_range`]).
    pub(crate) loop_drag: Option<crate::loop_range::LoopDrag>,
}

impl Default for StaffView {
    fn default() -> Self {
        Self {
            narrow_screen: false,
            em: 40.0,
            followed: Default::default(),
            touch_seen: crate::platform::finger_is_the_pointer(),
            touching: false,
            loop_drag: None,
        }
    }
}

/// The library's state on screen. Not persisted.
#[derive(Default)]
pub(crate) struct LibraryUi {
    /// Saved pattern whose card in the library is being renamed.
    pub(crate) renaming_pattern: Option<u64>,
    /// The name being typed for the card being renamed; it becomes the name
    /// on ✔ or Enter only.
    pub(crate) rename_typed: String,
    /// The pattern saved last and the UI time, for "✓ Saved" on its card.
    pub(crate) saved: Option<(u64, f64)>,
    /// A pattern's card to scroll into view once: the one just saved.
    pub(crate) scroll_to: Option<u64>,
    /// A pattern just saved from Practice, which opens in the score tab
    /// once the library closes (see `Grooph::open_practice_save`).
    pub(crate) open_on_close: Option<u64>,
}

/// Dialogs, pickers and short confirmations. Not persisted.
#[derive(Default)]
pub(crate) struct Dialogs {
    /// Load awaiting the "discard unsaved changes?" confirmation. `Some` shows
    /// the confirm dialog.
    pub(crate) pending_load: Option<PendingLoad>,
    /// Why a shared link could not be opened; `Some` shows an error dialog.
    pub(crate) link_error: Option<String>,
    /// UI time of the last "copy link" click, for a short confirmation.
    pub(crate) link_copied_at: Option<f64>,
    /// Setting whose picker dialog is open.
    pub(crate) picker: Option<Picker>,
    /// Pickers that opened the one in [`Self::picker`], the last one on
    /// top: each comes back when the one above it closes (Play along → MIDI
    /// input → Drum map).
    pub(crate) picker_return: Vec<Picker>,
    /// The drum map list while it is open (see `Picker::DrumMap`).
    pub(crate) drum_map: Option<crate::drum_map_list::DrumMapList>,
    /// The device key of a saved drum map whose deletion awaits its
    /// confirmation in the MIDI input picker.
    pub(crate) delete_drum_map: Option<String>,
    /// Taps of the tap-tempo buttons (tempo picker).
    pub(crate) tap_tempo: TapTempo,
    /// What the open tempo picker last wrote to the score tab's score, so
    /// that one opening of it is one undo step (#385).
    pub(crate) tempo_edit: Option<crate::pickers::TempoEdit>,
    /// A short notice shown for a few seconds (see `Grooph::notify`).
    pub(crate) notice: Option<crate::notice::Notice>,
    /// The voicing picker's rule while it is open (see `Picker::Voicing`).
    pub(crate) voicing_edit: Option<crate::voicing_picker::VoicingEdit>,
    /// A rule picked whose answer to "Revoice existing measures too?" is
    /// awaited; `Some` shows the question.
    pub(crate) voicing_prompt: Option<grooph_measure::Voicing>,
    /// The Songs picker's songbook and search (see `songs_panel`).
    pub(crate) songs: crate::songs_panel::SongsDialog,
    /// The section mark dialog's text while it is open (see
    /// `Picker::SectionMark`, #404).
    pub(crate) section_mark: Option<crate::section_mark::SectionMarkEdit>,
}

impl Dialogs {
    /// Opens `picker` anew: the BPM picker's edits are a new undo step
    /// (#385), also after a path that closed a picker without
    /// [`Self::close_picker`].
    pub(crate) fn open(&mut self, picker: crate::pickers::Picker) {
        self.tempo_edit = None;
        self.picker = Some(picker);
    }

    /// Closes the open picker: the one that opened it comes back. Ends what
    /// lives only while a picker is open (tap tempo, the drum map list's
    /// listening, a pending confirmation, the section mark's text).
    pub(crate) fn close_picker(&mut self) {
        if self.picker.take() == Some(Picker::DrumMap) {
            self.drum_map = None;
        }
        self.picker = self.picker_return.pop();
        self.delete_drum_map = None;
        self.tap_tempo.reset();
        self.tempo_edit = None;
        self.section_mark = None;
    }
}

/// Something that replaces the working score once unsaved changes are dealt with.
pub(crate) enum PendingLoad {
    Pattern(u64),
    Link(Box<SharedLink>),
    /// A new score on this staff (see `Grooph::new_score`).
    NewScore(grooph_measure::StaffKind),
    /// Practice's rhythm saved as a new pattern, which then opens in the
    /// score tab (see `Grooph::save_practice_rhythm`).
    PracticeRhythm,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flash_waits_for_the_first_downbeat() {
        let mut playback = PlaybackState { count_in: CountInState::Active, ..Default::default() };
        playback.reach_flash_beat((0, 0), true);
        assert_eq!(playback.flash_intensity, 0.0);
        playback.count_in = CountInState::Off;
        playback.reach_flash_beat((0, 0), true);
        assert_eq!(playback.flash_intensity, 1.0);
    }

    #[test]
    fn the_flash_fires_once_per_beat() {
        let mut playback = PlaybackState::default();
        playback.reach_flash_beat((0, 1), true);
        playback.flash_intensity = 0.5;
        playback.reach_flash_beat((0, 1), true);
        assert_eq!(playback.flash_intensity, 0.5);
        playback.reach_flash_beat((0, 2), true);
        assert_eq!(playback.flash_intensity, 1.0);
    }

    #[test]
    fn a_silent_bar_does_not_flash() {
        let mut playback = PlaybackState { bar_muted: true, ..Default::default() };
        playback.reach_flash_beat((0, 0), true);
        assert_eq!(playback.flash_shown(), 0.0);
        // The mute ends a frame late: the next bar's downbeat still shows.
        playback.reach_flash_beat((1, 0), true);
        playback.bar_muted = false;
        assert_eq!(playback.flash_shown(), 1.0);
    }

    #[test]
    fn the_flash_follows_the_click_bar() {
        for (mute, dark) in [
            (GapMute::Metronome, true),
            (GapMute::Everything, true),
            (GapMute::ClickBar, true),
            (GapMute::Counter, false),
        ] {
            let mut playback =
                PlaybackState { bar_muted: true, bar_mute: mute, ..Default::default() };
            playback.reach_flash_beat((0, 0), true);
            assert_eq!(playback.flash_shown() == 0.0, dark, "{mute:?}");
            playback.bar_muted = false;
            assert_eq!(playback.flash_shown(), 1.0, "{mute:?}");
        }
    }

    #[test]
    fn scroll_tween_shift_moves_the_glide_along() {
        let mut tween = ScrollTween::default();
        tween.update(0.0, 0.0);
        tween.update(100.0, 0.0);
        let mid = tween.update(100.0, SCROLL_TWEEN_MIN_S / 2.0);
        tween.shift(-40.0);
        // Same target, shifted: the glide goes on, shifted along.
        assert_eq!(tween.update(60.0, SCROLL_TWEEN_MIN_S / 2.0), mid - 40.0);
        assert_eq!(tween.update(60.0, SCROLL_TWEEN_MIN_S), 60.0);
    }

    #[test]
    fn scroll_tween_takes_the_first_offset_as_is() {
        let mut tween = ScrollTween::default();
        assert_eq!(tween.update(120.0, 0.0), 120.0);
        assert_eq!(tween.update(120.0, 1.0), 120.0);
    }

    #[test]
    fn scroll_tween_glides_to_the_next_row() {
        let mut tween = ScrollTween::default();
        tween.update(0.0, 0.0);
        // The next row starts the tween where the scroll is now.
        assert_eq!(tween.update(100.0, 1.0), 0.0);
        let mid = tween.update(100.0, 1.0 + SCROLL_TWEEN_MIN_S / 2.0);
        assert!((mid - 50.0).abs() < 0.01, "halfway at {mid}");
        assert_eq!(tween.update(100.0, 1.0 + SCROLL_TWEEN_MIN_S), 100.0);
        assert_eq!(tween.update(100.0, 5.0), 100.0);
    }

    #[test]
    fn scroll_tween_retargets_from_where_it_is() {
        let mut tween = ScrollTween::default();
        tween.update(0.0, 0.0);
        tween.update(100.0, 0.0);
        let mid = tween.update(100.0, SCROLL_TWEEN_MIN_S / 2.0);
        // Heading back mid-way continues from the current offset, no jump.
        assert_eq!(tween.update(0.0, SCROLL_TWEEN_MIN_S / 2.0), mid);
    }

    #[test]
    fn scroll_tween_takes_longer_for_a_long_jump() {
        let mut tween = ScrollTween::default();
        tween.update(2000.0, 0.0);
        tween.update(0.0, 0.0);
        assert!(tween.update(0.0, SCROLL_TWEEN_MIN_S) > 0.0);
        assert_eq!(tween.update(0.0, SCROLL_TWEEN_MAX_S), 0.0);
    }
}
