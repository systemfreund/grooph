//! MIDI abstraction with platform-specific backends.
//!
//! This crate provides a unified interface for MIDI input and output across native
//! (using midir) and web (using Web MIDI API) platforms.

mod error;
mod input;
#[cfg(not(feature = "device"))]
mod no_device;
mod output;
mod source;
mod sync;
mod transport;

pub use error::{Error, Result};

/// The error of the MIDI output (the same type as [`Error`]).
pub type MidiError = Error;
pub use input::{ClockSync, ClockSyncConfig, MidiClockState, MidiInput, MidiInputEvent};
pub use output::{MidiOutPort, MidiOutput, TimedMidiSink};
pub use source::MidiMessageSource;
pub use sync::MidiSyncInput;
pub use transport::{PULSES_PER_QUARTER, Transport};

/// MIDI note number type (0-127)
pub type MidiNote = u8;

/// MIDI velocity type (0-127)
pub type MidiVelocity = u8;
