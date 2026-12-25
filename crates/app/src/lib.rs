mod accuracy;
mod calibration;
mod chord_style_panel;
mod clock;
mod documents;
mod drift_chart;
mod drum_map;
mod drum_map_list;
mod embed;
mod generator;
mod guide;
mod help;
mod host;
mod keyboard_input;
mod kit_palette;
mod library;
mod library_panel;
mod loop_range;
mod measure_panel;
mod metronome_bars;
mod metronome_trainer;
mod metronome_view;
mod midi_input;
mod midi_out;
mod midi_out_panel;
mod mixer_panel;
mod notice;
mod persist;
mod pickers;
mod platform;
mod play_along;
mod play_along_settings;
mod playback_clock;
mod score_change;
mod section_mark;
mod settings;
mod settings_panel;
mod share;
mod shell;
mod songbook;
mod songs_panel;
mod staff_cache;
mod state;
mod style;
mod sync_panel;
#[cfg(test)]
mod test_support;
mod tokens;
mod tool_palette;
pub mod tools;
mod transport_sync;
mod undo;
mod update_check;
mod voicing_picker;
#[cfg(target_arch = "wasm32")]
mod web;

pub use host::Host;

use grooph_layout::staff::Staff;
use grooph_measure::duration::{Duration, NoteValue, TupletSpec, q};
use grooph_measure::{
    BarRange, BeatIdx, ChordProgression, Cursor, Instrument, Measure, Score, TimeSignature,
    VoiceBar,
};

use crate::accuracy::AccuracyState;
use crate::calibration::CalibrationPhase;
use crate::documents::{Document, Documents, RhythmDoc};
use crate::embed::{Embed, EmbedParams, embed_params};
use crate::generator::GeneratorState;
use crate::library::PatternLibrary;
use crate::loop_range::LoopPlayback;
use crate::metronome_bars::SavedMetronome;
use crate::metronome_view::MetronomeState;
use crate::platform::{PlatformRuntime, VisibilityEvent};
use crate::play_along::PlayAlongState;
use crate::score_change::{Origin, ScoreChange};
use crate::settings::{
    ChordSettings, DeviceSettings, EditorSettings, FeedbackSettings, GeneratorConfig,
    PlaybackSettings, TabPlayback, ViewSettings,
};
use crate::shell::{ShellState, Tab};
use crate::state::{
    AudioConfig, CountInState, Dialogs, EditorState, Fonts, LayoutSettings, LibraryUi, MicState,
    MidiState, PendingLoad, PlaybackController, PlaybackState, StaffView, UiShell,
};
use crate::tools::ToolKind;
use crate::tools::{BeatTemplate, Modifier, ToolId, all_tools};
use crate::undo::EditorSnapshot;
use eframe::egui::{Context, Ui};
use eframe::epaint::text::{FontInsert, InsertFontFamily};
use eframe::epaint::{FontFamily, FontId};
use eframe::{App, CreationContext, egui};
use grooph_audio::{AudioSettings, GapClick, PlaybackOptions, Played, PlayerState};
use grooph_link::{LinkContent, SharedLink};
use grooph_measure::counting::{CountConfig, CountingSystem, Subdivision, build_count_slots};
use grooph_measure::duration::NoteValue::*;
use grooph_measure::editing::Modification;
use grooph_measure::generator::GeneratorSettings;
use grooph_measure::swing::Swing;
use grooph_measure::tempo::ScoreTiming;
use grooph_measure::{Beat, BeatKind, ChordStyle};
use grooph_midi::MidiInput;
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A page's editor: tool palette on its document.
    Edit,
    /// A page playing its document: the metronome's ring, Practice's and
    /// the score tab's options sheet.
    Playback,
    /// The "More" tab's list of dialogs.
    MoreMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransportState {
    Stopped,
    Playing,
}

const APP_STATE_KEY: &str = "grooph_state";

/// Top-level app object. Holds three subsystems:
/// - [`EditorState`] — score, cursor, undo history, button thumbnails.
/// - [`PlaybackController`] — transport, audio, MIDI, accuracy.
/// - [`UiShell`] — modes, fonts, layout knobs, counting overlay, platform glue.
///
/// `Grooph` itself is a facade: most methods coordinate across subsystems,
/// which is why they stay attached to `Self` rather than moving onto the
/// individual structs.
pub struct Grooph {
    pub(crate) editor: EditorState,
    pub(crate) playback_ctl: PlaybackController,
    pub(crate) ui: UiShell,
    /// The chord progression of the last link opened, shared again with
    /// the share link. Not saved yet, and nothing edits or plays it yet.
    pub(crate) chords: Option<ChordProgression>,
    /// The chord style of the last link opened with a strum, until another
    /// link or the picker changes it; else the chord settings' style (see
    /// [`Grooph::effective_chord_style`]).
    pub(crate) chord_style: Option<ChordStyle>,
}

pub(crate) const PERSISTED_STATE_VERSION: u8 = 7;

/// A rhythm document as saved: the same entry for the score tab's and
/// Practice's.
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SavedDoc {
    score: Score,
    cursor: Cursor,
    /// Changed since it was saved to or loaded from the library.
    dirty: bool,
    /// The library pattern it is.
    active_pattern_id: Option<u64>,
    /// The loop range; not in the library or links. Written only when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    range: Option<BarRange>,
    /// The range last switched off, which the loop button brings back.
    #[serde(skip_serializing_if = "Option::is_none")]
    parked_range: Option<BarRange>,
}

impl Default for SavedDoc {
    fn default() -> Self {
        Self {
            score: Score::single(Grooph::default_measure()),
            cursor: Cursor::start(),
            dirty: false,
            active_pattern_id: None,
            range: None,
            parked_range: None,
        }
    }
}

impl SavedDoc {
    fn of(doc: &RhythmDoc) -> Self {
        Self {
            score: doc.score.clone(),
            cursor: doc.cursor,
            dirty: doc.dirty,
            active_pattern_id: doc.active_pattern_id,
            range: doc.range(),
            parked_range: doc.parked_range(),
        }
    }

    /// The document again, with nothing to undo: an empty score is one bar,
    /// and a pattern no longer in `library` is forgotten.
    fn into_doc(self, library: &PatternLibrary) -> RhythmDoc {
        // A measure always has beats (`VoiceBar`'s invariant, checked when
        // it loads), so the cursor clamps into a score with one.
        let mut score = if self.score.is_empty() {
            Score::single(Grooph::default_measure())
        } else {
            self.score
        };
        // Saved before a drum was struck by one voice at a time.
        let undoubled = score.undouble_instruments();
        let mut doc = RhythmDoc::new(score, self.cursor);
        doc.dirty = self.dirty || undoubled;
        doc.active_pattern_id = self.active_pattern_id.filter(|id| library.contains(*id));
        // A range that does not fit the score reads as none.
        let fits = |r: &BarRange| r.fits(doc.score.len());
        doc.load_range(self.range.filter(fits), self.parked_range.filter(fits));
        doc
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersistedState {
    version: u8,
    /// The score tab's document.
    score_doc: SavedDoc,
    /// Practice's document with its generated rhythm; a state saved before
    /// the two documents has none, and Practice starts with a new one.
    practice_doc: Option<SavedDoc>,
    /// The document shown, so the More screen opens again on the one it was
    /// opened from.
    document: Document,
    library: PatternLibrary,
    /// The metronome's tempo, count-in, swing, silent bars, tempo ramp and
    /// click; a state saved before each page had its own kept one group
    /// `playback` for all three (see [`persist`]).
    metronome_playback: PlaybackSettings,
    /// Practice's.
    practice_playback: PlaybackSettings,
    /// The score tab's, saved without its tempo: that is the score's start
    /// tempo (#385).
    #[serde(with = "settings::score_playback")]
    score_playback: PlaybackSettings,
    generator: GeneratorConfig,
    /// Sounds and volumes (the mixer).
    audio_settings: AudioSettings,
    devices: DeviceSettings,
    feedback: FeedbackSettings,
    view: ViewSettings,
    /// How the editors write (the voicing of a new drum groove).
    editor: EditorSettings,
    /// How the chord progression sounds: a block, or strummed.
    chords: ChordSettings,
    /// The metronome's click bars, counter rhythms and ratio names of
    /// every meter, and the meter it clicks.
    metronome: SavedMetronome,
    /// Tab open when the state was saved, reopened at the next start.
    tab: Tab,
    /// The page's editor was open, reopened with the tab.
    editing: bool,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            version: PERSISTED_STATE_VERSION,
            // The score tab starts with an empty drum groove.
            score_doc: SavedDoc {
                score: kit_palette::empty_groove(
                    TimeSignature::FOUR_FOUR,
                    grooph_measure::Voicing::default(),
                ),
                ..SavedDoc::default()
            },
            practice_doc: None,
            document: Document::Score,
            library: PatternLibrary::default(),
            metronome_playback: PlaybackSettings::default(),
            practice_playback: PlaybackSettings::default(),
            score_playback: PlaybackSettings::default(),
            generator: GeneratorConfig::default(),
            audio_settings: AudioSettings::default(),
            devices: DeviceSettings::default(),
            feedback: FeedbackSettings::default(),
            view: ViewSettings::default(),
            editor: EditorSettings::default(),
            chords: ChordSettings::default(),
            metronome: SavedMetronome::default(),
            tab: Tab::Metronome,
            editing: false,
        }
    }
}

impl PersistedState {
    fn from_app(app: &Grooph) -> Self {
        let docs = &app.editor.docs;
        let ctl = &app.playback_ctl;
        Self {
            version: PERSISTED_STATE_VERSION,
            score_doc: SavedDoc::of(&docs.score),
            practice_doc: Some(SavedDoc::of(&docs.practice)),
            document: app.document(),
            library: app.editor.library.clone(),
            metronome_playback: ctl.settings.metronome,
            practice_playback: ctl.settings.practice,
            score_playback: ctl.settings.score,
            generator: app.editor.generator.config,
            audio_settings: ctl.audio_cfg.settings,
            devices: ctl.devices.clone(),
            feedback: ctl.feedback,
            view: app.ui.view,
            editor: app.editor.settings,
            chords: ctl.chords.clone(),
            metronome: SavedMetronome::of(&docs.metronome),
            tab: app.tab(),
            editing: app.ui.mode == Mode::Edit,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
enum CountingBase {
    Off,
    Primary,
    Ands,
    Sixteenth,
    Triplet,
}

impl CountingBase {
    const ALL: [Self; 5] = [Self::Off, Self::Primary, Self::Ands, Self::Sixteenth, Self::Triplet];

    /// The subdivision counted in, `None` for `Off`.
    fn subdivision(self) -> Option<Subdivision> {
        match self {
            Self::Off => None,
            Self::Primary => Some(Subdivision::Beats),
            Self::Ands => Some(Subdivision::Halves),
            Self::Sixteenth => Some(Subdivision::Quarters),
            Self::Triplet => Some(Subdivision::Triplets),
        }
    }

    /// The name in the count menu: the start of the count in `system`, in
    /// the first bar of `score` it fits, else in 4/4 ("1 2 3 4 ...",
    /// "1 & 2 & ...", "ta ki da ...").
    fn label(self, system: CountingSystem, score: &Score) -> String {
        let Some(subdivision) = self.subdivision() else {
            return "Off".to_string();
        };
        let ts = score
            .measures()
            .iter()
            .map(|m| m.time_signature())
            .find(|ts| subdivision.fits(ts))
            .unwrap_or(TimeSignature::FOUR_FOUR);
        let config = CountConfig { subdivision, system };
        let slots = build_count_slots(&Measure::new(ts), &config);
        let take = if self == Self::Triplet { 3 } else { 4 };
        let labels: Vec<_> = slots.iter().filter_map(|s| s.label.as_deref()).take(take).collect();
        format!("{} ...", labels.join(" "))
    }

    /// Whether the subdivision counts sensibly in some measure of `score`.
    fn fits(self, score: &Score) -> bool {
        self.subdivision()
            .is_none_or(|s| score.measures().iter().any(|m| s.fits(&m.time_signature())))
    }
}

/// The counting overlay: a subdivision to count in (or `Off`, which hides
/// the overlay), in numbers or syllables, under or over the staff. A
/// reading preference, not part of the score.
#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(from = "StoredCountingSettings")]
struct CountingSettings {
    base: CountingBase,
    system: CountingSystem,
    /// Over the staff instead of under it.
    above: bool,
}

impl Default for CountingSettings {
    fn default() -> Self {
        Self { base: CountingBase::Off, system: CountingSystem::Numbers, above: false }
    }
}

/// Where the staff writes the stickings of the score ([`grooph_measure::Sticking`]):
/// under or over it, or not at all. A reading preference, not part of the
/// score or its links.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
struct StickingSettings {
    shown: bool,
    /// Over the staff instead of under it.
    above: bool,
}

impl Default for StickingSettings {
    fn default() -> Self {
        Self { shown: true, above: false }
    }
}

/// The side of the staff a row of text goes on.
fn text_side(above: bool) -> grooph_layout::text_rows::Side {
    match above {
        true => grooph_layout::text_rows::Side::Above,
        false => grooph_layout::text_rows::Side::Below,
    }
}

/// Saved form, still reading the `enabled` and `show_labels` switches that
/// older versions stored next to `base`: either one off hid the overlay. Their
/// `show_tuplets` switch is ignored.
#[derive(Deserialize)]
struct StoredCountingSettings {
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default = "yes")]
    show_labels: bool,
    base: CountingBase,
    #[serde(default)]
    system: CountingSystem,
    #[serde(default)]
    above: bool,
}

fn yes() -> bool {
    true
}

impl From<StoredCountingSettings> for CountingSettings {
    fn from(s: StoredCountingSettings) -> Self {
        if s.enabled && s.show_labels {
            Self { base: s.base, system: s.system, above: s.above }
        } else {
            Self { system: s.system, above: s.above, ..Self::default() }
        }
    }
}

fn add_font(ctx: &Context) {
    ctx.add_font(FontInsert::new(
        "Bravura",
        egui::FontData::from_static(include_bytes!("../assets/fonts/Bravura.otf")),
        vec![InsertFontFamily {
            family: FontFamily::Name("music".into()),
            priority: egui::epaint::text::FontPriority::Highest,
        }],
    ));
}

impl App for Grooph {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.apply_style(ui);
        self.ui.staff.narrow_screen = ui.available_width() < shell::NARROW_MAX_WIDTH;
        let embedded = self.embedded();
        // The root Ui spans the whole view; keep the app inside the safe
        // area: what the system bars (Android, see grooph-android) or the
        // chat host (embedded, see `raw_input_hook`) leave free. What they
        // cover keeps the app's background. Without insets it is all of it.
        let content = ui.ctx().content_rect();
        if content != ui.max_rect() {
            ui.painter().rect_filled(ui.max_rect(), 0, ui.visuals().panel_fill);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            if embedded { self.embed_ui(ui) } else { self.shell_ui(ui) }
        });
        self.update_metronome_trainer();
        self.update_endless();
        if !embedded {
            self.run_summary_window(ui);
            self.calibration_window(ui);
        }

        if self.ui.dialogs.pending_load.is_some() && !embedded {
            self.load_confirm_dialog(ui);
        }
        self.open_practice_save();

        if self.ui.dialogs.link_error.is_some() {
            self.link_error_dialog(ui);
        }
        self.notice_toast(ui);

        if !embedded {
            self.update_notice(ui, frame);
        }

        self.handle_keyboard_input(ui);
        if !embedded {
            self.handle_play_along_input(ui);
        }

        for ev in self.ui.platform.take_visibility_events() {
            match ev {
                VisibilityEvent::Hidden => self.hidden(),
                VisibilityEvent::Visible | VisibilityEvent::PageShow => {
                    self.playback_ctl.audio = None;
                }
            }
        }

        // The device's transport and clock first: they start, stop and steer the playback.
        self.sync_frame(grooph_clock::now_seconds());
        let audio_state = self.audio_state();

        // If we should be playing audio but have no audio engine, try to create it (works after user gesture on iOS)
        if audio_state == PlayerState::Playing && self.playback_ctl.audio.is_none() {
            debug!("Creating audio engine.");
            self.playback_ctl.audio = grooph_audio::Audio::new(self.page_bpm(self.document()));
            // A new engine has no chord sink yet: `sync_chord_midi` gives it one.
            self.playback_ctl.midi.output_applied = None;
            self.playback_ctl.midi.drum_applied = None;
            if let Some(audio) = &mut self.playback_ctl.audio {
                audio.set_seed(crate::platform::random_seed());
            }
        }

        // A saved MIDI out port is reconnected once the output can list ports
        // (on the web, after the browser granted access).
        // A saved drum port waits for its own access too.
        let drum_ready = self.playback_ctl.devices.midi_out.drum_port.is_none()
            || self.drum_midi_out().is_none_or(|output| crate::midi_out::lock(output).is_ready());
        if self.playback_ctl.midi.output_pending
            && self.midi_out().is_some_and(|output| crate::midi_out::lock(output).is_ready())
            && drum_ready
        {
            self.playback_ctl.midi.output_pending = false;
            self.refresh_midi_out();
        }

        let playback_options = self.playback_options();
        let bpm = self.played_bpm();
        let now = ui.input(|i| i.time);
        let mut output_lost = false;
        // The engine leaves `self` while it reads the played score, which
        // borrows `self`: no copy of the score per frame.
        let mut engine = self.playback_ctl.audio.take();
        if let Some(audio) = &mut engine {
            audio.set_audio_settings(self.playback_ctl.audio_cfg.settings);
            audio.set_playback_options(playback_options);
            self.sync_chord_midi(audio);
            // The web sends the chord notes from the frame; natively a thread does.
            audio.pump_chord_midi(grooph_clock::now_seconds());
            if let Some(after) = audio.update(&audio_state, bpm, self.played_score(), now) {
                ui.ctx().request_repaint_after(after);
            }
            // The web's frame sends the notes it is due, so keep the frames coming.
            #[cfg(target_arch = "wasm32")]
            if audio_state == PlayerState::Playing
                && self.playback_ctl.midi.output_applied.is_some()
                && (self.midi_out_connected() || self.drum_midi_out_connected())
            {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            }
            output_lost = audio.take_output_lost();
        }
        self.playback_ctl.audio = engine;
        // The output went away (e.g. a Bluetooth device): stop, as the next
        // play opens a new one.
        if output_lost {
            self.stop_transport(StopReason::Other);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        // Each embed starts from its link alone (see `embed`).
        if self.embedded() {
            return;
        }
        let state = PersistedState::from_app(self);
        eframe::set_value(storage, APP_STATE_KEY, &state);
        if let Some(backup) = self.editor.state_backup.take() {
            backup.write(storage);
        }
    }

    fn persist_egui_memory(&self) -> bool {
        !self.embedded()
    }

    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut egui::RawInput) {
        if self.embedded() {
            embed::cancel_scrolled_touch(ctx, raw_input);
            // What the chat covers at the edges, e.g. its composer over the
            // bottom in fullscreen: egui lays everything out inside the rest.
            if let Some(insets) = embed::host_safe_area(ctx) {
                raw_input.safe_area_insets = Some(insets);
            }
        }
    }
}

/// eframe's options for the web app. Embedded in a chat (see [`embed`]),
/// pointer and touch events are left to the page as well, so a vertical drag
/// that starts on the view scrolls the conversation.
#[cfg(target_arch = "wasm32")]
pub fn web_options() -> eframe::WebOptions {
    let mut options = eframe::WebOptions::default();
    if platform::link_query().as_deref().and_then(embed_params).is_some() {
        options.should_prevent_default = Box::new(|event| !embed::chat_takes(event));
    }
    options
}

/// Why playback stops, which decides on the Score whether a ramp's reached
/// tempo is kept (#385).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// The user stopped it (play button, Space): kept as an undoable edit.
    User,
    /// The page was switched while playing: kept without an undo step.
    PageSwitch,
    /// Anything else (a load, a lost output, a calibration): not kept.
    Other,
}

impl Grooph {
    /// The playback settings of the page shown, or of the page the More
    /// screen was opened from: each page has its own.
    pub(crate) fn tab_playback(&self) -> &PlaybackSettings {
        self.playback_ctl.settings.get(self.document())
    }

    pub(crate) fn tab_playback_mut(&mut self) -> &mut PlaybackSettings {
        self.playback_ctl.settings.get_mut(self.editor.document)
    }

    fn playback_options(&self) -> PlaybackOptions {
        // A calibration clicks every beat once counted in, whatever the
        // user's options.
        if self.calibrating() {
            return PlaybackOptions { count_in: true, ..Default::default() };
        }
        let generator = &self.editor.generator;
        PlaybackOptions {
            // A device's Start plays at once: no count-in.
            count_in: self.tab_playback().count_in && !self.playback_ctl.midi.sync_following,
            // On the generator's grid: Practice's rhythm only.
            ghost_notes: (generator.config.ghost_notes && self.document() == Document::Practice)
                .then_some(generator.config.settings.subdivision),
            swing: self.tab_playback().swing,
            // Editing always sounds every bar, so changes can be heard.
            gap: GapClick {
                enabled: self.tab_playback().gap_click.enabled && !self.editing(),
                mute: self.played_mute(),
                ..self.tab_playback().gap_click
            },
            ramp: self.played_ramp(),
            click: self.played_click_bars(),
            chords: self.chords.clone(),
            chord_pad: self.playback_ctl.devices.midi_out.chord_pad,
            chord_style: self.effective_chord_style(),
            // The metronome plays its click bar and counter rhythm alone.
            played: if self.metronome_mode() {
                Played::Clicks
            } else if self.tab_playback().click {
                Played::Score
            } else {
                Played::Rhythm
            },
            range: self.audio_range(),
        }
    }

    /// Whether the score or the metronome's clicks are being edited: a page's
    /// editor, or "Edit clicks" in the Metronome tab.
    pub(crate) fn editing(&self) -> bool {
        self.ui.mode == Mode::Edit
    }

    /// Tempo backbone of the working score, including swing. Must agree with
    /// the timing the audio engine builds from [`Self::playback_options`],
    /// including the tempo ramp of the bar being played.
    pub(crate) fn score_timing(&self) -> ScoreTiming {
        // A calibration plays without swing, as in `playback_options`.
        let swing = if self.calibrating() { Swing::default() } else { self.tab_playback().swing };
        ScoreTiming::from_score(self.played_score(), self.current_bpm())
            .with_swing(swing)
            .with_loop(self.played_range())
    }

    /// Tempo being played: the ramp tempo while a ramp runs, else the BPM setting.
    pub(crate) fn current_bpm(&self) -> u32 {
        self.playback_ctl.playback.ramp_bpm.unwrap_or(self.played_bpm())
    }

    /// The tempo of `doc`'s page: in the Score its score's start tempo,
    /// else the page's BPM setting (#385).
    pub(crate) fn page_bpm(&self, doc: Document) -> u32 {
        match doc {
            Document::Score => self.editor.docs.score.score.start_bpm(),
            _ => self.playback_ctl.settings.get(doc).bpm,
        }
    }

    /// Set `doc`'s page tempo: in the Score an undoable edit of the start
    /// tempo ([`ScoreChange::Tempo`]), else the page's setting
    /// ([`ScoreChange::Timing`]).
    pub(crate) fn set_page_bpm(&mut self, doc: Document, bpm: u32) {
        match doc {
            Document::Score => {
                self.edit_score_tempo(true, |score| score.set_start_bpm(bpm));
            }
            _ => {
                let settings = self.playback_ctl.settings.get_mut(doc);
                if settings.bpm != bpm {
                    settings.bpm = bpm;
                    self.score_changed(ScoreChange::Timing);
                }
            }
        }
    }

    /// An edit of the score tab's tempos (its start tempo or a tempo
    /// change) by `edit`, which tells whether it changed the score: then
    /// an unsaved change of the score ([`ScoreChange::Tempo`]), with an
    /// undo step before it if `step`. Whether it changed the score.
    pub(crate) fn edit_score_tempo(
        &mut self,
        step: bool,
        edit: impl FnOnce(&mut Score) -> bool,
    ) -> bool {
        let doc = &mut self.editor.docs.score;
        let snap = documents::Doc::snapshot(doc);
        if !edit(&mut doc.score) {
            return false;
        }
        if step {
            doc.history.push(snap);
        }
        self.score_changed(ScoreChange::Tempo);
        true
    }

    /// While playing, the tempo of the bar under the heard cursor, ramp
    /// included ("BPM now"). Built from [`Self::score_timing`], which is at
    /// the ramp tempo of the bar being played, so it holds for that bar only.
    pub(crate) fn played_bar_bpm(&self) -> Option<u32> {
        let (timing, idx) = self.played_bar()?;
        Some(timing.bpm_in_measure(idx))
    }

    /// While playing, the timing played and the bar under the heard cursor.
    fn played_bar(&self) -> Option<(ScoreTiming, grooph_measure::MeasureIdx)> {
        if self.playback_ctl.transport_state != TransportState::Playing {
            return None;
        }
        let timing = self.score_timing();
        let tick = timing.wrap_tick(self.playback_ctl.playback.smooth_tick);
        let idx = timing.measure_at_global_tick(tick);
        Some((timing, idx))
    }

    /// Whether the bar being played plays at the ramp's tempo: one before
    /// the score's first tempo change (#385). Always, without changes.
    pub(crate) fn ramp_plays_now(&self) -> bool {
        self.played_bar().is_some_and(|(timing, idx)| timing.follows_start(idx))
    }

    /// The ramp tempo last heard while playing: the one of the bar being
    /// played if the ramp scales it, else the last one a bar before the
    /// first tempo change played at ([`PlaybackState::heard_ramp_bpm`]).
    /// What "Keep the reached tempo" keeps: never a tempo not heard.
    pub(crate) fn heard_ramp_bpm(&self) -> Option<u32> {
        let playback = &self.playback_ctl.playback;
        if self.ramp_plays_now() { playback.ramp_bpm } else { playback.heard_ramp_bpm }
    }

    pub(crate) fn current_measure(&self) -> &Measure {
        self.editor.doc().score().current(self.editor.doc().cursor().measure_idx)
    }

    /// The staff the document is written on.
    pub(crate) fn staff_model(&self) -> &'static Staff {
        Staff::of(self.editor.doc().score().staff)
    }

    /// The instrument the tools write and change: the chosen one on a staff
    /// that writes it, else the staff's own (the one line's rhythm).
    pub(crate) fn edit_instrument(&self) -> Instrument {
        self.staff_model().instrument_or(self.editor.instrument)
    }

    /// The voice the cursor is in, whose beats the tools edit.
    pub(crate) fn current_voice(&self) -> &VoiceBar {
        self.editor
            .doc()
            .score()
            .voice_at(self.editor.doc().score().clamp_cursor(self.editor.doc().cursor()))
    }

    /// Change the voice the cursor is in with `edit` (see
    /// [`documents::Doc::edit_score`]).
    pub(crate) fn edit_current_voice<R>(
        &mut self,
        edit: impl FnOnce(&mut VoiceBar) -> R,
    ) -> Option<R> {
        let cursor = self.editor.doc().score().clamp_cursor(self.editor.doc().cursor());
        self.editor.doc_mut().edit_score(|score| edit(score.voice_at_mut(cursor)))
    }

    pub(crate) fn current_snapshot(&self) -> EditorSnapshot {
        self.editor.doc().snapshot()
    }

    pub(crate) fn can_undo(&self) -> bool {
        self.editor.doc().history().can_undo()
    }

    pub(crate) fn can_redo(&self) -> bool {
        self.editor.doc().history().can_redo()
    }

    /// Snapshot the current state, run `op`, and commit only if it reports a change.
    /// On commit, clears redo and reports the edit ([`ScoreChange::Edited`]).
    /// On no-op, the snapshot is discarded.
    pub(crate) fn with_undo_snapshot<F>(&mut self, op: F) -> bool
    where
        F: FnOnce(&mut Self) -> bool,
    {
        let snap = self.current_snapshot();
        if op(self) {
            self.editor.doc_mut().history_mut().push(snap);
            self.score_changed(ScoreChange::Edited);
            true
        } else {
            false
        }
    }

    /// A bar was inserted or removed: the loop range of the document shown
    /// follows its bars (see [`RhythmDoc::range_follows`]).
    fn range_follows(&mut self, follow: impl FnOnce(BarRange) -> Option<BarRange>) {
        if let Some(doc) = self.editor.rhythm_doc_mut() {
            doc.range_follows(follow);
        }
    }

    /// Bring back `snap`'s score and cursor, and in the metronome tab every
    /// meter's bars with them.
    fn restore_snapshot(&mut self, snap: EditorSnapshot) {
        self.editor.doc_mut().restore(snap);
    }

    fn undo(&mut self) {
        let current = self.current_snapshot();
        if let Some(prev) = self.editor.doc_mut().history_mut().pop_undo(current) {
            self.restore_snapshot(prev);
            self.score_changed(ScoreChange::Edited);
        }
    }

    fn redo(&mut self) {
        let current = self.current_snapshot();
        if let Some(next) = self.editor.doc_mut().history_mut().pop_redo(current) {
            self.restore_snapshot(next);
            self.score_changed(ScoreChange::Edited);
        }
    }

    fn set_beat(
        &mut self,
        idx: usize,
        base: NoteValue,
        beat_kind: Option<BeatKind>,
    ) -> Option<Modification> {
        let pen = self.edit_instrument();
        let result =
            self.edit_current_voice(|voice| voice.modify_beat(idx, base, beat_kind, pen)).flatten();
        if result.is_some() {
            self.step_cursor(|_| true);
        }

        result
    }

    /// After a tool wrote on the cursor's beat (a note, a rest, a
    /// sticking), move the cursor on to the next beat of its voice in the
    /// bar that `fits`; it stays if there is none.
    pub(crate) fn step_cursor(&mut self, fits: impl Fn(&Beat) -> bool) {
        let from = self.editor.doc().cursor().beat_idx;
        let next =
            self.current_voice().beats().iter().enumerate().skip(from + 1).find(|(_, b)| fits(b));
        if let Some((idx, _)) = next {
            self.editor.doc_mut().cursor_mut().beat_idx = idx;
        }
    }

    fn set_tuplet(&mut self, idx: usize, tuplet_spec: TupletSpec) -> Option<Modification> {
        let pen = self.edit_instrument();
        let result = self
            .edit_current_voice(|voice| voice.set_tuplet(idx, tuplet_spec, true, pen))
            .flatten();
        match &result {
            Some(Modification::DissolveTuplet(tuplet_idx)) => {
                let new_len = self.current_voice().beats().len();
                if new_len > 0 {
                    self.editor.doc_mut().cursor_mut().beat_idx =
                        tuplet_idx.start_idx.min(new_len - 1);
                } else {
                    self.editor.doc_mut().cursor_mut().beat_idx = 0;
                }
            }
            Some(Modification::SetTuplet(group_span)) => {
                self.editor.doc_mut().cursor_mut().beat_idx =
                    (group_span.end_idx + 1).min(self.current_voice().beats().len() - 1);
            }
            _ => {}
        }
        result
    }

    /// Add an empty bar after the last one, like it, and move the cursor
    /// there (the editor's ghost bar). Not in the metronome's one bar.
    pub(crate) fn push_measure(&mut self) {
        if self.metronome_mode() {
            return;
        }
        self.with_undo_snapshot(|app| {
            let doc = app.editor.doc_mut();
            doc.edit_score(|score| {
                let last = &score.measures()[score.len() - 1];
                score.push(last.empty_like(last.time_signature()).without_tempo_change());
            });
            let cursor = Cursor { measure_idx: doc.score().len() - 1, beat_idx: 0, ..doc.cursor() };
            *doc.cursor_mut() = doc.score().clamp_cursor(cursor);
            // The new bar lies after the loop range, also one of all bars.
            let appended = app.editor.doc().score().len() - 1;
            app.range_follows(|r| Some(r.after_insert(appended)));
            true
        });
    }

    /// Put a copy of the cursor's bar right after it and move the cursor
    /// there, to the same beat (the bar menu). Not in the metronome's one bar.
    pub(crate) fn duplicate_current_measure(&mut self) {
        if self.metronome_mode() {
            return;
        }
        self.with_undo_snapshot(|app| {
            let doc = app.editor.doc_mut();
            let cursor = doc.score().clamp_cursor(doc.cursor());
            doc.edit_score(|score| {
                let copy = score.measures()[cursor.measure_idx].clone();
                score.insert(cursor.measure_idx + 1, copy.without_tempo_change());
            });
            *doc.cursor_mut() = Cursor { measure_idx: cursor.measure_idx + 1, ..cursor };
            app.range_follows(|r| Some(r.after_insert(cursor.measure_idx + 1)));
            true
        });
    }

    /// Empty the cursor's bar, every voice of it (the bar menu). In the
    /// metronome only the click bar or counter rhythm being edited.
    pub(crate) fn clear_current_measure(&mut self) {
        if self.metronome_mode() {
            self.apply_tool(ToolId::MetaResetMeasure.tool());
            return;
        }
        self.with_undo_snapshot(|app| {
            let doc = app.editor.doc_mut();
            let cursor = doc.score().clamp_cursor(doc.cursor());
            doc.edit_score(|score| {
                let measure = &mut score.measures_mut()[cursor.measure_idx];
                *measure = measure.empty_like(measure.time_signature());
            });
            *doc.cursor_mut() = Cursor { beat_idx: 0, ..cursor };
            true
        });
    }

    /// Respell the cursor's bar for reading, every voice (the bar menu's
    /// "Clean up bar", see [`grooph_measure::Measure::clean_up`]): every
    /// note stays where it starts, with its heads; only the written lengths
    /// and the rests change. The cursor stays on the beat sounding at its
    /// time. Not in the metronome.
    pub(crate) fn clean_up_current_measure(&mut self) {
        if self.metronome_mode() {
            return;
        }
        self.with_undo_snapshot(|app| {
            let doc = app.editor.doc_mut();
            let cursor = doc.score().clamp_cursor(doc.cursor());
            let tick = doc.score().tick_of(cursor);
            if doc.edit_score(|score| score.measures_mut()[cursor.measure_idx].clean_up())
                != Some(true)
            {
                return false;
            }
            *doc.cursor_mut() = doc.score().cursor_at_tick(cursor, tick);
            true
        });
    }

    /// Whether "Clean up bar" would change the cursor's bar.
    pub(crate) fn can_clean_up_current_measure(&self) -> bool {
        let doc = self.editor.doc();
        let cursor = doc.score().clamp_cursor(doc.cursor());
        doc.score().measures()[cursor.measure_idx].needs_clean_up()
    }

    /// Remove the currently active measure. Does nothing if only one measure
    /// remains (Score invariant: at least one measure).
    pub(crate) fn remove_current_measure(&mut self) {
        if self.editor.doc().score().len() <= 1 {
            return;
        }
        self.with_undo_snapshot(|app| {
            let idx = app.editor.doc().cursor().measure_idx;
            app.editor.doc_mut().edit_score(|s| s.remove(idx));
            let doc = app.editor.doc_mut();
            *doc.cursor_mut() = doc.score().clamp_cursor(doc.cursor());
            app.range_follows(|r| r.after_remove(idx));
            true
        });
    }

    /// "Save": if a pattern is active, overwrite its score (with its tempo) in place
    /// (keeping id and name); otherwise save a new one (see
    /// [`Self::save_pattern_as`]). Returns the pattern's id.
    /// The library keeps the score tab's score, also when it is saved from
    /// another page.
    pub(crate) fn save_active_pattern(&mut self) -> u64 {
        // The score carries the score tab's tempo, whichever page it is
        // saved from.
        let doc = &mut self.editor.docs.score;
        match doc.active_pattern_id {
            Some(id) if self.editor.library.contains(id) => {
                self.editor.library.update(id, doc.score.clone());
                doc.dirty = false;
                id
            }
            _ => self.save_pattern_as(),
        }
    }

    /// "Save as new": always create a new library entry under the next free
    /// "Pattern N" and make it the active pattern.
    pub(crate) fn save_pattern_as(&mut self) -> u64 {
        let doc = &mut self.editor.docs.score;
        let names = self.editor.library.patterns.iter().map(|p| p.name.as_str());
        let name = library::next_default_name("Pattern", names);
        let id = self.editor.library.add(name, doc.score.clone());
        doc.active_pattern_id = Some(id);
        doc.dirty = false;
        id
    }

    /// Practice's rhythm as a new pattern under the next free "Pattern N",
    /// with Practice's tempo. Practice's document stays a generator rhythm
    /// without a pattern. Returns the pattern's id.
    fn add_practice_pattern(&mut self) -> u64 {
        let mut score = self.editor.docs.practice.score.clone();
        score.set_start_bpm(self.playback_ctl.settings.practice.bpm);
        let names = self.editor.library.patterns.iter().map(|p| p.name.as_str());
        let name = library::next_default_name("Pattern", names);
        self.editor.library.add(name, score)
    }

    /// "Save rhythm" on the practice page, and "Save as new" in the library
    /// opened from there: Practice's rhythm becomes a new pattern, which
    /// opens in the score tab. That replaces the score tab's score, so its
    /// unsaved changes ask first. `now` is the UI time, for "✓ Saved".
    pub(crate) fn request_save_practice_rhythm(&mut self, now: f64) {
        if self.editor.docs.score.dirty {
            self.ui.dialogs.pending_load = Some(PendingLoad::PracticeRhythm);
        } else {
            self.save_practice_rhythm(now);
        }
    }

    /// Save Practice's rhythm as a new pattern and open the library with its
    /// name to type. Practice stays the
    /// page underneath; the pattern opens in the score tab once the library
    /// closes (see [`Self::open_practice_save`]). Returns the pattern's id.
    pub(crate) fn save_practice_rhythm(&mut self, now: f64) -> u64 {
        let id = self.add_practice_pattern();
        let library = &mut self.ui.library;
        library.renaming_pattern = Some(id);
        library.rename_typed =
            self.editor.library.get(id).map(|p| p.name.clone()).unwrap_or_default();
        library.open_on_close = Some(id);
        self.ui.dialogs.picker = Some(pickers::Picker::Library);
        self.saved(id, now);
        id
    }

    /// Once the library is closed, the pattern just saved from Practice
    /// opens in the score tab, unless it was deleted meanwhile. Run every
    /// frame.
    pub(crate) fn open_practice_save(&mut self) {
        if self.ui.dialogs.picker == Some(pickers::Picker::Library) {
            return;
        }
        if let Some(id) = self.ui.library.open_on_close.take()
            && self.editor.library.contains(id)
        {
            self.load_pattern(id);
        }
    }

    /// Replace the score tab's score, its tempo with it, with the saved
    /// pattern `id`, and show the score tab: every pattern opens there, on
    /// either staff, also while that tab is hidden (it shows in the tab bar
    /// then). The load is one undoable step. Transport is stopped so
    /// playback restarts cleanly.
    pub(crate) fn load_pattern(&mut self, id: u64) {
        let Some(pattern) = self.editor.library.get(id) else {
            return;
        };
        let mut score = pattern.score.clone();
        // A drum struck by two voices at once is a change to save.
        let undoubled = score.undouble_instruments();

        self.stop_transport(StopReason::Other);
        self.show_document(Document::Score);
        self.replace_score(score, Origin::Pattern { id, undoubled });
        self.show_loaded_pattern();
    }

    /// A loaded pattern or score link opens on the score tab. The library
    /// closes; the editor stays open if it was.
    fn show_loaded_pattern(&mut self) {
        self.ui.dialogs.picker = None;
        if self.tab() != Tab::Score {
            self.select_tab(Tab::Score);
        }
    }

    /// Entry point for the load button: if the working score has unsaved changes,
    /// defer to the confirmation dialog; otherwise load immediately.
    pub(crate) fn request_load_pattern(&mut self, id: u64) {
        let dirty = self.editor.docs.score.dirty;
        if self.editor.docs.score.active_pattern_id == Some(id) && !dirty {
            // Already loaded and unchanged.
            self.ui.library.open_on_close = None;
            self.show_document(Document::Score);
            self.show_loaded_pattern();
            return;
        }
        // Asking first leaves the metronome playing, in case of a cancel.
        if dirty {
            self.ui.dialogs.pending_load = Some(PendingLoad::Pattern(id));
        } else {
            self.load_pattern(id);
        }
    }

    pub(crate) fn delete_pattern(&mut self, id: u64) {
        self.editor.library.remove(id);
        self.forget_pattern(id);
        // Saved from Practice and deleted before the library closed: the
        // score tab keeps its score.
        if self.ui.library.open_on_close == Some(id) {
            self.ui.library.open_on_close = None;
        }
        if matches!(self.ui.dialogs.pending_load, Some(PendingLoad::Pattern(p)) if p == id) {
            self.ui.dialogs.pending_load = None;
        }
    }

    /// Open a shared link. A score link replaces the score tab's score and
    /// asks first if it has unsaved changes; a generator link replaces
    /// Practice's rhythm, a metronome or tempo-only link applies right away.
    pub(crate) fn open_link(&mut self, link: SharedLink) {
        let replaces_score =
            matches!(link.content, Some(LinkContent::Score(_))) && !self.opens_on_practice(&link);
        if replaces_score && self.editor.docs.score.dirty {
            self.ui.dialogs.pending_load = Some(PendingLoad::Link(Box::new(link)));
        } else {
            self.apply_link(link);
        }
    }

    pub(crate) fn apply_link(&mut self, link: SharedLink) {
        // Each content opens on its own page: a score link on the score tab
        // (on Practice if shared from there, or while the score tab is
        // hidden), a generator link on Practice,
        // a metronome link on the metronome, with its meter and click bar.
        let shares_score = matches!(link.content, Some(LinkContent::Score(_)));
        // A score with tempo changes opens in the score tab, also while it
        // is hidden: Practice never has any (#385).
        if matches!(&link.content, Some(LinkContent::Score(s)) if s.has_tempo_changes()) {
            self.ui.view.show_score_tab = true;
        }
        // The tempo of the page the link opens; a score tab's is in its
        // score already.
        let tempo_of = match &link.content {
            Some(LinkContent::Score(_)) if self.opens_on_practice(&link) => {
                Some(Document::Practice)
            }
            Some(LinkContent::Score(_)) => None,
            Some(LinkContent::Generator { .. }) => Some(Document::Practice),
            Some(LinkContent::Metronome(_)) => Some(Document::Metronome),
            None => Some(self.document()),
        };
        match link.content {
            Some(LinkContent::Score(score)) if self.opens_on_practice(&link) => {
                self.replace_practice_from_link(score);
            }
            Some(LinkContent::Score(score)) => self.replace_score_from_link(score),
            Some(LinkContent::Metronome(ts)) => {
                self.stop_transport(StopReason::Other);
                // The meter plays the link's counter rhythm, or none; a
                // `poly` link's as picked in the app.
                self.set_metronome_clicks(ts, link.poly, link.counter.clone());
                // Before its tempo, which is then the metronome's, not a
                // change of the page shown before.
                self.show_document(Document::Metronome);
                self.ui.mode = Mode::Playback;
            }
            Some(LinkContent::Generator { settings, seed }) => {
                self.stop_transport(StopReason::Other);
                self.show_document(Document::Practice);
                self.editor.generator.config.settings = GeneratorSettings {
                    custom_patterns: self.editor.generator.config.settings.custom_patterns,
                    ..settings
                };
                self.generate_new_score_with_seed(seed);
                self.ui.mode = Mode::Playback;
            }
            None => {}
        }
        // In the score tab an undoable edit of its start tempo, as in the
        // BPM picker; elsewhere the page's setting.
        if let (Some(bpm), Some(doc)) = (link.bpm, tempo_of) {
            self.set_page_bpm(doc, bpm);
        }
        if let Some(swing) = link.swing {
            self.tab_playback_mut().swing = swing;
        }
        // A rhythm's link plays the click it was shared with: its click bar
        // if it carries one, else the standard click.
        if shares_score {
            self.tab_playback_mut().metronome_click = link.click.is_some();
        }
        if let Some(bar) = link.click {
            self.set_meter_click_bar(bar);
        }
        // The link's progression replaces the one held, none if it has none.
        self.chords = link.chords;
        // A link's strum plays for the session, as its chords do; one without
        // a strum leaves the chord style the user chose.
        self.chord_style = match link.chord_style {
            ChordStyle::Strum { .. } => Some(link.chord_style),
            ChordStyle::Block => None,
        };
    }

    /// The chord style that plays: the link's strum for the session, else
    /// the chord settings'.
    pub(crate) fn effective_chord_style(&self) -> ChordStyle {
        self.chord_style.clone().unwrap_or_else(|| self.playback_ctl.chords.style())
    }

    /// Whether `link`'s rhythm opens on the practice page: one of the one
    /// line not shared from the score tab (as every link from before), or
    /// any while the score tab is hidden (a developer setting), so it does
    /// not open on a page the user does not have, nor ask about that page's
    /// unsaved changes.
    fn opens_on_practice(&self, link: &SharedLink) -> bool {
        // One with tempo changes opens in the score tab, which it shows.
        if matches!(&link.content, Some(LinkContent::Score(s)) if s.has_tempo_changes()) {
            return false;
        }
        !self.ui.view.show_score_tab
            || (!link.score_tab
                && matches!(&link.content, Some(LinkContent::Score(s)) if s.staff == grooph_measure::StaffKind::Line))
    }

    /// A rhythm shared from the practice page replaces its rhythm, as a new
    /// one from the generator would.
    fn replace_practice_from_link(&mut self, mut score: Score) {
        // A kit score link opens here while the score tab is hidden.
        score.voicing = score.derive_voicing(grooph_measure::Voicing::default());
        let undoubled = score.undouble_instruments();
        self.stop_transport(StopReason::Other);
        self.show_document(Document::Practice);
        self.replace_score(score, Origin::Link { undoubled });
        self.ui.dialogs.picker = None;
        self.ui.mode = Mode::Playback;
    }

    fn replace_score_from_link(&mut self, mut score: Score) {
        // The link has no rule; the content shows it.
        score.voicing = score.derive_voicing(grooph_measure::Voicing::default());
        let undoubled = score.undouble_instruments();
        self.stop_transport(StopReason::Other);
        self.show_document(Document::Score);
        self.replace_score(score, Origin::Link { undoubled });
        self.show_loaded_pattern();
    }

    /// Run a pending load after the unsaved-changes dialog. `now` is the
    /// UI time, for "✓ Saved".
    pub(crate) fn finish_pending_load(&mut self, pending: PendingLoad, now: f64) {
        match pending {
            PendingLoad::Pattern(id) => self.load_pattern(id),
            PendingLoad::Link(link) => self.apply_link(*link),
            PendingLoad::NewScore(staff) => self.new_score(staff),
            PendingLoad::PracticeRhythm => {
                self.save_practice_rhythm(now);
            }
        }
    }

    /// The measure a tool button shows: one beat of `template`, or a whole
    /// group for a tuplet, in a time signature it fills exactly.
    pub(crate) fn build_button_measure(template: BeatTemplate) -> Measure {
        let denominator = template.duration.base_note().denominator();
        let time_signature = match template.duration {
            Duration::Tuplet(TupletSpec { m, .. }) => TimeSignature::new(m, denominator),
            // A dotted value fills (2^(dots+1) - 1) of its smallest part.
            Duration::Dotted { dots, .. } => {
                TimeSignature::new((1 << (dots + 1)) - 1, denominator << dots)
            }
            Duration::Simple(..) => TimeSignature::new(1, denominator),
        };
        let mut measure = Measure::new_init(time_signature, template.kind);

        match template.duration {
            Duration::Tuplet(TupletSpec { n, .. }) => {
                for i in 0..n {
                    measure
                        .first_voice_mut()
                        .set_beat(i as BeatIdx, Beat::note(template.duration))
                        .unwrap();
                }
            }
            Duration::Dotted { .. } => {
                let beat = match template.kind {
                    BeatKind::Note => Beat::note(template.duration),
                    BeatKind::Rest => Beat::rest(template.duration),
                };
                measure.first_voice_mut().set_beat(0, beat).unwrap();
            }
            Duration::Simple(..) => {}
        }
        if !matches!(template.duration, Duration::Tuplet(..)) {
            if template.accented {
                measure.first_voice_mut().toggle_accent(0, Instrument::Rhythm);
            }
            if template.soft {
                measure.first_voice_mut().toggle_soft(0, Instrument::Rhythm);
            }
        }

        measure
    }

    /// Give the app a host's share sheet and permissions (Android).
    pub fn set_host(&mut self, host: Box<dyn Host>) {
        self.ui.host = Some(host);
    }

    /// The system back button: close what is open on top, one step at a
    /// time. `false` when nothing is, so the host can leave the app.
    pub fn back(&mut self) -> bool {
        // Calibration and the run summary float above every page.
        if let Some(cal) = &self.playback_ctl.play_along.calibration {
            if matches!(cal.phase, CalibrationPhase::Done { .. }) {
                self.playback_ctl.play_along.calibration = None;
            } else {
                // Cancel.
                self.stop_transport(StopReason::Other);
            }
            return true;
        }
        if self.playback_ctl.transport_state == TransportState::Stopped
            && self.playback_ctl.accuracy.tracker.last_summary().is_some()
        {
            self.playback_ctl.accuracy.tracker.dismiss_summary();
            return true;
        }
        // Practice's and the score tab's options sheet.
        let practice_page = matches!(self.tab(), Tab::Practice | Tab::Score);
        let ui = &mut self.ui;
        if ui.dialogs.link_error.take().is_some()
            || ui.dialogs.pending_load.take().is_some()
            || ui.library.renaming_pattern.take().is_some()
        {
            return true;
        }
        if ui.dialogs.picker.is_some() {
            // As when the picker closes itself.
            ui.dialogs.close_picker();
            return true;
        }
        ui.mode = match ui.mode {
            // A page's editor ("Done"), back to the page itself.
            Mode::Edit => {
                ui.shell.options_collapsed = true;
                Mode::Playback
            }
            // The options sheet, when unfolded.
            _ if practice_page && !ui.shell.options_collapsed => {
                ui.shell.options_collapsed = true;
                return true;
            }
            _ => return false,
        };
        true
    }

    /// The app went to the background: stop playing and let go of the audio
    /// device, as the web page does when its tab is hidden, and of the
    /// microphone, which no frame would close while hidden.
    pub fn hidden(&mut self) {
        self.stop_transport(StopReason::Other);
        self.playback_ctl.audio = None;
        self.playback_ctl.mic.input = None;
    }

    /// Esc: into or out of the page's editor.
    fn toggle_edit(&mut self) {
        match self.ui.mode {
            Mode::Edit => self.leave_editor(),
            Mode::Playback => self.ui.mode = Mode::Edit,
            _ => {}
        }
    }

    /// Done: back from a page's editor to the page itself, its options sheet
    /// folded away, so the card, ring or staff shows.
    pub(crate) fn leave_editor(&mut self) {
        self.ui.mode = Mode::Playback;
        self.ui.shell.options_collapsed = true;
    }

    fn audio_state(&self) -> PlayerState {
        if self.playback_ctl.transport_state == TransportState::Playing {
            PlayerState::Playing
        } else {
            PlayerState::Stopped
        }
    }

    fn start_playback(&mut self) {
        // The drum map list takes the MIDI input: no run while it is open.
        if self.playback_ctl.transport_state == TransportState::Playing || self.drum_map_open() {
            return;
        }
        // Each run of endless mode is a new one, from two fresh bars.
        if self.endless_runs() {
            self.generate_new_score();
        }
        self.playback_ctl.transport_state = TransportState::Playing;
        if let Some(audio) = &mut self.playback_ctl.audio {
            audio.restart();
        }
        let midi_connected =
            self.playback_ctl.midi.input.as_ref().is_some_and(|input| input.is_connected());
        let accuracy_start = midi_connected.then(clock::now_seconds);
        self.playback_ctl.play_along.engaged = false;
        self.playback_ctl.accuracy.tracker.dismiss_summary();
        if self.accuracy_active() {
            self.playback_ctl.accuracy.tracker.on_playback_start(accuracy_start);
        } else {
            self.playback_ctl.accuracy.tracker.on_playback_stop();
        }
        self.playback_ctl.playback.reset();
        self.playback_ctl.loop_play = LoopPlayback::default();
        // Playback starts at the loop range's first bar.
        let start = playback_clock::loop_start(&self.score_timing());
        self.playback_ctl.playback.smooth_tick = start;
        self.playback_ctl.playback.heard_tick = start;
        if let Some(t) = accuracy_start.filter(|_| self.accuracy_active()) {
            self.playback_ctl.accuracy.tracker.on_playback_start_at(t, start);
        }
        // Mark the count-in as pending until the UI clock is known (first
        // frame of the measure panel fills in `since`).
        if self.playback_options().count_in {
            self.playback_ctl.playback.count_in = CountInState::Waiting { since: f64::NAN };
        }

        // The view in a chat has no permission for a wake lock.
        if !self.embedded() {
            self.ui.platform.acquire_wake_lock();
        }
    }

    /// Stop playing. With "keep the reached tempo", `reason` decides what
    /// the Score keeps (#385); Practice and the Metronome keep it always.
    fn stop_transport(&mut self, reason: StopReason) {
        if self.playback_ctl.transport_state == TransportState::Stopped {
            return;
        }
        // Asked while still playing: the bar being played.
        let heard = self.heard_ramp_bpm();
        self.playback_ctl.transport_state = TransportState::Stopped;
        let doc = self.editor.document;
        if self.tab_playback().tempo_ramp.keep_reached
            && let Some(bpm) = heard
            && bpm != self.page_bpm(doc)
            && self.playback_ctl.play_along.calibration.is_none()
        {
            match (doc, reason) {
                // The score's start tempo: an undoable edit when the user
                // stops, kept without a step of its own on a page switch,
                // and not at all otherwise.
                (Document::Score, StopReason::User) => {
                    self.edit_score_tempo(true, |score| score.set_start_bpm(bpm));
                }
                (Document::Score, StopReason::PageSwitch) => {
                    self.edit_score_tempo(false, |score| score.set_start_bpm(bpm));
                }
                (Document::Score, StopReason::Other) => {}
                // Practice's and the metronome's setting, whatever stopped.
                (_, _) => self.set_page_bpm(doc, bpm),
            }
        }
        if self.playback_ctl.play_along.calibration.is_some() {
            self.playback_ctl.accuracy.tracker.discard_session();
        } else {
            self.playback_ctl.accuracy.tracker.on_playback_stop();
        }
        self.playback_ctl.play_along.engaged = false;
        self.playback_ctl.playback.reset();
        self.playback_ctl.loop_play = LoopPlayback::default();
        self.end_calibration_run();

        self.ui.platform.release_wake_lock();
    }

    pub fn toggle_playback(&mut self) {
        match self.playback_ctl.transport_state {
            TransportState::Stopped => self.start_playback(),
            TransportState::Playing => self.stop_transport(StopReason::User),
        }
        info!("Toggle playback: {:?}", self.playback_ctl.transport_state);
    }

    /// Whether timing feedback is at work: switched on, in Practice (the
    /// rhythm to play along with), the metronome (its clicks and counter
    /// rhythm) and the score tab (its score, on one line or the kit's
    /// staff), but not while the score tab's score is edited. Never in the
    /// view in a chat.
    pub(crate) fn accuracy_active(&self) -> bool {
        self.playback_ctl.feedback.accuracy_enabled
            && !self.embedded()
            && !(self.document() == Document::Score && self.editing())
    }

    fn set_accuracy_enabled(&mut self, enabled: bool) {
        let ctl = &mut self.playback_ctl;
        ctl.accuracy.set_enabled(&mut ctl.feedback.accuracy_enabled, enabled, ctl.transport_state);
    }

    fn default_measure() -> Measure {
        let mut m = Measure::new(TimeSignature::FOUR_FOUR);
        m.first_voice_mut().set_beat(0, Beat::note(q())).unwrap();
        m.first_voice_mut().set_beat(1, Beat::note(q())).unwrap();
        m.first_voice_mut().set_beat(2, Beat::note(q())).unwrap();
        m.first_voice_mut().set_beat(3, Beat::note(q())).unwrap();
        m
    }

    fn build_count_config(&self) -> Option<CountConfig> {
        let counting = self.ui.view.counting;
        let subdivision = counting.base.subdivision()?;
        Some(CountConfig { subdivision, system: counting.system })
    }

    /// The rows of text the staff shows and their sides: the count while
    /// it is on, the stickings while they are, except in the metronome,
    /// whose clicks are played by no hand.
    fn text_rows(&self) -> grooph_layout::text_rows::TextRows {
        let sticking = self.ui.view.sticking;
        grooph_layout::text_rows::TextRows {
            count: self.build_count_config().map(|_| text_side(self.ui.view.counting.above)),
            sticking: (sticking.shown && !self.metronome_mode()).then(|| text_side(sticking.above)),
        }
    }

    pub fn new(cc: &CreationContext) -> Self {
        // Read before the link is opened, which clears the query.
        let query = platform::link_query();
        let embed = query.as_deref().and_then(embed_params);
        Self::new_with(cc, embed, query)
    }

    /// [`Self::new`] with the page's query and whether it embeds the app.
    pub(crate) fn new_with(
        cc: &CreationContext,
        embed: Option<EmbedParams>,
        query: Option<String>,
    ) -> Self {
        add_font(&cc.egui_ctx);
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let ff = FontFamily::Name("music".into());

        // Embedded, the user's own settings and library stay out of the chat.
        let saved = cc
            .storage
            .filter(|_| embed.is_none())
            .and_then(|storage| storage.get_string(APP_STATE_KEY));
        let (mut state, state_backup) = persist::restore(saved.as_deref());

        state.audio_settings = state.audio_settings.clamped();

        // Precompute button measures for all insert-beat tools
        let mut button_measures: HashMap<crate::tools::ToolId, Measure> = HashMap::new();
        for t in all_tools() {
            match t.kind {
                ToolKind::InsertBeat(template) => {
                    button_measures.insert(t.id, Self::build_button_measure(template));
                }
                ToolKind::Modify(Modifier::ToggleDotted { dots }) => {
                    button_measures.insert(
                        t.id,
                        Self::build_button_measure(BeatTemplate {
                            kind: BeatKind::Note,
                            duration: Duration::Dotted { dots, base: Quarter },
                            accented: false,
                            soft: false,
                        }),
                    );
                }
                ToolKind::Modify(Modifier::ToggleAccent) => {
                    button_measures.insert(
                        t.id,
                        Self::build_button_measure(BeatTemplate {
                            kind: BeatKind::Note,
                            duration: Duration::Simple(Quarter),
                            accented: true,
                            soft: false,
                        }),
                    );
                }
                ToolKind::Modify(Modifier::ToggleSoft) => {
                    button_measures.insert(
                        t.id,
                        Self::build_button_measure(BeatTemplate {
                            kind: BeatKind::Note,
                            duration: Duration::Simple(Quarter),
                            accented: false,
                            soft: true,
                        }),
                    );
                }
                _ => {}
            }
        }

        let midi = if embed.is_some() { None } else { Some(MidiInput::new()) };
        let (mut midi_input, midi_input_ports) = match midi.transpose() {
            Ok(None) => (None, Vec::new()),
            Ok(Some(mut input)) => {
                let ports = input.available_ports().unwrap_or_default();
                (Some(input), ports)
            }
            Err(err) => {
                warn!("Failed to initialize MIDI input: {:?}", err);
                (None, Vec::new())
            }
        };

        if let Some(ref mut input) = midi_input {
            let ctx = cc.egui_ctx.clone();
            input.set_event_notifier(Some(Arc::new(move || ctx.request_repaint())));
        }

        if let (Some(input), Some(port_id)) =
            (midi_input.as_mut(), state.devices.midi_port_id.as_ref())
            && let Some(idx) = input.find_port_index_by_id(port_id)
        {
            let _ = input.connect(idx);
        }

        // The transport sync's port, the saved one connected as the input's is.
        let mut sync_input = if embed.is_some() {
            None
        } else {
            match grooph_midi::MidiSyncInput::new() {
                Ok(input) => Some(input),
                Err(err) => {
                    warn!("Failed to initialize MIDI sync input: {:?}", err);
                    None
                }
            }
        };
        // A transport event wakes an idle UI, which takes it in its frame.
        if let Some(input) = sync_input.as_mut() {
            let ctx = cc.egui_ctx.clone();
            input.set_event_notifier(Some(Arc::new(move || ctx.request_repaint())));
        }
        if let (Some(input), Some(port_id)) =
            (sync_input.as_mut(), state.devices.sync_port_id.as_ref())
        {
            let _ = input.available_ports();
            if let Some(idx) = input.find_port_index_by_id(port_id) {
                let _ = input.connect(idx);
            }
        }

        // MIDI out: the saved port is reconnected at the first frame where
        // ports can be listed (see `Grooph::refresh_midi_out`).
        let midi_out_pending =
            state.devices.midi_out.port_id.is_some() || state.devices.midi_out.drum_port.is_some();
        // The drum notes' own port is a second output, with its own connection.
        let new_output = || match grooph_midi::MidiOutput::new() {
            Ok(output) => Some(Arc::new(std::sync::Mutex::new(output))),
            Err(err) => {
                warn!("Failed to initialize MIDI out: {:?}", err);
                None
            }
        };
        let (midi_out, drum_output) =
            if embed.is_some() { (None, None) } else { (new_output(), new_output()) };

        let platform = PlatformRuntime::new();
        platform.install_listeners(cc.egui_ctx.clone());
        if embed.is_none() {
            update_check::start(cc.egui_ctx.clone());
        }

        let mut generator = GeneratorState::new(state.generator);
        let score_doc = state.score_doc.into_doc(&state.library);
        // Saved before Practice had its own: Practice starts with a new rhythm.
        let practice_doc = match state.practice_doc {
            Some(doc) => doc.into_doc(&state.library),
            None => RhythmDoc::new(
                generator.generate().unwrap_or_else(|| Score::single(Self::default_measure())),
                Cursor::start(),
            ),
        };
        let mut app = Self {
            editor: EditorState {
                document: Document::Score,
                docs: Documents {
                    metronome: state.metronome.into_doc(),
                    practice: practice_doc,
                    score: score_doc,
                },
                button_measures,
                instrument: Instrument::Snare,
                settings: state.editor,
                library: state.library,
                state_backup,
                metronome: MetronomeState::new(),
                generator,
            },
            playback_ctl: PlaybackController {
                transport_state: TransportState::Stopped,
                settings: TabPlayback {
                    metronome: state.metronome_playback,
                    practice: state.practice_playback,
                    score: state.score_playback,
                },
                audio: None,
                audio_cfg: AudioConfig { settings: state.audio_settings },
                playback: PlaybackState::default(),
                devices: state.devices,
                chords: state.chords,
                feedback: state.feedback,
                accuracy: AccuracyState::default(),
                midi: MidiState {
                    input: midi_input,
                    available_ports: midi_input_ports,
                    output: midi_out,
                    drum_output,
                    drum_output_error: None,
                    output_ports: Vec::new(),
                    output_applied: None,
                    drum_applied: None,
                    output_pending: midi_out_pending,
                    output_error: None,
                    sync_input,
                    sync_ports: Vec::new(),
                    sync_listed_at: f64::NEG_INFINITY,
                    sync_lost: false,
                    sync_following: false,
                    sync_seek_now: false,
                    sync_settle_until: None,
                    sync_ratio: None,
                    sync_shown: None,
                    sync_error: None,
                },
                mic: MicState::default(),
                play_along: PlayAlongState::default(),
                loop_play: LoopPlayback::default(),
            },
            ui: UiShell {
                mode: Mode::Playback,
                platform,
                fonts: Fonts {
                    music_font_id: FontId::new(16.0, ff),
                    font_bump: 8.0,
                    baseline_dark: None,
                    baseline_light: None,
                },
                layout: LayoutSettings::default(),
                view: state.view,
                staff: StaffView::default(),
                library: LibraryUi::default(),
                dialogs: Dialogs::default(),
                shell: ShellState::default(),
                host: None,
                embed: embed.map(|params| Embed::new(&cc.egui_ctx, params)),
            },
            chords: None,
            chord_style: None,
        };
        // The page the More screen was opened from, then the saved tab;
        // Practice for the score tab while it is hidden.
        let shown = |tab| match tab {
            Tab::Score if !state.view.show_score_tab => Tab::Practice,
            tab => tab,
        };
        app.select_tab(shown(state.document.tab()));
        app.select_tab(shown(state.tab));
        // The editor of that page, if it was open.
        if state.editing && app.ui.mode == Mode::Playback && !app.embedded() {
            app.ui.mode = Mode::Edit;
        }
        // A link opens after the saved tab, so its tab wins.
        if let Some(query) = query {
            app.open_link_from_url(&query);
        }
        // Embedded, only the metronome is shown, whatever the link opened.
        if app.embedded() && !app.metronome_mode() {
            app.select_tab(Tab::Metronome);
        }
        app
    }

    /// Open the link the app was started with (web only) and drop its
    /// parameters from the address bar, so a reload keeps later edits.
    fn open_link_from_url(&mut self, query: &str) {
        match grooph_link::parse_query(query) {
            Ok(None) => return,
            Ok(Some(link)) => self.open_link(link),
            Err(err) => {
                warn!("Cannot open link: {err}");
                self.ui.dialogs.link_error = Some(err);
            }
        }
        platform::clear_link_query();
    }
}

#[cfg(test)]
mod tests {
    use super::{CountingBase, CountingSettings, PersistedState};
    use crate::documents::{Doc, Document};
    use crate::shell::Tab;
    use grooph_measure::counting::CountingSystem;
    use grooph_measure::{Measure, Score, TimeSignature};

    #[test]
    fn button_measures_fill_their_time_signature() {
        use super::Grooph;
        use crate::tools::{ToolKind, all_tools};
        use grooph_measure::grid::DEFAULT_GRID;

        let templates = all_tools().iter().filter_map(|t| match t.kind {
            ToolKind::InsertBeat(template) => Some(template),
            _ => None,
        });
        let dotted = super::BeatTemplate {
            kind: grooph_measure::BeatKind::Note,
            duration: grooph_measure::duration::Duration::Dotted {
                dots: 1,
                base: grooph_measure::duration::NoteValue::Quarter,
            },
            accented: false,
            soft: false,
        };
        let quarter = super::BeatTemplate {
            duration: grooph_measure::duration::Duration::Simple(
                grooph_measure::duration::NoteValue::Quarter,
            ),
            ..dotted
        };
        let accented = super::BeatTemplate { accented: true, ..quarter };
        let soft = super::BeatTemplate { soft: true, ..quarter };
        let mut count = 0;
        for template in templates.chain([dotted, accented, soft]) {
            let measure = Grooph::build_button_measure(template);
            let ticks: u32 = measure
                .first_voice()
                .beats()
                .iter()
                .map(|b| DEFAULT_GRID.ticks_of(&b.duration).unwrap())
                .sum();
            let ts = measure.time_signature();
            assert_eq!(ticks, DEFAULT_GRID.ticks_per_measure(&ts), "{:?}", template.duration);
            let first = measure.first_voice().beats()[0];
            assert_eq!((first.kind(), first.duration), (template.kind, template.duration));
            if !template.duration.is_tuplet() {
                assert_eq!(measure.first_voice().beats().len(), 1, "{:?}", template.duration);
                assert_eq!((first.accented(), first.soft()), (template.accented, template.soft));
            }
            count += 1;
        }
        assert!(count > 10);
    }

    #[test]
    fn back_closes_one_layer_at_a_time() {
        use super::{Grooph, Mode};
        use crate::pickers::Picker;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Settings);
        assert!(app.back());
        assert_eq!(app.ui.dialogs.picker, None);
        assert_eq!(app.ui.mode, Mode::MoreMenu);
        // The MIDI input picker opened from Play along goes back to it.
        app.ui.dialogs.picker = Some(Picker::MidiInput);
        app.ui.dialogs.picker_return = vec![Picker::PlayAlong];
        assert!(app.back());
        assert_eq!(app.ui.dialogs.picker, Some(Picker::PlayAlong));
        assert!(app.back());
        assert_eq!(app.ui.dialogs.picker, None);
        // Nothing left to close: the host leaves the app. The practice
        // options sheet is not on this page, so it does not count.
        app.ui.shell.options_collapsed = false;
        assert!(!app.back());
        assert_eq!(app.ui.mode, Mode::MoreMenu);
        // On the practice page, back folds the sheet first.
        app.select_tab(Tab::Practice);
        assert!(app.back());
        assert!(app.ui.shell.options_collapsed);
        assert!(!app.back());
        // Leaving an editor, by back, Esc or Done, shows the page itself:
        // its sheet folds away too.
        for tab in [Tab::Practice, Tab::Metronome] {
            app.select_tab(tab);
            for leave in [
                Grooph::back as fn(&mut Grooph) -> bool,
                |app| {
                    app.toggle_edit();
                    true
                },
                |app| {
                    app.leave_editor();
                    true
                },
            ] {
                app.ui.shell.options_collapsed = false;
                app.edit_page();
                assert!(leave(&mut app));
                assert_eq!(app.ui.mode, Mode::Playback, "{tab:?}");
                assert!(app.ui.shell.options_collapsed, "{tab:?}");
            }
        }
    }

    #[test]
    fn an_editor_folds_the_options_sheet_as_it_opens() {
        use super::Grooph;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        for tab in [Tab::Practice, Tab::Score, Tab::Metronome] {
            app.select_tab(tab);
            app.ui.shell.options_collapsed = false;
            shell_frame(&mut app, &ctx, 0.0, vec![]);
            app.edit_page();
            shell_frame(&mut app, &ctx, 0.1, vec![]);
            // Folded already, so Done shows no sheet sliding shut.
            assert!(app.ui.shell.options_collapsed, "{tab:?}");
            app.leave_editor();
        }
    }

    #[test]
    fn more_leaves_the_playing_metronome_alone() {
        use super::{Grooph, Mode, TransportState};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Metronome);
        app.start_playback();
        app.select_tab(Tab::More);
        assert_eq!(app.tab(), Tab::More);
        assert!(app.metronome_mode());
        assert_eq!(app.playback_ctl.transport_state, TransportState::Playing);
        app.select_tab(Tab::Metronome);
        assert_eq!(app.ui.mode, Mode::Playback);
        assert_eq!(app.playback_ctl.transport_state, TransportState::Playing);
        // From More to a rhythm page the metronome closes, as from its tab.
        app.select_tab(Tab::More);
        app.select_tab(Tab::Practice);
        assert!(!app.metronome_mode());
        assert_eq!(app.playback_ctl.transport_state, crate::TransportState::Stopped);
    }

    #[test]
    fn library_holds_the_score_and_loads_it_into_the_score_tab() {
        use super::{Grooph, Mode, TransportState};
        use crate::pickers::Picker;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        app.editor.doc_mut().edit_score(|s| {
            *s = Score::single(Measure::new(TimeSignature::new(3, 4)))
                .with_staff(grooph_measure::StaffKind::Kit)
        });
        let rhythm = app.editor.doc().score().clone();
        app.save_pattern_as();
        let id = app.editor.rhythm_doc().active_pattern_id.unwrap();

        // Through the metronome to More: the library leaves it open.
        app.select_tab(Tab::Metronome);
        app.start_playback();
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Library);
        assert!(app.metronome_mode());
        // Saving keeps the score tab's score, not the click bar, and the
        // click plays on.
        app.save_pattern_as();
        assert!(app.metronome_mode());
        assert_eq!(app.playback_ctl.transport_state, TransportState::Playing);
        assert_eq!(format!("{:?}", app.editor.docs.score.score), format!("{rhythm:?}"));
        let saved = app.editor.docs.score.active_pattern_id.unwrap();
        let saved = app.editor.library.get(saved).unwrap();
        assert_eq!(format!("{:?}", saved.score), format!("{rhythm:?}"));
        // So does loading.
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::Score);
        app.edit_page();
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::More);

        // Loading closes the dialog and opens the score tab.
        app.request_load_pattern(id);
        assert_eq!(app.tab(), Tab::Score);
        assert_eq!(app.ui.dialogs.picker, None);
        app.editor.rhythm_doc_mut().unwrap().active_pattern_id = None;
        app.editor.rhythm_doc_mut().unwrap().dirty = true;
        // From the practice page too, which keeps its rhythm.
        app.select_tab(Tab::Practice);
        let practice = format!("{:?}", app.editor.doc().score());
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Library);
        app.request_load_pattern(id);
        // The score tab's unsaved changes ask first, above the library.
        assert_eq!(app.tab(), Tab::More);
        assert_eq!(app.ui.dialogs.picker, Some(Picker::Library));
        let pending = app.ui.dialogs.pending_load.take().unwrap();
        app.finish_pending_load(pending, 0.0);
        assert_eq!(app.tab(), Tab::Score);
        assert_eq!(app.ui.dialogs.picker, None);
        assert_eq!(app.editor.rhythm_doc().active_pattern_id, Some(id));
        app.select_tab(Tab::Practice);
        assert_eq!(format!("{:?}", app.editor.doc().score()), practice);
        // Loading in the editor stays there.
        app.select_tab(Tab::Score);
        app.edit_page();
        app.editor.rhythm_doc_mut().unwrap().active_pattern_id = None;
        app.request_load_pattern(id);
        assert_eq!(app.ui.mode, Mode::Edit);
    }

    #[test]
    fn mixer_dialog_fits_its_sliders_where_the_screen_allows() {
        use super::Grooph;
        use crate::mixer_panel::mixer_width;
        use crate::pickers::Picker;
        use eframe::egui::{Pos2, RawInput, Rect, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.ui.dialogs.picker = Some(Picker::Mixer);
        let mut frame = |width: f32| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0))),
                ..Default::default()
            };
            let mut measured = None;
            let mut output = ctx.run_ui(input, |ui| {
                app.apply_style(ui);
                app.settings_picker(ui);
                measured = mixer_width(ui);
            });
            output.textures_delta.clear();
            measured.unwrap()
        };
        let mut sizes = Vec::new();
        for _ in 0..4 {
            sizes.push(frame(1200.0));
        }
        // Wider than the other dialogs, measured once and then stable.
        let wide = *sizes.last().unwrap();
        assert!(wide > 380.0 && wide < 1100.0, "{sizes:?}");
        assert_eq!(sizes[2], wide, "{sizes:?}");
    }

    #[test]
    fn library_previews_render_at_phone_width() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::{Pos2, RawInput, Rect, vec2};
        use grooph_measure::Beat;
        use grooph_measure::duration::{e, q, s, t8};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        // From sparse to too dense for the row, which then clips.
        for d in [q(), e(), s(), t8()] {
            let mut m = Measure::new(TimeSignature::FOUR_FOUR);
            let mut i = 0;
            while i < m.first_voice().beats().len() {
                m.first_voice_mut().set_beat(i, Beat::note(d)).unwrap();
                i += 1;
            }
            app.editor.doc_mut().edit_score(|s| *s = Score::new(vec![m.clone(), m]));
            app.save_pattern_as();
        }
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Library);
        for _ in 0..3 {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 844.0));
            let input = RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                app.apply_style(ui);
                app.settings_picker(ui);
            });
            output.textures_delta.clear();
        }
        assert_eq!(app.ui.dialogs.picker, Some(Picker::Library));
    }

    #[test]
    fn the_library_holds_rhythms_only() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::{Pos2, RawInput, Rect, Shape, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.save_pattern_as();
        let texts = |app: &mut Grooph| {
            let mut texts = Vec::new();
            for _ in 0..2 {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 844.0));
                let input = RawInput { screen_rect: Some(screen), ..Default::default() };
                let mut output = ctx.run_ui(input, |ui| {
                    app.apply_style(ui);
                    app.settings_picker(ui);
                });
                output.textures_delta.clear();
                texts = output
                    .shapes
                    .iter()
                    .filter_map(|clipped| match &clipped.shape {
                        Shape::Text(text) => Some(text.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
            }
            texts
        };
        // From every page, and from More in front of each: the rhythms, no
        // halves and no presets.
        for tab in [Tab::Practice, Tab::Score, Tab::Metronome] {
            for more in [false, true] {
                app.select_tab(tab);
                if more {
                    app.select_tab(Tab::More);
                }
                app.ui.dialogs.picker = Some(Picker::Library);
                let shown = texts(&mut app);
                assert!(shown.iter().any(|t| t == "Pattern 1"), "{tab:?}: {shown:?}");
                assert!(
                    !shown.iter().any(|t| t == "Rhythms" || t.contains("Preset")),
                    "{tab:?}: {shown:?}"
                );
                assert_eq!(app.ui.dialogs.picker, Some(Picker::Library));
            }
        }
    }

    /// Runs frames of the shell at phone size, `time` seconds into the run,
    /// with `events` in the first.
    fn shell_frame(
        app: &mut super::Grooph,
        ctx: &eframe::egui::Context,
        time: f64,
        events: Vec<eframe::egui::Event>,
    ) {
        use eframe::egui::{Pos2, RawInput, Rect, vec2};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 844.0));
        let input =
            RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            app.apply_style(ui);
            app.shell_ui(ui);
            app.update_endless();
            app.handle_keyboard_input(ui);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn endless_mode_drops_played_bars_behind_the_more_screen() {
        use super::Grooph;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Practice);
        app.editor.generator.config.endless = true;
        app.tab_playback_mut().bpm = 240;
        app.start_playback();
        app.select_tab(Tab::More);
        // A minute at 240 BPM: sixty bars of 4/4 go by.
        let mut time = 0.0;
        while time < 60.0 {
            shell_frame(&mut app, &ctx, time, vec![]);
            time += 0.1;
        }
        assert!(app.editor.doc().score().len() <= 4, "{} bars", app.editor.doc().score().len());
    }

    #[test]
    fn endless_mode_leaves_the_edited_score_alone() {
        use super::Grooph;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Practice);
        app.editor.generator.config.endless = true;
        app.select_tab(Tab::Score);
        app.edit_page();
        // The score tab's tempo is its score's (#385).
        app.editor.docs.score.score.set_start_bpm(240);
        let score = format!("{:?}", app.editor.doc().score());
        app.start_playback();
        // Also past the last bar and behind the More screen opened from Edit.
        let mut time = 0.0;
        while time < 20.0 {
            if time == 10.0 {
                app.select_tab(Tab::More);
            }
            shell_frame(&mut app, &ctx, time, vec![]);
            time += 0.5;
        }
        assert_eq!(format!("{:?}", app.editor.doc().score()), score);
    }

    #[test]
    fn esc_on_the_more_screen_closes_the_dialog_first() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::{Event, Key, Modifiers};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Mixer);
        shell_frame(&mut app, &ctx, 0.0, vec![]);
        let esc = |pressed| Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        shell_frame(&mut app, &ctx, 0.1, vec![esc(true), esc(false)]);
        assert_eq!(app.ui.dialogs.picker, None);
        assert_eq!(app.tab(), Tab::More);
        // Without a dialog, Esc stays on More, also with the metronome
        // behind it: its click bar editor does not open.
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::More);
        shell_frame(&mut app, &ctx, 0.2, vec![esc(true), esc(false)]);
        assert_eq!(app.tab(), Tab::More);
        assert!(app.metronome_mode());
        app.select_tab(Tab::Metronome);
        assert_eq!(app.ui.mode, super::Mode::Playback);
    }

    #[test]
    fn save_is_off_while_there_is_nothing_new_to_save() {
        use super::Grooph;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        // Rhythms: a new one while none is active, then the active one only
        // with changes.
        app.editor.rhythm_doc_mut().unwrap().active_pattern_id = None;
        let target = app.rhythm_save_target();
        assert_eq!((target.overwrites, target.enabled), (None, true));
        app.save_pattern_as();
        let target = app.rhythm_save_target();
        assert!(target.overwrites.is_some() && !target.enabled);
        app.editor.rhythm_doc_mut().unwrap().dirty = true;
        assert!(app.rhythm_save_target().enabled);
    }

    #[test]
    fn a_load_that_asks_first_leaves_the_metronome_playing() {
        use super::{Grooph, TransportState};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        let id = app.save_pattern_as();
        app.editor.rhythm_doc_mut().unwrap().dirty = true;
        app.select_tab(Tab::Metronome);
        app.start_playback();
        app.select_tab(Tab::More);
        app.request_load_pattern(id);
        assert!(app.ui.dialogs.pending_load.is_some());
        assert!(app.metronome_mode());
        assert_eq!(app.playback_ctl.transport_state, TransportState::Playing);
        // Loading after all puts the metronome away.
        let pending = app.ui.dialogs.pending_load.take().unwrap();
        app.finish_pending_load(pending, 0.0);
        assert!(!app.metronome_mode());
        assert_eq!(app.editor.rhythm_doc().active_pattern_id, Some(id));
    }

    #[test]
    fn library_dialog_stays_within_a_phone_screen() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::Id;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        let first = app.save_pattern_as();
        app.save_pattern_as();
        app.save_pattern_as();
        app.editor.library.patterns[1].name = "A name far too long for a phone's dialog".into();
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Library);
        let width = |app: &mut Grooph| {
            for i in 0..3 {
                shell_frame(app, &ctx, f64::from(i) * 0.1, vec![]);
            }
            ctx.memory(|m| m.area_rect(Id::unique("settings_picker"))).unwrap().width()
        };
        let closed = width(&mut app);
        assert!(closed <= 390.0, "{closed}");
        // Renaming opens a field and two buttons under the card.
        app.ui.library.renaming_pattern = Some(first);
        assert_eq!(width(&mut app), closed);
    }

    #[test]
    fn a_link_asks_first_for_a_rhythm_put_aside_by_the_metronome() {
        use super::Grooph;
        use grooph_link::{LinkContent, SharedLink};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        app.select_tab(Tab::Score);
        app.edit_page();
        app.editor.rhythm_doc_mut().unwrap().dirty = true;
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::More);
        // The metronome has no unsaved changes; the rhythm behind it has.
        let score = Score::single(Measure::new(TimeSignature::new(3, 4)))
            .with_staff(grooph_measure::StaffKind::Kit);
        app.open_link(SharedLink {
            content: Some(LinkContent::Score(score)),
            ..Default::default()
        });
        assert!(app.ui.dialogs.pending_load.is_some());
        assert!(app.metronome_mode());
    }

    #[test]
    fn a_link_opens_its_section_marks_and_sharing_writes_them_back() {
        use super::Grooph;

        // From the score tab and from practice (a one-line rhythm without p).
        for page in ["&p=score", ""] {
            let cc = crate::test_support::creation_context(eframe::egui::Context::default());
            let mut app = Grooph::new(&cc);
            app.ui.view.show_score_tab = true;
            let query = format!("v=2&r=4/4+q+q+q+q+%7C+h+h&marks=1:A,2:R%26B+x%3Ay%2Cz{page}");
            app.open_link(grooph_link::parse_query(&query).unwrap().unwrap());
            let score = app.editor.doc().score().clone();
            assert_eq!(score.section_mark(0), Some("A"), "{query}");
            assert_eq!(score.section_mark(1), Some("R&B x:y,z"), "{query}");
            let url = app.share_link_url().unwrap();
            assert!(url.contains("&marks=1:A,2:R%26B+x%3Ay%2Cz"), "{url}");
            let shared = grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap();
            let Some(grooph_link::LinkContent::Score(back)) = shared.content else {
                panic!("{url}")
            };
            assert_eq!(back.annotations(), score.annotations(), "{url}");
        }
    }

    #[test]
    fn a_link_strum_plays_for_the_session_and_is_shared_with_its_chords() {
        use super::Grooph;
        use grooph_measure::ChordStyle;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        assert_eq!(app.effective_chord_style(), ChordStyle::Block);
        let link =
            grooph_link::parse_query("v=2&ts=4/4&chords=Am|F&strum=q@D+e@U").unwrap().unwrap();
        app.open_link(link);
        assert!(matches!(app.effective_chord_style(), ChordStyle::Strum { .. }));
        let url = app.shared_link().to_url("/").unwrap();
        assert!(url.contains("&strum="), "{url}");
        // A link without a strum leaves the chord style the user chose.
        app.open_link(grooph_link::parse_query("v=2&ts=4/4&chords=Am|F").unwrap().unwrap());
        assert_eq!(app.effective_chord_style(), ChordStyle::Block);
        // A strum in the settings is not shared without its chords.
        app.playback_ctl.chords.pattern = Some("q@D e@U".into());
        app.chords = None;
        app.chord_style = None;
        assert!(matches!(app.effective_chord_style(), ChordStyle::Strum { .. }));
        assert!(!app.shared_link().to_url("/").unwrap().contains("strum"));
    }

    #[test]
    fn a_strum_reaches_the_playback_options_from_a_link_or_a_picked_preset() {
        use super::Grooph;
        use grooph_measure::ChordStyle;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        assert_eq!(app.playback_options().chord_style, ChordStyle::Block);
        app.open_link(
            grooph_link::parse_query("v=2&ts=4/4&chords=Am|F&strum=q@D+e@U").unwrap().unwrap(),
        );
        assert!(matches!(app.playback_options().chord_style, ChordStyle::Strum { .. }));
        // A link without a strum drops the session's strum.
        app.open_link(grooph_link::parse_query("v=2&ts=4/4&chords=Am|F").unwrap().unwrap());
        assert_eq!(app.playback_options().chord_style, ChordStyle::Block);
        // A picked preset is the saved style: it reaches the options too.
        app.playback_ctl.chords.pattern = Some("q@D e@D q@U e@D".into());
        app.playback_ctl.chords.spread_ms = 20;
        assert_eq!(
            app.playback_options().chord_style,
            ChordStyle::Strum {
                pattern: grooph_measure::StrumPattern::parse("q@D e@D q@U e@D").unwrap(),
                spread_ms: 20,
            }
        );
    }

    #[test]
    fn a_link_holds_its_chord_progression_for_the_share_link() {
        use super::Grooph;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        let link = grooph_link::parse_query("v=2&bpm=120&ts=4/4&chords=Am|F|C|G").unwrap().unwrap();
        app.open_link(link);
        assert_eq!(app.chords.as_ref().map(|c| c.len()), Some(4));
        assert_eq!(app.shared_link().to_url("/").unwrap(), "/?v=2&bpm=120&ts=4/4&chords=Am|F|C|G");
        // A link without chords has none: the progression is the link's.
        app.open_link(grooph_link::parse_query("v=2&bpm=100&ts=4/4").unwrap().unwrap());
        assert!(app.chords.is_none());
    }

    #[test]
    fn a_link_with_a_doubled_drum_opens_with_it_once() {
        use super::Grooph;
        use grooph_measure::notation::format_score;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        let groove = "4/4 S-H:q H:q H:h ; >S:q K:q K:h";
        let query = format!("v=2&r={}", groove.replace(' ', "+").replace(';', "%3B"));
        app.open_link(grooph_link::parse_query(&query).unwrap().unwrap());
        let score = app.editor.doc().score();
        assert_eq!(format_score(score).unwrap(), "4/4 >S-H:q H:q H:h ; r:q K:q K:h");
        // No longer the link's groove: a change to save.
        assert!(app.editor.rhythm_doc().dirty);
    }

    #[test]
    fn a_shared_rhythm_opens_on_the_page_it_was_shared_from() {
        use super::Grooph;
        use grooph_measure::notation::{format_score, parse_score};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut from = Grooph::new(&cc);
        for (tab, rhythm) in
            [(Tab::Practice, "4/4 q e e q q"), (Tab::Score, "3/4 H:q S-H:q H:q ; K:q r:q r:q")]
        {
            from.select_tab(tab);
            from.editor.doc_mut().edit_score(|s| *s = parse_score(rhythm).unwrap());
            if tab == Tab::Score {
                from.editor.doc_mut().edit_score(|s| s.staff = grooph_measure::StaffKind::Kit);
            }
            let url = from.share_link_url().unwrap();
            let query = url.split_once('?').unwrap().1;
            let mut to = Grooph::new(&cc);
            to.ui.view.show_score_tab = true;
            let practice_before = format_score(&to.editor.docs.practice.score).unwrap();
            to.open_link(grooph_link::parse_query(query).unwrap().unwrap());
            assert_eq!(to.tab(), tab, "{url}");
            assert_eq!(format_score(to.editor.doc().score()).unwrap(), rhythm);
            // The other page keeps its rhythm.
            if tab == Tab::Score {
                assert_eq!(format_score(&to.editor.docs.practice.score).unwrap(), practice_before);
            }
        }
        // With the score tab hidden, a score's link opens on Practice, without
        // asking about the hidden score's changes.
        let url = from.share_link_url().unwrap();
        let mut to = Grooph::new(&cc);
        assert!(!to.ui.view.show_score_tab);
        to.editor.docs.score.dirty = true;
        to.open_link(grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap());
        assert!(to.ui.dialogs.pending_load.is_none());
        assert_eq!(to.tab(), Tab::Practice);
        assert_eq!(
            format_score(to.editor.doc().score()).unwrap(),
            "3/4 H:q S-H:q H:q ; K:q r:q r:q"
        );
    }

    #[test]
    fn a_rhythm_of_the_one_line_opens_where_it_was_shared_from() {
        use super::Grooph;
        use grooph_measure::notation::{format_score, parse_score};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        app.select_tab(Tab::Score);
        assert!(app.editor.doc().score().staff == grooph_measure::StaffKind::Kit);
        // Shared from Practice, or written before the score tab said so:
        // Practice, without touching the score tab.
        let shared_from = |tab| {
            let mut from = Grooph::new(&cc);
            from.ui.view.show_score_tab = true;
            from.select_tab(tab);
            from.editor.doc_mut().edit_score(|s| *s = parse_score("3/4 q q e e").unwrap());
            from.share_link_url().unwrap()
        };
        for url in [shared_from(Tab::Practice), "https://grooph.app/?v=2&r=3/4+q+q+e+e".into()] {
            assert!(!url.contains("p=score"), "{url}");
            app.select_tab(Tab::Score);
            app.open_link(
                grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap(),
            );
            assert_eq!(app.tab(), Tab::Practice, "{url}");
            assert_eq!(format_score(app.editor.doc().score()).unwrap(), "3/4 q q e e");
            assert!(app.editor.docs.score.score.staff == grooph_measure::StaffKind::Kit);
        }
        // Shared from the score tab: the score tab.
        let url = shared_from(Tab::Score);
        assert!(url.ends_with("&p=score"), "{url}");
        app.open_link(grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap());
        assert_eq!(app.tab(), Tab::Score);
        assert_eq!(format_score(&app.editor.docs.score.score).unwrap(), "3/4 q q e e");
        // While the score tab is hidden, Practice.
        let mut hidden = Grooph::new(&cc);
        hidden
            .open_link(grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap());
        assert_eq!(hidden.tab(), Tab::Practice);
        assert_eq!(format_score(hidden.editor.doc().score()).unwrap(), "3/4 q q e e");
    }

    #[test]
    fn every_library_pattern_opens_in_the_score_tab() {
        use super::Grooph;
        use grooph_measure::notation::{format_score, parse_score};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        // A rhythm of the one line, as saved before the score tab wrote them.
        let old = app.editor.library.add("Old".into(), parse_score("4/4 h h").unwrap());
        let groove = parse_score("kit 4/4 H:q S-H:q H:q S-H:q ; K:h K:h").unwrap();
        let groove = app.editor.library.add("Groove".into(), groove);
        for (id, rhythm) in [(old, "4/4 h h"), (groove, "4/4 H:q S-H:q H:q S-H:q ; K:h K:h")] {
            app.select_tab(Tab::Practice);
            let practice_before = format_score(&app.editor.docs.practice.score).unwrap();
            app.request_load_pattern(id);
            assert!(app.ui.dialogs.pending_load.is_none());
            assert_eq!(app.tab(), Tab::Score);
            assert_eq!(format_score(app.editor.doc().score()).unwrap(), rhythm);
            assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
            assert_eq!(format_score(&app.editor.docs.practice.score).unwrap(), practice_before);
        }
        // Over unsaved changes in the score tab, it asks first, on either staff.
        app.editor.docs.score.dirty = true;
        app.request_load_pattern(old);
        assert!(
            matches!(app.ui.dialogs.pending_load, Some(crate::state::PendingLoad::Pattern(id)) if id == old)
        );
        // While the score tab is hidden, too: it then shows in the tab bar.
        app.ui.dialogs.pending_load = None;
        app.editor.docs.score.dirty = false;
        app.ui.view.show_score_tab = false;
        for (id, rhythm) in [(old, "4/4 h h"), (groove, "4/4 H:q S-H:q H:q S-H:q ; K:h K:h")] {
            app.select_tab(Tab::Practice);
            let practice_before = format_score(&app.editor.docs.practice.score).unwrap();
            app.request_load_pattern(id);
            assert!(app.ui.dialogs.pending_load.is_none());
            assert_eq!(app.document(), super::Document::Score);
            assert_eq!(app.tab(), Tab::Score);
            assert_eq!(format_score(app.editor.doc().score()).unwrap(), rhythm);
            assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
            assert_eq!(app.editor.docs.practice.active_pattern_id, None);
            assert_eq!(format_score(&app.editor.docs.practice.score).unwrap(), practice_before);
        }
        // And asks about the score tab's changes as well.
        app.editor.docs.score.dirty = true;
        app.request_load_pattern(old);
        assert!(app.ui.dialogs.pending_load.is_some());
    }

    /// An app on the practice page with a rhythm of its own, the score
    /// tab's score clean or `dirty`.
    fn practice_app(dirty: bool) -> super::Grooph {
        use grooph_measure::notation::parse_score;
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.editor.docs.score.score = parse_score("4/4 q q q q").unwrap();
        app.editor.docs.score.dirty = dirty;
        app.select_tab(Tab::Practice);
        app.editor.docs.practice.score = parse_score("4/4 e e q h").unwrap();
        app.tab_playback_mut().bpm = 97;
        app
    }

    fn text_of(score: &Score) -> String {
        grooph_measure::notation::format_score(score).unwrap()
    }

    #[test]
    fn practice_saves_its_rhythm_and_opens_it_in_the_score_tab() {
        use crate::pickers::Picker;

        for show_score_tab in [false, true] {
            let mut app = practice_app(false);
            app.ui.view.show_score_tab = show_score_tab;
            app.editor.library.add("Pattern 1".into(), app.editor.docs.score.score.clone());
            app.start_playback();
            app.request_save_practice_rhythm(2.0);
            // One new pattern, Practice's rhythm at the current tempo.
            assert_eq!(app.editor.library.patterns.len(), 2);
            let id = app.editor.library.patterns[1].id;
            let saved = app.editor.library.get(id).unwrap();
            assert_eq!(saved.name, "Pattern 2");
            assert_eq!(text_of(&saved.score), "4/4 e e q h");
            assert_eq!(saved.score.start_bpm(), 97);
            // The library on its rhythms, with the name to type, over
            // Practice.
            assert_eq!(app.ui.dialogs.picker, Some(Picker::Library));
            assert_eq!(app.ui.library.renaming_pattern, Some(id));
            assert_eq!(app.ui.library.rename_typed, "Pattern 2");
            assert_eq!(app.ui.library.saved, Some((id, 2.0)));
            assert_eq!(app.document(), super::Document::Practice);
            assert_eq!(app.tab(), Tab::Practice);
            app.open_practice_save();
            assert_eq!(app.tab(), Tab::Practice);
            assert_eq!(text_of(&app.editor.docs.score.score), "4/4 q q q q");

            // Closed: the score tab shows it, unchanged, and playback stops.
            app.ui.dialogs.picker = None;
            app.open_practice_save();
            assert_eq!(app.tab(), Tab::Score);
            assert_eq!(text_of(&app.editor.docs.score.score), "4/4 e e q h");
            assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
            assert!(!app.editor.docs.score.dirty);
            assert_eq!(app.playback_ctl.transport_state, super::TransportState::Stopped);
            // Practice keeps its rhythm, without a pattern.
            assert_eq!(text_of(&app.editor.docs.practice.score), "4/4 e e q h");
            assert_eq!(app.editor.docs.practice.active_pattern_id, None);
            assert!(app.ui.library.open_on_close.is_none());

            // Saving again gives a second pattern.
            app.select_tab(Tab::Practice);
            app.request_save_practice_rhythm(3.0);
            assert_eq!(app.editor.library.patterns.len(), 3);
            assert_eq!(app.editor.library.patterns[2].name, "Pattern 3");
        }
    }

    #[test]
    fn saving_from_practice_asks_about_the_score_tabs_changes() {
        use crate::pickers::Picker;
        use crate::state::PendingLoad;

        // Cancel: nothing saved, nothing opened.
        let mut app = practice_app(true);
        app.request_save_practice_rhythm(1.0);
        assert!(matches!(app.ui.dialogs.pending_load, Some(PendingLoad::PracticeRhythm)));
        assert!(app.editor.library.patterns.is_empty());
        assert_eq!(app.ui.dialogs.picker, None);
        app.ui.dialogs.pending_load = None;
        app.open_practice_save();
        assert!(app.editor.library.patterns.is_empty());
        assert_eq!(app.tab(), Tab::Practice);
        assert_eq!(text_of(&app.editor.docs.score.score), "4/4 q q q q");
        assert!(app.editor.docs.score.dirty);
        assert_eq!(text_of(&app.editor.docs.practice.score), "4/4 e e q h");

        // "Save & …": the score tab's score is saved first.
        let mut app = practice_app(true);
        app.request_save_practice_rhythm(1.0);
        let pending = app.ui.dialogs.pending_load.take().unwrap();
        app.save_active_pattern();
        app.finish_pending_load(pending, 1.0);
        assert_eq!(app.editor.library.patterns.len(), 2);
        assert_eq!(text_of(&app.editor.library.patterns[0].score), "4/4 q q q q");
        let id = app.editor.library.patterns[1].id;
        assert_eq!(text_of(&app.editor.library.patterns[1].score), "4/4 e e q h");
        assert_eq!(app.ui.dialogs.picker, Some(Picker::Library));
        app.ui.dialogs.picker = None;
        app.open_practice_save();
        assert_eq!(app.tab(), Tab::Score);
        assert_eq!(app.editor.docs.score.active_pattern_id, Some(id));
        assert!(!app.editor.docs.score.dirty);

        // Without saving: only Practice's rhythm is saved.
        let mut app = practice_app(true);
        app.request_save_practice_rhythm(1.0);
        let pending = app.ui.dialogs.pending_load.take().unwrap();
        app.finish_pending_load(pending, 1.0);
        assert_eq!(app.editor.library.patterns.len(), 1);
        app.ui.dialogs.picker = None;
        app.open_practice_save();
        assert_eq!(text_of(&app.editor.docs.score.score), "4/4 e e q h");
        assert!(!app.editor.docs.score.dirty);
    }

    #[test]
    fn another_score_in_the_score_tab_drops_the_rhythm_saved_from_practice() {
        use grooph_link::{LinkContent, SharedLink};
        use grooph_measure::StaffKind;

        for staff in [StaffKind::Line, StaffKind::Kit] {
            let mut app = practice_app(false);
            app.ui.view.show_score_tab = true;
            app.save_practice_rhythm(1.0);
            // "New rhythm" / "New drum groove" in the library.
            app.new_score(staff);
            assert!(app.ui.library.open_on_close.is_none());
            app.open_practice_save();
            assert_eq!(app.editor.docs.score.score.staff, staff);
            assert_eq!(app.editor.docs.score.active_pattern_id, None);
        }

        // Another pattern, or a score link.
        let mut app = practice_app(false);
        let other = app.editor.library.add("Other".into(), app.editor.docs.score.score.clone());
        app.save_practice_rhythm(1.0);
        app.request_load_pattern(other);
        app.open_practice_save();
        assert_eq!(app.editor.docs.score.active_pattern_id, Some(other));

        let mut app = practice_app(false);
        app.ui.view.show_score_tab = true;
        app.save_practice_rhythm(1.0);
        let score = grooph_measure::notation::parse_score("kit 4/4 H:h H:h ; K:w").unwrap();
        app.open_link(SharedLink {
            content: Some(LinkContent::Score(score)),
            ..Default::default()
        });
        app.open_practice_save();
        assert_eq!(app.editor.docs.score.active_pattern_id, None);
        assert_eq!(text_of(&app.editor.docs.score.score), "4/4 H:h H:h ; K:w");
    }

    #[test]
    fn practice_saves_its_endless_bars_as_they_are() {
        let mut app = practice_app(false);
        app.editor.generator.config.endless = true;
        app.generate_new_score();
        let rhythm = text_of(&app.editor.docs.practice.score);
        let id = app.save_practice_rhythm(1.0);
        assert_eq!(text_of(&app.editor.library.get(id).unwrap().score), rhythm);
    }

    #[test]
    fn a_rhythm_deleted_before_the_library_closes_does_not_open() {
        let mut app = practice_app(false);
        let id = app.save_practice_rhythm(1.0);
        app.delete_pattern(id);
        app.ui.dialogs.picker = None;
        app.open_practice_save();
        assert_eq!(app.tab(), Tab::Practice);
        assert_eq!(text_of(&app.editor.docs.score.score), "4/4 q q q q");
        assert!(app.editor.library.patterns.is_empty());
    }

    #[test]
    fn the_library_saves_the_rhythm_of_the_page_it_was_opened_from() {
        use crate::library_panel::RhythmSaving;

        let mut app = practice_app(false);
        assert_eq!(app.rhythm_saving(), RhythmSaving::Practice);
        app.select_tab(Tab::More);
        assert_eq!(app.rhythm_saving(), RhythmSaving::Practice);
        app.select_tab(Tab::Score);
        assert_eq!(app.rhythm_saving(), RhythmSaving::Score);
        app.select_tab(Tab::More);
        assert_eq!(app.rhythm_saving(), RhythmSaving::Score);
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::More);
        assert_eq!(app.rhythm_saving(), RhythmSaving::Off);
    }

    /// Runs the shell with the library open on `tab`'s page; the texts it
    /// painted.
    fn library_texts(app: &mut super::Grooph, tab: Tab) -> Vec<String> {
        let ctx = eframe::egui::Context::default();
        app.select_tab(tab);
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(crate::pickers::Picker::Library);
        let mut texts = vec![];
        for i in 0..3 {
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::Pos2::ZERO,
                    eframe::egui::vec2(390.0, 844.0),
                )),
                time: Some(f64::from(i) * 0.1),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                app.apply_style(ui);
                app.shell_ui(ui);
            });
            output.textures_delta.clear();
            texts = output
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    eframe::egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        texts
    }

    #[test]
    fn the_library_shows_the_save_buttons_of_its_page() {
        let mut app = practice_app(false);
        let texts = library_texts(&mut app, Tab::Score);
        assert!(texts.iter().any(|t| t == "💾 Save"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "➕ Save as new"), "{texts:?}");
        let texts = library_texts(&mut app, Tab::Practice);
        assert!(!texts.iter().any(|t| t.starts_with("💾 Save")), "{texts:?}");
        assert_eq!(texts.iter().filter(|t| *t == "➕ Save as new").count(), 1, "{texts:?}");
        let texts = library_texts(&mut app, Tab::Metronome);
        assert!(!texts.iter().any(|t| t.contains("Save")), "{texts:?}");
    }

    #[test]
    fn the_bar_meter_picker_swallows_the_shortcuts() {
        use super::{Grooph, TransportState};
        use eframe::egui::{Event, Key, Modifiers};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        app.apply_tool(crate::tools::ToolId::MetaChangeTimeSignature.tool());
        let space = Event::Key {
            key: Key::Space,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        shell_frame(&mut app, &ctx, 0.0, vec![space]);
        assert_eq!(app.playback_ctl.transport_state, TransportState::Stopped);
        assert_eq!(app.ui.mode, super::Mode::Edit);
    }

    #[test]
    fn the_editor_draws_timing_marks_beside_its_ghost_bar() {
        use super::Grooph;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Practice);
        app.playback_ctl.feedback.accuracy_enabled = true;
        app.edit_page();
        // A run's marks are on the staff while the editor shows the ghost bar.
        app.playback_ctl.accuracy.tracker.on_playback_start(Some(0.0));
        assert!(app.playback_ctl.accuracy.tracker.has_marks());
        shell_frame(&mut app, &ctx, 0.0, vec![]);
        shell_frame(&mut app, &ctx, 0.1, vec![]);
    }

    #[test]
    fn after_a_finger_the_staff_leaves_its_drags_to_the_scroll_area() {
        use super::Grooph;
        use eframe::egui::{Event, TouchDeviceId, TouchId, TouchPhase, pos2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        let touch = |phase| Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(0),
            phase,
            pos: pos2(100.0, 100.0),
            force: None,
        };
        shell_frame(&mut app, &ctx, 0.0, vec![]);
        assert!(!app.ui.staff.touch_seen);
        // The finger is down: not yet, a gesture keeps its sense.
        shell_frame(&mut app, &ctx, 0.1, vec![touch(TouchPhase::Start)]);
        assert!(!app.ui.staff.touch_seen);
        shell_frame(&mut app, &ctx, 0.2, vec![touch(TouchPhase::End)]);
        shell_frame(&mut app, &ctx, 0.3, vec![]);
        assert!(app.ui.staff.touch_seen);
    }

    #[test]
    fn the_score_tab_always_shows_its_meter() {
        use super::Grooph;
        use eframe::egui::{Pos2, RawInput, Rect, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 300.0));
        let first = |app: &mut Grooph, tab| {
            app.select_tab(tab);
            let mut shown = false;
            let input = RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                shown = app.staff_opts(ui, rect).time_signature_first;
            });
            output.textures_delta.clear();
            shown
        };
        assert!(first(&mut app, Tab::Score));
        assert!(!first(&mut app, Tab::Practice));
    }

    #[test]
    fn the_editor_shows_an_empty_bar_as_a_whole_rest_the_metronome_does_not() {
        use super::Grooph;
        use eframe::egui::{Pos2, RawInput, Rect, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 300.0));
        let bar_rests = |app: &Grooph| {
            let mut shown = false;
            let input = RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                shown = app.staff_opts(ui, rect).bar_rests;
            });
            output.textures_delta.clear();
            shown
        };
        app.select_tab(Tab::Practice);
        assert!(bar_rests(&app), "playing");
        app.ui.mode = super::Mode::Edit;
        assert!(bar_rests(&app), "editing");
        app.select_tab(Tab::Metronome);
        assert!(app.metronome_mode());
        assert!(!bar_rests(&app), "the metronome");
    }

    #[test]
    fn the_editor_veils_the_rests_the_score_hides() {
        use super::Grooph;
        use eframe::egui::{Pos2, RawInput, Rect, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 300.0));
        let veiled = |app: &Grooph| {
            let mut veil = false;
            let input = RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                veil = app.staff_opts(ui, rect).veil_hidden_rests;
            });
            output.textures_delta.clear();
            veil
        };
        app.select_tab(Tab::Score);
        assert!(!veiled(&app), "playing");
        app.ui.mode = super::Mode::Edit;
        assert!(veiled(&app), "editing");
    }

    #[test]
    fn a_kit_link_opens_and_shares_the_groove() {
        use super::Grooph;
        use grooph_measure::StaffKind;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        let groove = "4/4 H:e S-H:e H:e H:e H:e S-H:e Ho:e Hc:e ; K:q r:q K:q r:q";
        let query = format!("v=2&bpm=96&r={}", groove.replace(' ', "+").replace(';', "%3B"));
        app.open_link(grooph_link::parse_query(&query).unwrap().unwrap());
        assert_eq!(app.editor.doc().score().staff, StaffKind::Kit);
        assert_eq!(app.editor.doc().score().measures()[0].voices().len(), 2);
        // It opens in the score tab; Practice keeps its rhythm.
        assert_eq!(app.tab(), Tab::Score);
        for (i, tab) in [Tab::Score, Tab::Practice, Tab::Score].into_iter().enumerate() {
            app.select_tab(tab);
            shell_frame(&mut app, &ctx, i as f64 * 0.1, vec![]);
            assert_eq!(app.editor.doc().score().staff == StaffKind::Kit, tab == Tab::Score);
        }
        // Sharing writes the groove back.
        let url = app.share_link_url().unwrap();
        let shared = grooph_link::parse_query(url.split_once('?').unwrap().1).unwrap().unwrap();
        let Some(grooph_link::LinkContent::Score(score)) = shared.content else { panic!("{url}") };
        assert_eq!(grooph_measure::notation::format_score(&score).unwrap(), groove);
    }

    #[test]
    fn a_tap_below_the_line_edits_the_lower_voice() {
        use super::{Grooph, Mode};
        use eframe::egui::{Event, Modifiers, PointerButton, pos2};
        use grooph_measure::Cursor;
        use grooph_measure::notation::parse_score;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        app.editor.doc_mut().edit_score(|s| {
            *s = parse_score("4/4 H:e H:e H:e H:e H:e H:e H:e H:e ; K:q K:q K:q K:q").unwrap()
        });
        app.ui.mode = Mode::Edit;
        let mut time = 0.0;
        let mut tap = |app: &mut Grooph, y: f32| {
            let pos = pos2(215.0, y);
            for pressed in [true, false] {
                let event = Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                time += 0.5;
                shell_frame(app, &ctx, time, vec![Event::PointerMoved(pos), event]);
            }
            app.editor.doc().cursor()
        };
        shell_frame(&mut app, &ctx, 0.0, vec![]);
        // Down from the top of the staff: the hands first, then the kick.
        // Down the middle of the staff: the hands' fifth eighth, then the
        // kick's third quarter.
        let cursors: Vec<Cursor> = (0..100).step_by(4).map(|y| tap(&mut app, y as f32)).collect();
        let kick = cursors.iter().position(|c| c.voice == 1).expect("a tap on the kick");
        assert!(cursors[..kick].contains(&Cursor::in_voice(0, 0, 4)), "{cursors:?}");
        assert_eq!(cursors[kick], Cursor::in_voice(0, 1, 2));
    }

    #[test]
    fn deleting_the_rhythm_behind_the_metronome_forgets_it() {
        use super::Grooph;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        let id = app.save_pattern_as();
        app.select_tab(Tab::Metronome);
        app.select_tab(Tab::More);
        app.delete_pattern(id);
        app.select_tab(Tab::Score);
        app.edit_page();
        assert_eq!(app.editor.rhythm_doc().active_pattern_id, None);
    }

    #[test]
    fn keys_on_the_more_screen_leave_the_hidden_score_alone() {
        use super::{Grooph, TransportState};
        use crate::tools::all_tools;
        use eframe::egui::{Event, Key, Modifiers};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        app.select_tab(Tab::More);
        let score = format!("{:?}", app.editor.doc().score());
        let key = |key, pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        // Every plain tool key: none edits the score behind More (tools run
        // in edit mode only).
        let mut time = 0.0;
        for tool in all_tools() {
            for shortcut in tool.shortcuts.iter().filter(|s| !s.shift && !s.command) {
                if shortcut.key == Key::Space || shortcut.key == Key::Escape {
                    continue;
                }
                time += 0.1;
                shell_frame(
                    &mut app,
                    &ctx,
                    time,
                    vec![key(shortcut.key, true), key(shortcut.key, false)],
                );
            }
        }
        assert_eq!(format!("{:?}", app.editor.doc().score()), score);
        assert_eq!(app.tab(), Tab::More);
        // Space still plays.
        shell_frame(
            &mut app,
            &ctx,
            time + 0.1,
            vec![key(Key::Space, true), key(Key::Space, false)],
        );
        assert_eq!(app.playback_ctl.transport_state, TransportState::Playing);
    }

    #[test]
    fn save_as_new_opens_the_name_and_says_saved() {
        use super::Grooph;
        use crate::library_panel::SaveAs;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        app.edit_page();
        let id = app.save_rhythm(SaveAs::New, 1.0);
        assert_eq!(app.ui.library.renaming_pattern, Some(id));
        assert_eq!(app.ui.library.rename_typed, app.editor.library.get(id).unwrap().name);
        assert_eq!(app.ui.library.saved, Some((id, 1.0)));
        assert_eq!(app.ui.library.scroll_to, Some(id));
        // Overwriting names no new pattern and opens no name.
        app.ui.library.renaming_pattern = None;
        app.editor.rhythm_doc_mut().unwrap().dirty = true;
        assert_eq!(app.save_rhythm(SaveAs::Update, 2.0), id);
        assert_eq!(app.editor.library.patterns.len(), 1);
        assert_eq!(app.ui.library.renaming_pattern, None);
    }

    #[test]
    fn more_dialogs_stay_within_a_phone_screen() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::Id;

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        let mut time = 0.0;
        // The tempo ramp shows all of its fields while on.
        app.tab_playback_mut().tempo_ramp.enabled = true;
        for picker in [Picker::Mixer, Picker::Settings, Picker::Help, Picker::TempoRamp] {
            app.select_tab(Tab::More);
            app.ui.dialogs.picker = Some(picker);
            for _ in 0..3 {
                time += 0.1;
                shell_frame(&mut app, &ctx, time, vec![]);
            }
            let rect = ctx.memory(|m| m.area_rect(Id::unique("settings_picker"))).unwrap();
            assert!(rect.width() <= 390.0 && rect.height() <= 844.0, "{picker:?}: {rect:?}");
        }
    }

    #[test]
    fn the_tempo_ramp_picker_fits_a_phone_held_sideways() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::{Id, Pos2, RawInput, Rect, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Practice);
        app.tab_playback_mut().tempo_ramp.enabled = true;
        app.ui.dialogs.picker = Some(Picker::TempoRamp);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(844.0, 390.0));
        for i in 0..3 {
            let input = RawInput {
                screen_rect: Some(screen),
                time: Some(i as f64 * 0.1),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                app.apply_style(ui);
                app.shell_ui(ui);
            });
            output.textures_delta.clear();
        }
        let rect = ctx.memory(|m| m.area_rect(Id::unique("settings_picker"))).unwrap();
        // Done, at its bottom, stays on the screen.
        assert!(rect.top() >= 0.0 && rect.bottom() <= screen.height(), "{rect:?}");
    }

    #[test]
    fn the_settings_have_no_tempo_ramp_section() {
        use super::Grooph;
        use crate::pickers::Picker;
        use eframe::egui::{Pos2, RawInput, Rect, Shape, vec2};

        let ctx = eframe::egui::Context::default();
        let cc = crate::test_support::creation_context(ctx.clone());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::More);
        app.ui.dialogs.picker = Some(Picker::Settings);
        let mut texts = Vec::new();
        for _ in 0..2 {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(390.0, 844.0));
            let input = RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                app.apply_style(ui);
                app.settings_picker(ui);
            });
            output.textures_delta.clear();
            texts = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>();
        }
        assert!(texts.iter().any(|t| t == "Developer settings"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.to_lowercase().contains("tempo ramp")), "{texts:?}");
    }

    /// Everything a calibration run must leave alone, as text.
    fn user_state(app: &super::Grooph) -> String {
        let docs = &app.editor.docs;
        let audio = &app.playback_ctl.settings;
        format!(
            "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {} {} {} {} {} | {:?} {} {}",
            docs.metronome.score(),
            docs.practice.score,
            docs.score.score,
            docs.metronome.cursor(),
            docs.practice.cursor,
            docs.score.cursor,
            docs.practice.active_pattern_id,
            docs.score.active_pattern_id,
            docs.practice.dirty,
            docs.score.dirty,
            docs.metronome.history().can_undo(),
            docs.practice.history.can_undo(),
            docs.score.history.can_undo(),
            audio,
            app.editor.generator.config.endless,
            app.editor.generator.config.ghost_notes,
        )
    }

    #[test]
    fn a_calibration_run_touches_no_page_and_no_setting() {
        use super::Grooph;
        use crate::play_along::HitSource;
        use grooph_measure::swing::Swing;

        for page in [Tab::Metronome, Tab::Practice, Tab::Score] {
            let cc = crate::test_support::creation_context(eframe::egui::Context::default());
            let mut app = Grooph::new(&cc);
            app.select_tab(page);
            let doc = app.document();
            app.set_page_bpm(doc, 133);
            app.tab_playback_mut().swing =
                Swing { unit: grooph_measure::swing::SwingUnit::Eighths, percent: 66 };
            app.editor.generator.config.endless = true;
            app.editor.generator.config.ghost_notes = true;
            app.tab_playback_mut().gap_click.enabled = true;
            let document = app.document();
            app.select_tab(Tab::More);
            let before = user_state(&app);
            app.start_calibration(HitSource::Tap);
            // It plays its own click bar at its own tempo, plainly.
            assert!(app.calibrating());
            assert_eq!(app.played_bpm(), crate::calibration::CALIBRATION_BPM, "{page:?}");
            let bar = format!("{:?}", Score::single(Grooph::default_measure()));
            assert_eq!(format!("{:?}", *app.played_score()), bar, "{page:?}");
            // Hits are measured against that bar, and taps count on every
            // page, the metronome's too.
            assert!(app.tap_capture_active(), "{page:?}");
            // Counted in, and none of the user's options: no ghost notes,
            // swing, gap, ramp, click pattern or counter rhythm.
            assert_eq!(
                app.playback_options(),
                grooph_audio::PlaybackOptions { count_in: true, ..Default::default() },
                "{page:?}"
            );
            assert_eq!(app.score_timing().swing(), Swing::default());
            assert!(!app.endless_runs());
            // The page and everything of the user's stay as they are,
            // also for a save during the run.
            assert_eq!(app.tab(), Tab::More);
            assert_eq!(app.document(), document, "{page:?}");
            assert_eq!(user_state(&app), before, "{page:?}");
            let saved = PersistedState::from_app(&app);
            let saved_playback = match document {
                Document::Metronome => saved.metronome_playback,
                Document::Practice => saved.practice_playback,
                Document::Score => saved.score_playback,
            };
            // The score tab's tempo is saved in its score (#385).
            let saved_bpm = match document {
                Document::Score => saved.score_doc.score.start_bpm(),
                _ => saved_playback.bpm,
            };
            assert_eq!(saved_bpm, 133);
            assert_eq!(
                saved_playback.swing,
                Swing { unit: grooph_measure::swing::SwingUnit::Eighths, percent: 66 }
            );
            assert_eq!(
                format!("{:?}", saved.score_doc.score),
                format!("{:?}", app.editor.docs.score.score)
            );
            // Cancelled: nothing to put back.
            app.stop_transport(super::StopReason::Other);
            assert!(!app.calibrating());
            assert_eq!(user_state(&app), before, "{page:?}");
            assert_eq!(app.played_bpm(), 133);
        }
    }

    #[test]
    fn a_calibration_applies_the_offset_it_finds() {
        use super::Grooph;
        use crate::calibration::{CALIBRATION_HITS, CALIBRATION_WARMUP};
        use crate::play_along::HitSource;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::More);
        let before = user_state(&app);
        app.start_calibration(HitSource::Tap);
        let cal = app.playback_ctl.play_along.calibration.as_mut().unwrap();
        // The warm-up hits are ignored, the median of the rest is the offset.
        for _ in 0..CALIBRATION_WARMUP {
            cal.push(-200.0);
        }
        for i in 0..CALIBRATION_HITS {
            cal.push(if i % 2 == 0 { 24.0 } else { 26.0 });
        }
        app.advance_calibration();
        assert_eq!(app.playback_ctl.feedback.play_along.offset_ms(HitSource::Tap), 25.0);
        assert!(!app.calibrating());
        assert_eq!(app.playback_ctl.transport_state, crate::TransportState::Stopped);
        assert_eq!(user_state(&app), before);
    }

    #[test]
    fn the_metronome_measures_hits_against_its_clicks() {
        use super::Grooph;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Metronome);
        // It plays its own document as clicks, and hits count against it.
        assert_eq!(
            format!("{:?}", app.played_score()),
            format!("{:?}", app.editor.docs.metronome.score())
        );
        assert!(app.played_score().measures()[0].first_voice().beats().iter().any(|b| b.is_note()));
        assert_eq!(app.playback_options().played, grooph_audio::Played::Clicks);
        app.select_tab(Tab::Practice);
        assert_eq!(app.playback_options().played, grooph_audio::Played::Score);
    }

    #[test]
    fn polyrhythm_switch_brings_back_the_last_ratio() {
        use super::Grooph;
        use grooph_measure::counter::Ratio;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Metronome);
        let first = app.counter_choices().first().copied();
        assert!(first.is_some());
        assert_eq!(app.counter_to_restore(), first);
        let last = *app.counter_choices().last().unwrap();
        app.ui.shell.last_counter = Some(last);
        assert_eq!(app.counter_to_restore(), Some(last));
        // A ratio the meter has no counter bar for falls back to the first.
        app.ui.shell.last_counter = Some(Ratio { n: 97, span: 1 });
        assert_eq!(app.counter_to_restore(), first);
    }

    #[test]
    fn silent_bars_row_names_the_pattern() {
        use crate::pickers::silent_bars_label;
        use grooph_audio::{GapClick, GapMode};

        let mut gap =
            GapClick { on_bars: 3, off_bars: 1, random_percent: 25, ..GapClick::default() };
        // Off shows what switching on brings back.
        assert_eq!(silent_bars_label(&gap, gap.mute), "3 on · 1 off");
        gap.enabled = true;
        assert_eq!(silent_bars_label(&gap, gap.mute), "3 on · 1 off");
        gap.mode = GapMode::Random;
        assert_eq!(silent_bars_label(&gap, gap.mute), "Random 25%");
    }

    #[test]
    fn each_tab_has_its_own_playback_settings() {
        use super::Grooph;
        use grooph_audio::GapMute;
        use grooph_measure::swing::{Swing, SwingUnit};

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        let tabs = [Tab::Metronome, Tab::Practice, Tab::Score];
        // A setting of each kind changed on one page leaves the others alone.
        let changes: [fn(&mut crate::settings::PlaybackSettings); 6] = [
            |p| p.bpm = 77,
            |p| p.count_in = !p.count_in,
            |p| p.swing = Swing { unit: SwingUnit::Sixteenths, percent: 60 },
            |p| {
                p.gap_click.enabled = true;
                p.gap_click.mute = GapMute::Counter;
            },
            |p| p.tempo_ramp.enabled = true,
            |p| {
                p.click = false;
                p.metronome_click = true;
            },
        ];
        for tab in tabs {
            for change in changes {
                let before = app.playback_ctl.settings;
                app.select_tab(tab);
                change(app.tab_playback_mut());
                let after = app.playback_ctl.settings;
                for other in tabs.into_iter().filter(|&t| t != tab) {
                    app.select_tab(other);
                    let doc = app.document();
                    assert_eq!(after.get(doc), before.get(doc), "{tab:?} changed {other:?}");
                    // Each tab shows its own values.
                    assert_eq!(app.tab_playback(), before.get(doc));
                }
                app.select_tab(tab);
                assert_ne!(app.tab_playback(), before.get(app.document()), "{tab:?}");
                app.playback_ctl.settings = before;
            }
        }
    }

    /// An app on `tab` whose ramp keeps the reached tempo, played and
    /// ramped up to 150 from 100.
    fn ramped_to_150(tab: Tab) -> super::Grooph {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        app.select_tab(tab);
        app.set_page_bpm(app.document(), 100);
        let ramp = &mut app.tab_playback_mut().tempo_ramp;
        (ramp.enabled, ramp.keep_reached) = (true, true);
        app.start_playback();
        app.playback_ctl.playback.ramp_bpm = Some(150);
        app
    }

    /// The tempo of each page: Metronome, Practice, Score.
    fn page_bpms(app: &super::Grooph) -> [u32; 3] {
        [Document::Metronome, Document::Practice, Document::Score].map(|doc| app.page_bpm(doc))
    }

    #[test]
    fn the_reached_tempo_is_kept_on_its_own_page_the_scores_as_one_undo_step() {
        use super::StopReason;
        for tab in [Tab::Metronome, Tab::Practice, Tab::Score] {
            let mut app = ramped_to_150(tab);
            let doc = app.document();
            let before = page_bpms(&app);
            let pushed = app.editor.docs.score.history.pushed();
            app.stop_transport(StopReason::User);
            let after = page_bpms(&app);
            for (i, other) in
                [Document::Metronome, Document::Practice, Document::Score].iter().enumerate()
            {
                let want = if *other == doc { 150 } else { before[i] };
                assert_eq!(after[i], want, "{tab:?}: {other:?}");
            }
            if doc == Document::Score {
                assert_eq!(app.editor.docs.score.score.start_bpm(), 150);
                assert_eq!(app.editor.docs.score.history.pushed(), pushed + 1);
                app.undo();
                assert_eq!(app.editor.docs.score.score.start_bpm(), 100);
            } else {
                assert_eq!(app.playback_ctl.settings.get(doc).bpm, 150, "{tab:?}");
            }
        }
    }

    #[test]
    fn a_page_switch_keeps_the_scores_reached_tempo_without_an_undo_step() {
        let mut app = ramped_to_150(Tab::Score);
        app.editor.docs.score.dirty = false;
        let pushed = app.editor.docs.score.history.pushed();
        app.select_tab(Tab::Practice);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 150);
        assert_eq!(app.editor.docs.score.history.pushed(), pushed);
        assert!(app.editor.docs.score.dirty);
    }

    #[test]
    fn a_lost_output_leaves_the_scores_start_tempo_and_history_alone() {
        let mut app = ramped_to_150(Tab::Score);
        let pushed = app.editor.docs.score.history.pushed();
        app.stop_transport(super::StopReason::Other);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 100);
        assert_eq!(app.editor.docs.score.history.pushed(), pushed);
    }

    #[test]
    fn undoing_the_edit_before_a_page_switch_also_takes_back_the_reached_tempo() {
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        app.duplicate_current_measure();
        let bars = app.editor.docs.score.score.len();
        app.start_playback();
        app.playback_ctl.playback.ramp_bpm = Some(150);
        app.select_tab(Tab::Practice);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 150);
        app.select_tab(Tab::Score);
        app.undo();
        assert_eq!(app.editor.docs.score.score.len(), bars - 1);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 100);
    }

    #[test]
    fn law_stop_reason_decides_score_tempo_over_random_ramps() {
        use super::StopReason;
        let mut rng = grooph_measure::generator::Rng::new(385);
        for _ in 0..12 {
            let reached = 21 + rng.below(279) as u32;
            let reason =
                [StopReason::User, StopReason::PageSwitch, StopReason::Other][rng.below(3)];
            let mut app = ramped_to_150(Tab::Score);
            app.playback_ctl.playback.ramp_bpm = Some(reached);
            let pushed = app.editor.docs.score.history.pushed();
            match reason {
                StopReason::PageSwitch => app.select_tab(Tab::Practice),
                _ => app.stop_transport(reason),
            }
            let (want, steps) = match reason {
                StopReason::User => (reached, u64::from(reached != 100)),
                StopReason::PageSwitch => (reached, 0),
                StopReason::Other => (100, 0),
            };
            let score = &app.editor.docs.score;
            assert_eq!(score.score.start_bpm(), want, "{reason:?} at {reached}");
            assert_eq!(score.history.pushed(), pushed + steps, "{reason:?} at {reached}");
        }
    }

    /// Departure from the plan, after the review: "Keep the reached tempo"
    /// keeps the ramp tempo last heard, the one of the last bar before the
    /// first tempo change played (`Grooph::heard_ramp_bpm`), never one the
    /// ramp reached on later bars, which play their written tempo. The laws
    /// stop-reason-decides-score-tempo and practice-metronome-stop-keeps-reached
    /// over the inputs it changes: the bar being played and the tempo heard
    /// before it.
    #[test]
    fn law_stop_reason_decides_score_tempo_keeping_only_a_heard_ramp_tempo() {
        use super::StopReason;
        use grooph_measure::notation::parse_score;
        let mut rng = grooph_measure::generator::Rng::new(0x3850);
        let random_bpm = |rng: &mut grooph_measure::generator::Rng| 21 + rng.below(279) as u32;
        for _ in 0..40 {
            let reason =
                [StopReason::User, StopReason::PageSwitch, StopReason::Other][rng.below(3)];
            let mut app = ramped_to_150(Tab::Score);
            // Bars 1-2 at the start tempo 100, bars 3-4 at their written 160.
            let mut score = parse_score("4/4 h h | h h | ♩=160 h h | h h").unwrap();
            score.set_start_bpm(100);
            app.editor.docs.score.score = score;
            let reached = random_bpm(&mut rng);
            let earlier = [None, Some(random_bpm(&mut rng))][rng.below(2)];
            let bar = rng.below(4);
            app.playback_ctl.playback.ramp_bpm = Some(reached);
            app.playback_ctl.playback.heard_ramp_bpm = earlier;
            let tick = app.score_timing().measure_start_tick(bar) as f64 + 1.0;
            app.playback_ctl.playback.smooth_tick = tick;
            let heard = if bar < 2 { Some(reached) } else { earlier };
            assert_eq!(app.heard_ramp_bpm(), heard, "bar {bar}");
            let pushed = app.editor.docs.score.history.pushed();
            match reason {
                StopReason::PageSwitch => app.select_tab(Tab::Practice),
                _ => app.stop_transport(reason),
            }
            let kept = heard.filter(|_| reason != StopReason::Other);
            let want = kept.unwrap_or(100);
            let steps = u64::from(reason == StopReason::User && want != 100);
            let doc = &app.editor.docs.score;
            assert_eq!(doc.score.start_bpm(), want, "{reason:?} bar {bar} {heard:?}");
            assert_eq!(doc.history.pushed(), pushed + steps, "{reason:?} bar {bar}");
            assert_eq!(doc.score.tempo_change(2), Some(160));
        }
        // Practice and the metronome have no changes: every bar is heard
        // at the ramp tempo, and every stop keeps it.
        for tab in [Tab::Practice, Tab::Metronome] {
            for _ in 0..10 {
                let mut app = ramped_to_150(tab);
                let reached = random_bpm(&mut rng);
                app.playback_ctl.playback.ramp_bpm = Some(reached);
                let bars = app.score_timing().measure_count();
                let tick = app.score_timing().measure_start_tick(rng.below(bars)) as f64;
                app.playback_ctl.playback.smooth_tick = tick;
                assert_eq!(app.heard_ramp_bpm(), Some(reached));
                app.stop_transport(StopReason::Other);
                assert_eq!(app.page_bpm(app.document()), reached, "{tab:?}");
            }
        }
        // The trainer notes the tempo heard on a start bar only.
        let mut app = ramped_to_150(Tab::Score);
        let mut score = parse_score("4/4 h h | ♩=160 h h").unwrap();
        score.set_start_bpm(100);
        app.editor.docs.score.score = score;
        app.playback_ctl.playback.heard_ramp_bpm = None;
        let second = app.score_timing().measure_start_tick(1) as f64 + 1.0;
        app.playback_ctl.playback.smooth_tick = second;
        app.update_metronome_trainer();
        assert_eq!(app.playback_ctl.playback.heard_ramp_bpm, None);
        app.playback_ctl.playback.smooth_tick = 1.0;
        app.update_metronome_trainer();
        assert_eq!(app.playback_ctl.playback.heard_ramp_bpm, Some(100));
    }

    #[test]
    fn law_practice_metronome_stop_keeps_reached_over_every_reason() {
        use super::StopReason;
        let mut rng = grooph_measure::generator::Rng::new(0x385);
        for tab in [Tab::Practice, Tab::Metronome] {
            for reason in [StopReason::User, StopReason::PageSwitch, StopReason::Other] {
                let reached = 21 + rng.below(279) as u32;
                let cc = crate::test_support::creation_context(eframe::egui::Context::default());
                let mut app = super::Grooph::new(&cc);
                app.select_tab(tab);
                let ramp = &mut app.tab_playback_mut().tempo_ramp;
                (ramp.enabled, ramp.keep_reached) = (true, true);
                let doc = app.document();
                app.start_playback();
                app.playback_ctl.playback.ramp_bpm = Some(reached);
                app.stop_transport(reason);
                assert_eq!(app.playback_ctl.settings.get(doc).bpm, reached, "{tab:?} {reason:?}");
            }
        }
    }

    #[test]
    fn law_pageswitch_undone_with_previous_edit_over_random_tempos() {
        let mut rng = grooph_measure::generator::Rng::new(0x3851);
        for _ in 0..8 {
            let reached = 21 + rng.below(279) as u32;
            let mut app = ramped_to_150(Tab::Score);
            app.stop_transport(super::StopReason::Other);
            app.duplicate_current_measure();
            app.start_playback();
            app.playback_ctl.playback.ramp_bpm = Some(reached);
            app.select_tab(Tab::Practice);
            app.select_tab(Tab::Score);
            app.undo();
            assert_eq!(app.editor.docs.score.score.start_bpm(), 100, "{reached}");
        }
    }

    #[test]
    fn law_per_page_tempo_independent_over_random_edits() {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        let docs = [Document::Metronome, Document::Practice, Document::Score];
        let mut rng = grooph_measure::generator::Rng::new(385);
        for _ in 0..30 {
            let i = rng.below(3);
            let doc = docs[i];
            let before = page_bpms(&app);
            let ramps = docs.map(|d| app.playback_ctl.settings.get(d).tempo_ramp);
            if rng.chance(0.5) {
                let bpm = 20 + rng.below(281) as u32;
                app.set_page_bpm(doc, bpm);
                assert_eq!(app.page_bpm(doc), bpm);
            } else {
                app.playback_ctl.settings.get_mut(doc).tempo_ramp.target_bpm =
                    20 + rng.below(281) as u32;
            }
            let after = page_bpms(&app);
            for j in (0..3).filter(|&j| j != i) {
                assert_eq!(after[j], before[j], "{doc:?} changed {:?}", docs[j]);
                assert_eq!(app.playback_ctl.settings.get(docs[j]).tempo_ramp, ramps[j]);
            }
        }
    }

    /// Departure from the plan: the score tab's settings keep a `bpm` field
    /// (`PlaybackSettings`), unused. The law per-page-tempo-independent over
    /// the states it changes: whatever that field holds, the score tab's
    /// tempo is its start tempo, and the other pages' tempos stay.
    #[test]
    fn law_per_page_tempo_independent_whatever_the_score_settings_bpm() {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        app.select_tab(Tab::Score);
        let mut rng = grooph_measure::generator::Rng::new(0x385);
        for _ in 0..30 {
            let [unused, start, practice, metronome] = [0; 4].map(|_| 20 + rng.below(281) as u32);
            app.set_page_bpm(Document::Score, start);
            app.set_page_bpm(Document::Practice, practice);
            app.set_page_bpm(Document::Metronome, metronome);
            app.playback_ctl.settings.score.bpm = unused;
            assert_eq!(page_bpms(&app), [metronome, practice, start], "{unused}");
            assert_eq!(app.played_bpm(), start, "{unused}");
            assert_eq!(app.score_timing().bpm_in_measure(0), start, "{unused}");
            assert_eq!(app.shared_link().bpm, None);
            let saved = PersistedState::from_app(&app);
            assert_eq!(saved.score_doc.score.start_bpm(), start, "{unused}");
        }
    }

    #[test]
    fn several_moves_in_one_opening_of_the_bpm_picker_undo_in_one_step() {
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        app.editor.docs.score.dirty = false;
        let pushed = app.editor.docs.score.history.pushed();
        app.ui.dialogs.picker = Some(crate::pickers::Picker::Bpm);
        for bpm in [101, 102, 107, 96] {
            app.pick_tempo(bpm);
            assert_eq!(app.editor.docs.score.score.start_bpm(), bpm);
        }
        app.ui.dialogs.close_picker();
        assert_eq!(app.editor.docs.score.history.pushed(), pushed + 1);
        assert!(app.editor.docs.score.dirty);
        app.undo();
        assert_eq!(app.editor.docs.score.score.start_bpm(), 100);
    }

    #[test]
    fn opening_and_closing_the_bpm_picker_without_a_change_adds_no_step() {
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        let pushed = app.editor.docs.score.history.pushed();
        app.ui.dialogs.picker = Some(crate::pickers::Picker::Bpm);
        app.pick_tempo(100);
        app.ui.dialogs.close_picker();
        assert_eq!(app.editor.docs.score.history.pushed(), pushed);
    }

    /// Departure from the plan, after the review: every opening of a picker
    /// (`Dialogs::open`) starts a new undo step for the BPM picker, also
    /// after a path that closed a picker with `picker = None`, which leaves
    /// the last opening's state behind. The law one-undo-step-per-picker-opening
    /// over the inputs it changes: openings after such a close.
    #[test]
    fn law_one_undo_step_per_picker_opening_after_any_close() {
        let mut rng = grooph_measure::generator::Rng::new(0x385f);
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        for _ in 0..30 {
            let before = app.editor.docs.score.score.start_bpm();
            let pushed = app.editor.docs.score.history.pushed();
            app.ui.dialogs.open(crate::pickers::Picker::Bpm);
            // At times the stale tempo first: the value the last opening wrote.
            let mut moves: Vec<u32> =
                (0..rng.below(4)).map(|_| 20 + rng.below(281) as u32).collect();
            if rng.chance(0.5) {
                moves.insert(0, before);
            }
            for &bpm in &moves {
                app.pick_tempo(bpm);
            }
            if rng.chance(0.5) {
                app.ui.dialogs.close_picker();
            } else {
                // As `new_score`, a load or a link close it.
                app.ui.dialogs.picker = None;
            }
            let changed = moves.iter().any(|&b| b != before);
            assert_eq!(
                app.editor.docs.score.history.pushed(),
                pushed + u64::from(changed),
                "{moves:?}"
            );
            if changed {
                let reached = app.editor.docs.score.score.start_bpm();
                app.undo();
                assert_eq!(app.editor.docs.score.score.start_bpm(), before, "{moves:?}");
                app.redo();
                assert_eq!(app.editor.docs.score.score.start_bpm(), reached, "{moves:?}");
            }
        }
    }

    #[test]
    fn law_one_undo_step_per_picker_opening_over_random_moves() {
        let mut rng = grooph_measure::generator::Rng::new(385);
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        for _ in 0..20 {
            let before = app.editor.docs.score.score.start_bpm();
            let pushed = app.editor.docs.score.history.pushed();
            app.ui.dialogs.picker = Some(crate::pickers::Picker::Bpm);
            let moves: Vec<u32> = (0..rng.below(5)).map(|_| 20 + rng.below(281) as u32).collect();
            for &bpm in &moves {
                app.pick_tempo(bpm);
            }
            app.ui.dialogs.close_picker();
            let changed =
                moves.last().is_some_and(|&b| b != before) || moves.iter().any(|&b| b != before);
            assert_eq!(
                app.editor.docs.score.history.pushed(),
                pushed + u64::from(changed),
                "{moves:?}"
            );
            if changed {
                let reached = app.editor.docs.score.score.start_bpm();
                app.undo();
                assert_eq!(app.editor.docs.score.score.start_bpm(), before, "{moves:?}");
                app.redo();
                assert_eq!(app.editor.docs.score.score.start_bpm(), reached, "{moves:?}");
            }
        }
    }

    #[test]
    fn law_undo_redo_replays_tempo_over_random_edits() {
        let mut rng = grooph_measure::generator::Rng::new(0x385);
        let mut app = ramped_to_150(Tab::Score);
        app.stop_transport(super::StopReason::Other);
        for _ in 0..3 {
            app.push_measure();
        }
        for _ in 0..20 {
            let bar = 1 + rng.below(3);
            let bpm = 20 + rng.below(281) as u32;
            let before = format!("{:?}", app.editor.docs.score.score);
            let edited = if rng.chance(0.5) {
                app.set_page_bpm(Document::Score, bpm);
                true
            } else {
                app.with_undo_snapshot(|app| {
                    app.editor
                        .doc_mut()
                        .edit_score(|s| s.set_tempo_change(bar, rng.chance(0.7).then_some(bpm)))
                        .unwrap_or(false)
                })
            };
            let after = app.editor.docs.score.score.clone();
            if !edited || format!("{after:?}") == before {
                continue;
            }
            app.undo();
            assert_eq!(format!("{:?}", app.editor.docs.score.score), before);
            app.redo();
            let redone = &app.editor.docs.score.score;
            assert_eq!(format!("{redone:?}"), format!("{after:?}"));
            assert_eq!(redone.start_bpm(), after.start_bpm());
            assert_eq!(
                (0..redone.len()).map(|i| redone.tempo_change(i)).collect::<Vec<_>>(),
                (0..after.len()).map(|i| after.tempo_change(i)).collect::<Vec<_>>()
            );
        }
    }

    /// An app showing the Score tab with `text` as its score.
    fn score_app(text: &str) -> super::Grooph {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        app.ui.view.show_score_tab = true;
        app.select_tab(Tab::Score);
        let score = grooph_measure::notation::parse_score(text).unwrap();
        app.replace_score(score, crate::score_change::Origin::New);
        app
    }

    #[test]
    fn loading_a_pattern_brings_its_tempo_in_one_undo_step() {
        let mut app = score_app("4/4 ♩=100 q q q q");
        let mut groove = grooph_measure::notation::parse_score("4/4 h h | ♩=140 q q h").unwrap();
        groove.set_start_bpm(87);
        let id = app.editor.library.add("Groove".into(), groove);
        let pushed = app.editor.docs.score.history.pushed();
        app.load_pattern(id);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 87);
        assert_eq!(app.editor.docs.score.score.tempo_change(1), Some(140));
        assert_eq!(app.editor.docs.score.history.pushed(), pushed + 1);
        app.undo();
        assert_eq!(app.editor.docs.score.score.start_bpm(), 100);
        assert!(!app.editor.docs.score.score.has_tempo_changes());
    }

    #[test]
    fn a_duplicated_or_appended_bar_has_no_tempo_change() {
        let mut app = score_app("4/4 q q q q | ♩=140 q q h");
        app.editor.docs.score.cursor.measure_idx = 1;
        app.duplicate_current_measure();
        app.push_measure();
        let score = &app.editor.docs.score.score;
        assert_eq!(score.len(), 4);
        assert_eq!(
            (0..4).map(|i| score.tempo_change(i)).collect::<Vec<_>>(),
            [None, Some(140), None, None]
        );
        assert_eq!(score.tempo_at(2), 140);
    }

    #[test]
    fn a_new_score_keeps_the_start_tempo() {
        let mut app = score_app("4/4 ♩=96 q q q q | ♩=140 q q h");
        app.new_score(grooph_measure::StaffKind::Line);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 96);
        assert!(!app.editor.docs.score.score.has_tempo_changes());
    }

    #[test]
    fn a_link_with_tempo_changes_opens_the_hidden_score_tab() {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        assert!(!app.ui.view.show_score_tab);
        let practice_bpm = app.page_bpm(Document::Practice);
        let link = "v=2&r=4/4+%E2%99%A9%3D96+q+q+q+q+%7C+%E2%99%A9%3D120+h+h";
        app.open_link(grooph_link::parse_query(link).unwrap().unwrap());
        assert!(app.ui.view.show_score_tab);
        assert_eq!(app.document(), Document::Score);
        assert_eq!(app.editor.docs.score.score.start_bpm(), 96);
        assert_eq!(app.editor.docs.score.score.tempo_change(1), Some(120));
        assert_eq!(app.page_bpm(Document::Practice), practice_bpm);
    }

    #[test]
    fn a_link_without_changes_opens_in_practice_at_its_tempo_and_leaves_the_score_alone() {
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = super::Grooph::new(&cc);
        let start = app.page_bpm(Document::Score);
        app.open_link(
            grooph_link::parse_query("v=2&r=4/4+%E2%99%A9%3D96+q+q+q+q").unwrap().unwrap(),
        );
        assert!(!app.ui.view.show_score_tab);
        assert_eq!(app.document(), Document::Practice);
        assert_eq!(app.page_bpm(Document::Practice), 96);
        assert_eq!(app.page_bpm(Document::Score), start);
    }

    #[test]
    fn bpm_now_shows_the_written_tempo_of_a_bar_after_a_change() {
        let mut app = score_app("4/4 ♩=100 q q q q | ♩=140 q q h");
        app.start_playback();
        assert_eq!(app.played_bar_bpm(), Some(100));
        app.playback_ctl.playback.ramp_bpm = Some(110);
        assert_eq!(app.played_bar_bpm(), Some(110));
        assert_eq!(app.score_timing().bpm_in_measure(1), 140);
        app.stop_transport(super::StopReason::Other);
        assert_eq!(app.played_bar_bpm(), None);
    }

    #[test]
    fn editing_a_tempo_change_while_playing_keeps_playing_at_the_new_tempo() {
        let mut app = score_app("4/4 ♩=100 q q q q | ♩=140 q q h");
        app.start_playback();
        app.with_undo_snapshot(|app| {
            app.editor.doc_mut().edit_score(|s| s.set_tempo_change(1, Some(60))).unwrap_or(false)
        });
        assert_eq!(app.playback_ctl.transport_state, crate::TransportState::Playing);
        assert_eq!(app.score_timing().bpm_in_measure(1), 60);
    }

    #[test]
    fn the_score_shares_its_tempo_in_bar_one_and_practice_with_bpm() {
        let mut app = score_app("4/4 ♩=96 q q q q | ♩=120 h h");
        let url = app.shared_link().to_url("/").unwrap();
        assert!(url.contains("r=4/4+%E2%99%A9%3D96+"), "{url}");
        assert!(!url.contains("bpm="), "{url}");
        app.select_tab(Tab::Practice);
        app.set_page_bpm(Document::Practice, 84);
        let url = app.shared_link().to_url("/").unwrap();
        assert!(url.contains("bpm=84"), "{url}");
    }

    #[test]
    fn muted_bars_sound_while_editing() {
        use super::Grooph;

        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        let pages = &mut app.playback_ctl.settings;
        for page in [&mut pages.metronome, &mut pages.practice, &mut pages.score] {
            page.gap_click.enabled = true;
        }
        for tab in [Tab::Practice, Tab::Metronome] {
            app.select_tab(tab);
            assert!(app.playback_options().gap.enabled, "{tab:?}");
        }
        app.select_tab(Tab::Score);
        app.edit_page();
        assert!(!app.playback_options().gap.enabled);
        // Editing the metronome's clicks too.
        app.select_tab(Tab::Metronome);
        app.ui.mode = super::Mode::Edit;
        assert!(!app.playback_options().gap.enabled);
        app.select_tab(Tab::Score);
        app.edit_page();
        // The setting itself stays on, and bars are muted again after editing.
        assert!(app.tab_playback().gap_click.enabled);
        app.select_tab(Tab::Practice);
        assert!(app.playback_options().gap.enabled);
    }

    fn load(saved: &str) -> CountingSettings {
        ron::from_str(saved).unwrap()
    }

    #[test]
    fn counting_overlay_is_off_by_default() {
        let c = CountingSettings::default();
        assert!(c.base == CountingBase::Off);
    }

    #[test]
    fn fresh_practice_has_no_space_and_no_timing_feedback() {
        let s = PersistedState::default();
        assert_eq!(s.generator.settings.space, 0.0);
        assert!(!s.feedback.accuracy_enabled);
    }

    #[test]
    fn saved_tab_round_trips_and_first_start_opens_metronome() {
        let s = PersistedState { tab: Tab::Score, ..Default::default() };
        let back: PersistedState = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.tab, Tab::Score);
        assert_eq!(PersistedState::default().tab, Tab::Metronome);
        let older: PersistedState = ron::from_str("(version: 2)").unwrap();
        assert_eq!(older.tab, Tab::Metronome);
        assert!(!older.editing);
    }

    #[test]
    fn saved_sounds_still_load() {
        // The rhythm, metronome and counter sounds were separate enums with
        // these variant names; they all load as the one `Sound`.
        use grooph_audio::{AudioSettings, Sound};
        for (saved, sound) in [
            ("Click", Sound::Click),
            ("Claves", Sound::Claves),
            ("Snare", Sound::Snare),
            ("Xylophone", Sound::Xylophone),
        ] {
            assert_eq!(ron::from_str::<Sound>(saved).unwrap(), sound);
        }
        // Settings saved before a voice had its sound get that voice's default.
        let saved = ron::to_string(&AudioSettings::default()).unwrap();
        let older = saved.replace("counter_sound:Xylophone,", "");
        assert_ne!(older, saved);
        let back: AudioSettings = ron::from_str(&older).unwrap();
        assert_eq!(back.counter_sound, Sound::COUNTER_DEFAULT);
    }

    #[test]
    fn settings_saved_before_the_kit_get_its_volumes() {
        use grooph_audio::{AudioSettings, KitVolumes};
        let mut settings = AudioSettings { kit_muted: true, ..AudioSettings::default() };
        settings.kit.toms = 0.25;
        let saved = ron::to_string(&settings).unwrap();
        assert_eq!(ron::from_str::<AudioSettings>(&saved).unwrap(), settings);
        let kit = saved.find(",kit:").expect("kit saved");
        let older = format!("{})", &saved[..kit]);
        let back: AudioSettings = ron::from_str(&older).unwrap();
        assert_eq!(back.kit, KitVolumes::default());
        assert!(!back.kit_muted);
    }

    #[test]
    fn counting_settings_round_trip() {
        let c = CountingSettings {
            base: CountingBase::Sixteenth,
            system: CountingSystem::Takadimi,
            above: true,
        };
        let back = load(&ron::to_string(&c).unwrap());
        assert!(back.base == CountingBase::Sixteenth);
        assert_eq!(back.system, CountingSystem::Takadimi);
        assert!(back.above);
        // Saved before the side, the count is under the staff.
        assert!(!load("(base: Ands, system: Numbers)").above);
    }

    #[test]
    fn the_text_rows_are_a_view_setting_saved_with_the_app() {
        use super::{Grooph, StickingSettings, persist};
        use grooph_layout::text_rows::{Side, TextRows};
        let cc = crate::test_support::creation_context(eframe::egui::Context::default());
        let mut app = Grooph::new(&cc);
        app.select_tab(Tab::Score);
        // By default the stickings go under the staff, the count (once on)
        // under them.
        assert_eq!(app.text_rows(), TextRows { sticking: Some(Side::Below), count: None });
        app.ui.view.counting.base = CountingBase::Ands;
        app.ui.view.counting.above = true;
        app.ui.view.sticking = StickingSettings { shown: false, above: true };
        assert_eq!(app.text_rows(), TextRows { sticking: None, count: Some(Side::Above) });
        let saved = ron::to_string(&PersistedState::from_app(&app)).unwrap();
        let (state, _) = persist::restore(Some(&saved));
        assert_eq!(state.view.sticking, StickingSettings { shown: false, above: true });
        assert!(state.view.counting.above);
        // A state saved before stickings shows them under the staff.
        let (state, _) = persist::restore(Some("(version: 3)"));
        assert_eq!(state.view.sticking, StickingSettings::default());
        // Not part of the score or its link.
        app.editor
            .doc_mut()
            .edit_score(|s| *s = grooph_measure::notation::parse_score("4/4 q@R q q q").unwrap());
        let score = ron::to_string(app.editor.doc().score()).unwrap();
        assert!(!score.contains("above") && !score.contains("shown"));
    }

    #[test]
    fn the_count_menu_shows_each_system() {
        use CountingSystem::*;
        let four_four = Score::single(Measure::new(TimeSignature::FOUR_FOUR));
        let labels = |system| CountingBase::ALL.map(|b| b.label(system, &four_four));
        assert_eq!(
            labels(Numbers),
            ["Off", "1 2 3 4 ...", "1 & 2 & ...", "1 e & a ...", "1 trip let ..."]
        );
        assert_eq!(
            labels(Takadimi),
            ["Off", "ta ta ta ta ...", "ta di ta di ...", "ta ka di mi ...", "ta ki da ..."]
        );
        assert_eq!(
            labels(Gordon),
            ["Off", "du du du du ...", "du de du de ...", "du ta de ta ...", "du da di ..."]
        );
    }

    #[test]
    fn the_count_menu_spells_the_count_in_the_meter() {
        use CountingSystem::*;
        let six_eight = Score::single(Measure::new(TimeSignature::new(6, 8)));
        let labels = |system| {
            [CountingBase::Primary, CountingBase::Ands, CountingBase::Triplet]
                .map(|b| b.label(system, &six_eight))
        };
        assert_eq!(labels(Numbers), ["1 2 ...", "1 ta la ta ...", "1 la li ..."]);
        assert_eq!(labels(Takadimi), ["ta ta ...", "ta va ki di ...", "ta ki da ..."]);
        assert_eq!(labels(Gordon), ["du du ...", "du ta da ta ...", "du da di ..."]);
    }

    #[test]
    fn the_count_menu_spells_a_count_in_the_first_bar_it_fits() {
        let score = Score::new(vec![
            Measure::new(TimeSignature::new(6, 16)),
            Measure::new(TimeSignature::new(6, 8)),
        ]);
        assert_eq!(CountingBase::Primary.label(CountingSystem::Numbers, &score), "1 2 ...");
        assert_eq!(CountingBase::Ands.label(CountingSystem::Numbers, &score), "1 ta la ta ...");
        let lone = Score::single(Measure::new(TimeSignature::new(6, 16)));
        assert_eq!(CountingBase::Ands.label(CountingSystem::Numbers, &lone), "1 & 2 & ...");
    }

    #[test]
    fn older_counting_switches_still_hide_the_overlay() {
        let on = load("(enabled: true, show_labels: true, base: Ands, show_tuplets: true)");
        assert!(on.base == CountingBase::Ands);
        assert_eq!(on.system, CountingSystem::Numbers);
        for hidden in [
            "(enabled: false, show_labels: true, base: Ands, show_tuplets: true)",
            "(enabled: true, show_labels: false, base: Ands, show_tuplets: true)",
        ] {
            let c = load(hidden);
            assert!(c.base == CountingBase::Off, "{hidden}");
        }
    }

    #[test]
    fn generator_settings_with_an_old_figure_selection_still_load() {
        use grooph_measure::generator::GeneratorSettings;
        let settings = GeneratorSettings { complexity: 4, ..GeneratorSettings::default() };
        // A selection stored by figure ids before the computed patterns (and
        // the switch from before the figures rename) loads without it.
        let stored = ron::to_string(&settings).unwrap();
        for old in ["custom_figures: (5)", "custom_groupings: (5)"] {
            let stored = stored.replacen("(", &format!("({old}, "), 1);
            let back: GeneratorSettings = ron::from_str(&stored).unwrap();
            assert_eq!(back.complexity, 4, "{stored}");
            assert!(back.custom_patterns.is_empty(), "{stored}");
        }
    }
}
