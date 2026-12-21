//! One synthetic test worker. No approved request, account or address enters
//! the child. The parent accepts exactly one readiness byte and then EOF.
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CHILD: &str = "RUSTIDE_SETUP_CHILD_FIXTURE";
const TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Helper {
    child: Child,
    first: Receiver<bool>,
    reader: Option<JoinHandle<bool>>,
}

impl Helper {
    pub(super) fn serve() -> bool {
        let Ok(mode) = std::env::var(CHILD) else {
            return false;
        };
        let message: &[u8] = match mode.as_str() {
            "silent" => return true,
            "duplicate" => b"RR",
            "ready" => b"R",
            _ => panic!("unknown setup fixture"),
        };
        std::io::stderr().write_all(message).unwrap();
        // No commands. The parent holds stdin open until it releases the
        // worker or kills it. Losing the parent also closes this pipe.
        let _ = std::io::stdin().read_exact(&mut [0]);
        true
    }

    pub(super) fn spawn(test: &'static str, mode: &'static str) -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let mut command = Command::new(&exe);
        // A regular executable cannot serve as a working directory.
        // This exercises a real failed spawn without looking up a new path.
        if mode == "refuse" {
            command.current_dir(&exe);
        } else {
            command.current_dir(exe.parent().unwrap());
        }
        let child = command
            .env_clear()
            .env(CHILD, mode)
            .args(["--exact", test, "--nocapture"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self::watch(child))
    }

    /// Install the cleanup guard before waiting for any fixture protocol.
    pub(super) fn watch(child: Child) -> Self {
        let (send, first) = sync_channel(1);
        let mut helper = Self {
            child,
            first,
            reader: None,
        };
        let mut pipe = helper.child.stderr.take().unwrap();
        helper.reader = Some(thread::spawn(move || {
            let mut byte = [0];
            let ready = matches!(pipe.read(&mut byte), Ok(1)) && byte == *b"R";
            let _ = send.try_send(ready);
            // A duplicate or any other trailing output is a protocol failure.
            matches!(pipe.read(&mut byte), Ok(0))
        }));
        helper
    }

    pub(super) fn ready(&self) -> bool {
        self.first.recv_timeout(TIMEOUT).unwrap()
    }

    pub(super) fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    pub(super) fn finish(mut self, kill: bool) -> bool {
        if kill {
            assert!(self.running());
            self.child.kill().unwrap();
        } else {
            drop(self.child.stdin.take());
        }
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed() < TIMEOUT, "setup helper did not exit");
            thread::sleep(Duration::from_millis(1));
        };
        let reader = self.reader.take().unwrap();
        while !reader.is_finished() {
            assert!(start.elapsed() < TIMEOUT, "setup helper pipe did not close");
            thread::sleep(Duration::from_millis(1));
        }
        let eof = reader.join().unwrap();
        if kill {
            assert!(!status.success());
        }
        status.success() && eof
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            drop(self.child.stdin.take());
            let _ = self.child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
