//! MIDI output: sends chord and note messages at times on the app clock
//! ([`grooph_clock::now_seconds`]), to a port the user picks.
//!
//! Natively a sender thread releases each message when it is due (midir
//! sends at once); on the web the browser schedules them with
//! `send_with_timestamp`. The app can therefore queue a bar ahead and never
//! sleep on the audio thread. [`MidiOutput`] also tracks the notes it has
//! sent, so stopping can turn them off: see [`TimedMidiSink::all_notes_off`].

#[cfg(all(not(target_arch = "wasm32"), feature = "device"))]
mod queue;
#[cfg_attr(
    not(any(target_arch = "wasm32", feature = "device")),
    allow(dead_code, reason = "the stub backend never sends, so no note is tracked")
)]
mod schedule;

#[cfg(all(not(target_arch = "wasm32"), feature = "device"))]
mod native;
#[cfg(all(not(target_arch = "wasm32"), not(feature = "device")))]
mod stub;
#[cfg(target_arch = "wasm32")]
mod web;

use grooph_clock::now_seconds;
use schedule::Message;

#[cfg(all(not(target_arch = "wasm32"), feature = "device"))]
use native::Native as Platform;
#[cfg(all(not(target_arch = "wasm32"), not(feature = "device")))]
use stub::Stub as Platform;
#[cfg(target_arch = "wasm32")]
use web::Web as Platform;

use crate::{MidiError, Result};

/// Sends MIDI messages at times on the app clock.
pub trait TimedMidiSink: Send {
    /// Sends `bytes` (a channel message) at `at_seconds` on
    /// [`grooph_clock::now_seconds`]'s timeline. Returns at once; a time that
    /// has passed sends now.
    fn send_at(&mut self, at_seconds: f64, bytes: &[u8]);

    /// Turns off `channel` (0..=15) now: a note-off for each note sent on it
    /// and not yet turned off, then controller 123. Messages queued for that
    /// channel and not yet sent are dropped.
    fn all_notes_off(&mut self, channel: u8);
}

/// An output port: `id` identifies it across scans and runs, `name` is for
/// the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiOutPort {
    pub id: String,
    pub name: String,
}

/// A MIDI output port connection. See the module docs.
pub struct MidiOutput {
    out: Outgoing<Platform>,
}

impl MidiOutput {
    /// Opens the MIDI output system. Natively this fails without a backend
    /// (built without the `device` feature); on the web it always works, and
    /// the ports come after [`MidiOutput::request_access`].
    #[cfg_attr(
        all(not(target_arch = "wasm32"), not(feature = "device")),
        allow(
            unreachable_code,
            reason = "without a MIDI backend `open` fails, so the output is never built"
        )
    )]
    pub fn new() -> std::result::Result<Self, MidiError> {
        Ok(Self { out: Outgoing::new(Platform::open()?) })
    }

    /// The output ports, with their stable ids. Empty when none are found or
    /// (on the web) access has not been granted yet.
    pub fn available_ports(&mut self) -> Vec<MidiOutPort> {
        self.out.backend.ports()
    }

    /// Sends to the port with `id` from [`MidiOutput::available_ports`],
    /// replacing any connection. Turns off the notes of the old one first.
    pub fn connect(&mut self, id: &str) -> std::result::Result<(), MidiError> {
        self.disconnect();
        self.out.backend.connect(id)
    }

    /// Turns off every channel used, then closes the port. Messages still
    /// queued are dropped after the note-offs.
    pub fn disconnect(&mut self) {
        self.out.disconnect();
    }

    /// Whether a port is connected.
    pub fn is_connected(&self) -> bool {
        self.out.backend.is_connected()
    }

    /// Whether the ports can be listed. Always true natively; on the web,
    /// true once the user has granted MIDI access (see
    /// [`MidiOutput::request_access`]).
    pub fn is_ready(&self) -> bool {
        self.out.backend.is_ready()
    }

    /// Asks the browser for MIDI access, which it shows to the user as a
    /// permission prompt: call it from a user action. Natively nothing
    /// happens. Check [`MidiOutput::is_ready`] afterwards, or
    /// [`MidiOutput::access_error`] for a refusal.
    pub fn request_access(&mut self) {
        self.out.backend.request_access();
    }

    /// Why access was refused or unavailable, once it was asked for.
    pub fn access_error(&self) -> Option<String> {
        self.out.backend.access_error()
    }
}

impl TimedMidiSink for MidiOutput {
    fn send_at(&mut self, at_seconds: f64, bytes: &[u8]) {
        self.out.send_at(at_seconds, bytes);
    }

    fn all_notes_off(&mut self, channel: u8) {
        self.out.all_notes_off_at(channel, now_seconds());
    }
}

/// What a platform output does with messages. The shared logic in
/// [`Outgoing`] decides which messages; a backend only delivers them.
pub(crate) trait Backend {
    fn is_connected(&self) -> bool;
    fn ports(&mut self) -> Vec<MidiOutPort>;
    fn connect(&mut self, id: &str) -> Result<()>;
    /// Queues `bytes` for `at` (seconds on the app clock). Not connected:
    /// dropped.
    fn send_at(&mut self, at: f64, bytes: &[u8]);
    /// Drops the messages queued for `channel` that were not sent yet, and
    /// returns what turns off the notes sent on it. The caller sends those.
    fn all_notes_off(&mut self, channel: u8) -> Vec<Message>;
    /// Returns what turns off every channel used, and forgets them.
    fn release_all(&mut self) -> Vec<Message>;
    /// Sends `last` now, then closes the port.
    fn close(&mut self, last: &[Message]);
    fn request_access(&mut self);
    fn is_ready(&self) -> bool;
    fn access_error(&self) -> Option<String>;
}

/// The rules of an output over a backend: an all-notes-off sends the
/// turn-offs now, and a disconnect turns off the used channels first. The
/// backend tracks what went out, since a queued note may be cancelled.
pub(crate) struct Outgoing<B: Backend> {
    pub(crate) backend: B,
}

impl<B: Backend> Outgoing<B> {
    pub(crate) fn new(backend: B) -> Self {
        Self { backend }
    }

    pub(crate) fn send_at(&mut self, at: f64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.backend.send_at(at, bytes);
    }

    /// [`TimedMidiSink::all_notes_off`] with the time given.
    pub(crate) fn all_notes_off_at(&mut self, channel: u8, now: f64) {
        let channel = channel & 0x0F;
        for message in self.backend.all_notes_off(channel) {
            self.backend.send_at(now, &message);
        }
    }

    pub(crate) fn disconnect(&mut self) {
        if !self.backend.is_connected() {
            return;
        }
        let last = self.backend.release_all();
        self.backend.close(&last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A port that records what is sent to it and whether it is connected.
    /// Its turn-offs are fixed: the sender's rules are tested in `queue`.
    #[derive(Default)]
    struct Fake {
        connected: bool,
        sent: Vec<(f64, Vec<u8>)>,
        cancelled: Vec<u8>,
        closed_with: Option<Vec<Message>>,
    }

    impl Backend for Fake {
        fn is_connected(&self) -> bool {
            self.connected
        }
        fn ports(&mut self) -> Vec<MidiOutPort> {
            Vec::new()
        }
        fn connect(&mut self, _id: &str) -> Result<()> {
            self.connected = true;
            Ok(())
        }
        fn send_at(&mut self, at: f64, bytes: &[u8]) {
            self.sent.push((at, bytes.to_vec()));
        }
        fn all_notes_off(&mut self, channel: u8) -> Vec<Message> {
            self.cancelled.push(channel);
            vec![[0x80 | channel, 60, 0], [0xB0 | channel, 123, 0]]
        }
        fn release_all(&mut self) -> Vec<Message> {
            vec![[0x82, 48, 0], [0xB2, 123, 0]]
        }
        fn close(&mut self, last: &[Message]) {
            self.closed_with = Some(last.to_vec());
            self.connected = false;
        }
        fn request_access(&mut self) {}
        fn is_ready(&self) -> bool {
            true
        }
        fn access_error(&self) -> Option<String> {
            None
        }
    }

    #[test]
    fn all_notes_off_cancels_the_channel_and_sends_its_turn_offs_at_the_given_time() {
        let mut out = Outgoing::new(Fake { connected: true, ..Fake::default() });
        out.all_notes_off_at(0x13, 2.0); // the channel is taken modulo 16

        assert_eq!(out.backend.cancelled, [3]);
        assert_eq!(out.backend.sent, [(2.0, vec![0x83, 60, 0]), (2.0, vec![0xB3, 123, 0])]);
    }

    #[test]
    fn disconnect_sends_the_backends_last_messages_then_closes() {
        let mut out = Outgoing::new(Fake { connected: true, ..Fake::default() });
        out.disconnect();

        assert_eq!(out.backend.closed_with, Some(vec![[0x82, 48, 0], [0xB2, 123, 0]]));
        assert!(!out.backend.is_connected(), "closed");
    }

    #[test]
    fn disconnect_when_not_connected_sends_nothing() {
        let mut out = Outgoing::new(Fake::default());
        out.disconnect();
        assert_eq!(out.backend.closed_with, None);
    }

    #[test]
    fn an_empty_message_is_ignored() {
        let mut out = Outgoing::new(Fake { connected: true, ..Fake::default() });
        out.send_at(1.0, &[]);
        assert!(out.backend.sent.is_empty());
    }
}
