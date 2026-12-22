//! One explicit Unicode text transfer. No polling, clipboard backup, format
//! negotiation, text in errors, or access from the session worker.
use super::{Reply, Typing, TypingStatus};
use clipboard_win::{formats::CF_UNICODETEXT, raw};
#[cfg(test)]
mod tests;
use std::{num::NonZeroIsize, sync::Arc, thread};
use winit::{
    event_loop::EventLoopProxy,
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

const LIMIT: usize = Typing::MAX_CLIPBOARD_BYTES;
// Even an all-ASCII payload must have a complete UTF-16 NUL in this buffer.
const CAPACITY: usize = (LIMIT + 1) * 2;

type Result<T> = std::result::Result<T, TypingStatus>;
const FAILED: TypingStatus = TypingStatus::ClipboardFailed;
const LARGE: TypingStatus = TypingStatus::ClipboardLimit;

pub(super) fn start(
    window: Arc<Window>,
    proxy: EventLoopProxy<Reply>,
    output: Option<String>,
) -> Result<()> {
    // winit only supplies the handle on its GUI thread. Retain the window
    // until close. The HWND is opaque and is never dereferenced here.
    let RawWindowHandle::Win32(handle) = window.window_handle().map_err(|_| FAILED)?.as_raw()
    else {
        return Err(FAILED);
    };
    let owner = Windows(handle.hwnd);
    thread::Builder::new()
        .name("rustide-clipboard".into())
        .spawn(move || {
            let result = transfer(&owner, output.as_deref());
            drop(window);
            let _ = proxy.send_event(Reply::Clipboard(result));
            // close() uses thread impersonation. Never reuse this thread.
        })
        .map_err(|_| FAILED)?;
    Ok(())
}

trait Clipboard {
    fn open(&self) -> Result<()>;
    fn empty(&self) -> Result<()>;
    fn write(&self, bytes: &[u8]) -> Result<()>;
    fn read(&self, bytes: &mut [u8]) -> Result<usize>;
    fn close(&self) -> Result<()>;
}

struct Windows(NonZeroIsize);

impl Clipboard for Windows {
    fn open(&self) -> Result<()> {
        raw::open_for(self.0.get() as clipboard_win::types::HWND).map_err(|_| FAILED)
    }

    fn empty(&self) -> Result<()> {
        raw::empty().map_err(|_| FAILED)
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        raw::set_without_clear(CF_UNICODETEXT, bytes).map_err(|_| FAILED)
    }

    fn read(&self, bytes: &mut [u8]) -> Result<usize> {
        raw::get(CF_UNICODETEXT, bytes).map_err(|_| FAILED)
    }

    fn close(&self) -> Result<()> {
        raw::close().map_err(|_| FAILED)
    }
}

fn transfer(backend: &impl Clipboard, output: Option<&str>) -> Result<Option<String>> {
    // Allocate and validate before acquiring the global clipboard. Failure
    // after emptying can lose its old contents, but must never cause a cut.
    let mut bytes = match output {
        Some(text) => encode(text)?,
        None => vec![0; CAPACITY],
    };
    backend.open()?;
    let result = if output.is_some() {
        backend
            .empty()
            .and_then(|()| backend.write(&bytes))
            .map(|()| None)
    } else {
        backend.read(&mut bytes).map(Some)
    };
    // Always close, including after read, empty or write failure. Decode
    // only the bytes actually copied, after releasing the system clipboard.
    backend.close()?;
    result?
        .map(|len| decode(bytes.get(..len).ok_or(FAILED)?))
        .transpose()
}

fn encode(text: &str) -> Result<Vec<u8>> {
    if text.len() > LIMIT {
        return Err(LARGE);
    }
    if text.is_empty() || text.contains('\0') {
        return Err(FAILED);
    }
    let mut bytes = Vec::with_capacity(CAPACITY);
    let mut units = text.encode_utf16().peekable();
    let mut size = text.len();
    while let Some(unit) = units.next() {
        if unit == 13 || unit == 10 {
            if unit != 13 || units.next_if_eq(&10).is_none() {
                size += 1;
                if size > LIMIT {
                    return Err(LARGE);
                }
            }
            bytes.extend_from_slice(b"\r\0\n\0");
        } else {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Result<String> {
    // GlobalSize includes allocator padding. Stop at the first aligned NUL
    // and never substitute a replacement character for an invalid surrogate.
    let end =
        bytes
            .chunks_exact(2)
            .position(|b| b == [0, 0])
            .ok_or(if bytes.len() >= CAPACITY {
                LARGE
            } else {
                FAILED
            })?;
    if end == 0 {
        return Err(FAILED);
    }
    let units = bytes[..2 * end]
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]));
    let mut text = String::with_capacity(LIMIT);
    for ch in char::decode_utf16(units) {
        let ch = ch.map_err(|_| FAILED)?;
        if text.len() + ch.len_utf8() > LIMIT {
            return Err(LARGE);
        }
        text.push(ch);
    }
    Ok(text)
}
