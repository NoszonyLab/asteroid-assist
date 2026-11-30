//! Plays an MP3 while it arrives.

use std::{
    io::{self, Read},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, bail};
use bytes::{Buf as _, Bytes};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::DecoderOptions,
    errors::Error,
    formats::FormatOptions,
    io::{MediaSourceStream, ReadOnlySource},
    meta::MetadataOptions,
    probe::Hint,
};
use tokio::sync::mpsc;

use crate::audio::{Player, Sink};

/// Parts as they come from the network. A connection that breaks is an end like
/// any other: what came before is heard.
pub struct Incoming {
    parts: mpsc::Receiver<Bytes>,
    now: Bytes,
}

impl Incoming {
    pub fn new(parts: mpsc::Receiver<Bytes>) -> Self {
        Self {
            parts,
            now: Bytes::new(),
        }
    }
}

impl Read for Incoming {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.now.is_empty() {
            match self.parts.blocking_recv() {
                Some(part) => self.now = part,
                None => return Ok(0),
            }
        }
        let length = out.len().min(self.now.len());
        self.now.copy_to_slice(&mut out[..length]);
        Ok(length)
    }
}

/// Blocks until it has been heard, or `stop` is set.
pub fn play(
    sound: impl Read + Send + Sync + 'static,
    player: &dyn Player,
    stop: &Arc<AtomicBool>,
    heard: impl FnOnce(),
) -> anyhow::Result<()> {
    let stream = MediaSourceStream::new(Box::new(ReadOnlySource::new(sound)), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("not an MP3")?
        .format;
    let track = format.default_track().context("no sound in it")?;
    let id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut sink: Option<(u32, u8, Box<dyn Sink>)> = None;
    let mut heard = Some(heard);
    while !stop.load(Ordering::Relaxed) {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let sound = match decoder.decode(&packet) {
            Ok(sound) => sound,
            Err(Error::DecodeError(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let spec = *sound.spec();
        let channels = u8::try_from(spec.channels.count())?;
        if sink.is_none() {
            sink = Some((spec.rate, channels, player.open(spec.rate, channels, stop)?));
        }
        let (rate, count, out) = sink.as_mut().context("no sink")?;
        if (*rate, *count) != (spec.rate, channels) {
            bail!("the sound changes its format");
        }
        let mut samples = SampleBuffer::<i16>::new(sound.capacity() as u64, spec);
        samples.copy_interleaved_ref(sound);
        out.write(samples.samples(), stop)?;
        if !stop.load(Ordering::Relaxed)
            && let Some(heard) = heard.take()
        {
            heard();
        }
    }
    match sink {
        Some((_, _, mut out)) if !stop.load(Ordering::Relaxed) => out.drain(stop),
        _ => Ok(()),
    }
}
