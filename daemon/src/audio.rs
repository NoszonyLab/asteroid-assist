//! Sound in and out, as the rest sees it.

use std::sync::atomic::AtomicBool;

use tokio::sync::mpsc;

/// What Home Assistant takes: 16 bit, little endian, one channel.
pub const RATE: u32 = 16_000;
pub const BYTES_PER_SECOND: usize = RATE as usize * 2;

pub trait Recorder: Send + Sync {
    /// Opens the microphone, without waiting for it. One that fails gives nothing
    /// and ends.
    fn start(&self) -> anyhow::Result<Recording>;
}

/// The microphone is open as long as this exists.
pub struct Recording {
    pub sound: mpsc::UnboundedReceiver<Vec<u8>>,
    /// Closes the microphone when it is dropped.
    #[allow(dead_code)]
    pub guard: Box<dyn Send + Sync>,
}

/// Called from threads that may block.
pub trait Player: Send + Sync {
    fn muted(&self) -> bool;
    fn open(&self, rate: u32, channels: u8, stop: &AtomicBool) -> anyhow::Result<Box<dyn Sink>>;
}

/// Dropping it throws away what has not been heard.
pub trait Sink {
    /// Waits for room, or until `stop` is set.
    fn write(&mut self, samples: &[i16], stop: &AtomicBool) -> anyhow::Result<()>;
    /// Waits until everything has been heard, or `stop` is set.
    fn drain(&mut self, stop: &AtomicBool) -> anyhow::Result<()>;
}
