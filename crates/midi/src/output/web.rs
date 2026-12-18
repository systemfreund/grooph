//! Web MIDI output: the browser's `MIDIOutput` with `send_with_timestamp`,
//! which schedules each message itself. The timestamps are `performance.now()`
//! milliseconds, the timeline of [`grooph_clock::now_seconds`] on the web.
//!
//! The JS handles live in a thread-local (the browser's objects are not
//! `Send`), one session per [`Web`] output, and [`Web`] is only the key to
//! its session. Access is requested only by [`Backend::request_access`],
//! which the app calls on a user action.

use std::cell::RefCell;

use js_sys::Uint8Array;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{MidiAccess, MidiOutput as WebOutput};

use super::Backend;
use super::schedule::{Message, Notes};
use crate::{Error, MidiOutPort, Result};

#[derive(Default)]
struct Session {
    access: Option<MidiAccess>,
    requested: bool,
    error: Option<String>,
    output: Option<WebOutput>,
    /// The notes handed to the browser, for the turn-offs.
    notes: Notes,
}

thread_local! {
    /// The sessions of the outputs opened so far, by slot. A closed output's
    /// slot is reset, not reused.
    static SESSIONS: RefCell<Vec<Session>> = const { RefCell::new(Vec::new()) };
}

fn with_session<T>(slot: usize, f: impl FnOnce(&mut Session) -> T) -> T {
    SESSIONS.with(|sessions| f(&mut sessions.borrow_mut()[slot]))
}

/// The outputs of the granted access, as browser objects.
fn outputs(access: &MidiAccess) -> Vec<WebOutput> {
    let map = access.outputs();
    web_sys::MidiOutputMap::values(&map)
        .into_iter()
        .filter_map(|value| value.ok()?.dyn_into::<WebOutput>().ok())
        .collect()
}

/// `performance.now()` in milliseconds: the timeline of
/// [`grooph_clock::now_seconds`] on the web, in the unit of `send_with_timestamp`.
fn now_ms() -> f64 {
    grooph_clock::now_seconds() * 1000.0
}

/// A browser MIDI output, reached through its session in [`SESSIONS`]. Two
/// of them are two connections, each with its own session.
pub(crate) struct Web {
    slot: usize,
}

impl Web {
    pub(crate) fn open() -> Result<Self> {
        let slot = SESSIONS.with(|sessions| {
            let mut sessions = sessions.borrow_mut();
            sessions.push(Session::default());
            sessions.len() - 1
        });
        Ok(Self { slot })
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        with_session(self.slot, |s| *s = Session::default());
    }
}

impl Backend for Web {
    fn is_connected(&self) -> bool {
        with_session(self.slot, |s| s.output.is_some())
    }

    fn ports(&mut self) -> Vec<MidiOutPort> {
        let Some(access) = with_session(self.slot, |s| s.access.clone()) else {
            return Vec::new();
        };
        outputs(&access)
            .into_iter()
            .map(|output| {
                let id = output.id();
                let name = output.name().unwrap_or_else(|| id.clone());
                MidiOutPort { id, name }
            })
            .collect()
    }

    fn connect(&mut self, id: &str) -> Result<()> {
        let access = with_session(self.slot, |s| s.access.clone())
            .ok_or_else(|| Error::ConnectionFailed("MIDI access is not granted".into()))?;
        let output = outputs(&access)
            .into_iter()
            .find(|output| output.id() == id)
            .ok_or_else(|| Error::ConnectionFailed(format!("no MIDI output port {id}")))?;
        // Opening is asynchronous; the browser queues sends until it is open.
        let _ = output.open();
        with_session(self.slot, |s| s.output = Some(output));
        Ok(())
    }

    fn send_at(&mut self, at: f64, bytes: &[u8]) {
        with_session(self.slot, |s| {
            if let Some(output) = &s.output {
                s.notes.observe(bytes);
                let data: JsValue = Uint8Array::from(bytes).into();
                let _ = output.send_with_timestamp(&data, at * 1000.0);
            }
        });
    }

    /// The browser's queued sends cannot be taken back: a note-on handed to
    /// it before this call still sounds, after its turn-off. Only the
    /// turn-offs of the notes handed over are sent now.
    fn all_notes_off(&mut self, channel: u8) -> Vec<Message> {
        with_session(self.slot, |s| s.notes.all_notes_off(channel))
    }

    fn release_all(&mut self) -> Vec<Message> {
        with_session(self.slot, |s| s.notes.disconnect())
    }

    fn close(&mut self, last: &[Message]) {
        let Some(output) = with_session(self.slot, |s| s.output.take()) else { return };
        let now = now_ms();
        for message in last {
            let data: JsValue = Uint8Array::from(&message[..]).into();
            let _ = output.send_with_timestamp(&data, now);
        }
        let _ = output.close();
    }

    fn request_access(&mut self) {
        let slot = self.slot;
        let first = with_session(slot, |s| {
            let first = !s.requested && s.access.is_none();
            s.requested |= first;
            first
        });
        if !first {
            return;
        }
        let promise = web_sys::window().ok_or_else(|| "no window".to_owned()).and_then(|window| {
            window
                .navigator()
                .request_midi_access()
                .map_err(|_| "Web MIDI is not available".to_owned())
        });
        let promise = match promise {
            Ok(promise) => promise,
            Err(error) => {
                with_session(slot, |s| s.error = Some(error));
                return;
            }
        };
        spawn_local(async move {
            match JsFuture::from(promise).await {
                Ok(value) => match value.dyn_into::<MidiAccess>() {
                    Ok(access) => with_session(slot, |s| s.access = Some(access)),
                    Err(_) => with_session(slot, |s| s.error = Some("no MIDI access".into())),
                },
                Err(_) => {
                    with_session(slot, |s| s.error = Some("MIDI access was not granted".into()))
                }
            }
        });
    }

    fn is_ready(&self) -> bool {
        with_session(self.slot, |s| s.access.is_some())
    }

    fn access_error(&self) -> Option<String> {
        with_session(self.slot, |s| s.error.clone())
    }
}
