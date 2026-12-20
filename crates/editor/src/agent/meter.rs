//! Host-owned limits and accounting. Cost is in millionths of a US dollar.
use super::{Failure, MAX_TURNS};
use std::time::Duration;

pub const MAX_CONTEXT_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub turns: usize,
    pub elapsed: Duration,
    pub cost_micros: Option<u64>,
    /// UTF-8 payload bytes. Does not predict a provider's token count.
    pub context_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            turns: MAX_TURNS,
            elapsed: Duration::from_secs(300),
            cost_micros: None,
            context_bytes: MAX_CONTEXT_BYTES,
        }
    }
}

/// A pause ends dispatch. The developer can start a new, separately scoped run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pause {
    TimeLimit,
    CostLimit,
    UnknownCost,
    ContextLimit,
}

/// The adapter's local quote for the next request. An estimate is not a receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Price {
    Free,
    Estimated(u64),
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Reported,
    Estimated,
}

/// One normalized adapter report. Cached tokens are a subset of input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: Option<u64>,
    pub context_tokens: Option<u64>,
    pub context_capacity: Option<u64>,
    pub cost_micros: Option<u64>,
    pub source: Source,
}

/// Cumulative totals through settled requests. Missing data stays unknown.
/// The last report carries the most recent context window and its source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Meter {
    pub elapsed: Duration,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
    pub includes_estimates: bool,
    pub last: Option<Usage>,
}

impl Meter {
    pub fn available_tokens(self) -> Option<u64> {
        let last = self.last?;
        last.context_capacity?.checked_sub(last.context_tokens?)
    }
}

pub(super) struct Budget {
    pub limits: Limits,
    pub meter: Meter,
    clock: Box<dyn Fn() -> Duration>,
    outstanding: Option<Price>,
}

fn add(total: Option<u64>, increment: Option<u64>) -> Result<Option<u64>, Failure> {
    match (total, increment) {
        (Some(a), Some(b)) => a.checked_add(b).map(Some).ok_or(Failure::InvalidUsage),
        _ => Ok(None),
    }
}

impl Budget {
    pub fn new(limits: Limits, clock: impl Fn() -> Duration + 'static) -> Result<Self, Failure> {
        if limits.turns > MAX_TURNS || limits.context_bytes > MAX_CONTEXT_BYTES {
            return Err(Failure::InvalidLimits);
        }
        Ok(Self {
            limits,
            clock: Box::new(clock),
            outstanding: None,
            meter: Meter {
                elapsed: Duration::ZERO,
                input_tokens: Some(0),
                output_tokens: Some(0),
                cached_tokens: Some(0),
                cost_micros: Some(0),
                includes_estimates: false,
                last: None,
            },
        })
    }

    pub fn expired(&mut self) -> Result<bool, Failure> {
        let elapsed = (self.clock)();
        if elapsed < self.meter.elapsed {
            return Err(Failure::InvalidClock);
        }
        self.meter.elapsed = elapsed;
        Ok(elapsed >= self.limits.elapsed)
    }

    pub fn reserve(&mut self, price: Price) -> Result<(), Pause> {
        if let Some(cap) = self.limits.cost_micros
            && price != Price::Free
        {
            let Price::Estimated(next) = price else {
                return Err(Pause::UnknownCost);
            };
            let spent = self.meter.cost_micros.ok_or(Pause::UnknownCost)?;
            if spent >= cap || next > cap - spent {
                return Err(Pause::CostLimit);
            }
        }
        self.outstanding = Some(price);
        Ok(())
    }

    pub fn report(&mut self, usage: Usage) -> Result<(), Failure> {
        let price = self.outstanding.ok_or(Failure::InvalidUsage)?;
        if usage.cached_tokens.is_some_and(|n| n > usage.input_tokens)
            || matches!((usage.context_tokens, usage.context_capacity), (Some(n), Some(cap)) if n > cap)
            || (price == Price::Free && usage.cost_micros.is_some_and(|n| n != 0))
        {
            return Err(Failure::InvalidUsage);
        }
        let cost = if price == Price::Free {
            Some(0)
        } else {
            usage.cost_micros
        };
        let old = self.meter;
        self.meter = Meter {
            elapsed: old.elapsed,
            input_tokens: add(old.input_tokens, Some(usage.input_tokens))?,
            output_tokens: add(old.output_tokens, Some(usage.output_tokens))?,
            cached_tokens: add(old.cached_tokens, usage.cached_tokens)?,
            cost_micros: add(old.cost_micros, cost)?,
            includes_estimates: old.includes_estimates || usage.source == Source::Estimated,
            last: Some(usage),
        };
        self.outstanding = None;
        Ok(())
    }

    /// Includes interruption and cancellation before the adapter sent a report.
    pub fn settle(&mut self) {
        if let Some(price) = self.outstanding.take() {
            self.meter.last = None;
            self.meter.input_tokens = None;
            self.meter.output_tokens = None;
            self.meter.cached_tokens = None;
            if price != Price::Free {
                self.meter.cost_micros = None;
            }
        }
    }
}
