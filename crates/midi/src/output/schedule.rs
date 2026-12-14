//! The pure part of MIDI output: what a channel message is and which notes
//! are held. No device, no clock and no thread here.

pub(crate) const NOTE_OFF: u8 = 0x80;
pub(crate) const NOTE_ON: u8 = 0x90;
pub(crate) const CONTROL_CHANGE: u8 = 0xB0;
/// Controller 123: all notes off.
pub(crate) const ALL_NOTES_OFF: u8 = 123;

/// A short channel message (three bytes; the ones sent here are all three).
pub(crate) type Message = [u8; 3];

/// Note-off of `note` on `channel` (0..=15), velocity 0.
pub(crate) fn note_off(channel: u8, note: u8) -> Message {
    [NOTE_OFF | channel, note, 0]
}

/// Controller 123 on `channel`: every note off, the receiver's way.
pub(crate) fn all_notes_off_cc(channel: u8) -> Message {
    [CONTROL_CHANGE | channel, ALL_NOTES_OFF, 0]
}

/// The notes held on each channel, as the messages sent so far left them,
/// and the channels that were used at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Notes {
    /// Bit `n` of `held[channel]` is note `n`.
    held: [u128; 16],
    /// Bit `channel` is set once a channel message went to that channel.
    used: u16,
}

impl Notes {
    /// Records a message sent: note-ons hold their note, note-offs (and
    /// note-ons of velocity 0) release it, controller 123 releases all.
    pub(crate) fn observe(&mut self, bytes: &[u8]) {
        let Some(&status) = bytes.first() else { return };
        if !(0x80..0xF0).contains(&status) {
            return;
        }
        let channel = usize::from(status & 0x0F);
        let kind = status & 0xF0;
        self.used |= 1 << channel;
        match (kind, bytes.get(1), bytes.get(2)) {
            (NOTE_ON, Some(&note), Some(&velocity)) if velocity > 0 => {
                self.held[channel] |= 1 << (note & 0x7F);
            }
            (NOTE_OFF | NOTE_ON, Some(&note), _) => {
                self.held[channel] &= !(1 << (note & 0x7F));
            }
            (CONTROL_CHANGE, Some(&ALL_NOTES_OFF), _) => self.held[channel] = 0,
            _ => {}
        }
    }

    /// The messages that turn off `channel`: a note-off for each held note
    /// (lowest first), then controller 123. Forgets the channel's notes.
    pub(crate) fn all_notes_off(&mut self, channel: u8) -> Vec<Message> {
        let channel = channel & 0x0F;
        let held = std::mem::take(&mut self.held[usize::from(channel)]);
        let mut messages: Vec<Message> = (0..128u8)
            .filter(|&note| held & (1 << note) != 0)
            .map(|note| note_off(channel, note))
            .collect();
        messages.push(all_notes_off_cc(channel));
        messages
    }

    /// The messages for leaving: [`Notes::all_notes_off`] on every channel
    /// that was used, then forgets the channels.
    pub(crate) fn disconnect(&mut self) -> Vec<Message> {
        let mut messages = Vec::new();
        for channel in 0..16u8 {
            if self.used & (1 << channel) != 0 {
                messages.extend(self.all_notes_off(channel));
            }
        }
        self.used = 0;
        messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_off_and_controller_123_bytes() {
        assert_eq!(note_off(3, 60), [0x83, 60, 0]);
        assert_eq!(all_notes_off_cc(3), [0xB3, 123, 0]);
        // A channel above 15 wraps into the status nibble, never past it.
        assert_eq!(note_off(0x0F, 127), [0x8F, 127, 0]);
    }

    #[test]
    fn all_notes_off_sends_offs_for_the_held_notes_then_controller_123() {
        let mut notes = Notes::default();
        notes.observe(&[0x90, 64, 90]);
        notes.observe(&[0x90, 60, 90]);
        notes.observe(&[0x91, 70, 90]);
        assert_eq!(
            notes.all_notes_off(0),
            [[0x80, 60, 0], [0x80, 64, 0], [0xB0, 123, 0]],
            "lowest note first, then CC123, channel 0 only"
        );
        // Channel 1's note is still held, and channel 0 has forgotten its notes.
        assert_eq!(notes.all_notes_off(1), [[0x81, 70, 0], [0xB1, 123, 0]]);
        assert_eq!(notes.all_notes_off(0), [[0xB0, 123, 0]]);
    }

    #[test]
    fn a_note_on_of_velocity_zero_is_a_note_off() {
        let mut notes = Notes::default();
        notes.observe(&[0x90, 60, 100]);
        notes.observe(&[0x90, 60, 0]);
        assert_eq!(notes.all_notes_off(0), [[0xB0, 123, 0]]);
    }

    #[test]
    fn a_note_off_and_the_senders_own_controller_123_release_notes() {
        let mut notes = Notes::default();
        notes.observe(&[0x90, 60, 100]);
        notes.observe(&[0x80, 60, 0]);
        notes.observe(&[0x90, 62, 100]);
        notes.observe(&[0xB0, 123, 0]);
        assert_eq!(notes.all_notes_off(0), [[0xB0, 123, 0]]);
    }

    #[test]
    fn disconnect_sends_offs_on_every_used_channel_then_forgets_them() {
        let mut notes = Notes::default();
        notes.observe(&[0x92, 48, 100]);
        notes.observe(&[0x95, 72, 100]);
        assert_eq!(
            notes.disconnect(),
            [[0x82, 48, 0], [0xB2, 123, 0], [0x85, 72, 0], [0xB5, 123, 0]]
        );
        assert!(notes.disconnect().is_empty(), "nothing left after leaving");
    }

    #[test]
    fn running_status_and_system_messages_are_not_channel_messages() {
        let mut notes = Notes::default();
        notes.observe(&[0xF8]); // MIDI clock
        notes.observe(&[60, 100]); // data without a status byte
        assert!(notes.disconnect().is_empty());
    }
}
