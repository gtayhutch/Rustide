//! Cooperative scheduling. The host requests one turn per workspace command.
//! A slow producer, a failed stream and a review awaiting a decision each
//! consume at most one turn per round, without taking keyboard focus.
use super::{OpenFile, ReviewError, ReviewId, Session, State, TabRun};
use crate::agent::responses::{DeliveryStep, Revocation};
use std::collections::VecDeque;

#[derive(Debug)]
pub struct ResponseTurn {
    pub review: ReviewId,
    pub result: Result<ResponseStep, ReviewError>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ResponseStep {
    Delivery(DeliveryStep),
    /// Direct input and pending approvals only need their deadline and
    /// permission checked. They must never consume another turn's input.
    Timer(State),
}

#[derive(Default)]
pub(in crate::workspace::session) struct Schedule {
    round: VecDeque<ReviewId>,
    pub(in crate::workspace::session) pending: Option<Revocation>,
    closed: bool,
}

impl Schedule {
    pub(in crate::workspace::session) fn dismiss_prompt(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.revoke();
        }
    }

    pub(super) fn check_open(&self) -> Result<(), ReviewError> {
        if self.closed {
            Err(ReviewError::ResponsesClosed)
        } else {
            Ok(())
        }
    }
}

fn live(item: &OpenFile) -> Option<ReviewId> {
    let TabRun::Response(_) = item.review.as_ref()? else {
        return None;
    };
    Some(ReviewId {
        document: item.file.document().id(),
        run: item.active_review()?,
    })
}

impl Session {
    /// Submit on readiness and on a timer, including during silence. Returns
    /// None when idle. Waiting and errors yield to the next attempt.
    pub fn step_responses(&mut self) -> Option<ResponseTurn> {
        if self.responses.closed {
            return None;
        }
        loop {
            // Snapshot at most RECOVERY_SLOTS exact identities. New attempts
            // join the next round. Never redirect a stale slot to a retry.
            if self.responses.round.is_empty() {
                self.responses
                    .round
                    .extend(self.open.iter().filter_map(live));
            }
            let review = self.responses.round.pop_front()?;
            let Ok(TabRun::Response(stream)) = self.review_mut(review) else {
                continue;
            };
            let result = match stream.state() {
                State::Running if stream.queued() => {
                    self.poll_response(review).map(ResponseStep::Delivery)
                }
                State::Running | State::Reviewing => {
                    self.tick_response(review).map(ResponseStep::Timer)
                }
                _ => continue,
            };
            return Some(ResponseTurn { review, result });
        }
    }

    /// Permanently stop Responses for this session. Wake every producer
    /// before journal I/O. The host still owns joins, card history and draft
    /// decisions. Already interrupted attempts retain their notices.
    pub fn shutdown_responses(&mut self) -> usize {
        self.stop_responses();
        let stopped = self.responses.round.len();
        while let Some(review) = self.responses.round.pop_front() {
            self.retire(review.run);
        }
        stopped
    }

    // On host loss keep the durable phases for explicit recovery.
    pub(in crate::workspace::session) fn stop_responses(&mut self) {
        self.responses.closed = true;
        self.responses.dismiss_prompt();
        self.responses.round.clear();
        for item in &mut self.open {
            if let Some(review) = live(item)
                && let Some(run) = &mut item.review
            {
                run.cancel();
                self.responses.round.push_back(review);
            }
        }
    }
}
