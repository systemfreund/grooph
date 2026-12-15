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
use grooph_measure::Voicing;
use grooph_measure::generator::GeneratorSettings;
use grooph_measure::swing::Swing;
use grooph_measure::tempo::DEFAULT_BPM;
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
}

impl Default for MidiOutSettings {
    fn default() -> Self {
        Self { port_id: None, channel: 1, velocity: 100, latency_ms: 0.0, chord_pad: true }
    }
}

impl MidiOutSettings {
    /// The MIDI channel as sent (0 to 15), the velocity clamped to 1 to 127.
    pub(crate) fn wire_channel_and_velocity(&self) -> (u8, u8) {
        (self.channel.clamp(1, 16) - 1, self.velocity.clamp(1, 127))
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
