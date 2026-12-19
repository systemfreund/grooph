//! The MIDI port the transport sync is received from: its own connection and
//! its own [`TransportClock`], apart from the port the hits come from. The
//! same port can be both: each input is its own client, so the device sends
//! to both, and disconnecting one does not touch the other's transport.

use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(feature = "device"))]
use crate::no_device::{Ignore, MidiInputConnection, MidiInputPort, MidirInput};
#[cfg(feature = "device")]
use midir::{Ignore, MidiInput as MidirInput, MidiInputConnection, MidiInputPort};

use crate::input::clock_now;
use crate::transport::{Transport, TransportClock};
use crate::{Error, Result};

const SYNC_CLIENT_NAME: &str = "grooph-sync-in";

/// A MIDI input port that only receives the transport: clock, Start, Continue
/// and Stop. Its state is separate from the hits' ([`crate::MidiInput`]).
pub struct MidiSyncInput {
    midi_in: Option<MidirInput>,
    connection: Option<MidiInputConnection<()>>,
    ports: Vec<MidiInputPort>,
    transport: Arc<Mutex<TransportClock>>,
    /// Called from the MIDI thread when Start, Continue or Stop arrives, so
    /// that the app wakes up and takes the event (see [`Self::set_event_notifier`]).
    notifier: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[cfg_attr(
    not(feature = "device"),
    allow(
        unreachable_code,
        unused_variables,
        reason = "without a MIDI backend the port and connection types are uninhabited, so code past them never runs"
    )
)]
impl MidiSyncInput {
    fn new_midir_input() -> Result<MidirInput> {
        let mut midi_in = MidirInput::new(SYNC_CLIENT_NAME)?;
        // Clock is a timing message: it must not be ignored.
        midi_in.ignore(Ignore::None);
        Ok(midi_in)
    }

    /// A sync input with no port connected.
    pub fn new() -> Result<Self> {
        let midi_in = Self::new_midir_input()?;
        let ports = midi_in.ports();
        Ok(Self {
            midi_in: Some(midi_in),
            connection: None,
            ports,
            transport: Arc::new(Mutex::new(TransportClock::default())),
            notifier: None,
        })
    }

    /// Call `notifier` from the MIDI thread when a transport event (Start,
    /// Continue or Stop) arrives, so that a UI that is idle wakes up and takes
    /// it. It applies from the next connection. Clock pulses do not call it.
    pub fn set_event_notifier(&mut self, notifier: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.notifier = notifier;
    }

    fn transport(&self) -> std::sync::MutexGuard<'_, TransportClock> {
        self.transport.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The names of the ports there are now. Ports whose name cannot be read
    /// are left out, so a name's index is the index to [`Self::connect`].
    pub fn available_ports(&mut self) -> Result<Vec<String>> {
        let fresh;
        let midi_in = match self.midi_in {
            Some(ref midi_in) => midi_in,
            None if self.connection.is_some() => {
                fresh = Self::new_midir_input()?;
                &fresh
            }
            None => return Err(Error::NotConnected),
        };
        let (ports, names) = midi_in
            .ports()
            .into_iter()
            .filter_map(|port| midi_in.port_name(&port).ok().map(|name| (port, name)))
            .unzip();
        self.ports = ports;
        Ok(names)
    }

    /// The stable identifier of the port at `port_index`.
    pub fn port_id(&self, port_index: usize) -> Option<String> {
        self.ports.get(port_index).map(|port| port.id())
    }

    /// The index of the port with identifier `id`, in the last listing.
    pub fn find_port_index_by_id(&self, id: &str) -> Option<usize> {
        self.ports.iter().position(|port| port.id() == id)
    }

    /// Connect to the port at `port_index`. The transport starts over: it
    /// runs from the next Start or Continue.
    pub fn connect(&mut self, port_index: usize) -> Result<()> {
        if self.connection.is_some() {
            self.disconnect()?;
        }
        let midi_in = self.midi_in.take().ok_or(Error::NotConnected)?;
        let port = self.ports.get(port_index).ok_or(Error::NoDevicesAvailable)?.clone();
        let transport = Arc::clone(&self.transport);
        let notifier = self.notifier.clone();
        self.transport().detach();
        let connection = match midi_in.connect(
            &port,
            "grooph-sync",
            move |_timestamp, message, _| {
                let mut transport = transport.lock().unwrap_or_else(PoisonError::into_inner);
                transport.process(message, clock_now());
                drop(transport);
                // Start 0xFA, Continue 0xFB, Stop 0xFC: not the clock 0xF8.
                if let (Some(notify), Some(0xFA..=0xFC)) = (&notifier, message.first()) {
                    notify();
                }
            },
            (),
        ) {
            Ok(connection) => connection,
            Err(err) => {
                let message = err.to_string();
                self.midi_in = Some(err.into_inner());
                return Err(Error::ConnectionFailed(message));
            }
        };
        self.connection = Some(connection);
        Ok(())
    }

    /// Close the connection. The transport is no longer known: it does not
    /// run, and no event is queued for it.
    pub fn disconnect(&mut self) -> Result<()> {
        if let Some(connection) = self.connection.take() {
            let (midi_in, _) = connection.close();
            self.midi_in = Some(midi_in);
            self.transport().detach();
        }
        Ok(())
    }

    /// Whether a port is connected.
    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    /// Whether the transport runs (from Start or Continue until Stop).
    pub fn running(&self) -> bool {
        self.transport().running()
    }

    /// The BPM the clock pulses estimate.
    pub fn bpm(&self) -> f32 {
        self.transport().bpm()
    }

    /// Whether a pulse has come since the last Start, Continue or Stop (the
    /// position is known from such a pulse on).
    pub fn has_pulse(&self) -> bool {
        self.transport().has_pulse()
    }

    /// The position in quarter notes at app-clock time `now`, counted from
    /// the Start; `None` before a Start or Continue.
    pub fn quarters_at(&self, now: f64) -> Option<f64> {
        self.transport().quarters_at(now)
    }

    /// The transport messages received since the last call, in order.
    pub fn drain_transport(&self) -> Vec<Transport> {
        self.transport().drain_events()
    }
}

impl Drop for MidiSyncInput {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}
