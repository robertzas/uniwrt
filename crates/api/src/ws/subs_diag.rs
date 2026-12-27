//! The `diag:<id>` topic of a connection (D-141): one diagnostics run, its lines kept by the
//! controller as a snapshot, then the lines it adds and how it ends. The topic watches the run
//! (an unwatched run is stopped after a minute).

use std::collections::VecDeque;

use uniwrt_engine::{DiagUpdate, Watch, produced_by};
use uniwrt_model::diag::{DiagEnd, DiagLine, DiagRun, RunState};

use super::message::ServerMessage;

/// The most lines a `diag` topic keeps between flushes; older ones are dropped.
const MAX_LINES: usize = 2_000;

pub(super) struct DiagPending {
    id: u32,
    /// The index of the next line the client lacks (every line produced before it was sent or
    /// dropped).
    next: u64,
    lines: VecDeque<DiagLine>,
    /// The lines the engine dropped from the run's start (`DiagRun::dropped`).
    engine_dropped: u32,
    /// The lines this topic dropped from its pending buffer before they could be sent.
    pending_dropped: u32,
    end: Option<DiagEnd>,
    /// Whether the client knows how it ended.
    ended: bool,
    dirty: bool,
    _watch: Option<Watch>,
}

impl DiagPending {
    /// The topic's state after its snapshot `run`.
    pub(super) fn new(run: &DiagRun, watch: Watch) -> Self {
        Self {
            id: run.id,
            next: produced_by(run),
            lines: VecDeque::new(),
            engine_dropped: run.dropped,
            pending_dropped: 0,
            end: None,
            ended: run.state != RunState::Running,
            dirty: false,
            _watch: Some(watch),
        }
    }

    /// Notes what `update` adds, if it is about this run and the client lacks it.
    pub(super) fn apply(&mut self, update: &DiagUpdate) {
        if update.id != self.id {
            return;
        }
        // A gap happens when the engine dropped lines before this one: the update's indices
        // start later than our next expected line.
        if update.first > self.next {
            self.next = update.first;
        }
        let skip = self.next.saturating_sub(update.first);
        let fresh = update
            .lines
            .iter()
            .skip(usize::try_from(skip).unwrap_or(usize::MAX));
        for line in fresh {
            if self.lines.len() == MAX_LINES {
                self.lines.pop_front();
                self.pending_dropped = self.pending_dropped.saturating_add(1);
            }
            self.lines.push_back(line.clone());
            self.next += 1;
            self.dirty = true;
        }
        if update.dropped != self.engine_dropped {
            self.engine_dropped = update.dropped;
            self.dirty = true;
        }
        if let Some(end) = &update.end
            && !self.ended
        {
            self.end = Some(end.clone());
            self.ended = true;
            self.dirty = true;
        }
    }

    pub(super) fn flush(&mut self, topic: &str) -> Option<ServerMessage> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        Some(ServerMessage::DiagDelta {
            topic: topic.to_owned(),
            lines: self.lines.drain(..).collect(),
            dropped: self.engine_dropped.saturating_add(self.pending_dropped),
            end: self.end.take(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use uniwrt_core::Timestamp;
    use uniwrt_engine::DiagUpdate;
    use uniwrt_model::diag::DiagLine;

    use super::{DiagPending, MAX_LINES};
    use crate::ws::message::ServerMessage;

    fn line(text: &str) -> DiagLine {
        DiagLine {
            at: Timestamp::UNIX_EPOCH,
            err: false,
            text: text.to_owned(),
        }
    }

    fn pending(next: u64) -> DiagPending {
        DiagPending {
            id: 7,
            next,
            lines: VecDeque::new(),
            engine_dropped: 0,
            pending_dropped: 0,
            end: None,
            ended: false,
            dirty: false,
            _watch: None,
        }
    }

    #[test]
    fn overflow_of_the_pending_buffer_is_reported_as_dropped() {
        let mut pending = pending(0);
        let lines: Vec<_> = (0..MAX_LINES + 5)
            .map(|i| line(&format!("line {i}")))
            .collect();
        pending.apply(&DiagUpdate {
            id: 7,
            first: 0,
            lines,
            dropped: 0,
            end: None,
        });
        let Some(ServerMessage::DiagDelta {
            lines,
            dropped,
            end,
            ..
        }) = pending.flush("diag:7")
        else {
            panic!("expected a delta");
        };
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(lines[0].text, "line 5");
        assert_eq!(dropped, 5);
        assert_eq!(end, None);
        assert_eq!(pending.next, (MAX_LINES + 5) as u64);
    }

    #[test]
    fn a_gap_advances_next_to_the_update_s_end() {
        let mut pending = pending(3);
        let lines = vec![line("a"), line("b"), line("c")];
        pending.apply(&DiagUpdate {
            id: 7,
            first: 10,
            lines,
            dropped: 10,
            end: None,
        });
        let Some(ServerMessage::DiagDelta { lines, dropped, .. }) = pending.flush("diag:7") else {
            panic!("expected a delta");
        };
        assert_eq!(lines.len(), 3);
        assert_eq!(dropped, 10);
        assert_eq!(pending.next, 13);
        // An already-seen update is ignored, and an overlapping one only appends the rest.
        pending.apply(&DiagUpdate {
            id: 7,
            first: 10,
            lines: vec![line("a"), line("b"), line("c")],
            dropped: 10,
            end: None,
        });
        assert!(pending.flush("diag:7").is_none());
        pending.apply(&DiagUpdate {
            id: 7,
            first: 12,
            lines: vec![line("c"), line("d")],
            dropped: 10,
            end: None,
        });
        let Some(ServerMessage::DiagDelta { lines, .. }) = pending.flush("diag:7") else {
            panic!("expected a delta");
        };
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "d");
        assert_eq!(pending.next, 14);
    }
}
