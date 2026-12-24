//! A display host must invalidate before attaching and serialize actual
//! transfers. A submitted buffer by itself says nothing about visible pixels.
//! Offline callers can use Frame::paint without any native presentation.
use super::{Arc, Error, Workbench};

#[derive(PartialEq, Eq)]
pub(super) enum Display {
    Offline,
    AwaitingPaint,
    Presented,
    Failed,
}

impl Display {
    pub(super) fn ready(&self) -> bool {
        matches!(self, Self::Offline | Self::Presented)
    }
}

/// One attempt on one view. Dropping the receipt leaves input paused.
#[must_use]
pub struct PaintAttempt {
    id: Arc<()>,
    size: (u32, u32),
}

/// Cancellation authority for exactly one paint. Cannot confirm a transfer.
#[must_use]
pub struct PaintWatch(Arc<()>);

impl PaintAttempt {
    /// Retain with the host deadline before sending the receipt to the painter.
    pub fn watch(&self) -> PaintWatch {
        PaintWatch(self.id.clone())
    }
}

/// FullClient means the host submitted the entire frame at unchanged client
/// dimensions. A queued redraw or offscreen render cannot confirm submission.
/// The backend may not be able to verify that the pixels became visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintResult {
    FullClient { width: u32, height: u32 },
    Partial,
    Failed,
}

impl Workbench<'_> {
    /// A button press has no visual change. A needless repaint before its
    /// release would retire the target. Real surface changes still cancel it.
    pub fn awaiting_release(&self) -> bool {
        self.pressed.is_some()
    }

    /// Require a successful repaint before accepting input, permanently
    /// enabling this check for subsequent frames. Call also on surface loss,
    /// uncertain paint order, failed input delivery or an unexpected repaint.
    pub fn invalidate_surface(&mut self) {
        #[cfg(feature = "local-files")]
        self.cancel_board_action();
        self.palette = None;
        self.cancel_resolution();
        self.cancel_copy();
        self.reset_wheel();
        self.pressed = None;
        self.tabs.dismiss();
        self.cancel_drag();
        self.frame.display = Display::AwaitingPaint;
        self.refresh();
    }

    /// Pump one outstanding transfer and one latest layout. Further changes
    /// replace that layout in place. Nothing queues another buffer. Failed
    /// transfers require explicit recovery, never automatic retries.
    pub fn take_repaint(&mut self, pixels: &mut [u32]) -> Result<Option<PaintAttempt>, Error> {
        if self.in_flight.is_some()
            || self.suspended
            || self.frame.display != Display::AwaitingPaint
        {
            return Ok(None);
        }
        self.begin_paint(pixels).map(Some)
    }

    fn paint_failed(&mut self) {
        #[cfg(feature = "local-files")]
        if self.cancel_board_action() {
            self.refresh();
        }
        self.reset_wheel();
        self.frame.display = Display::Failed;
        if self.cancel_resolution()
            || self.palette.take().is_some()
            || self.cancel_copy()
            || self.is_dragging()
            || self.tabs.has_prompt()
        {
            self.tabs.dismiss();
            self.cancel_drag();
            self.refresh();
        }
    }

    /// Expire only this transfer. Do not retry until the host has established
    /// that no older transfer can affect the client. Timers cannot enable input.
    pub fn expire_paint(&mut self, watch: PaintWatch) -> Result<(), Error> {
        self.retire_paint(&watch.0)?;
        self.paint_failed();
        Ok(())
    }

    fn retire_paint(&mut self, id: &Arc<()>) -> Result<(), Error> {
        if !self
            .in_flight
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, id))
        {
            return Err(Error::Stale);
        }
        self.in_flight = None;
        Ok(())
    }

    /// Explicitly start or retry after the host has drained any previous
    /// transfer. Captured divider and card gestures may span redraws. Prefer
    /// take_repaint for the normal loop, including delayed completions.
    pub fn begin_paint(&mut self, pixels: &mut [u32]) -> Result<PaintAttempt, Error> {
        self.pressed = None;
        self.in_flight = None;
        self.frame.epoch = Arc::new(());
        self.frame.display = Display::AwaitingPaint;
        if self.suspended {
            return Err(Error::Inactive);
        }
        if let Err(e) = self.frame.paint(pixels) {
            self.paint_failed();
            return Err(e);
        }
        self.in_flight = Some(self.frame.epoch.clone());
        Ok(PaintAttempt {
            id: self.frame.epoch.clone(),
            size: self.frame.viewport().physical_size(),
        })
    }

    /// The host must check the submission result and prevent older work
    /// from overwriting the frame. Never infer success from a timer.
    pub fn finish_paint(
        &mut self,
        attempt: PaintAttempt,
        result: PaintResult,
    ) -> Result<(), Error> {
        self.retire_paint(&attempt.id)?;
        if !matches!(result,PaintResult::FullClient{width,height} if (width,height)==attempt.size) {
            self.paint_failed();
            return Err(Error::Unpresented);
        }
        // The completed layout could have been superseded during the paint.
        // Release its slot without authorizing actions on the new layout.
        if !Arc::ptr_eq(&self.frame.epoch, &attempt.id) {
            return Err(Error::Stale);
        }
        self.frame.display = Display::Presented;
        Ok(())
    }
}
