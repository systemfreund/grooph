//! The queue of timed messages of the native sender thread, with the notes
//! that have actually gone out. Pure: the thread supplies the clock and the
//! wire, so this is tested with explicit times and a recording closure.
//!
//! Notes are tracked when a message is *sent*, not when it is queued: a
//! note-off that is queued and then cancelled never sounded its note-off,
//! so its note still needs one, and a note-on that is cancelled never
//! sounded at all.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::schedule::{Message, Notes};

/// A message waiting for its time. Ordered by time, then by the order it was
/// pushed, so messages at the same time keep their order.
struct Due {
    /// Seconds as bits: non-negative finite floats order like their bits.
    at: u64,
    seq: u64,
    /// The channel of a channel message, so [`Queue::cancel_channel`] finds it.
    channel: Option<u8>,
    bytes: Vec<u8>,
}

impl PartialEq for Due {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}

impl Eq for Due {}

impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Due {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.at, self.seq).cmp(&(other.at, other.seq))
    }
}

/// Timed messages in the order they are due.
#[derive(Default)]
pub(crate) struct Queue {
    heap: BinaryHeap<Reverse<Due>>,
    next_seq: u64,
}

impl Queue {
    /// Queues `bytes` to go out at `at` seconds. A time that is not finite
    /// or is before 0 goes out with the next release.
    pub(crate) fn push(&mut self, at: f64, bytes: &[u8]) {
        let at = if at.is_finite() && at > 0.0 { at } else { 0.0 };
        let channel = match bytes.first() {
            Some(&status) if (0x80..0xF0).contains(&status) => Some(status & 0x0F),
            _ => None,
        };
        self.next_seq += 1;
        self.heap.push(Reverse(Due {
            at: at.to_bits(),
            seq: self.next_seq,
            channel,
            bytes: bytes.to_vec(),
        }));
    }

    /// Hands every message due at `now` (or earlier) to `send`, in order.
    pub(crate) fn release(&mut self, now: f64, mut send: impl FnMut(&[u8])) {
        while let Some(Reverse(due)) = self.heap.peek() {
            if f64::from_bits(due.at) > now {
                break;
            }
            if let Some(Reverse(due)) = self.heap.pop() {
                send(&due.bytes);
            }
        }
    }

    /// When the next queued message is due, if any.
    pub(crate) fn next_due(&self) -> Option<f64> {
        self.heap.peek().map(|Reverse(due)| f64::from_bits(due.at))
    }

    /// Drops the messages still queued on `channel`.
    pub(crate) fn cancel_channel(&mut self, channel: u8) {
        self.heap.retain(|Reverse(due)| due.channel != Some(channel));
    }

    /// Drops every queued message.
    pub(crate) fn clear(&mut self) {
        self.heap.clear();
    }
}

/// The queue and what has gone out of it: the notes held on the wire.
#[derive(Default)]
pub(crate) struct Scheduler {
    queue: Queue,
    notes: Notes,
}

impl Scheduler {
    pub(crate) fn push(&mut self, at: f64, bytes: &[u8]) {
        self.queue.push(at, bytes);
    }

    /// Sends what is due at `now` through `send`, noting each as sent.
    pub(crate) fn release(&mut self, now: f64, mut send: impl FnMut(&[u8])) {
        let notes = &mut self.notes;
        self.queue.release(now, |bytes| {
            notes.observe(bytes);
            send(bytes);
        });
    }

    /// Drops the queued messages of `channel`, and returns what turns off the
    /// notes that went out on it (the caller sends those now).
    pub(crate) fn all_notes_off(&mut self, channel: u8) -> Vec<Message> {
        self.queue.cancel_channel(channel);
        self.notes.all_notes_off(channel)
    }

    /// Returns what turns off every channel used, and forgets them: for
    /// leaving the port.
    pub(crate) fn release_all(&mut self) -> Vec<Message> {
        self.notes.disconnect()
    }

    pub(crate) fn next_due(&self) -> Option<f64> {
        self.queue.next_due()
    }

    pub(crate) fn clear_queue(&mut self) {
        self.queue.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a release sent, in order.
    fn sent_by(scheduler: &mut Scheduler, now: f64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        scheduler.release(now, |bytes| out.push(bytes.to_vec()));
        out
    }

    #[test]
    fn queue_releases_due_messages_in_time_order_and_in_push_order_at_equal_times() {
        let mut queue = Queue::default();
        queue.push(2.0, &[0x90, 1, 1]);
        queue.push(1.0, &[0x90, 2, 1]);
        queue.push(1.0, &[0x90, 3, 1]);
        queue.push(3.0, &[0x90, 4, 1]);
        let mut sent = Vec::new();
        let release = |queue: &mut Queue, now: f64, sent: &mut Vec<Vec<u8>>| {
            queue.release(now, |bytes| sent.push(bytes.to_vec()));
        };

        release(&mut queue, 0.5, &mut sent);
        assert!(sent.is_empty(), "nothing is due before 1.0");
        assert_eq!(queue.next_due(), Some(1.0));

        release(&mut queue, 1.0, &mut sent);
        assert_eq!(sent, [vec![0x90, 2, 1], vec![0x90, 3, 1]]);

        release(&mut queue, 2.5, &mut sent);
        assert_eq!(sent.last(), Some(&vec![0x90, 1, 1]));
        assert_eq!(queue.next_due(), Some(3.0));

        release(&mut queue, 10.0, &mut sent);
        assert_eq!(sent.len(), 4);
        assert_eq!(queue.next_due(), None);
    }

    #[test]
    fn a_time_in_the_past_or_not_finite_is_sent_at_the_next_release() {
        let mut scheduler = Scheduler::default();
        scheduler.push(-5.0, &[0x90, 1, 1]);
        scheduler.push(f64::NAN, &[0x90, 2, 1]);
        assert_eq!(sent_by(&mut scheduler, 0.0).len(), 2);
    }

    #[test]
    fn cancel_channel_drops_only_that_channels_queued_messages() {
        let mut scheduler = Scheduler::default();
        scheduler.push(5.0, &[0x90, 1, 1]);
        scheduler.push(5.0, &[0x91, 2, 1]);
        scheduler.push(5.0, &[0xF8]);
        scheduler.all_notes_off(0);
        assert_eq!(sent_by(&mut scheduler, 10.0), [vec![0x91, 2, 1], vec![0xF8]]);
    }

    #[test]
    fn a_cancelled_note_off_still_turns_its_note_off() {
        // The note sounded at 0.2; its note-off was queued for 0.7 and the
        // all-notes-off at 0.6 cancels that note-off. The note still needs one.
        let mut scheduler = Scheduler::default();
        scheduler.push(0.2, &[0x90, 60, 100]);
        assert_eq!(sent_by(&mut scheduler, 0.2), [vec![0x90, 60, 100]]);
        scheduler.push(0.7, &[0x80, 60, 0]);
        assert_eq!(scheduler.all_notes_off(0), [[0x80, 60, 0], [0xB0, 123, 0]]);
        assert!(sent_by(&mut scheduler, 1.0).is_empty(), "the cancelled note-off is gone");
    }

    #[test]
    fn a_cancelled_note_on_never_sounded_so_it_gets_no_note_off() {
        let mut scheduler = Scheduler::default();
        scheduler.push(1.0, &[0x90, 67, 100]);
        assert_eq!(scheduler.all_notes_off(0), [[0xB0, 123, 0]]);
        assert!(sent_by(&mut scheduler, 2.0).is_empty());
    }

    #[test]
    fn release_all_turns_off_the_sent_notes_and_the_used_channels() {
        let mut scheduler = Scheduler::default();
        scheduler.push(0.0, &[0x92, 48, 100]);
        scheduler.push(0.0, &[0x95, 72, 100]);
        sent_by(&mut scheduler, 0.0);
        assert_eq!(
            scheduler.release_all(),
            [[0x82, 48, 0], [0xB2, 123, 0], [0x85, 72, 0], [0xB5, 123, 0]]
        );
    }
}
