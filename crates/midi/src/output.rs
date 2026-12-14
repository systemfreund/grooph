/// A MIDI output that takes messages with the time to send them. Times are
/// on the app clock, `grooph_clock::now_seconds()`; an implementation may hold
/// a message until its time.
pub trait TimedMidiSink: Send {
    fn send_at(&mut self, at_seconds: f64, bytes: &[u8]); // at_seconds on grooph_clock::now_seconds() timeline
    fn all_notes_off(&mut self, channel: u8);
}
