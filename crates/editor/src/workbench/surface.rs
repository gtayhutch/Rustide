//! A display host must invalidate before attaching and serialize actual
//! transfers. A submitted buffer by itself says nothing about visible pixels.
//! Offline callers can use Frame::paint without any native presentation.
use super::{Arc, Error, Workbench};

#[derive(PartialEq, Eq)]
pub(super) enum Display {
    Offline,
    AwaitingPaint,
    Presented,
}

/// One attempt on one view. Dropping the receipt leaves input paused.
#[must_use]
pub struct PaintAttempt(Arc<()>);

/// Report only the completed client repaint including all labels. A queued
/// redraw, offscreen print or retained buffer is not a completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintResult {
    FullClient { width: u32, height: u32 },
    Partial,
    Failed,
}

impl Workbench<'_> {
    /// Require a successful repaint before accepting input, permanently
    /// enabling this check for subsequent frames. Call also on surface loss,
    /// uncertain paint order, failed input delivery or an unexpected repaint.
    pub fn invalidate_surface(&mut self) {
        self.pressed = None;
        self.frame.epoch = Arc::new(());
        self.frame.display = Display::AwaitingPaint;
    }

    /// Start a full repaint. Every retry invalidates previous receipts and
    /// pending actions, even if the pixels and dimensions are unchanged.
    pub fn begin_paint(&mut self, pixels: &mut [u32]) -> Result<PaintAttempt, Error> {
        self.invalidate_surface();
        if self.suspended {
            return Err(Error::Inactive);
        }
        self.frame.paint(pixels)?;
        Ok(PaintAttempt(self.frame.epoch.clone()))
    }

    /// Requires a trusted host that can observe a completed transfer and
    /// prevent older work from overwriting it. Never infer this from a timer.
    pub fn finish_paint(
        &mut self,
        attempt: PaintAttempt,
        result: PaintResult,
    ) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.frame.epoch, &attempt.0) {
            return Err(Error::Stale);
        }
        match result {
            PaintResult::FullClient { width, height } if (width, height) == self.frame.size() => {
                self.frame.display = Display::Presented;
                Ok(())
            }
            _ => Err(Error::Unpresented),
        }
    }
}
