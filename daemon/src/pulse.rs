//! Sound through PulseAudio.
//!
//! Every recording and every answer has a connection of its own, in a thread of
//! its own that looks at its stop every few milliseconds: PulseAudio may start
//! again, or hang, at any time.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use libpulse_binding::{
    context::{Context, FlagSet as ContextFlags, State as ContextState},
    def::{BufferAttr, Retval},
    mainloop::standard::Mainloop,
    operation::State as OperationState,
    sample::{Format, Spec},
    stream::{FlagSet, PeekResult, SeekMode, State as StreamState, Stream},
    time::MicroSeconds,
};
use tokio::sync::mpsc;

use crate::audio::{self, Player, Recorder, Recording, Sink};

const CONNECT: Duration = Duration::from_secs(3);
const ASK: Duration = Duration::from_millis(800);
/// What PulseAudio plays to when there is nothing to play to.
const NOBODY: &str = "auto_null";
/// How often the stop is looked at.
const STEP: MicroSeconds = MicroSeconds(20_000);
/// How much of the microphone comes at once.
const PIECE: u32 = audio::BYTES_PER_SECOND as u32 / 50;

#[derive(Clone, Default)]
pub struct Pulse {
    /// Another one than that of the user.
    pub server: Option<String>,
}

/// Closes the microphone when it is dropped.
struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Recorder for Pulse {
    fn start(&self) -> anyhow::Result<Recording> {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, sound) = mpsc::unbounded_channel();
        let (server, stopped) = (self.server.clone(), stop.clone());
        std::thread::Builder::new()
            .name("microphone".into())
            .spawn(move || {
                if let Err(error) = record(server.as_deref(), &sender, &stopped) {
                    log::warn!("microphone: {error:#}");
                }
            })?;
        Ok(Recording {
            sound,
            guard: Box::new(Guard(stop)),
        })
    }
}

impl Player for Pulse {
    fn muted(&self) -> bool {
        match muted(self.server.as_deref()) {
            Ok(muted) => muted,
            Err(error) => {
                // What cannot be asked cannot be played to either.
                log::warn!("sound: {error:#}");
                true
            }
        }
    }

    fn open(&self, rate: u32, channels: u8, stop: &AtomicBool) -> anyhow::Result<Box<dyn Sink>> {
        Ok(Box::new(Speaker::open(
            self.server.as_deref(),
            rate,
            channels,
            stop,
        )?))
    }
}

struct Connection {
    // Dropped before the main loop it lives in.
    context: Context,
    mainloop: Mainloop,
}

impl Connection {
    fn open(server: Option<&str>, end: Instant, stop: &AtomicBool) -> anyhow::Result<Self> {
        let mainloop = Mainloop::new().context("no main loop")?;
        let mut context = Context::new(&mainloop, "Assist").context("no context")?;
        context.connect(server, ContextFlags::NOAUTOSPAWN, None)?;
        let mut connection = Self { context, mainloop };
        loop {
            match connection.context.get_state() {
                ContextState::Ready => return Ok(connection),
                ContextState::Failed | ContextState::Terminated => bail!("PulseAudio is not there"),
                _ => connection.wait(end, stop)?,
            }
        }
    }

    /// Lets PulseAudio talk, for one step at most.
    fn step(&mut self) -> anyhow::Result<()> {
        self.mainloop.prepare(Some(STEP))?;
        self.mainloop.poll()?;
        self.mainloop.dispatch()?;
        match self.context.get_state() {
            ContextState::Failed | ContextState::Terminated => bail!("PulseAudio has gone"),
            _ => Ok(()),
        }
    }

    fn wait(&mut self, end: Instant, stop: &AtomicBool) -> anyhow::Result<()> {
        if stop.load(Ordering::SeqCst) {
            bail!("stopped");
        }
        if Instant::now() > end {
            bail!("PulseAudio does not answer");
        }
        self.step()
    }

    fn ready(&mut self, stream: &Stream, stop: &AtomicBool) -> anyhow::Result<()> {
        let end = Instant::now() + CONNECT;
        loop {
            match stream.get_state() {
                StreamState::Ready => return Ok(()),
                StreamState::Failed | StreamState::Terminated => bail!("PulseAudio refuses"),
                _ => self.wait(end, stop)?,
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.context.disconnect();
        self.mainloop.quit(Retval(0));
    }
}

fn record(
    server: Option<&str>,
    sender: &mpsc::UnboundedSender<Vec<u8>>,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let stopped = || stop.load(Ordering::SeqCst);
    let mut connection = match Connection::open(server, Instant::now() + CONNECT, stop) {
        Err(_) if stopped() => return Ok(()),
        connection => connection?,
    };
    let source = names(&mut connection, Instant::now() + CONNECT, stop)?
        .source
        .context("no source")?;
    if source.ends_with(".monitor") {
        bail!("there is no microphone");
    }
    let spec = Spec {
        format: Format::S16le,
        channels: 1,
        rate: audio::RATE,
    };
    let mut stream =
        Stream::new(&mut connection.context, "Assist", &spec, None).context("no stream")?;
    let buffer = BufferAttr {
        maxlength: u32::MAX,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: PIECE,
    };
    stream.connect_record(
        Some(&source),
        Some(&buffer),
        FlagSet::ADJUST_LATENCY | FlagSet::DONT_MOVE,
    )?;
    let result = connection.ready(&stream, stop).and_then(|()| {
        while !stopped() {
            connection.step()?;
            if stream.get_state() != StreamState::Ready {
                bail!("the microphone has gone");
            }
            loop {
                let piece = match stream.peek()? {
                    PeekResult::Empty => break,
                    PeekResult::Hole(_) => None,
                    PeekResult::Data(data) => Some(data.to_vec()),
                };
                stream.discard()?;
                if let Some(piece) = piece
                    && (stopped() || sender.send(piece).is_err())
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    });
    let _ = stream.disconnect();
    let _ = connection.mainloop.iterate(false);
    if stopped() { Ok(()) } else { result }
}

#[derive(Clone, Default)]
struct Names {
    source: Option<String>,
    sink: Option<String>,
}

fn names(connection: &mut Connection, end: Instant, stop: &AtomicBool) -> anyhow::Result<Names> {
    let found = Rc::new(Cell::new(None));
    let answer = found.clone();
    let operation = connection
        .context
        .introspect()
        .get_server_info(move |info| {
            answer.set(Some(Names {
                source: info.default_source_name.as_ref().map(ToString::to_string),
                sink: info.default_sink_name.as_ref().map(ToString::to_string),
            }));
        });
    while operation.get_state() == OperationState::Running {
        connection.wait(end, stop)?;
    }
    found.take().context("PulseAudio does not say")
}

fn muted(server: Option<&str>) -> anyhow::Result<bool> {
    let late = Arc::new(AtomicBool::new(false));
    let end = Instant::now() + ASK;
    let mut connection = Connection::open(server, end, &late)?;
    let sink = names(&mut connection, end, &late)?
        .sink
        .context("no sink")?;
    if sink == NOBODY {
        return Ok(true);
    }
    let found = Rc::new(Cell::new(None));
    let answer = found.clone();
    let operation = connection
        .context
        .introspect()
        .get_sink_info_by_name(&sink, move |info| {
            if let libpulse_binding::callbacks::ListResult::Item(info) = info {
                answer.set(Some(info.mute || info.volume.is_muted()));
            }
        });
    while operation.get_state() == OperationState::Running {
        connection.wait(end, &late)?;
    }
    found.take().context("PulseAudio does not say")
}

struct Speaker {
    // Dropped before the connection it lives in.
    stream: Stream,
    connection: Connection,
}

impl Speaker {
    fn open(
        server: Option<&str>,
        rate: u32,
        channels: u8,
        stop: &AtomicBool,
    ) -> anyhow::Result<Self> {
        let mut connection = Connection::open(server, Instant::now() + CONNECT, stop)?;
        let spec = Spec {
            format: Format::S16le,
            channels,
            rate,
        };
        if !spec.is_valid() {
            bail!("not a format to play");
        }
        let mut stream =
            Stream::new(&mut connection.context, "Assist", &spec, None).context("no stream")?;
        let second = rate * u32::from(channels) * 2;
        let buffer = BufferAttr {
            maxlength: u32::MAX,
            // What is heard late: the network may stutter.
            tlength: second,
            prebuf: second / 2,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        stream.connect_playback(None, Some(&buffer), FlagSet::NOFLAGS, None, None)?;
        connection.ready(&stream, stop)?;
        Ok(Self { stream, connection })
    }

    fn step(&mut self) -> anyhow::Result<()> {
        self.connection.step()?;
        if self.stream.get_state() != StreamState::Ready {
            bail!("the sound has gone");
        }
        Ok(())
    }
}

impl Sink for Speaker {
    fn write(&mut self, samples: &[i16], stop: &AtomicBool) -> anyhow::Result<()> {
        let data: Vec<u8> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let mut rest = data.as_slice();
        while !rest.is_empty() && !stop.load(Ordering::SeqCst) {
            let room = self.stream.writable_size().context("no room")? & !3;
            if room == 0 {
                self.step()?;
                continue;
            }
            let (now, later) = rest.split_at(room.min(rest.len()));
            self.stream.write_copy(now, 0, SeekMode::Relative)?;
            rest = later;
        }
        Ok(())
    }

    fn drain(&mut self, stop: &AtomicBool) -> anyhow::Result<()> {
        let operation = self.stream.drain(None);
        while operation.get_state() == OperationState::Running && !stop.load(Ordering::SeqCst) {
            self.step()?;
        }
        Ok(())
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // What has not been heard is not heard any more.
        let _ = self.stream.disconnect();
        let _ = self.connection.mainloop.iterate(false);
    }
}

#[cfg(test)]
#[path = "pulse_tests.rs"]
mod tests;
