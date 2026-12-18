//! Natively without the `device` feature: no MIDI output backend. Opening
//! fails, so the other methods never run, as in the input's `no_device`.

use super::Backend;
use super::schedule::Message;
use crate::{Error, MidiOutPort, Result};

pub(crate) enum Stub {}

impl Stub {
    pub(crate) fn open() -> Result<Self> {
        Err(Error::MidiError("built without a MIDI backend (feature `device`)".into()))
    }
}

impl Backend for Stub {
    fn is_connected(&self) -> bool {
        match *self {}
    }
    fn ports(&mut self) -> Vec<MidiOutPort> {
        match *self {}
    }
    fn connect(&mut self, _id: &str) -> Result<()> {
        match *self {}
    }
    fn send_at(&mut self, _at: f64, _bytes: &[u8]) {
        match *self {}
    }
    fn all_notes_off(&mut self, _channel: u8) -> Vec<Message> {
        match *self {}
    }
    fn release_all(&mut self) -> Vec<Message> {
        match *self {}
    }
    fn close(&mut self, _last: &[Message]) {
        match *self {}
    }
    fn request_access(&mut self) {
        match *self {}
    }
    fn is_ready(&self) -> bool {
        match *self {}
    }
    fn access_error(&self) -> Option<String> {
        match *self {}
    }
}
