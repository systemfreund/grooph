//! The app's settings, one group per feature. Each group is the same struct
//! at runtime and in the saved state ([`crate::PersistedState`]), so a new
//! setting is a field in its group and nothing else lists it by hand.
//!
//! Every field falls back to its default on its own: a group is restored
//! field by field (see [`crate::persist`]), and a field missing from a
//! saved group reads as its default.

use crate::documents::Document;
use crate::drum_map::DrumMaps;
use crate::guide::Guide;
use crate::play_along::PlayAlongSettings;
use crate::{CountingSettings, StickingSettings};
use grooph_audio::{GapClick, TempoRamp};
use grooph_link::MAX_STRUM_SPREAD_MS;
use grooph_measure::Instrument;
use grooph_measure::generator::GeneratorSettings;
use grooph_measure::swing::Swing;
use grooph_measure::tempo::DEFAULT_BPM;
use grooph_measure::{ChordStyle, StrumPattern, Voicing};
use serde::{Deserialize, Serialize};

/// How the rhythm or click is played: tempo, count-in, swing and the
/// metronome trainer (gap click, tempo ramp). Each page has its own
/// ([`TabPlayback`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PlaybackSettings {
    pub(crate) bpm: u32,
    /// Play one bar of clicks before playback starts.
    pub(crate) count_in: bool,
    /// Swing feel of the playback (notation stays straight).
    pub(crate) swing: Swing,
    /// Metronome trainer: muted bars.
    pub(crate) gap_click: GapClick,
    /// Metronome trainer: stepwise tempo change from `bpm`.
    pub(crate) tempo_ramp: TempoRamp,
    /// Practice and the score tab click along with the rhythm.
    pub(crate) click: bool,
    /// Practice and the score tab click the click bars edited in the
    /// metronome; off, each meter's own.
    pub(crate) metronome_click: bool,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            bpm: DEFAULT_BPM,
            count_in: false,
            swing: Swing::default(),
            gap_click: GapClick::default(),
            tempo_ramp: TempoRamp::default(),
            click: true,
            metronome_click: false,
        }
    }
}

/// The score tab's [`PlaybackSettings`] as saved: all but `bpm`, since the
/// score tab's tempo is its score's start tempo (#385), saved with the
/// score only.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ScorePlayback {
    pub(crate) count_in: bool,
    pub(crate) swing: Swing,
    pub(crate) gap_click: GapClick,
    pub(crate) tempo_ramp: TempoRamp,
    pub(crate) click: bool,
    pub(crate) metronome_click: bool,
}

impl Default for ScorePlayback {
    fn default() -> Self {
        Self::of(&PlaybackSettings::default())
    }
}

impl ScorePlayback {
    /// `settings` without the tempo. Every field is named, so a new one of
    /// [`PlaybackSettings`] does not compile until it is saved here too.
    pub(crate) fn of(settings: &PlaybackSettings) -> Self {
        let PlaybackSettings {
            bpm: _,
            count_in,
            swing,
            gap_click,
            tempo_ramp,
            click,
            metronome_click,
        } = *settings;
        Self { count_in, swing, gap_click, tempo_ramp, click, metronome_click }
    }

    /// The settings again, at [`DEFAULT_BPM`], which the score tab never
    /// reads: it plays its score's start tempo.
    pub(crate) fn into_settings(self) -> PlaybackSettings {
        let Self { count_in, swing, gap_click, tempo_ramp, click, metronome_click } = self;
        PlaybackSettings {
            bpm: DEFAULT_BPM,
            count_in,
            swing,
            gap_click,
            tempo_ramp,
            click,
            metronome_click,
        }
    }
}

/// Saves the score tab's [`PlaybackSettings`] as a [`ScorePlayback`], for
/// `#[serde(with)]`.
pub(crate) mod score_playback {
    use super::{PlaybackSettings, ScorePlayback};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(crate) fn serialize<S: Serializer>(
        settings: &PlaybackSettings,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        ScorePlayback::of(settings).serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PlaybackSettings, D::Error> {
        ScorePlayback::deserialize(deserializer).map(ScorePlayback::into_settings)
    }
}

/// The playback settings of each page: the metronome's, Practice's and the
/// score tab's. A change on one page leaves the others alone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TabPlayback {
    pub(crate) metronome: PlaybackSettings,
    pub(crate) practice: PlaybackSettings,
    pub(crate) score: PlaybackSettings,
}

impl TabPlayback {
    /// The settings of `doc`'s page.
    pub(crate) fn get(&self, doc: Document) -> &PlaybackSettings {
        match doc {
            Document::Metronome => &self.metronome,
            Document::Practice => &self.practice,
            Document::Score => &self.score,
        }
    }

    pub(crate) fn get_mut(&mut self, doc: Document) -> &mut PlaybackSettings {
        match doc {
            Document::Metronome => &mut self.metronome,
            Document::Practice => &mut self.practice,
            Document::Score => &mut self.score,
        }
    }
}

/// What Practice's rhythm generator writes, and how.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GeneratorConfig {
    pub(crate) settings: GeneratorSettings,
    /// Keep adding measures while playing instead of looping the score.
    pub(crate) endless: bool,
    /// Play quiet ghost notes on the free slots of the generator subdivision.
    pub(crate) ghost_notes: bool,
}

/// The devices of this machine: the output latency, the MIDI input and the
/// MIDI devices' drum maps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DeviceSettings {
    pub(crate) latency_enabled: bool,
    /// Output latency (seconds) the cursor and the timing feedback allow for.
    pub(crate) offset: f32,
    /// The MIDI input port played along on.
    pub(crate) midi_port_id: Option<String>,
    /// The MIDI port the transport sync is received from (see
    /// [`crate::transport_sync`]); `None` is Off.
    pub(crate) sync_port_id: Option<String>,
    /// The custom drum maps, by device key (see [`crate::drum_map`]); a
    /// device without one plays by the built-in table.
    pub(crate) drum_maps: DrumMaps,
    /// The MIDI output the chords go to (see [`crate::midi_out`]).
    pub(crate) midi_out: MidiOutSettings,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            latency_enabled: true,
            offset: 0.0,
            midi_port_id: None,
            sync_port_id: None,
            drum_maps: DrumMaps::new(),
            midi_out: MidiOutSettings::default(),
        }
    }
}

/// The MIDI output: the chords of the played progression sent as notes to a
/// synth or a DAW, timed with the click.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MidiOutSettings {
    /// The port the chords are sent to; reconnected on start.
    pub(crate) port_id: Option<String>,
    /// The channel of the notes, 1 to 16.
    pub(crate) channel: u8,
    /// The velocity of the note-ons, 1 to 127.
    pub(crate) velocity: u8,
    /// A correction (ms) for the synth's delay: the notes are sent this much
    /// ahead of the output's timing. Zero by default, as the output times
    /// its notes by when its buffer plays.
    pub(crate) latency_ms: f32,
    /// Whether the chord pad (the chords the click sounds) plays. Off
    /// silences the pad only; the MIDI notes are sent either way.
    pub(crate) chord_pad: bool,
    /// Whether the drum score's hits go out as notes too, on the drum
    /// channel, at the notes of the MIDI input's drum map.
    pub(crate) drum_score: bool,
    /// The channel of the drum notes, 1 to 16 (10 is General MIDI's drums).
    pub(crate) drum_channel: u8,
    /// The port the drum notes go to, by name; `None` sends them to the
    /// chords' port ("Same as chords"), on one connection.
    pub(crate) drum_port: Option<String>,
    /// Whether each instrument of the drum score is sent on its own channel
    /// (see `instrument_channels`). Off, all of it goes on the drum channel.
    pub(crate) channel_per_instrument: bool,
    /// The channel of each instrument set to one of its own, 1 to 16. An
    /// instrument not listed is on the drum channel.
    pub(crate) instrument_channels: Vec<(Instrument, u8)>,
}

impl Default for MidiOutSettings {
    fn default() -> Self {
        Self {
            port_id: None,
            channel: 1,
            velocity: 100,
            latency_ms: 0.0,
            chord_pad: true,
            drum_score: false,
            drum_channel: 10,
            drum_port: None,
            channel_per_instrument: false,
            instrument_channels: Vec::new(),
        }
    }
}

impl MidiOutSettings {
    /// The MIDI channel as sent (0 to 15), the velocity clamped to 1 to 127.
    pub(crate) fn wire_channel_and_velocity(&self) -> (u8, u8) {
        (self.channel.clamp(1, 16) - 1, self.velocity.clamp(1, 127))
    }

    /// The drum channel as sent (0 to 15).
    pub(crate) fn wire_drum_channel(&self) -> u8 {
        self.drum_channel.clamp(1, 16) - 1
    }

    /// The channel `instrument`'s drum notes are shown on, 1 to 16: its own
    /// channel with the option on, else the drum channel.
    pub(crate) fn instrument_channel(&self, instrument: Instrument) -> u8 {
        self.instrument_channels
            .iter()
            .find(|(i, _)| *i == instrument)
            .map_or(self.drum_channel, |(_, channel)| *channel)
    }

    /// The instruments' own channels as sent (0 to 15): none with the option
    /// off, so the drum notes are all on the drum channel as before.
    pub(crate) fn wire_instrument_channels(&self) -> Vec<(Instrument, u8)> {
        if !self.channel_per_instrument {
            return Vec::new();
        }
        self.instrument_channels.iter().map(|(i, c)| (*i, (*c).clamp(1, 16) - 1)).collect()
    }

    /// The latency in seconds.
    pub(crate) fn latency_s(&self) -> f64 {
        f64::from(self.latency_ms.max(0.0)) / 1000.0
    }
}

impl DeviceSettings {
    /// The latency offset in seconds, 0 while switched off.
    pub(crate) fn latency_s(&self) -> f64 {
        if self.latency_enabled { self.offset as f64 } else { 0.0 }
    }
}

/// Feedback while playing: timing feedback, the staff's beat flash and
/// how hits are played along (taps, MIDI, microphone).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FeedbackSettings {
    /// Timing feedback (see `Grooph::accuracy_active`).
    pub(crate) accuracy_enabled: bool,
    /// Whether the staff flashes on every beat while playing.
    pub(crate) flash_enabled: bool,
    pub(crate) play_along: PlayAlongSettings,
}

/// How the staff is read: the counting and sticking rows, the practice
/// guide, and whether the score tab is shown.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ViewSettings {
    pub(crate) counting: CountingSettings,
    pub(crate) sticking: StickingSettings,
    /// What the practice staff shows while it plays.
    pub(crate) guide: Guide,
    /// Whether the tab bar shows the score tab, which is not finished yet
    /// (a developer setting, off by default). A link or pattern that opens
    /// the score tab still shows it while it is open.
    pub(crate) show_score_tab: bool,
}

/// How the chord progression sounds: all its tones at once, held (the
/// default), or strummed with a pattern of strokes (see
/// [`grooph_measure::strum`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ChordSettings {
    /// The strum pattern, one bar of the rhythm notation; `None` plays the
    /// chords as a block. A pattern that does not parse plays as a block.
    pub(crate) pattern: Option<String>,
    /// The time between a stroke's first and last tone, 0 to 100 ms.
    pub(crate) spread_ms: u16,
    /// The text of the custom pattern field, kept while a preset is picked.
    pub(crate) custom: String,
}

/// The pattern a new custom field starts with: the folk pattern.
const FOLK_PATTERN: &str = "q@D e@D e@U r:e e@U e@D e@U";

/// The presets of the chord style picker: name and pattern, each one bar of
/// four beats (a pattern restarts at every measure).
pub(crate) const STRUM_PRESETS: [(&str, &str); 5] = [
    ("Quarters down", "q@D q@D q@D q@D"),
    ("Eighths down-up", "e@D e@U e@D e@U e@D e@U e@D e@U"),
    ("Folk", FOLK_PATTERN),
    ("Offbeat up", "r:e e@U r:e e@U r:e e@U r:e e@U"),
    ("Sixteenths", "s@D s@U r:s s@U s@D s@U r:s s@U s@D s@U r:s s@U s@D s@U r:s s@U"),
];

/// The spread a new strum starts with, in milliseconds.
pub(crate) const DEFAULT_SPREAD_MS: u16 = 15;

impl Default for ChordSettings {
    fn default() -> Self {
        Self { pattern: None, spread_ms: DEFAULT_SPREAD_MS, custom: FOLK_PATTERN.to_owned() }
    }
}

impl ChordSettings {
    /// The chord style these settings play.
    pub(crate) fn style(&self) -> ChordStyle {
        match self.pattern.as_deref().map(StrumPattern::parse) {
            Some(Ok(pattern)) => {
                ChordStyle::Strum { pattern, spread_ms: self.spread_ms.min(MAX_STRUM_SPREAD_MS) }
            }
            _ => ChordStyle::Block,
        }
    }
}

/// How the editors write: the rule a new drum groove gets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EditorSettings {
    /// The voicing of a new drum groove ("Write new grooves as"): a preset,
    /// or one copied from a score.
    pub(crate) new_groove_voicing: Voicing,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_out_starts_on_channel_1_at_velocity_100_with_20_ms_latency_and_the_pad() {
        let settings = MidiOutSettings::default();
        assert_eq!(settings.port_id, None);
        assert_eq!(settings.channel, 1);
        assert_eq!(settings.velocity, 100);
        assert_eq!(settings.latency_ms, 0.0);
        assert!(settings.chord_pad);
        assert!(!settings.drum_score);
        assert_eq!(settings.drum_channel, 10);
    }

    #[test]
    fn settings_saved_before_the_drum_score_load_with_it_off_on_channel_10() {
        // The fields are new: an older save has neither, and keeps the rest.
        let saved = "(port_id:Some(\"p\"),channel:3,velocity:90,latency_ms:5.0,chord_pad:false)";
        let loaded: MidiOutSettings = ron::from_str(saved).unwrap();
        assert_eq!(loaded.channel, 3);
        assert!(!loaded.chord_pad);
        assert!(!loaded.drum_score);
        assert_eq!(loaded.drum_channel, 10);
        assert_eq!(loaded.drum_port, None, "Same as chords");
    }

    #[test]
    fn settings_saved_before_the_channel_per_instrument_load_with_it_off() {
        let saved = "(drum_score:true,drum_channel:11)";
        let loaded: MidiOutSettings = ron::from_str(saved).unwrap();
        assert!(loaded.drum_score);
        assert_eq!(loaded.drum_channel, 11);
        assert!(!loaded.channel_per_instrument);
        assert!(loaded.instrument_channels.is_empty());
        assert_eq!(loaded.wire_instrument_channels(), []);
    }

    #[test]
    fn the_instrument_channels_are_saved_and_sent_only_with_the_option_on() {
        let settings = MidiOutSettings {
            drum_score: true,
            channel_per_instrument: true,
            instrument_channels: vec![(Instrument::Kick, 2), (Instrument::Snare, 16)],
            ..Default::default()
        };
        let text = ron::to_string(&settings).unwrap();
        let loaded: MidiOutSettings = ron::from_str(&text).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(
            loaded.wire_instrument_channels(),
            [(Instrument::Kick, 1), (Instrument::Snare, 15)],
        );
        let off = MidiOutSettings { channel_per_instrument: false, ..settings };
        assert_eq!(off.wire_instrument_channels(), []);
    }

    #[test]
    fn an_instrument_shows_the_drum_channel_unless_it_has_its_own() {
        let settings = MidiOutSettings {
            drum_channel: 11,
            instrument_channels: vec![(Instrument::Kick, 2)],
            ..Default::default()
        };
        assert_eq!(settings.instrument_channel(Instrument::Kick), 2);
        assert_eq!(settings.instrument_channel(Instrument::Snare), 11);
    }

    #[test]
    fn the_drum_channel_is_sent_as_0_to_15() {
        let at = |drum_channel| MidiOutSettings { drum_channel, ..Default::default() };
        assert_eq!(at(10).wire_drum_channel(), 9);
        assert_eq!(at(1).wire_drum_channel(), 0);
        assert_eq!(at(0).wire_drum_channel(), 0);
        assert_eq!(at(40).wire_drum_channel(), 15);
    }

    #[test]
    fn chords_are_block_by_default_and_a_pattern_that_does_not_parse_plays_as_block() {
        let settings = ChordSettings::default();
        assert_eq!(settings.style(), ChordStyle::Block);
        let broken = ChordSettings { pattern: Some("q@R".into()), ..Default::default() };
        assert_eq!(broken.style(), ChordStyle::Block);
    }

    #[test]
    fn a_saved_pattern_plays_strummed_at_its_spread() {
        let settings =
            ChordSettings { pattern: Some("q@D e@U".into()), spread_ms: 40, ..Default::default() };
        let ChordStyle::Strum { pattern, spread_ms } = settings.style() else {
            panic!("strummed");
        };
        assert_eq!(pattern.strokes().len(), 2);
        assert_eq!(spread_ms, 40);
    }

    #[test]
    fn every_preset_is_one_bar_of_four_beats() {
        for (name, text) in STRUM_PRESETS {
            let pattern = StrumPattern::parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            let beat = grooph_measure::grid::DEFAULT_GRID
                .ticks_of(&grooph_measure::duration::q())
                .unwrap();
            assert_eq!(pattern.bar_ticks(), 4 * beat, "{name}");
        }
    }

    #[test]
    fn midi_out_sends_channels_0_to_15_and_clamps_velocity_and_latency() {
        let at = |channel, velocity| MidiOutSettings { channel, velocity, ..Default::default() };
        assert_eq!(at(1, 100).wire_channel_and_velocity(), (0, 100));
        assert_eq!(at(16, 100).wire_channel_and_velocity(), (15, 100));
        assert_eq!(at(0, 0).wire_channel_and_velocity(), (0, 1));
        assert_eq!(at(10, 200).wire_channel_and_velocity(), (9, 127));
        let late = MidiOutSettings { latency_ms: 35.0, ..Default::default() };
        assert!((late.latency_s() - 0.035).abs() < 1e-12);
        let negative = MidiOutSettings { latency_ms: -5.0, ..Default::default() };
        assert_eq!(negative.latency_s(), 0.0);
    }
}
