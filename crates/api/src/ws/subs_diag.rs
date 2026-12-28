//! The `diag:<id>` topic of a connection (D-141): one diagnostics run, its lines kept by the
//! controller as a snapshot, then the lines it adds and how it ends. The topic watches the run
//! (an unwatched run is stopped after a minute).

use std::collections::VecDeque;

use uniwrt_engine::{DiagUpdate, Watch, produced_by};
use uniwrt_model::diag::{DiagEnd, DiagLine, DiagRun, RunState};

use super::message::ServerMessage;

/// The most lines a `diag` topic keeps between flushes; a delta that would exceed this asks for
/// a snapshot instead of silently dropping lines.
const MAX_LINES: usize = 2_000;

pub(super) struct DiagPending {
    id: u32,
    /// The produced-index range `[flushed_start, flushed_next)` the client currently has.
    flushed_start: u64,
    flushed_next: u64,
    /// Lines queued for the next delta, contiguous from `flushed_next` onward.
    lines: VecDeque<DiagLine>,
    /// The lines the engine dropped from the run's start (`DiagRun::dropped`).
    engine_dropped: u32,
    /// A gap or an overflow occurred: the next flush sends a fresh snapshot instead of a delta.
    snapshot: bool,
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
            flushed_start: u64::from(run.dropped),
            flushed_next: produced_by(run),
            lines: VecDeque::new(),
            engine_dropped: run.dropped,
            snapshot: false,
            end: None,
            ended: run.state != RunState::Running,
            dirty: false,
            _watch: Some(watch),
        }
    }

    pub(super) fn id(&self) -> u32 {
        self.id
    }

    /// Notes what `update` adds, if it is about this run and the client lacks it.
    pub(super) fn apply(&mut self, update: &DiagUpdate) {
        if update.id != self.id || self.snapshot {
            return;
        }
        let first = update.first;
        let end = first.saturating_add(update.lines.len() as u64);
        let pending_end = self.flushed_next.saturating_add(self.lines.len() as u64);
        let dropped = update.dropped;
        let mut changed = false;

        // The engine dropping lines the client still holds (or lines not even sent yet) can
        // leave a gap the delta protocol cannot express: send a fresh snapshot.
        if u64::from(dropped) > self.flushed_next {
            self.snapshot = true;
            self.lines.clear();
            self.engine_dropped = dropped;
            self.dirty = true;
            if let Some(end) = &update.end
                && !self.ended
            {
                self.end = Some(end.clone());
                self.ended = true;
            }
            return;
        }

        if end > pending_end {
            if first > pending_end {
                // Lines between what the client has and this update were never sent: snapshot.
                self.snapshot = true;
                self.lines.clear();
                self.engine_dropped = dropped;
                self.dirty = true;
                if let Some(end) = &update.end
                    && !self.ended
                {
                    self.end = Some(end.clone());
                    self.ended = true;
                }
                return;
            }
            let skip = usize::try_from(pending_end - first).unwrap_or(usize::MAX);
            for line in update.lines.iter().skip(skip) {
                if self.lines.len() >= MAX_LINES {
                    self.snapshot = true;
                    self.lines.clear();
                    self.engine_dropped = dropped;
                    self.dirty = true;
                    if let Some(end) = &update.end
                        && !self.ended
                    {
                        self.end = Some(end.clone());
                        self.ended = true;
                    }
                    return;
                }
                self.lines.push_back(line.clone());
                changed = true;
            }
        }

        if dropped > self.engine_dropped {
            self.engine_dropped = dropped;
            changed = true;
        }
        if let Some(end) = &update.end
            && !self.ended
        {
            self.end = Some(end.clone());
            self.ended = true;
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
    }

    pub(super) fn flush(
        &mut self,
        topic: &str,
        current: Option<&DiagRun>,
    ) -> Option<ServerMessage> {
        if self.snapshot {
            let Some(run) = current else {
                // The run was pruned or vanished before the snapshot could be read: clear the
                // pending snapshot so the topic does not stay stuck sending nothing forever.
                self.snapshot = false;
                self.lines.clear();
                self.end = None;
                self.ended = true;
                self.dirty = false;
                return Some(ServerMessage::Error {
                    topic: Some(topic.to_owned()),
                    message: format!(
                        "The diagnostics run {} is no longer kept: runs are kept for 15 minutes \
                         after they end, and not across restarts",
                        self.id
                    ),
                });
            };
            self.snapshot = false;
            self.flushed_start = u64::from(run.dropped);
            self.flushed_next = produced_by(run);
            self.lines.clear();
            self.engine_dropped = run.dropped;
            self.end = None;
            self.ended = run.state != RunState::Running;
            self.dirty = false;
            return Some(ServerMessage::DiagSnapshot {
                topic: topic.to_owned(),
                run: run.clone(),
            });
        }
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        // `dropped` counts only lines the client already has: trim those from the pre-delta view.
        let dropped = u64::from(self.engine_dropped);
        let trim = if dropped > self.flushed_start {
            dropped
                .min(self.flushed_next)
                .saturating_sub(self.flushed_start)
        } else {
            0
        };
        let lines: Vec<DiagLine> = self.lines.drain(..).collect();
        let end = self.end.take();
        if trim == 0 && lines.is_empty() && end.is_none() {
            return None;
        }
        self.flushed_start = self.flushed_start.saturating_add(trim);
        self.flushed_next = self.flushed_next.saturating_add(lines.len() as u64);
        Some(ServerMessage::DiagDelta {
            topic: topic.to_owned(),
            lines,
            dropped: u32::try_from(trim).unwrap_or(u32::MAX),
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use uniwrt_core::{NodeId, Timestamp};
    use uniwrt_engine::DiagUpdate;
    use uniwrt_model::diag::{DiagLine, DiagRun, DiagTool, RunState};

    use super::{DiagPending, MAX_LINES};
    use crate::ws::message::ServerMessage;

    fn line(text: &str) -> DiagLine {
        DiagLine {
            at: Timestamp::UNIX_EPOCH,
            err: false,
            text: text.to_owned(),
        }
    }

    fn run(lines: Vec<DiagLine>, dropped: u32) -> DiagRun {
        DiagRun {
            id: 7,
            node: NodeId::new(1),
            tool: DiagTool::Ping {
                target: "1.1.1.1".to_owned(),
                family: None,
                count: 1,
            },
            state: RunState::Running,
            by: None,
            started_at: Timestamp::UNIX_EPOCH,
            ended_at: None,
            exit_code: None,
            error: None,
            lines,
            dropped,
        }
    }

    fn pending_at(start: u64, next: u64) -> DiagPending {
        DiagPending {
            id: 7,
            flushed_start: start,
            flushed_next: next,
            lines: std::collections::VecDeque::new(),
            engine_dropped: u32::try_from(start).unwrap(),
            snapshot: false,
            end: None,
            ended: false,
            dirty: false,
            _watch: None,
        }
    }

    #[test]
    fn overflow_of_the_pending_buffer_asks_for_a_snapshot() {
        let mut pending = pending_at(0, 0);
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
        let current = run(
            (0..MAX_LINES + 5)
                .map(|i| line(&format!("line {i}")))
                .collect(),
            0,
        );
        let Some(ServerMessage::DiagSnapshot { topic, run }) =
            pending.flush("diag:7", Some(&current))
        else {
            panic!("expected a snapshot");
        };
        assert_eq!(topic, "diag:7");
        assert_eq!(run.lines.len(), MAX_LINES + 5);
        assert_eq!(run.lines[0].text, "line 0");
        assert!(pending.flush("diag:7", Some(&current)).is_none());
    }

    #[test]
    fn a_gap_asks_for_a_snapshot_and_only_held_lines_are_trimmed() {
        // A gap between what the client has (indices 0..3) and the next update (10..) is
        // filled by a snapshot.
        let mut pending = pending_at(0, 3);
        pending.apply(&DiagUpdate {
            id: 7,
            first: 10,
            lines: vec![line("a"), line("b"), line("c")],
            dropped: 10,
            end: None,
        });
        let current = run(vec![line("a"), line("b"), line("c")], 10);
        assert!(matches!(
            pending.flush("diag:7", Some(&current)),
            Some(ServerMessage::DiagSnapshot { .. })
        ));

        // No gap: the engine dropped the five lines the client held, and the delta asks to
        // trim those five pre-delta lines only.
        let mut pending = pending_at(0, 5);
        pending.apply(&DiagUpdate {
            id: 7,
            first: 5,
            lines: (5..10).map(|i| line(&format!("new {i}"))).collect(),
            dropped: 5,
            end: None,
        });
        let Some(ServerMessage::DiagDelta { lines, dropped, .. }) = pending.flush("diag:7", None)
        else {
            panic!("expected a delta");
        };
        assert_eq!(dropped, 5);
        assert_eq!(lines.len(), 5);
        assert_eq!(pending.flushed_start, 5);
        assert_eq!(pending.flushed_next, 10);

        // An already-seen update is ignored, and an overlapping one only appends the rest.
        pending.apply(&DiagUpdate {
            id: 7,
            first: 5,
            lines: (5..10).map(|i| line(&format!("new {i}"))).collect(),
            dropped: 5,
            end: None,
        });
        assert!(pending.flush("diag:7", None).is_none());
        pending.apply(&DiagUpdate {
            id: 7,
            first: 8,
            lines: vec![line("new 8"), line("new 9"), line("new 10")],
            dropped: 5,
            end: None,
        });
        let Some(ServerMessage::DiagDelta { lines, dropped, .. }) = pending.flush("diag:7", None)
        else {
            panic!("expected a delta");
        };
        assert_eq!(dropped, 0);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "new 10");
        assert_eq!(pending.flushed_next, 11);
    }

    #[test]
    fn a_snapshot_for_a_vanished_run_reports_an_error_and_clears() {
        let mut pending = pending_at(0, 0);
        pending.snapshot = true;
        pending.dirty = true;
        pending.lines.push_back(line("pending"));
        let Some(ServerMessage::Error {
            topic: Some(topic),
            message,
        }) = pending.flush("diag:7", None)
        else {
            panic!("expected an error for the vanished run");
        };
        assert_eq!(topic, "diag:7");
        assert!(message.contains("no longer kept"), "{message}");
        assert!(!pending.snapshot);
        assert!(!pending.dirty);
        assert!(pending.lines.is_empty());
        assert!(pending.flush("diag:7", None).is_none());
    }
}
