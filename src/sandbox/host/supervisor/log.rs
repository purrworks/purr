//! The output one process produced, kept in the order the pumps took it.

use crate::sandbox::{OutputChunk, SessionOutput, SessionStream};

/// What the two pumps have taken off the pipes so far.
pub(super) struct Log {
    /// Every chunk, in the order it was read.
    ///
    /// Nothing is dropped, so a chunk's sequence number is its index and a page is a slice rather than
    /// a search. A host built on this supervisor never reports a gap, because it never discards
    /// output.
    chunks: Vec<OutputChunk>,
    /// Streams still writing; zero means the output has finished.
    open: usize,
}

impl Log {
    /// One log, with both output streams still writing.
    pub(super) fn new() -> Self {
        Self {
            chunks: Vec::new(),
            open: 2,
        }
    }

    /// Take one chunk of output, at the next sequence number.
    pub(super) fn push(&mut self, stream: SessionStream, bytes: Vec<u8>) {
        let seq = self.chunks.len() as u64;
        self.chunks.push(OutputChunk { seq, stream, bytes });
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
        let start = usize::try_from(after_seq).unwrap_or(usize::MAX);
        let mut chunks: Vec<OutputChunk> = Vec::new();
        let mut taken = 0;
        for chunk in self.chunks.get(start..).unwrap_or_default() {
            // One chunk always fits, however large it is: a page that carried nothing would read as a
            // session with nothing to say while it is saying something.
            if !chunks.is_empty() && taken + chunk.bytes.len() > max_bytes {
                break;
            }
            taken += chunk.bytes.len();
            chunks.push(chunk.clone());
        }
        let next_seq = chunks.last().map_or(after_seq, |chunk| chunk.seq + 1);
        let drained = start.saturating_add(chunks.len()) >= self.chunks.len();
        SessionOutput {
            next_seq,
            // An abandoned tail ends the output as far as a caller is concerned: the pipes are still
            // open, and nothing that arrives on them will be kept.
            eof: drained && (self.open == 0 || abandoned),
            tail_lost: abandoned.then_some(after_seq),
            chunks,
            dropped_before: None,
        }
    }
}
