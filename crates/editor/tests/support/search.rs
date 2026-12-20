use rustide_editor::workspace::{FileError, SearchResults, SearchTicket};
use std::time::{Duration, Instant};

pub fn finish(ticket: &SearchTicket) -> Result<SearchResults, FileError> {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(results) = ticket.try_take()? {
            return Ok(results);
        }
        assert!(Instant::now() < until, "search did not finish");
        std::thread::yield_now();
    }
}
