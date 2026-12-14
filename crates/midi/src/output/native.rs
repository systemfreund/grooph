//! Native MIDI output: midir, and a sender thread that sends each queued
//! message when it is due (the queue and its rules are in `schedule`).
//!
//! The thread sleeps until the next message is due, and wakes early when a
//! message is queued, cancelled or the port is closed. Each send goes
//! through midir at once; a send that fails is dropped, as midir reports it
//! per message and there is no one to tell.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use midir::{MidiOutput as MidirOutput, MidiOutputConnection, MidiOutputPort};

use super::Backend;
use super::queue::Scheduler;
use super::schedule::Message;
use crate::{Error, MidiOutPort, Result};

const CLIENT_NAME: &str = "grooph-midi-out";
const PORT_NAME: &str = "grooph-output";

/// The queue shared with the sender thread.
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    scheduler: Scheduler,
    /// Set by [`Backend::close`]: send what is due, then stop.
    stop: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A connected port: its queue and the thread that sends from it.
struct Link {
    shared: Arc<Shared>,
    thread: JoinHandle<MidiOutputConnection>,
}

pub(crate) struct Native {
    /// The midir output that lists ports; `None` while connected (midir
    /// hands it to the connection), then listing makes a new one.
    midi_out: Option<MidirOutput>,
    /// The listed ports with their midir handles, for [`Backend::connect`].
    ports: Vec<(MidiOutPort, MidiOutputPort)>,
    link: Option<Link>,
}

impl Native {
    pub(crate) fn open() -> Result<Self> {
        let midi_out = MidirOutput::new(CLIENT_NAME)?;
        Ok(Self { midi_out: Some(midi_out), ports: Vec::new(), link: None })
    }

    fn scan(&self) -> Result<Vec<(MidiOutPort, MidiOutputPort)>> {
        let fresh;
        let midi_out = match self.midi_out {
            Some(ref midi_out) => midi_out,
            None => {
                fresh = MidirOutput::new(CLIENT_NAME)?;
                &fresh
            }
        };
        Ok(midi_out
            .ports()
            .into_iter()
            .filter_map(|port| {
                let name = midi_out.port_name(&port).ok()?;
                Some((MidiOutPort { id: port.id(), name }, port))
            })
            .collect())
    }
}

impl Backend for Native {
    fn is_connected(&self) -> bool {
        self.link.is_some()
    }

    fn ports(&mut self) -> Vec<MidiOutPort> {
        let Ok(found) = self.scan() else { return Vec::new() };
        let listed = found.iter().map(|(port, _)| port.clone()).collect();
        self.ports = found;
        listed
    }

    fn connect(&mut self, id: &str) -> Result<()> {
        let port = self
            .ports
            .iter()
            .find(|(listed, _)| listed.id == id)
            .map(|(_, port)| port.clone())
            .ok_or_else(|| Error::ConnectionFailed(format!("no MIDI output port {id}")))?;
        let midi_out = self.midi_out.take().ok_or(Error::NotConnected)?;
        let connection = match midi_out.connect(&port, PORT_NAME) {
            Ok(connection) => connection,
            Err(err) => {
                let message = err.to_string();
                self.midi_out = Some(err.into_inner());
                return Err(Error::ConnectionFailed(message));
            }
        };
        let shared = Arc::new(Shared::default());
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("grooph-midi-out".into())
            .spawn(move || run(&thread_shared, connection))
            .map_err(|err| Error::MidiError(err.to_string()))?;
        self.link = Some(Link { shared, thread });
        Ok(())
    }

    fn send_at(&mut self, at: f64, bytes: &[u8]) {
        let Some(link) = &self.link else { return };
        link.shared.lock().scheduler.push(at, bytes);
        link.shared.wake.notify_one();
    }

    fn all_notes_off(&mut self, channel: u8) -> Vec<Message> {
        match &self.link {
            Some(link) => link.shared.lock().scheduler.all_notes_off(channel),
            None => Vec::new(),
        }
    }

    fn release_all(&mut self) -> Vec<Message> {
        match &self.link {
            Some(link) => link.shared.lock().scheduler.release_all(),
            None => Vec::new(),
        }
    }

    fn close(&mut self, last: &[Message]) {
        let Some(link) = self.link.take() else { return };
        {
            let mut state = link.shared.lock();
            state.scheduler.clear_queue();
            let now = grooph_clock::now_seconds();
            for message in last {
                state.scheduler.push(now, message);
            }
            state.stop = true;
        }
        link.shared.wake.notify_one();
        // Joined so the last messages are out before the port closes. A
        // thread that panicked keeps no connection: the port is then closed,
        // and listing makes a new one.
        if let Ok(connection) = link.thread.join() {
            self.midi_out = Some(connection.close());
        }
    }

    fn request_access(&mut self) {}

    fn is_ready(&self) -> bool {
        true
    }

    fn access_error(&self) -> Option<String> {
        None
    }
}

/// The sender thread: sends what is due, then sleeps until the next message
/// is due or it is woken. Returns the connection once told to stop.
fn run(shared: &Shared, mut connection: MidiOutputConnection) -> MidiOutputConnection {
    let mut state = shared.lock();
    loop {
        let now = grooph_clock::now_seconds();
        state.scheduler.release(now, |bytes| {
            // A failed send is dropped: midir reports it per message, and a
            // dropped note-off is still better than a thread that stops.
            let _ = connection.send(bytes);
        });
        if state.stop {
            state.scheduler.clear_queue();
            return connection;
        }
        state = match state.scheduler.next_due() {
            Some(due) => {
                let wait = Duration::from_secs_f64((due - now).max(0.0));
                shared.wake.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0
            }
            None => shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
        };
    }
}
