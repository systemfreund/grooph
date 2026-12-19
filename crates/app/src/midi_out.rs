//! MIDI out: the chords of the played progression, sent as notes to a synth
//! or a DAW (see `grooph_audio::Audio::set_chord_midi`). The app keeps the
//! output, the audio holds the same output as its sink, and each frame the
//! app brings the two in line: the sink while a port is connected, the saved
//! port reconnected when it can be listed, and a port that is gone dropped.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grooph_audio::{Audio, DrumMidi, DrumNotes};
use grooph_measure::Instrument;
use grooph_midi::{MidiOutPort, MidiOutput, TimedMidiSink};
use log::warn;

use crate::Grooph;
use crate::drum_map::{DrumMapEntry, device_key, map_for};
use crate::settings::MidiOutSettings;

/// The output the app and the audio's chord sink share.
pub(crate) type SharedOutput = Arc<Mutex<MidiOutput>>;

/// Locks a shared output. A poisoned lock still gives the output: a panic
/// elsewhere must not stop the notes or the picker.
pub(crate) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A shared sink: what the audio holds while the app keeps the same sink.
pub(crate) struct Shared<T>(pub(crate) Arc<Mutex<T>>);

impl<T: TimedMidiSink> TimedMidiSink for Shared<T> {
    fn send_at(&mut self, at_seconds: f64, bytes: &[u8]) {
        lock(&self.0).send_at(at_seconds, bytes);
    }

    fn all_notes_off(&mut self, channel: u8) {
        lock(&self.0).all_notes_off(channel);
    }
}

/// The drum setting: the drum notes, and whether they have a port of their
/// own. `None` while the drum score is off. Compared to decide whether the
/// audio's drum setting changes; the ports themselves are not part of it.
pub(crate) type DrumKey = (DrumNotes, bool);

/// The drum setting for `settings` and the drum map of the MIDI input.
pub(crate) fn drum_key(settings: &MidiOutSettings, drum_map: &[DrumMapEntry]) -> Option<DrumKey> {
    settings.drum_score.then(|| {
        let notes = DrumNotes::new(
            settings.wire_drum_channel(),
            drum_map.iter().map(|e| (e.instrument, e.technique, e.note)),
        )
        .with_instrument_channels(settings.wire_instrument_channels());
        (notes, settings.drum_port.is_some())
    })
}

/// The instruments of a drum map, each once, in the map's order: the ones
/// the drum score's per-instrument channels are set for.
pub(crate) fn drum_instruments(drum_map: &[DrumMapEntry]) -> Vec<Instrument> {
    let mut instruments: Vec<Instrument> = Vec::new();
    for entry in drum_map {
        if !instruments.contains(&entry.instrument) {
            instruments.push(entry.instrument);
        }
    }
    instruments
}

/// What the audio's MIDI must be told: a new chord sink (which restarts the
/// chord notes), only the drum setting, or nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SinkChange {
    Nothing,
    Drums,
    Chords,
}

/// The change to make, given what the audio has (`applied_*`) and what the
/// settings want (`chord`, `drum`).
pub(crate) fn sink_change(
    chord: Option<(u8, u8)>,
    applied_chord: Option<(u8, u8)>,
    drum: &Option<DrumKey>,
    applied_drum: &Option<DrumKey>,
) -> SinkChange {
    if chord != applied_chord {
        SinkChange::Chords
    } else if drum != applied_drum {
        SinkChange::Drums
    } else {
        SinkChange::Nothing
    }
}

/// The names of the connected outputs: the chords' port, and the drum
/// notes' port when it is one of their own.
pub(crate) fn output_names(chords: Option<&str>, drums: Option<&str>) -> Vec<String> {
    chords.into_iter().chain(drums).map(str::to_owned).collect()
}

/// Whether the MIDI input is a device one of the outputs is too: such a
/// device may send back the notes it is sent (soft thru), which then count
/// as played hits. Compared by device, not by port (see `device_key`).
pub(crate) fn echoes_hits(input: Option<&str>, outputs: &[String]) -> bool {
    let Some(input) = input else { return false };
    let key = device_key(input);
    outputs.iter().any(|output| device_key(output) == key)
}

/// The port the saved drum port name is listed as, if it is listed.
pub(crate) fn drum_port_id(saved: Option<&str>, listed: &[MidiOutPort]) -> Option<String> {
    let name = saved?;
    listed.iter().find(|port| port.name == name).map(|port| port.id.clone())
}

/// What to do about the saved port, given whether a port is connected and
/// which ports can be listed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PortAction {
    Connect(String),
    Disconnect,
    Keep,
}

/// The saved port is connected when it is listed and nothing is connected.
/// A connected port that is no longer listed is gone (unplugged): it is
/// disconnected, and the saved port is kept, so it reconnects when back.
pub(crate) fn reconcile(
    saved: Option<&str>,
    connected: bool,
    listed: &[MidiOutPort],
) -> PortAction {
    let is_listed = |id: &str| listed.iter().any(|port| port.id == id);
    match (saved, connected) {
        (Some(id), false) if is_listed(id) => PortAction::Connect(id.to_owned()),
        (Some(id), true) if !is_listed(id) => PortAction::Disconnect,
        (None, true) => PortAction::Disconnect,
        _ => PortAction::Keep,
    }
}

impl Grooph {
    /// The shared output, if this build and this page have one.
    pub(crate) fn midi_out(&self) -> Option<&SharedOutput> {
        self.playback_ctl.midi.output.as_ref()
    }

    /// The output of the drum notes' own port, if this build has one.
    pub(crate) fn drum_midi_out(&self) -> Option<&SharedOutput> {
        self.playback_ctl.midi.drum_output.as_ref()
    }

    /// Whether a port is connected.
    pub(crate) fn midi_out_connected(&self) -> bool {
        self.midi_out().is_some_and(|output| lock(output).is_connected())
    }

    /// Whether the drum notes' port is connected.
    pub(crate) fn drum_midi_out_connected(&self) -> bool {
        self.drum_midi_out().is_some_and(|output| lock(output).is_connected())
    }

    /// Lists the ports and brings the connections in line with the saved
    /// ports (see [`reconcile`]). Called when the saved ports are first known
    /// to be listable, and by the picker's Look for devices. Each connection
    /// is its own: losing one port does not touch the other.
    pub(crate) fn refresh_midi_out(&mut self) {
        let saved_drum = self.playback_ctl.devices.midi_out.drum_port.clone();
        if let Some(output) = self.midi_out().cloned() {
            let ports = {
                let mut output = lock(&output);
                let ports = output.available_ports();
                let saved = self.playback_ctl.devices.midi_out.port_id.as_deref();
                match reconcile(saved, output.is_connected(), &ports) {
                    PortAction::Connect(id) => match output.connect(&id) {
                        Ok(()) => self.playback_ctl.midi.output_error = None,
                        Err(err) => {
                            warn!("Failed to reconnect MIDI out: {err}");
                            self.playback_ctl.midi.output_error =
                                Some(format!("Could not reconnect the MIDI out port. {err}"));
                        }
                    },
                    PortAction::Disconnect => {
                        warn!("The MIDI out port is gone");
                        output.disconnect();
                    }
                    PortAction::Keep => {}
                }
                ports
            };
            self.playback_ctl.midi.output_ports = ports;
        }
        if let Some(drum) = self.drum_midi_out().cloned() {
            let mut drum = lock(&drum);
            let ports = drum.available_ports();
            let saved = drum_port_id(saved_drum.as_deref(), &ports);
            match reconcile(saved.as_deref(), drum.is_connected(), &ports) {
                PortAction::Connect(id) => match drum.connect(&id) {
                    Ok(()) => self.playback_ctl.midi.drum_output_error = None,
                    Err(err) => {
                        warn!("Failed to reconnect the drum MIDI port: {err}");
                        self.playback_ctl.midi.drum_output_error =
                            Some(format!("Could not reconnect the drum port. {err}"));
                    }
                },
                PortAction::Disconnect => {
                    warn!("The drum MIDI port is gone");
                    drum.disconnect();
                }
                PortAction::Keep => {}
            }
        }
    }

    /// The drum setting the audio gets, with the drum port's sink when the
    /// drum notes have a port of their own.
    fn drum_midi(&self, key: Option<DrumKey>) -> Option<DrumMidi> {
        let (notes, own) = key?;
        let own_port = match (own, self.drum_midi_out().cloned()) {
            (true, Some(drum)) => Some(Box::new(Shared(drum)) as Box<dyn TimedMidiSink>),
            _ => None,
        };
        Some(DrumMidi { notes, own_port })
    }

    /// The names of the connected outputs: the chords' port, and the drum
    /// notes' port when they have one (see [`echoes_hits`]).
    pub(crate) fn connected_output_names(&self) -> Vec<String> {
        let settings = &self.playback_ctl.devices.midi_out;
        let chords = self
            .midi_out_connected()
            .then_some(settings.port_id.as_deref())
            .flatten()
            .and_then(|id| self.playback_ctl.midi.output_ports.iter().find(|p| p.id == id))
            .map(|port| port.name.as_str());
        let drums =
            self.drum_midi_out_connected().then_some(settings.drum_port.as_deref()).flatten();
        output_names(chords, drums)
    }

    /// Gives `audio` the chord sink and the drum setting. The chord sink is
    /// set while a chord output exists, connected or not: a port that is
    /// gone sends nothing, and the drums keep theirs. A chord sink is only
    /// set anew when its channel or velocity changes (a new sink restarts the
    /// chord notes); the drum setting changes without touching them.
    pub(crate) fn sync_chord_midi(&mut self, audio: &mut Audio) {
        let settings = self.playback_ctl.devices.midi_out.clone();
        audio.set_midi_trim(settings.latency_s());
        let map = map_for(&self.playback_ctl.devices.drum_maps, self.connected_midi_port());
        let drum = drum_key(&settings, map);
        let chord = self.midi_out().is_some().then(|| settings.wire_channel_and_velocity());
        let midi = &self.playback_ctl.midi;
        match sink_change(chord, midi.output_applied, &drum, &midi.drum_applied) {
            SinkChange::Nothing => {}
            SinkChange::Drums => {
                audio.set_drum_midi(self.drum_midi(drum));
                self.playback_ctl.midi.drum_applied = drum;
            }
            SinkChange::Chords => {
                match (chord, self.midi_out().cloned()) {
                    (Some((channel, velocity)), Some(output)) => audio.set_chord_midi(
                        Some(Box::new(Shared(output))),
                        channel,
                        velocity,
                        self.drum_midi(drum),
                    ),
                    _ => audio.set_chord_midi(None, 0, 1, None),
                }
                self.playback_ctl.midi.output_applied = chord;
                self.playback_ctl.midi.drum_applied = drum;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drum_map::GM_DRUM_MAP;
    use grooph_measure::{Instrument, Technique};
    use std::sync::Mutex;

    /// A sink that records what it was given.
    #[derive(Default)]
    struct Recorder {
        sent: Vec<(f64, Vec<u8>)>,
        off: Vec<u8>,
    }

    impl TimedMidiSink for Recorder {
        fn send_at(&mut self, at_seconds: f64, bytes: &[u8]) {
            self.sent.push((at_seconds, bytes.to_vec()));
        }
        fn all_notes_off(&mut self, channel: u8) {
            self.off.push(channel);
        }
    }

    fn port(id: &str) -> MidiOutPort {
        MidiOutPort { id: id.to_owned(), name: format!("Port {id}") }
    }

    #[test]
    fn the_shared_sink_forwards_to_the_one_output_the_app_keeps() {
        let shared = Arc::new(Mutex::new(Recorder::default()));
        let mut sink = Shared(Arc::clone(&shared));
        sink.send_at(1.5, &[0x90, 60, 100]);
        sink.all_notes_off(3);
        let kept = lock(&shared);
        assert_eq!(kept.sent, [(1.5, vec![0x90, 60, 100])]);
        assert_eq!(kept.off, [3]);
    }

    #[test]
    fn the_drum_instruments_are_the_maps_each_once_in_its_order() {
        let instruments = drum_instruments(GM_DRUM_MAP);
        assert!(instruments.contains(&Instrument::Kick));
        assert!(instruments.contains(&Instrument::HiHat));
        assert!(instruments.iter().enumerate().all(|(i, x)| !instruments[..i].contains(x)));
        assert_eq!(instruments.first(), GM_DRUM_MAP.first().map(|e| &e.instrument));
    }

    #[test]
    fn the_drum_key_routes_each_instrument_on_its_channel_only_with_the_option_on() {
        let routed = MidiOutSettings {
            drum_score: true,
            channel_per_instrument: true,
            instrument_channels: vec![(Instrument::Kick, 2)],
            ..Default::default()
        };
        let (drums, _) = drum_key(&routed, GM_DRUM_MAP).expect("the drum score is on");
        // The kick on channel 2 (0-based 1); every other instrument on the drum channel 10.
        assert_eq!(drums.channels_used(), (1 << 1) | (1 << 9));
        assert_eq!(drums.note_of(Instrument::Kick, Technique::Normal), Some(35));
        // With the option off, the same settings are the drum score as before.
        let off = MidiOutSettings { channel_per_instrument: false, ..routed };
        let plain = MidiOutSettings { drum_score: true, ..Default::default() };
        assert_eq!(drum_key(&off, GM_DRUM_MAP), drum_key(&plain, GM_DRUM_MAP));
    }

    #[test]
    fn the_drum_setting_is_on_only_with_the_drum_score_on_its_channel() {
        let settings = MidiOutSettings { drum_score: true, drum_channel: 11, ..Default::default() };
        let (drums, own) = drum_key(&settings, GM_DRUM_MAP).expect("the drum score is on");
        assert_eq!(drums.channel(), 10);
        assert_eq!(drums.note_of(Instrument::Kick, Technique::Normal), Some(35));
        assert!(!own, "no drum port: the chords' connection");
        assert_eq!(drum_key(&MidiOutSettings::default(), GM_DRUM_MAP), None);
    }

    #[test]
    fn same_as_chords_is_one_connection_and_a_drum_port_is_its_own() {
        let same = MidiOutSettings { drum_score: true, ..Default::default() };
        assert_eq!(drum_key(&same, GM_DRUM_MAP).map(|(_, own)| own), Some(false));
        let named = MidiOutSettings {
            drum_score: true,
            drum_port: Some("Synth".into()),
            ..Default::default()
        };
        assert_eq!(drum_key(&named, GM_DRUM_MAP).map(|(_, own)| own), Some(true));
        // Choosing a port changes the drum setting, and only that.
        assert_ne!(drum_key(&same, GM_DRUM_MAP), drum_key(&named, GM_DRUM_MAP));
    }

    #[test]
    fn a_drum_option_changes_only_the_drums_and_a_chord_option_restarts_the_chords() {
        let chord = Some((0, 100));
        let plain =
            drum_key(&MidiOutSettings { drum_score: true, ..Default::default() }, GM_DRUM_MAP);
        let channel = drum_key(
            &MidiOutSettings { drum_score: true, drum_channel: 11, ..Default::default() },
            GM_DRUM_MAP,
        );
        // Switching the drum score or its channel: the drums only.
        assert_eq!(sink_change(chord, chord, &plain, &None), SinkChange::Drums);
        assert_eq!(sink_change(chord, chord, &channel, &plain), SinkChange::Drums);
        // A drum port chosen: the drums only, too.
        let own = drum_key(
            &MidiOutSettings {
                drum_score: true,
                drum_port: Some("Synth".into()),
                ..Default::default()
            },
            GM_DRUM_MAP,
        );
        assert_eq!(sink_change(chord, chord, &own, &plain), SinkChange::Drums);
        // The chord channel or velocity, or a first sink: the chords.
        assert_eq!(sink_change(Some((9, 100)), chord, &plain, &plain), SinkChange::Chords);
        assert_eq!(sink_change(chord, None, &None, &None), SinkChange::Chords);
        assert_eq!(sink_change(chord, chord, &plain, &plain), SinkChange::Nothing);
    }

    #[test]
    fn the_chord_channel_and_velocity_are_what_the_chord_sink_is_set_with() {
        let settings = MidiOutSettings { channel: 10, velocity: 90, ..Default::default() };
        assert_eq!(settings.wire_channel_and_velocity(), (9, 90));
    }

    #[test]
    fn the_echo_hint_shows_for_the_same_device_on_the_chords_or_the_drums() {
        // The chords' port is the input's device: its notes come back.
        let chords = output_names(Some("TD-17"), None);
        assert!(echoes_hits(Some("TD-17"), &chords));
        // The drum port is the input's device (the chords are another one).
        let drums = output_names(Some("Synth"), Some("TD-17"));
        assert!(echoes_hits(Some("TD-17"), &drums));
        // Drums on the chords' port (Same as chords): the same device again.
        assert!(echoes_hits(Some("TD-17"), &output_names(Some("TD-17"), None)));
    }

    #[test]
    fn the_echo_hint_does_not_show_for_other_devices_or_without_a_connection() {
        // Different devices on both outputs.
        assert!(!echoes_hits(Some("TD-17"), &output_names(Some("Synth"), Some("Pad"))));
        // No output connected, or no input.
        assert!(!echoes_hits(Some("TD-17"), &output_names(None, None)));
        assert!(!echoes_hits(None, &output_names(Some("TD-17"), Some("TD-17"))));
    }

    #[test]
    fn the_drum_port_is_found_by_its_name() {
        let listed = [port("a"), MidiOutPort { id: "7:0".into(), name: "Synth".into() }];
        assert_eq!(drum_port_id(Some("Synth"), &listed), Some("7:0".into()));
        assert_eq!(drum_port_id(Some("Gone"), &listed), None);
        assert_eq!(drum_port_id(None, &listed), None);
    }

    #[test]
    fn a_drum_score_sent_on_a_map_reads_back_as_the_same_instruments() {
        use crate::drum_map::{CustomDrumMap, lookup};
        // The built-in table, and a learned one with a note the table lacks.
        let mut learned = CustomDrumMap::default();
        learned.assign(60, (Instrument::Snare, Technique::Rimshot));
        for map in [GM_DRUM_MAP, learned.entries()] {
            let drums = DrumNotes::new(9, map.iter().map(|e| (e.instrument, e.technique, e.note)));
            for e in map {
                let note = drums.note_of(e.instrument, e.technique).expect("sent");
                assert_eq!(lookup(map, note), Some((e.instrument, e.technique)), "note {note}");
            }
        }
    }

    #[test]
    fn a_saved_port_that_is_listed_connects_when_nothing_is_connected() {
        assert_eq!(
            reconcile(Some("b"), false, &[port("a"), port("b")]),
            PortAction::Connect("b".into())
        );
    }

    #[test]
    fn a_saved_port_that_is_not_listed_is_not_connected() {
        assert_eq!(reconcile(Some("c"), false, &[port("a")]), PortAction::Keep);
    }

    #[test]
    fn a_connected_port_that_is_no_longer_listed_is_disconnected() {
        assert_eq!(reconcile(Some("b"), true, &[port("a")]), PortAction::Disconnect);
        assert_eq!(reconcile(None, true, &[port("a")]), PortAction::Disconnect);
    }

    #[test]
    fn a_connected_listed_port_is_left_alone() {
        assert_eq!(reconcile(Some("a"), true, &[port("a")]), PortAction::Keep);
    }

    #[test]
    fn nothing_saved_and_nothing_connected_keeps_everything() {
        assert_eq!(reconcile(None, false, &[port("a")]), PortAction::Keep);
    }
}
