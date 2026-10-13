//! Disk and pipe writes must never stall QUIC's packet-processing tasks.
use std::io::{self, Write};
use std::sync::{Arc, Mutex, mpsc::{self, SyncSender}};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

#[derive(Clone)]
pub struct BackgroundLog(Arc<Worker>);

struct Worker {
    sender: Option<SyncSender<Vec<u8>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    dropped: AtomicU64,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The final owner drains pending records at shutdown, outside live packet handling.
        self.sender.take();
        if let Ok(thread) = self.thread.get_mut()
            && let Some(thread) = thread.take()
        {
            let _ = thread.join();
        }
    }
}

impl BackgroundLog {
    pub fn new(writer: impl Write + Send + 'static, name: &str) -> io::Result<Self> {
        Self::with_capacity(writer, name, 1024)
    }

    fn with_capacity(mut writer: impl Write + Send + 'static, name: &str, capacity: usize) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(capacity);
        let thread = thread::Builder::new().name(name.to_owned()).spawn(move || {
            for record in receiver {
                // Logging failures are non-fatal, as with the former synchronous logger.
                let _ = writer.write_all(&record);
            }
            let _ = writer.flush();
        })?;
        Ok(Self(Arc::new(Worker { sender: Some(sender), thread: Mutex::new(Some(thread)),
                                 dropped: AtomicU64::new(0) })))
    }

    pub fn submit(&self, record: Vec<u8>) {
        // A full queue loses diagnostics instead of blocking gameplay or growing without bound.
        if self.0.sender.as_ref().unwrap().try_send(record).is_err() {
            self.0.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn dropped_records(&self) -> u64 { self.0.dropped.load(Ordering::Relaxed) }

    pub fn record(&self) -> LogRecord { LogRecord { sink: self.clone(), bytes: Vec::new() } }
}

// tracing may format one event through several writes; enqueue it as one complete record.
pub struct LogRecord { sink: BackgroundLog, bytes: Vec<u8> }
impl Write for LogRecord {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
impl Drop for LogRecord {
    fn drop(&mut self) {
        if !self.bytes.is_empty() { self.sink.submit(std::mem::take(&mut self.bytes)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct BlockedWriter {
        started: Option<mpsc::Sender<()>>,
        release: mpsc::Receiver<()>,
        output: Arc<Mutex<Vec<u8>>>,
    }
    impl Write for BlockedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if let Some(started) = self.started.take() {
                started.send(()).unwrap();
                self.release.recv().unwrap();
            }
            self.output.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }

    #[test]
    fn blocked_output_does_not_block_producers_and_drains_in_order() {
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let output = Arc::new(Mutex::new(Vec::new()));
        let log = BackgroundLog::with_capacity(BlockedWriter { started: Some(started), release: wait,
            output: output.clone() }, "blocked-log-test", 1).unwrap();
        log.submit(b"first\n".to_vec());
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let producer = log.clone();
        let (done, completed) = mpsc::channel();
        let producer_thread = thread::spawn(move || {
            producer.submit(b"second\n".to_vec());
            producer.submit(b"overflow\n".to_vec());
            done.send(()).unwrap();
        });
        let completed_while_blocked = completed.recv_timeout(Duration::from_secs(2)).is_ok();
        release.send(()).unwrap();
        producer_thread.join().unwrap();
        assert!(completed_while_blocked, "logging stalled the packet producer");
        assert_eq!(log.dropped_records(), 1);
        drop(log); // Drain worker before checking the result.
        assert_eq!(*output.lock().unwrap(), b"first\nsecond\n");
    }

    #[test]
    fn fragmented_trace_writes_remain_one_record() {
        let output = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> { self.0.lock().unwrap().extend_from_slice(b); Ok(b.len()) }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let log = BackgroundLog::new(Capture(output.clone()), "trace-record-test").unwrap();
        { let mut record = log.record(); record.write_all(b"one ").unwrap(); record.write_all(b"event\n").unwrap(); }
        drop(log);
        assert_eq!(*output.lock().unwrap(), b"one event\n");
    }
}
