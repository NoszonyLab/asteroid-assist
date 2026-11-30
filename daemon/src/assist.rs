//! One run of Home Assistant's Assist: what is said goes up while it is said,
//! the answer comes down as text and as sound.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::{SinkExt as _, StreamExt as _, stream::SplitSink};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use crate::{
    audio::{BYTES_PER_SECOND, Player, Recorder, Recording},
    auth::{Access, Auth},
    mp3,
    net::{Net, Stream},
    origin::Origin,
    problem::Problem,
};

const MESSAGE_LIMIT: usize = 1024 * 1024;
const SPEECH_LIMIT: usize = 8 * 1024 * 1024;
const TTS_PATH: &str = "/api/tts_proxy/";
/// A microphone that has just been opened gives nothing for a moment: samples
/// not beyond this, which is below the noise of any room.
const NOTHING: i16 = 4;
/// After so long it is the sound: there are microphones that cut the noise off.
const NOTHING_LIMIT: usize = BYTES_PER_SECOND;
/// Sound that waits to be sent, from which on it is said to be late.
const LATE: usize = BYTES_PER_SECOND;

#[derive(Clone)]
pub struct Limits {
    pub connect: Duration,
    /// The microphone has to give something.
    pub first_sound: Duration,
    pub recording: Duration,
    /// Without a word, counted from where Home Assistant listens.
    pub silence: Duration,
    pub recognition: Duration,
    pub answer: Duration,
    /// Between two parts of the spoken answer.
    pub speech: Duration,
    /// All of the spoken answer.
    pub speaking: Duration,
    /// For reading a question that is not spoken, at most.
    pub reading: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(8),
            first_sound: Duration::from_secs(3),
            recording: Duration::from_secs(15),
            silence: Duration::from_secs(5),
            recognition: Duration::from_secs(15),
            answer: Duration::from_secs(30),
            speech: Duration::from_secs(10),
            speaking: Duration::from_secs(120),
            reading: Duration::from_secs(8),
        }
    }
}

pub struct Context {
    pub net: Net,
    pub auth: Arc<Auth>,
    pub recorder: Arc<dyn Recorder>,
    pub player: Arc<dyn Player>,
    pub limits: Limits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// The first sound is there.
    Listening,
    /// The microphone is closed.
    Thinking,
    Heard(String),
    Answer(String),
    Speaking,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub conversation: Option<String>,
    /// Home Assistant wants to hear more.
    pub go_on: bool,
}

pub struct Request {
    pub conversation: Option<String>,
    /// Nothing that was said leaves the watch before this is true.
    pub present: watch::Receiver<bool>,
}

pub type Report = Arc<dyn Fn(Progress) + Send + Sync>;

/// Dropping the future closes the microphone, the connection and the sound.
/// `finish` ends the recording, or the spoken answer.
pub async fn run(
    context: &Context,
    request: Request,
    finish: &Notify,
    report: &Report,
) -> Result<Outcome, Problem> {
    let limits = &context.limits;
    let mut voice = Voice::start(context, report)?;
    let player = context.player.clone();
    let muted = tokio::task::spawn_blocking(move || player.muted());
    // A sound system that does not answer does not speak either.
    let muted = matches!(
        timeout(Duration::from_secs(1), muted).await,
        Ok(Ok(true)) | Ok(Err(_)) | Err(_)
    );
    let (socket, origin) = {
        let connect = connect(context, request.present);
        tokio::pin!(connect);
        loop {
            tokio::select! {
                connected = &mut connect => break connected?,
                result = voice.next() => result?,
                () = finish.notified() => voice.close(),
            }
        }
    };
    let (sink, mut socket) = socket.split();
    let mut writer = Writer::start(sink, limits.connect);
    let mut turn = Turn::new(context, origin, report.clone(), request.conversation, muted);
    turn.begin(&writer);
    while !turn.over {
        voice.send(&writer, turn.handler);
        let (end, problem) = turn.deadline(&voice, &writer);
        tokio::select! {
            biased;
            // What Home Assistant says explains why the connection breaks.
            message = socket.next() => turn.message(message, &mut voice, &writer)?,
            result = voice.next(), if voice.open() => result?,
            () = finish.notified() => {
                if voice.open() { voice.close() } else { turn.hush() }
            }
            problem = writer.failed.recv() => return Err(problem.unwrap_or(Problem::Offline)),
            () = sleep_until(end) => {
                // It may have moved while nothing else happened.
                if turn.deadline(&voice, &writer).0 <= Instant::now() {
                    return Err(problem);
                }
            }
        }
    }
    drop((voice, writer, socket));
    if let Some(mut speech) = turn.speech.take() {
        tokio::select! {
            _ = speech.done.recv() => {}
            () = finish.notified() => {}
            () = sleep(limits.speaking) => log::warn!("the spoken answer does not end"),
        }
    } else if turn.outcome.go_on && !turn.hushed {
        let time = Duration::from_millis(1500 + 60 * turn.answer as u64);
        tokio::select! {
            () = sleep(time.min(limits.reading)) => {}
            () = finish.notified() => {}
        }
    }
    Ok(turn.outcome)
}

type Socket = WebSocketStream<Box<dyn Stream>>;

/// Signs in, and waits for the app.
async fn connect(
    context: &Context,
    mut present: watch::Receiver<bool>,
) -> Result<(Socket, Origin), Problem> {
    let connect = async {
        let access = context.auth.access().await?;
        match sign_in(&context.net, &access).await {
            Ok(socket) => Ok((socket, access.origin)),
            Err(Some(problem)) => Err(problem),
            Err(None) => {
                // Not tried again here: the next run gets a new token, or is
                // told that the sign-in is over.
                context.auth.forget_access();
                Err(Problem::SignedOut)
            }
        }
    };
    let connected = timeout(context.limits.connect, connect)
        .await
        .map_err(|_| Problem::Offline)??;
    present
        .wait_for(|present| *present)
        .await
        .map_err(|_| Problem::NoWindow)?;
    Ok(connected)
}

/// `None` is a refused token.
async fn sign_in(net: &Net, access: &Access) -> Result<Socket, Option<Problem>> {
    let origin = &access.origin;
    let stream = net.open(origin).await?;
    let url = format!(
        "{}://{}/api/websocket",
        if origin.secure() { "wss" } else { "ws" },
        origin.name()
    );
    let config = WebSocketConfig::default()
        .max_message_size(Some(MESSAGE_LIMIT))
        .max_frame_size(Some(MESSAGE_LIMIT));
    let (mut socket, _) = client_async_with_config(url, stream, Some(config))
        .await
        .map_err(|error| Some(broken(&error)))?;
    loop {
        let message = hear(socket.next().await)?;
        match message
            .as_ref()
            .and_then(|message| message["type"].as_str())
        {
            Some("auth_required") => {
                say(
                    &mut socket,
                    &json!({ "type": "auth", "access_token": access.token }),
                )
                .await?;
            }
            Some("auth_ok") => return Ok(socket),
            Some("auth_invalid") => return Err(None),
            None if message.is_none() => {}
            _ => return Err(Some(Problem::Protocol)),
        }
    }
}

/// The name of the user, as Home Assistant has it.
pub async fn user_name(net: &Net, access: &Access, limit: Duration) -> Result<String, Problem> {
    timeout(limit, ask_name(net, access))
        .await
        .map_err(|_| Problem::Timeout)?
}

async fn ask_name(net: &Net, access: &Access) -> Result<String, Problem> {
    let mut socket = sign_in(net, access)
        .await
        .map_err(|error| error.unwrap_or(Problem::SignedOut))?;
    say(
        &mut socket,
        &json!({ "id": 1, "type": "auth/current_user" }),
    )
    .await?;
    loop {
        if let Some(message) = hear(socket.next().await)? {
            let name = message["result"]["name"]
                .as_str()
                .ok_or(Problem::Protocol)?;
            return Ok(name.chars().take(64).collect());
        }
    }
}

type Received = Option<Result<Message, tokio_tungstenite::tungstenite::Error>>;

/// Pings and the like are `None`.
fn hear(message: Received) -> Result<Option<Value>, Problem> {
    match message {
        Some(Ok(Message::Text(text))) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| Problem::Protocol),
        Some(Ok(Message::Close(_))) | None => Err(Problem::Offline),
        Some(Ok(_)) => Ok(None),
        Some(Err(error)) => Err(broken(&error)),
    }
}

async fn say(socket: &mut Socket, message: &Value) -> Result<(), Problem> {
    socket
        .send(Message::text(message.to_string()))
        .await
        .map_err(|error| broken(&error))
}

fn broken(error: &tokio_tungstenite::tungstenite::Error) -> Problem {
    log::info!("websocket: {error}");
    Problem::Offline
}

/// Sends while the rest goes on listening to Home Assistant.
struct Writer {
    frames: mpsc::UnboundedSender<Message>,
    failed: mpsc::Receiver<Problem>,
    sent: Arc<Sent>,
    task: tokio::task::JoinHandle<()>,
}

struct Sent {
    /// Bytes that wait.
    waiting: AtomicUsize,
    /// What waits of the sound is not wanted any more.
    skip: AtomicBool,
    /// When something was sent, and when that was late, for the last time.
    times: Mutex<(Instant, Instant)>,
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Writer {
    fn start(mut sink: SplitSink<Socket, Message>, limit: Duration) -> Self {
        let (frames, mut waiting) = mpsc::unbounded_channel::<Message>();
        let (failure, failed) = mpsc::channel(1);
        let now = Instant::now();
        let sent = Arc::new(Sent {
            waiting: AtomicUsize::new(0),
            skip: AtomicBool::new(false),
            times: Mutex::new((now, now)),
        });
        let state = sent.clone();
        let task = tokio::spawn(async move {
            while let Some(frame) = waiting.recv().await {
                let length = frame.len();
                // One byte is the handler alone, the end of the speech.
                let skip = frame.is_binary() && length > 1 && state.skip.load(Ordering::SeqCst);
                if !skip {
                    let problem = match timeout(limit, sink.send(frame)).await {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(broken(&error)),
                        Err(_) => Some(Problem::Offline),
                    };
                    if let Some(problem) = problem {
                        let _ = failure.send(problem).await;
                        return;
                    }
                }
                let before = state.waiting.fetch_sub(length, Ordering::SeqCst);
                let mut times = state.times.lock().unwrap_or_else(PoisonError::into_inner);
                times.0 = Instant::now();
                if before > LATE {
                    times.1 = times.0;
                }
            }
        });
        Self {
            frames,
            failed,
            sent,
            task,
        }
    }

    fn send(&self, frame: Message) {
        self.sent.waiting.fetch_add(frame.len(), Ordering::SeqCst);
        let _ = self.frames.send(frame);
    }

    fn late(&self) -> bool {
        self.sent.waiting.load(Ordering::SeqCst) > LATE
    }

    fn times(&self) -> (Instant, Instant) {
        let times = self.sent.times.lock();
        *times.unwrap_or_else(PoisonError::into_inner)
    }
}

/// The microphone, and what was not given to the writer of it yet.
struct Voice {
    recording: Option<Recording>,
    waiting: VecDeque<Vec<u8>>,
    /// What was left out at the start.
    nothing: usize,
    taken: usize,
    most: usize,
    end: Instant,
    first: Instant,
    ended: bool,
    closed_at: Option<Instant>,
    report: Report,
}

impl Voice {
    fn start(context: &Context, report: &Report) -> Result<Self, Problem> {
        let recording = context.recorder.start().map_err(|error| {
            log::warn!("microphone: {error:#}");
            Problem::Microphone
        })?;
        let limits = &context.limits;
        let now = Instant::now();
        Ok(Self {
            recording: Some(recording),
            waiting: VecDeque::new(),
            nothing: 0,
            taken: 0,
            most: (limits.recording.as_secs_f64() * BYTES_PER_SECOND as f64) as usize,
            end: now + limits.recording,
            first: now + limits.first_sound,
            ended: false,
            closed_at: None,
            report: report.clone(),
        })
    }

    fn open(&self) -> bool {
        self.recording.is_some()
    }

    fn close(&mut self) {
        if self.recording.take().is_some() {
            self.closed_at = Some(Instant::now());
            (self.report)(Progress::Thinking);
        }
    }

    /// Home Assistant has heard enough.
    fn enough(&mut self, writer: &Writer) {
        self.close();
        self.waiting.clear();
        writer.sent.skip.store(true, Ordering::SeqCst);
    }

    /// Takes a piece of sound. Waits for ever once the microphone is closed.
    async fn next(&mut self) -> Result<(), Problem> {
        let Some(recording) = &mut self.recording else {
            return std::future::pending().await;
        };
        let until = if self.taken == 0 {
            self.first.min(self.end)
        } else {
            self.end
        };
        tokio::select! {
            sound = recording.sound.recv() => match sound {
                Some(mut sound) => {
                    if self.taken == 0 {
                        let left_out = match start_of(&sound) {
                            Some(start) => start,
                            None if self.nothing >= NOTHING_LIMIT => 0,
                            None => sound.len(),
                        };
                        self.nothing += left_out;
                        sound.drain(..left_out);
                        if sound.is_empty() {
                            return Ok(());
                        }
                        (self.report)(Progress::Listening);
                    }
                    sound.truncate(self.most - self.taken);
                    self.taken += sound.len();
                    self.waiting.push_back(sound);
                    if self.taken >= self.most {
                        self.close();
                    }
                }
                // Half a sentence could be another command.
                None => return Err(Problem::Microphone),
            },
            () = sleep_until(until) => {
                if self.taken == 0 {
                    log::warn!("microphone: no sound");
                    return Err(Problem::Microphone);
                }
                self.close();
            }
        }
        Ok(())
    }

    fn send(&mut self, writer: &Writer, handler: Option<u8>) {
        let Some(handler) = handler else {
            return;
        };
        let frame = |sound: &[u8]| {
            let mut frame = Vec::with_capacity(1 + sound.len());
            frame.push(handler);
            frame.extend_from_slice(sound);
            Message::binary(frame)
        };
        while let Some(sound) = self.waiting.pop_front() {
            if !sound.is_empty() {
                writer.send(frame(&sound));
            }
        }
        if !self.open() && !self.ended {
            self.ended = true;
            writer.send(frame(&[]));
        }
    }
}

/// Where the sound starts, in bytes.
fn start_of(sound: &[u8]) -> Option<usize> {
    sound
        .chunks_exact(2)
        .position(|two| {
            i16::from_le_bytes([two[0], two[1]]).unsigned_abs() > NOTHING.unsigned_abs()
        })
        .map(|sample| sample * 2)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Starting,
    Listening,
    Hearing,
    Recognised,
    Answered,
}

struct Speech {
    /// Closed when it has been heard.
    done: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    fetch: tokio::task::JoinHandle<()>,
}

impl Drop for Speech {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.fetch.abort();
    }
}

struct Turn<'a> {
    context: &'a Context,
    origin: Origin,
    report: Report,
    stage: Stage,
    since: Instant,
    handler: Option<u8>,
    tts: Option<String>,
    speech: Option<Speech>,
    hushed: bool,
    conversation: Option<String>,
    muted: bool,
    /// Of the command whose events count.
    id: u64,
    /// Characters of the answer.
    answer: usize,
    outcome: Outcome,
    over: bool,
}

impl<'a> Turn<'a> {
    fn new(
        context: &'a Context,
        origin: Origin,
        report: Report,
        conversation: Option<String>,
        muted: bool,
    ) -> Self {
        Self {
            context,
            origin,
            report,
            stage: Stage::Starting,
            since: Instant::now(),
            handler: None,
            tts: None,
            speech: None,
            hushed: false,
            conversation,
            muted,
            id: 0,
            answer: 0,
            outcome: Outcome::default(),
            over: false,
        }
    }

    fn begin(&mut self, writer: &Writer) {
        self.id += 1;
        self.enter(Stage::Starting);
        let command = json!({
            "id": self.id,
            "type": "assist_pipeline/run",
            "start_stage": "stt",
            "end_stage": if self.muted { "intent" } else { "tts" },
            "input": { "sample_rate": crate::audio::RATE },
            "conversation_id": self.conversation,
            "timeout": 60,
        });
        writer.send(Message::text(command.to_string()));
    }

    fn enter(&mut self, stage: Stage) {
        self.stage = stage;
        self.since = Instant::now();
    }

    fn deadline(&self, voice: &Voice, writer: &Writer) -> (Instant, Problem) {
        let limits = &self.context.limits;
        let (sent, late) = writer.times();
        // The end of the recording is the voice's own.
        let closed = voice.closed_at.unwrap_or(voice.end);
        let closed = closed.max(self.since).max(sent);
        match self.stage {
            Stage::Starting => (self.since + limits.connect, Problem::Timeout),
            // Home Assistant cannot have heard what is still on its way.
            Stage::Listening if voice.open() && !writer.late() => {
                (self.since.max(late) + limits.silence, Problem::NoSpeech)
            }
            Stage::Listening | Stage::Hearing => (closed + limits.recognition, Problem::Timeout),
            Stage::Recognised => (self.since + limits.answer, Problem::Timeout),
            Stage::Answered => (self.since + limits.recognition, Problem::Timeout),
        }
    }

    /// Nothing that is not heard yet: that would be to lose the answer.
    fn hush(&mut self) {
        if self.speech.take().is_some() {
            self.hushed = true;
        }
    }

    fn message(
        &mut self,
        message: Received,
        voice: &mut Voice,
        writer: &Writer,
    ) -> Result<(), Problem> {
        let Some(message) = hear(message)? else {
            return Ok(());
        };
        if message["id"].as_u64() != Some(self.id) {
            return Ok(());
        }
        match message["type"].as_str() {
            Some("result") if message["success"] == json!(false) => {
                let code = message["error"]["code"].as_str();
                // A pipeline may have no voice: then the text will do.
                if code == Some("validation-error") && !self.muted {
                    self.muted = true;
                    self.begin(writer);
                    return Ok(());
                }
                Err(refused(code))
            }
            Some("event") => self.event(&message["event"], voice, writer),
            _ => Ok(()),
        }
    }

    fn event(&mut self, event: &Value, voice: &mut Voice, writer: &Writer) -> Result<(), Problem> {
        let data = &event["data"];
        match event["type"].as_str().unwrap_or_default() {
            "run-start" => {
                let handler = data["runner_data"]["stt_binary_handler_id"].as_u64();
                self.handler = Some(
                    handler
                        .and_then(|id| u8::try_from(id).ok())
                        .ok_or(Problem::Protocol)?,
                );
                self.keep_conversation(&data["conversation_id"]);
                self.keep_tts(&data["tts_output"]);
                self.enter(Stage::Listening);
            }
            // An engine that finds the end by itself tells nothing of it.
            "stt-start" if data["audio_processing"]["requires_external_vad"] == json!(false) => {
                self.enter(Stage::Hearing);
            }
            "stt-vad-start" => self.enter(Stage::Hearing),
            "stt-vad-end" => voice.enough(writer),
            "stt-end" => {
                // Some engines end by themselves, without the event before.
                voice.enough(writer);
                self.enter(Stage::Recognised);
                if let Some(text) = data["stt_output"]["text"].as_str() {
                    (self.report)(Progress::Heard(text.trim().to_string()));
                }
            }
            "intent-progress" => {
                // It is being written; Home Assistant has a limit for that.
                self.enter(Stage::Recognised);
                if data["tts_start_streaming"] == json!(true) {
                    self.speak();
                }
            }
            "intent-end" => {
                self.enter(Stage::Answered);
                let output = &data["intent_output"];
                self.keep_conversation(&output["conversation_id"]);
                self.outcome.go_on = output["continue_conversation"] == json!(true);
                if let Some(text) = output["response"]["speech"]["plain"]["speech"].as_str() {
                    self.answer = text.chars().count();
                    (self.report)(Progress::Answer(text.trim().to_string()));
                }
            }
            "tts-end" => {
                self.keep_tts(&data["tts_output"]);
                self.speak();
            }
            "run-end" => {
                voice.enough(writer);
                if self.stage != Stage::Answered {
                    return Err(Problem::Assist);
                }
                self.over = true;
            }
            "error" => return Err(refused(data["code"].as_str())),
            _ => {}
        }
        Ok(())
    }

    fn keep_conversation(&mut self, id: &Value) {
        if let Some(id) = id.as_str() {
            self.outcome.conversation = Some(id.to_string());
        }
    }

    fn keep_tts(&mut self, output: &Value) {
        if output["mime_type"]
            .as_str()
            .is_some_and(|mime| mime != "audio/mpeg")
        {
            log::warn!("the answer is not an MP3");
            self.tts = None;
        } else if let Some(url) = output["url"].as_str() {
            self.tts = tts_path(url);
        }
    }

    fn speak(&mut self) {
        if self.speech.is_some() || self.hushed {
            return;
        }
        let Some(path) = self.tts.clone() else {
            return;
        };
        let (done, waiting) = mpsc::channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let (net, origin) = (self.context.net.clone(), self.origin.clone());
        let (player, limits) = (self.context.player.clone(), self.context.limits.clone());
        let (report, stopped) = (self.report.clone(), stop.clone());
        let fetch = tokio::spawn(async move {
            // The text is on the screen: a failure here is none of the run.
            if let Err(problem) =
                fetch(&net, &origin, &path, player, &limits, report, stopped).await
            {
                log::info!("spoken answer: {problem}");
            }
            drop(done);
        });
        self.speech = Some(Speech {
            done: waiting,
            stop,
            fetch,
        });
    }
}

async fn fetch(
    net: &Net,
    origin: &Origin,
    path: &str,
    player: Arc<dyn Player>,
    limits: &Limits,
    report: Report,
    stop: Arc<AtomicBool>,
) -> Result<(), Problem> {
    // The answer starts when the text it says is there.
    let mut answer = timeout(limits.answer, net.get(origin, path))
        .await
        .map_err(|_| Problem::Timeout)??;
    if answer.status() != 200 {
        return Err(Problem::Protocol);
    }
    let (parts, incoming) = mpsc::channel::<Bytes>(16);
    let heard = Mutex::new(Some(report));
    let playing = tokio::task::spawn_blocking(move || {
        mp3::play(mp3::Incoming::new(incoming), &*player, &stop, || {
            if let Some(report) = heard.lock().ok().and_then(|mut report| report.take()) {
                report(Progress::Speaking);
            }
        })
    });
    let mut length = 0;
    let mut broken = Ok(());
    loop {
        let wait = if length == 0 {
            limits.answer
        } else {
            limits.speech
        };
        let frame = match timeout(wait, answer.frame()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(_))) => {
                broken = Err(Problem::Offline);
                break;
            }
            Ok(None) => break,
            Err(_) => {
                broken = Err(Problem::Timeout);
                break;
            }
        };
        if let Ok(part) = frame.into_data() {
            length += part.len();
            if length > SPEECH_LIMIT {
                broken = Err(Problem::Protocol);
                break;
            }
            // The player has gone if this fails.
            if parts.send(part).await.is_err() {
                break;
            }
        }
    }
    drop(parts);
    match playing.await {
        Ok(Ok(())) => broken,
        Ok(Err(error)) => {
            log::warn!("player: {error:#}");
            broken
        }
        Err(_) => Err(Problem::Protocol),
    }
}

/// Only the path counts, and only one of Home Assistant's spoken answers: it
/// is asked of the Home Assistant of the sign-in, whatever the address says.
fn tts_path(url: &str) -> Option<String> {
    let path = match url.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/')?..],
        None => url,
    };
    let name = path.strip_prefix(TTS_PATH)?;
    let fine = !name.is_empty()
        && name.len() <= 256
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte));
    fine.then(|| path.to_string())
}

fn refused(code: Option<&str>) -> Problem {
    match code {
        Some("stt-no-text-recognized") => Problem::NoSpeech,
        Some("timeout") => Problem::Timeout,
        Some("unauthorized" | "intent-unauthorized") => Problem::Denied,
        code => {
            let plain = |code: &&str| {
                code.len() <= 64
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || b"-_".contains(&byte))
            };
            log::warn!(
                "Home Assistant: {}",
                code.filter(plain).unwrap_or("an error")
            );
            Problem::Assist
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_spoken_answers_are_fetched() {
        for (url, path) in [
            (
                "/api/tts_proxy/a-b_C1.mp3",
                Some("/api/tts_proxy/a-b_C1.mp3"),
            ),
            (
                "https://elsewhere.example/api/tts_proxy/a.mp3",
                Some("/api/tts_proxy/a.mp3"),
            ),
            ("https://elsewhere.example", None),
            ("/api/states", None),
            ("/api/tts_proxy/", None),
            ("/api/tts_proxy/../states", None),
            ("/api/tts_proxy/..", None),
            ("/api/tts_proxy/a/b", None),
            ("/api/tts_proxy/a?b", None),
            ("/api/tts_proxy/a\r\nX: y", None),
        ] {
            assert_eq!(tts_path(url).as_deref(), path, "{url:?}");
        }
    }

    #[tokio::test]
    async fn a_connection_that_takes_nothing_is_late_and_then_lost() {
        let (here, _there) = tokio::io::duplex(1024);
        let stream: Box<dyn Stream> = Box::new(here);
        let role = tokio_tungstenite::tungstenite::protocol::Role::Client;
        let socket = WebSocketStream::from_raw_socket(stream, role, None).await;
        let (sink, _stream) = socket.split();
        let mut writer = Writer::start(sink, Duration::from_millis(200));
        for _ in 0..4 {
            writer.send(Message::binary(vec![0; LATE / 2]));
        }
        assert!(writer.late());
        assert_eq!(writer.failed.recv().await, Some(Problem::Offline));
    }
}
