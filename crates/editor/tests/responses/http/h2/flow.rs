//! Shared turn, byte and receive-window accounting for both offline drivers.
use super::Failure;

pub(super) const PLAINTEXT: usize = 4 * 1024 * 1024;
pub(super) const HEADER: usize = 9;
pub(super) const PER_TURN: usize = 16;
pub(super) const FRAMES: usize = 4096;
pub(super) const CONTROL_OUTPUT: usize = 8192;
pub(super) const CONNECTION: usize = 65_535;
pub(super) const WINDOW_UPDATE: usize = HEADER + 4;
pub(super) const GOAWAY: usize = HEADER + 8;
// Begin after settings synchronization. Charge five client settings (table,
// push, peer streams, stream window, list) plus the ACK of peer settings.
pub(super) const SETUP: usize = HEADER + 5 * 6 + HEADER;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Turn {
    Yield,
    Blocked,
    Complete,
}

// One cumulative budget, including work scheduled but not yet flushed.
#[derive(Default)]
pub(super) struct Control {
    pub(super) scheduled: usize,
}

impl Control {
    pub(super) fn schedule(&mut self, bytes: usize) -> Result<(), Failure> {
        if bytes > CONTROL_OUTPUT - self.scheduled {
            return Err(Failure::SizeLimit);
        }
        self.scheduled += bytes;
        Ok(())
    }
}

pub(super) struct Window<const LIMIT: usize> {
    pub(super) remaining: usize,
    pub(super) unclaimed: usize,
}

impl<const LIMIT: usize> Window<LIMIT> {
    pub(super) fn new() -> Self {
        Self {
            remaining: LIMIT,
            unclaimed: 0,
        }
    }

    pub(super) fn receive(&mut self, n: usize) -> Result<(), Failure> {
        self.remaining = self.remaining.checked_sub(n).ok_or(Failure::SizeLimit)?;
        Ok(())
    }

    pub(super) fn release(&mut self, n: usize, control: &mut Control) -> Result<(), Failure> {
        if n > LIMIT - self.remaining - self.unclaimed {
            return Err(Failure::Interrupted);
        }
        self.unclaimed += n;
        // h2 0.4.21 FlowControl::unclaimed_capacity, with fixed targets.
        // Model an immediate writer turn after each release. Only a scheduled
        // update can restore the peer's allowance for the next DATA frame.
        if self.unclaimed > 0 && self.unclaimed >= self.remaining / 2 {
            control.schedule(WINDOW_UPDATE)?;
            self.remaining += self.unclaimed;
            self.unclaimed = 0;
        }
        Ok(())
    }
}
