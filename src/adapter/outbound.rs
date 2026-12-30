//! Outbound write path for the reference adapter: lane-checked
//! admission with a bounded drain wait and no run-loop parking.
//! Data frames count against the peer's receive cap; control frames
//! ride the priority lane exempt from data caps within their own
//! bound. Admission reserves Outbox usage first, so every queued or
//! deferred byte is bounded by the negotiated caps. A write that
//! cannot enqueue at once is DEFERRED, never retried in place: the
//! run loop stays responsive to inbound fence, cancel, terminate,
//! and ping traffic while the lane is full, and the deferred queues
//! drain in enqueue order at every loop turn. Only a full drain wait
//! with zero completed writes fails the session (via the loop-top
//! watchdog), never a single blocked send.

use std::sync::atomic::Ordering;

use serde_json::Value;

use super::Adapter;
use super::writer::{Lane, WriterEvent};

impl<'a> Adapter<'a> {
    pub(crate) fn write_value(&mut self, value: &Value) -> Result<(), ()> {
        let bytes = serde_json::to_vec(value).map_err(|_| ())?;
        self.drain_writer_events();
        if self.outbox.push_data(bytes.len()).is_err() {
            self.record("outbox_full", "response refused at queue cap");
            self.failed = true;
            return Err(());
        }
        // Operative bound is the negotiated maximum; the bootstrap
        // ceiling applies while frame_bound still holds it.
        let bound = self.frame_bound.load(Ordering::Relaxed);
        if bytes.len() > bound {
            self.outbox.release_data(bytes.len());
            self.record("transport_write_failed", "frame exceeds the bound");
            self.failed = true;
            return Err(());
        }
        let result = self.enqueue(Lane::Data, bytes);
        if result.is_ok() {
            self.note_queued();
        }
        result
    }

    /// Writes a control-lane frame (lifecycle events, ping replies,
    /// submit/persist/choice terminal outcomes): exempt from data
    /// caps within its own negotiated control bound. Admission
    /// failure escalates: the session terminalizes rather than
    /// dropping or silently queueing control traffic. A full control
    /// channel defers like data; the run loop keeps dispatching
    /// rather than parking in the send.
    pub(crate) fn write_control(&mut self, value: &Value) -> Result<(), ()> {
        let bytes = serde_json::to_vec(value).map_err(|_| ())?;
        self.drain_writer_events();
        if self.outbox.push_control().is_err() {
            self.record(
                "control_lane_full",
                "control admission escalates to terminalization",
            );
            self.failed = true;
            return Err(());
        }
        let bound = self.frame_bound.load(Ordering::Relaxed);
        if bytes.len() > bound {
            self.outbox.release_control();
            self.record("control_write_failed", "frame exceeds the bound");
            self.failed = true;
            return Err(());
        }
        let result = self.enqueue(Lane::Control, bytes);
        if result.is_ok() {
            self.note_queued();
        }
        result
    }

    /// Enqueues one bound-checked frame on its lane WITHOUT blocking:
    /// a full lane defers the frame to the per-lane deferred queue
    /// (still counted against the Outbox reservation, so deferred
    /// memory stays bounded by the negotiated caps) and reports
    /// success — the run loop flushes deferred frames every turn and
    /// never parks inside a send. When the lane already holds
    /// deferred frames the new one appends behind them no matter
    /// what the channel currently holds: skipping the queue on a
    /// transiently free slot would reorder same-lane traffic. A
    /// disconnected queue means the writer already reported the
    /// transport dead (no wire reply is required on a dead channel):
    /// usage is released and the attempt terminalizes locally. In
    /// lockstep replay each direct send additionally waits for its
    /// own completion (see quiesce), which is what makes replayed
    /// wire order exactly the enqueue order.
    fn enqueue(&mut self, lane: Lane, bytes: Vec<u8>) -> Result<(), ()> {
        let len = bytes.len();
        // Deferred backlog first: a lane holding unflushed frames
        // keeps exact enqueue order by appending behind them, even
        // when the channel momentarily has room again.
        match lane {
            Lane::Data if !self.deferred_data.is_empty() => {
                self.deferred_data.push_back(bytes);
                return Ok(());
            },
            Lane::Control if !self.deferred_ctrl.is_empty() => {
                // Increment first so the count never understates the
                // queue to a concurrent writer take.
                if let Some(queues) = &self.queues {
                    queues.deferred_ctrl.fetch_add(1, Ordering::Release);
                }
                self.deferred_ctrl.push_back(bytes);
                return Ok(());
            },
            _ => {},
        }
        // Clone the lane sender so the rest of this function owns no
        // queue borrow and may freely mutate accounting below.
        let tx = match self.queues.as_ref() {
            Some(queues) => match lane {
                Lane::Data => queues.data_tx.clone(),
                Lane::Control => queues.ctrl_tx.clone(),
            },
            None => {
                self.record("transport_dead", "writer is gone");
                self.failed = true;
                return Err(());
            },
        };
        // Separate bounded channels per lane: control never waits
        // behind a full data queue, and data never waits behind a
        // full control queue. Deferred frames preserve exact enqueue
        // order per lane; the writer serves queued control first at
        // every intact frame boundary.
        match tx.try_send(bytes) {
            Ok(()) => {
                if let Some(queues) = &self.queues {
                    queues.notify();
                }
                if self.lockstep_replay {
                    // Replay seam: the next enqueue starts only once
                    // this frame is on the wire, so cross-lane order
                    // is exactly enqueue order under every schedule.
                    self.quiesce();
                }
                Ok(())
            },
            Err(std::sync::mpsc::TrySendError::Full(frame)) => {
                match lane {
                    Lane::Data => self.deferred_data.push_back(frame),
                    Lane::Control => {
                        if let Some(queues) = &self.queues {
                            queues
                                .deferred_ctrl
                                .fetch_add(1, Ordering::Release);
                        }
                        self.deferred_ctrl.push_back(frame);
                    },
                }
                Ok(())
            },
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                match lane {
                    Lane::Data => self.outbox.release_data(len),
                    Lane::Control => self.outbox.release_control(),
                }
                self.record("transport_dead", "writer reported a dead peer");
                self.failed = true;
                Err(())
            },
        }
    }

    /// Blocks until every outstanding byte is acknowledged, so the
    /// next enqueue starts with an idle writer and the wire order is
    /// exactly the enqueue order. Only used in lockstep replay;
    /// requires a draining writer (a parked transport stalls here
    /// exactly as it stalls a live drain — replay traces must drain).
    fn quiesce(&mut self) {
        while !self.outbox.is_empty() && !self.failed && !self.writer_exited {
            match self.writer_events.recv() {
                Ok(WriterEvent::Written { lane, len }) => match lane {
                    Lane::Data => self.outbox.release_data(len),
                    Lane::Control => self.outbox.release_control(),
                },
                Ok(WriterEvent::Dead { context }) => {
                    self.record("transport_dead", &context);
                    self.failed = true;
                },
                Ok(WriterEvent::Exited) => {
                    self.writer_exited = true;
                },
                Err(_) => {
                    self.failed = true;
                },
            }
        }
    }

    /// Flushes deferred frames in enqueue order, control lane first:
    /// queued control preempts queued data at this boundary, while
    /// each lane keeps its own order. Stops a lane at the first full
    /// channel; a disconnected queue drops the lane's remainder with
    /// usage released and marks the transport failed.
    pub(crate) fn flush_deferred(&mut self) {
        for lane in [Lane::Control, Lane::Data] {
            loop {
                let front = match lane {
                    Lane::Data => self.deferred_data.front(),
                    Lane::Control => self.deferred_ctrl.front(),
                };
                if front.is_none() {
                    break;
                }
                let Some(queues) = &self.queues else {
                    self.drop_deferred(lane, "writer is gone");
                    break;
                };
                let tx = match lane {
                    Lane::Data => &queues.data_tx,
                    Lane::Control => &queues.ctrl_tx,
                };
                // Pop-then-send: a Full return puts the frame back at
                // the head, preserving exact lane order.
                let frame = match lane {
                    Lane::Data => {
                        self.deferred_data.pop_front().expect("head seen")
                    },
                    Lane::Control => {
                        self.deferred_ctrl.pop_front().expect("head seen")
                    },
                };
                match tx.try_send(frame) {
                    Ok(()) => {
                        // A moved control frame leaves the deferred
                        // set: publish the shorter queue so the
                        // writer's view never lags behind reality.
                        if matches!(lane, Lane::Control) {
                            queues
                                .deferred_ctrl
                                .fetch_sub(1, Ordering::AcqRel);
                        }
                        // Wake a writer parked with empty lanes: the
                        // moved frame is new work either way.
                        queues.notify();
                    },
                    Err(std::sync::mpsc::TrySendError::Full(returned)) => {
                        match lane {
                            Lane::Data => {
                                self.deferred_data.push_front(returned);
                            },
                            Lane::Control => {
                                self.deferred_ctrl.push_front(returned);
                            },
                        }
                        break;
                    },
                    Err(std::sync::mpsc::TrySendError::Disconnected(
                        frame,
                    )) => {
                        // The popped head can never send: release its
                        // reservation with the remainder below.
                        match lane {
                            Lane::Data => {
                                self.outbox.release_data(frame.len());
                            },
                            Lane::Control => self.outbox.release_control(),
                        }
                        self.drop_deferred(
                            lane,
                            "writer reported a dead peer",
                        );
                        break;
                    },
                }
            }
        }
        if self.lockstep_replay {
            // Lockstep replay: flushed frames complete before the
            // run loop proceeds, keeping even flooded replays byte-exact.
            self.quiesce();
        }
    }

    /// Drops a lane's deferred queue after transport death, releasing
    /// every reserved byte so accounting stays exact, and records the
    /// typed cause once. The writer's view of the control backlog is
    /// reset to match: nothing remains unflushed.
    fn drop_deferred(&mut self, lane: Lane, detail: &str) {
        let (count, bytes) = match lane {
            Lane::Data => {
                let frames = std::mem::take(&mut self.deferred_data);
                let bytes = frames.iter().map(Vec::len).sum();
                (frames.len(), bytes)
            },
            Lane::Control => {
                let frames = std::mem::take(&mut self.deferred_ctrl);
                (frames.len(), 0)
            },
        };
        match lane {
            Lane::Data => self.outbox.release_data(bytes),
            Lane::Control => {
                for _ in 0..count {
                    self.outbox.release_control();
                }
                if let Some(queues) = &self.queues {
                    queues.deferred_ctrl.store(0, Ordering::Release);
                }
            },
        }
        let _ = count;
        self.record("transport_dead", detail);
        self.failed = true;
    }
}

/// Lockstep replay tests.
#[cfg(test)]
mod lockstep_tests;

/// Deferred-queue ordering and saturation dispatch tests.
#[cfg(test)]
mod deferred_tests;
