//! Background sampling thread.
//!
//! The UI thread never touches `/proc` itself: a dedicated thread collects a
//! snapshot at the configured interval, hands it over through a channel and wakes
//! the UI. Between samples egui sleeps, so an idle Vigil costs close to nothing.

use crate::export::Recording;
use crate::model::Snapshot;
use crate::platform::Collector;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub enum Command {
    SetInterval(Duration),
    SetPaused(bool),
    /// Scan the process list only every N-th refresh (1 = every refresh).
    SetProcessEvery(u32),
    RefreshNow,
    SetRecording(bool),
}

pub enum Event {
    Sample(Arc<Snapshot>),
    RecordingStarted(PathBuf),
    RecordingStopped(PathBuf),
    RecordingFailed(std::io::Error),
}

pub struct Sampler {
    commands: Sender<Command>,
    events: Receiver<Event>,
}

impl Sampler {
    /// Starts the sampler. `wake` is called after each new snapshot (used to repaint the UI).
    pub fn spawn(interval: Duration, paused: bool, wake: impl Fn() + Send + 'static) -> Sampler {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (snap_tx, snap_rx) = mpsc::channel::<Event>();
        std::thread::Builder::new()
            .name("vigil-sampler".into())
            .spawn(move || run(interval, paused, cmd_rx, snap_tx, wake))
            .expect("failed to start sampler thread");
        Sampler {
            commands: cmd_tx,
            events: snap_rx,
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }

    /// Returns all events received since the last call, oldest first.
    pub fn drain(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

fn run(
    mut interval: Duration,
    mut paused: bool,
    commands: Receiver<Command>,
    out: Sender<Event>,
    wake: impl Fn(),
) {
    let mut collector: Option<Collector> = None;
    let mut recording: Option<Recording> = None;
    let mut failures = 0u32;
    let mut process_every: u32 = 1;
    let mut tick: u64 = 0;
    let mut force_processes = true;
    loop {
        if collector.is_none() {
            match catch_unwind(Collector::new) {
                Ok(c) => collector = Some(c),
                Err(_) => {
                    eprintln!("vigil: failed to initialise the system collector");
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            }
        }
        let started = Instant::now();
        let c = collector.as_mut().expect("initialised above");
        // A bug in a collector must never take the whole application down:
        // recover by starting with a fresh collector.
        let with_processes = force_processes || tick.is_multiple_of(process_every.max(1) as u64);
        force_processes = false;
        tick += 1;
        match catch_unwind(AssertUnwindSafe(|| c.sample(with_processes))) {
            Ok(snapshot) => {
                failures = 0;
                if let Some(csv) = &mut recording
                    && let Err(e) = csv.record(&snapshot)
                {
                    recording = None;
                    let _ = out.send(Event::RecordingFailed(e));
                }
                if out.send(Event::Sample(Arc::new(snapshot))).is_err() {
                    return; // UI is gone
                }
                wake();
            }
            Err(_) => {
                failures += 1;
                eprintln!("vigil: sampling failed ({failures}), restarting collector");
                collector = None;
                if failures > 3 {
                    std::thread::sleep(Duration::from_secs(failures.min(30) as u64));
                }
                continue;
            }
        }

        // Wait for the next tick while handling commands.
        let mut deadline = started + interval;
        loop {
            let timeout = if paused {
                Duration::from_secs(3600)
            } else {
                deadline.saturating_duration_since(Instant::now())
            };
            match commands.recv_timeout(timeout) {
                Ok(Command::SetRecording(enabled)) => {
                    let event = if enabled && recording.is_none() {
                        match Recording::start() {
                            Ok(csv) => {
                                let path = csv.path.clone();
                                recording = Some(csv);
                                Event::RecordingStarted(path)
                            }
                            Err(e) => Event::RecordingFailed(e),
                        }
                    } else if !enabled && let Some(csv) = recording.take() {
                        Event::RecordingStopped(csv.path)
                    } else {
                        continue;
                    };
                    let _ = out.send(event);
                    wake();
                }
                Ok(Command::SetInterval(d)) => {
                    interval = d.max(Duration::from_millis(100));
                    deadline = started + interval;
                }
                Ok(Command::SetPaused(p)) => {
                    paused = p;
                    if !paused {
                        break;
                    }
                }
                Ok(Command::SetProcessEvery(n)) => {
                    // Switching to a page with process data should not wait for the next scan.
                    if n < process_every {
                        force_processes = true;
                        process_every = n.max(1);
                        break;
                    }
                    process_every = n.max(1);
                }
                Ok(Command::RefreshNow) => {
                    force_processes = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !paused {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}
