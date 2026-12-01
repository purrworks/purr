//! The output one process produced, kept in the order the pumps took it.
//!
//! A **bounded** log, because a command can print without limit and a host that kept all of it would
//! be a host whose memory is decided by whatever it runs. The room is fixed when the session starts and
//! the oldest chunk is dropped to make space, which is the scrollback model rather than the terminal's:
//! a tty frees space as it is read, and a cursor log cannot, because a caller may replay from an older
//! position. What that costs is named on the page it affects — [`SessionOutput::dropped_before`] — and
//! only for a caller whose cursor is actually behind, so a reader that keeps up never sees a gap it does
//! not have.

use std::collections::VecDeque;

use crate::sandbox::{OutputChunk, SessionOutput, SessionStream};

/// How much one session keeps when the caller declares no cap.
///
/// A number rather than "unlimited": the default is the value most callers will live with, and an
/// unlimited default is the hole this exists to close. One MiB is roughly a hundred chunks of the
/// largest size a pump makes, which is enough for the build log in front of the person reading it.
pub(super) const DEFAULT_CAP: u64 = 1024 * 1024;

/// What the two pumps have taken off the pipes, up to the cap.
pub(super) struct Log {
    /// The chunks still held, oldest first.
    chunks: VecDeque<OutputChunk>,
    /// The sequence number of the first chunk held.
    ///
    /// The sequence of a chunk is no longer its index, because the front is dropped: a page finds its
    /// start by offsetting the cursor against this.
    first_seq: u64,
    /// What the held chunks weigh, so dropping to make room does not have to add them up.
    bytes: usize,
    /// How many bytes may be held.
    cap: u64,
    /// Streams still writing; zero means the output has finished.
    open: usize,
}

impl Log {
    /// One log for one process, with both output streams still writing.
    pub(super) fn new(cap: u64) -> Self {
        Self {
            chunks: VecDeque::new(),
            first_seq: 0,
            bytes: 0,
            cap,
            open: 2,
        }
    }

    /// Take one chunk of output, dropping the oldest while the cap is exceeded.
    pub(super) fn push(&mut self, stream: SessionStream, bytes: Vec<u8>) {
        let seq = self.first_seq + self.chunks.len() as u64;
        self.bytes = self.bytes.saturating_add(bytes.len());
        self.chunks.push_back(OutputChunk { seq, stream, bytes });
        // The newest chunk is kept even when it alone is over the cap: a page has to carry something,
        // and a chunk that arrived is a fact a caller may already be reading.
        while self.bytes > self.cap as usize && self.chunks.len() > 1 {
            let Some(dropped) = self.chunks.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(dropped.bytes.len());
            self.first_seq = dropped.seq + 1;
        }
    }

    /// Say that one stream has ended.
    pub(super) fn end_stream(&mut self) {
        self.open = self.open.saturating_sub(1);
    }

    /// How many streams are still writing.
    pub(super) fn open_streams(&self) -> usize {
        self.open
    }

    /// One page of what the pumps have taken so far.
    ///
    /// `eof` is the pipes' answer: both have closed. Whether the *process* has ended is the reader's
    /// question, because a child exits before its pumps have drained what is already in the pipe.
    pub(super) fn page(&self, after_seq: u64, max_bytes: usize, abandoned: bool) -> SessionOutput {
        // A cursor behind what is held is answered from the first chunk still here, and the page says
        // what was lost to get there. A cursor that is not behind gets no gap, so a reader keeping up is
        // never told about output it did not miss.
        let dropped_before = (after_seq < self.first_seq).then_some(self.first_seq);
        let start = after_seq.max(self.first_seq);
        let offset = usize::try_from(start - self.first_seq).unwrap_or(usize::MAX);
        let mut chunks: Vec<OutputChunk> = Vec::new();
        let mut taken = 0;
        for chunk in self.chunks.iter().skip(offset) {
            // One chunk always fits, however large it is: a page that carried nothing would read as a
            // session with nothing to say while it is saying something.
            if !chunks.is_empty() && taken + chunk.bytes.len() > max_bytes {
                break;
            }
            taken += chunk.bytes.len();
            chunks.push(chunk.clone());
        }
        let next_seq = chunks.last().map_or(start, |chunk| chunk.seq + 1);
        let drained = offset.saturating_add(chunks.len()) >= self.chunks.len();
        SessionOutput {
            next_seq,
            // An abandoned tail ends the output as far as a caller is concerned: the pipes are still
            // open, and nothing that arrives on them will be kept.
            eof: drained && (self.open == 0 || abandoned),
            tail_lost: abandoned.then_some(after_seq),
            chunks,
            dropped_before,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The size a pump reads with, restated here so a test that depends on it fails when it changes.
    const CHUNK_TEST: usize = 8 * 1024;

    fn filled(cap: u64, chunks: usize) -> Log {
        let mut log = Log::new(cap);
        for _ in 0..chunks {
            log.push(SessionStream::Stdout, vec![b'x'; 10]);
        }
        log
    }

    #[test]
    fn a_log_told_to_keep_eight_bytes_keeps_the_newest_chunk_that_fits() {
        // The cap is a room, not a promise to keep the first thing that filled it: what a caller reading
        // a long-running command wants is the recent output, not the beginning.
        let log = filled(25, 5);
        let page = log.page(0, usize::MAX, false);
        assert_eq!(page.dropped_before, Some(3), "{page:?}");
        let kept: Vec<u64> = page.chunks.iter().map(|chunk| chunk.seq).collect();
        assert_eq!(kept, vec![3, 4], "the three oldest are gone: {page:?}");
    }

    #[test]
    fn a_reader_that_keeps_up_is_never_told_about_a_gap() {
        // `dropped_before` answers "is my cursor behind", not "did this log ever drop anything", because
        // a reader told about a gap it does not have would go looking for output that never left.
        let mut log = filled(25, 5);
        let page = log.page(3, usize::MAX, false);
        assert_eq!(page.dropped_before, None, "{page:?}");
        assert_eq!(page.chunks.len(), 2);

        log.push(SessionStream::Stdout, vec![b'y'; 10]);
        // One more chunk pushed the oldest out, so a cursor that was current when it was read is now
        // behind, and a later one is not.
        let behind = log.page(3, usize::MAX, false);
        assert_eq!(behind.dropped_before, Some(4), "{behind:?}");
        assert_eq!(behind.chunks.first().map(|chunk| chunk.seq), Some(4));
        let current = log.page(5, usize::MAX, false);
        assert_eq!(current.dropped_before, None, "{current:?}");
    }

    #[test]
    fn a_cap_of_zero_still_hands_over_what_arrives() {
        // The newest chunk is kept even when it alone exceeds the cap: a page has to carry something,
        // and output that arrived is a fact. Everything before it is gone.
        let log = filled(0, 3);
        let page = log.page(0, usize::MAX, false);
        assert_eq!(page.dropped_before, Some(2), "{page:?}");
        assert_eq!(page.chunks.len(), 1, "{page:?}");
        assert_eq!(page.chunks[0].seq, 2);
    }

    #[test]
    fn a_cap_that_is_a_whole_number_of_chunks_holds_exactly_that_many() {
        // The boundary the arithmetic has to get right at both ends: a cap of exactly two 8 KiB chunks
        // keeps two, and the third arrival is what pushes the first out. An off-by-one here either
        // exceeds the cap by a chunk or drops one it could have kept.
        let chunk = vec![b'x'; CHUNK_TEST];
        let mut log = Log::new(2 * CHUNK_TEST as u64);

        log.push(SessionStream::Stdout, chunk.clone());
        log.push(SessionStream::Stdout, chunk.clone());
        assert_eq!(
            log.page(0, usize::MAX, false).dropped_before,
            None,
            "both fit"
        );

        log.push(SessionStream::Stdout, chunk.clone());
        let page = log.page(0, usize::MAX, false);
        assert_eq!(page.dropped_before, Some(1), "{page:?}");
        assert_eq!(
            page.chunks.len(),
            2,
            "a cap of two chunks keeps two: {page:?}"
        );
        assert_eq!(
            page.chunks
                .iter()
                .map(|chunk| chunk.bytes.len())
                .sum::<usize>(),
            2 * CHUNK_TEST
        );
    }

    #[test]
    fn a_chunk_larger_than_the_cap_is_the_one_thing_a_page_still_carries() {
        // A pump reads up to 8 KiB, and a confine may declare a smaller cap than that. The chunk that
        // arrived is a fact, so it is kept — and everything before it is not, which is what makes the
        // overshoot one chunk rather than a bound that was never applied.
        let mut log = Log::new(1024);
        for _ in 0..5 {
            log.push(SessionStream::Stdout, vec![b'x'; CHUNK_TEST]);
        }
        let page = log.page(0, usize::MAX, false);
        assert_eq!(page.dropped_before, Some(4), "{page:?}");
        assert_eq!(page.chunks.len(), 1, "{page:?}");
        assert_eq!(page.chunks[0].bytes.len(), CHUNK_TEST);
    }

    #[test]
    fn a_reader_that_keeps_up_is_unaffected_by_one_that_falls_behind() {
        // Two cursors on one log, which is what two handles on one session are. Dropping the front for
        // the reader that fell behind must not take anything from the reader that did not.
        let mut log = Log::new(3 * 10);
        for _ in 0..3 {
            log.push(SessionStream::Stdout, vec![b'x'; 10]);
        }
        let current = log.page(0, usize::MAX, false);
        assert_eq!(current.chunks.len(), 3);

        for _ in 0..3 {
            log.push(SessionStream::Stdout, vec![b'y'; 10]);
        }

        // The reader that stayed at the front lost the first three chunks; the one that moved on has
        // the three it had plus the three that arrived, in order and with no gap.
        let behind = log.page(0, usize::MAX, false);
        assert_eq!(behind.dropped_before, Some(3), "{behind:?}");
        let current = log.page(3, usize::MAX, false);
        assert_eq!(current.dropped_before, None, "{current:?}");
        let seqs: Vec<u64> = current.chunks.iter().map(|chunk| chunk.seq).collect();
        assert_eq!(seqs, vec![3, 4, 5], "{current:?}");
    }

    #[test]
    fn a_cursor_past_the_end_reads_nothing_and_reports_no_gap() {
        let log = filled(1024, 2);
        let page = log.page(9, usize::MAX, false);
        assert!(page.chunks.is_empty(), "{page:?}");
        assert_eq!(page.next_seq, 9);
        assert_eq!(page.dropped_before, None);
        assert!(
            !page.eof,
            "both streams are still open, so this is not the end"
        );
    }
}
