use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use khive_storage::StorageResult;

pub(super) struct Deadline {
    stop: Arc<(Mutex<bool>, Condvar)>,
    watcher: Option<JoinHandle<()>>,
}

impl Deadline {
    pub(super) fn start(conn: &rusqlite::Connection, deadline: Instant) -> StorageResult<Self> {
        let interrupt = conn.get_interrupt_handle();
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let watcher = std::thread::Builder::new()
            .name("database-copy-deadline".into())
            .spawn(move || {
                let (lock, wake) = &*signal;
                let mut stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
                while !*stopped {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        interrupt.interrupt();
                        break;
                    }
                    let (next, _) = wake
                        .wait_timeout(stopped, remaining)
                        .unwrap_or_else(|error| error.into_inner());
                    stopped = next;
                }
            })
            .map_err(super::driver)?;
        Ok(Self {
            stop,
            watcher: Some(watcher),
        })
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_all();
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}
