//! Bounded single-producer/single-consumer input queues for device IRQ paths.
//!
//! Each queue has one producer (its device IRQ handler) and one consumer on the
//! bootstrap CPU. Producers never wait or allocate; full queues drop the newest
//! byte and increment a saturating overflow counter.

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

pub const INPUT_QUEUE_CAPACITY: usize = 256;

pub static UART_INPUT: ByteRing<INPUT_QUEUE_CAPACITY> = ByteRing::new();
pub static KEYBOARD_INPUT: ByteRing<INPUT_QUEUE_CAPACITY> = ByteRing::new();
pub static INPUT_EVENT_PENDING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// A fixed-capacity SPSC queue. Its producer and consumer must remain unique.
pub struct ByteRing<const CAPACITY: usize> {
    bytes: [AtomicU8; CAPACITY],
    head: AtomicUsize,
    tail: AtomicUsize,
    // Physical slot positions wrap at CAPACITY, independently of counter wrap.
    head_index: AtomicUsize,
    tail_index: AtomicUsize,
    overflows: AtomicUsize,
}

impl<const CAPACITY: usize> ByteRing<CAPACITY> {
    pub const fn new() -> Self {
        Self {
            bytes: [const { AtomicU8::new(0) }; CAPACITY],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            head_index: AtomicUsize::new(0),
            tail_index: AtomicUsize::new(0),
            overflows: AtomicUsize::new(0),
        }
    }

    /// Push without waiting. Returns false when the queue is full.
    pub fn try_push(&self, byte: u8) -> bool {
        if CAPACITY == 0 {
            self.increment_overflows();
            return false;
        }
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= CAPACITY {
            self.increment_overflows();
            return false;
        }
        let index = self.head_index.load(Ordering::Relaxed);
        self.bytes[index].store(byte, Ordering::Relaxed);
        self.head_index
            .store(self.next_index(index), Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// Pop one byte if available; this never waits.
    pub fn try_pop(&self) -> Option<u8> {
        if CAPACITY == 0 {
            return None;
        }
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return None;
        }
        let index = self.tail_index.load(Ordering::Relaxed);
        let byte = self.bytes[index].load(Ordering::Relaxed);
        self.tail_index
            .store(self.next_index(index), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Some(byte)
    }

    /// Remove the first queued occurrence of `wanted`, preserving the
    /// order of every other byte, and report whether one was present.
    /// Used by the terminal `^C` poll: the byte is consumed as a signal
    /// request without stealing the child's other queued input.
    ///
    /// Precondition: the caller is the sole consumer and the producer
    /// cannot interleave (in the kernel this runs from IF-clear syscall
    /// dispatch, the same quiescence the fd0 read path relies on). The
    /// pop/repush is not safe against a concurrently pushing producer.
    pub fn take_first_matching(&self, wanted: u8) -> bool {
        let mut held = [0u8; CAPACITY];
        let mut held_len = 0usize;
        let mut found = false;
        while let Some(byte) = self.try_pop() {
            if !found && byte == wanted {
                found = true;
                continue;
            }
            held[held_len] = byte;
            held_len += 1;
        }
        for byte in &held[..held_len] {
            debug_assert!(self.try_push(*byte));
        }
        found
    }

    pub fn overflow_count(&self) -> usize {
        self.overflows.load(Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }

    fn next_index(&self, index: usize) -> usize {
        if index == CAPACITY - 1 {
            0
        } else {
            index + 1
        }
    }

    fn increment_overflows(&self) {
        let _ = self
            .overflows
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                Some(count.saturating_add(1))
            });
    }
}

impl<const CAPACITY: usize> Default for ByteRing<CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::ByteRing;
    use core::assert_eq;
    use core::sync::atomic::Ordering;

    #[test]
    fn bounded_queue_preserves_order_and_reports_overflow() {
        let queue = ByteRing::<3>::new();
        assert!(queue.is_empty());
        assert!(queue.try_push(b'a'));
        assert!(queue.try_push(b'b'));
        assert!(queue.try_push(b'c'));
        assert!(!queue.try_push(b'd'));
        assert_eq!(queue.overflow_count(), 1);
        assert_eq!(queue.try_pop(), Some(b'a'));
        assert!(queue.try_push(b'd'));
        assert_eq!(queue.try_pop(), Some(b'b'));
        assert_eq!(queue.try_pop(), Some(b'c'));
        assert_eq!(queue.try_pop(), Some(b'd'));
        assert_eq!(queue.try_pop(), None);
        assert!(queue.is_empty());
    }

    #[test]
    fn non_power_of_two_capacity_survives_counter_wraparound() {
        let queue = ByteRing::<3>::new();
        queue.head.store(usize::MAX, Ordering::Relaxed);
        queue.tail.store(usize::MAX, Ordering::Relaxed);

        assert!(queue.try_push(b'a'));
        assert!(queue.try_push(b'b'));
        assert!(queue.try_push(b'c'));
        assert_eq!(queue.try_pop(), Some(b'a'));
        assert!(queue.try_push(b'd'));
        assert_eq!(queue.try_pop(), Some(b'b'));
        assert_eq!(queue.try_pop(), Some(b'c'));
        assert_eq!(queue.try_pop(), Some(b'd'));
        assert_eq!(queue.try_pop(), None);
    }

    #[test]
    fn take_first_matching_removes_only_the_first_occurrence_in_order() {
        let queue = ByteRing::<8>::new();
        assert!(!queue.take_first_matching(3));
        for byte in [b'a', 3, b'b', 3, b'c'] {
            assert!(queue.try_push(byte));
        }
        assert!(queue.take_first_matching(3));
        assert_eq!(queue.try_pop(), Some(b'a'));
        assert_eq!(queue.try_pop(), Some(b'b'));
        assert_eq!(queue.try_pop(), Some(3));
        assert_eq!(queue.try_pop(), Some(b'c'));
        assert_eq!(queue.try_pop(), None);
        // Missing byte: queue untouched.
        assert!(queue.try_push(b'x'));
        assert!(!queue.take_first_matching(3));
        assert_eq!(queue.try_pop(), Some(b'x'));
    }

    #[test]
    fn zero_capacity_queue_fails_without_dividing_or_waiting() {
        let queue = ByteRing::<0>::new();
        assert!(!queue.try_push(1));
        assert_eq!(queue.try_pop(), None);
        assert_eq!(queue.overflow_count(), 1);
    }
}
