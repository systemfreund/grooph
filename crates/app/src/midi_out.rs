//! MIDI out: the chords of the played progression, sent as notes to a synth
//! or a DAW (see `grooph_audio::Audio::set_chord_midi`). The app keeps the
//! output, the audio holds the same output as its sink, and each frame the
//! app brings the two in line: the sink while a port is connected, the saved
//! port reconnected when it can be listed, and a port that is gone dropped.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grooph_audio::Audio;
use grooph_midi::{MidiOutPort, MidiOutput, TimedMidiSink};
use log::warn;

use crate::Grooph;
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

/// What the audio's chord sink should be: `Some((channel, velocity))` as
/// sent (channel 0 to 15) while a port is connected, `None` otherwise.
pub(crate) fn sink_setting(connected: bool, settings: &MidiOutSettings) -> Option<(u8, u8)> {
    connected.then(|| settings.wire_channel_and_velocity())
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

    /// Whether a port is connected.
    pub(crate) fn midi_out_connected(&self) -> bool {
        self.midi_out().is_some_and(|output| lock(output).is_connected())
    }

    /// Lists the ports and brings the connection in line with the saved port
    /// (see [`reconcile`]). Called when the saved port is first known to be
    /// listable, and by the picker's Look for devices.
    pub(crate) fn refresh_midi_out(&mut self) {
        let Some(output) = self.midi_out().cloned() else { return };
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

    /// Gives `audio` the chord sink for the connected port, and its latency.
    /// The sink is only changed when its channel or velocity changes or the
    /// connection does: a new sink restarts the chord notes.
    pub(crate) fn sync_chord_midi(&mut self, audio: &mut Audio) {
        let settings = self.playback_ctl.devices.midi_out.clone();
        audio.set_midi_latency(settings.latency_s());
        let wanted = sink_setting(self.midi_out_connected(), &settings);
        if wanted == self.playback_ctl.midi.output_applied {
            return;
        }
        match (wanted, self.midi_out().cloned()) {
            (Some((channel, velocity)), Some(output)) => {
                audio.set_chord_midi(Some(Box::new(Shared(output))), channel, velocity);
            }
            _ => audio.set_chord_midi(None, 0, 1),
        }
        self.playback_ctl.midi.output_applied = wanted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn the_sink_is_set_only_while_a_port_is_connected_with_its_channel_and_velocity() {
        let settings = MidiOutSettings { channel: 10, velocity: 90, ..Default::default() };
        assert_eq!(sink_setting(false, &settings), None);
        assert_eq!(sink_setting(true, &settings), Some((9, 90)));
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
