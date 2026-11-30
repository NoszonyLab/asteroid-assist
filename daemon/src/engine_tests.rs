//! Against a Home Assistant and a PulseAudio that are made up here.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::RootCertStore;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

use super::*;
use crate::{
    assist::Limits,
    audio::{Player, Recorder, Recording, Sink},
    auth::{Auth, challenge},
    net::Net,
    store::{Credentials, Store, tests::directory},
};

const HANDLER: u8 = 7;
const TONE: &[u8] = include_bytes!("../tests-data/tone.mp3");
const REFRESH: &str = "refresh-SECRET";
const ACCESS: &str = "access-SECRET";
const CODE: &str = "code-SECRET";

// ---------------------------------------------------------------- PulseAudio

#[derive(Default)]
struct Sound {
    open: AtomicUsize,
    starts: AtomicUsize,
    broken: AtomicBool,
    silent: AtomicBool,
    /// Breaks after some pieces.
    breaks: AtomicBool,
    /// Pieces of nothing at the start.
    gap: AtomicUsize,
    muted: AtomicBool,
    played: AtomicUsize,
    drained: AtomicUsize,
    /// Every piece takes a while.
    slow: AtomicBool,
    stuck: AtomicBool,
}

struct Microphone(Arc<Sound>);

impl Drop for Microphone {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Fake(Arc<Sound>);

impl Recorder for Fake {
    fn start(&self) -> anyhow::Result<Recording> {
        if self.0.broken.load(Ordering::SeqCst) {
            anyhow::bail!("broken");
        }
        self.0.open.fetch_add(1, Ordering::SeqCst);
        self.0.starts.fetch_add(1, Ordering::SeqCst);
        let (sender, sound) = mpsc::unbounded_channel();
        let silent = self.0.silent.load(Ordering::SeqCst);
        let breaks = self.0.breaks.load(Ordering::SeqCst);
        let gap = self.0.gap.load(Ordering::SeqCst);
        let feed = tokio::spawn(async move {
            // Nothing at first, with the dither of the converter.
            for _ in 0..gap {
                if sender.send([1, 0, 255, 255].repeat(80)).is_err() {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
            // Every piece says which it is.
            for number in 0..if breaks { 3 } else { u16::MAX - 100 } {
                if !silent
                    && sender
                        .send((number + 100).to_le_bytes().repeat(160))
                        .is_err()
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        });
        struct Guard(#[allow(dead_code)] Microphone, JoinHandle<()>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.1.abort();
            }
        }
        Ok(Recording {
            sound,
            guard: Box::new(Guard(Microphone(self.0.clone()), feed)),
        })
    }
}

struct Speaker(Arc<Sound>);

impl Player for Speaker {
    fn muted(&self) -> bool {
        self.0.muted.load(Ordering::SeqCst)
    }
    fn open(&self, rate: u32, channels: u8, _: &AtomicBool) -> anyhow::Result<Box<dyn Sink>> {
        assert_eq!((rate, channels), (44100, 1));
        Ok(Box::new(Out(self.0.clone())))
    }
}

struct Out(Arc<Sound>);

impl Sink for Out {
    fn write(&mut self, samples: &[i16], _: &AtomicBool) -> anyhow::Result<()> {
        if self.0.slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.0.stuck.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1500));
        }
        self.0.played.fetch_add(samples.len(), Ordering::SeqCst);
        Ok(())
    }
    fn drain(&mut self, _: &AtomicBool) -> anyhow::Result<()> {
        self.0.drained.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

// ------------------------------------------------------------------ the watch

#[derive(Default)]
struct Wrist {
    buzzes: Mutex<Vec<Buzz>>,
    awake: AtomicBool,
    /// How often the watch was let go to sleep: at the end of every run.
    ends: AtomicUsize,
    launches: AtomicUsize,
    wifi: AtomicBool,
}

impl Host for Wrist {
    fn buzz(&self, buzz: Buzz) {
        self.buzzes.lock().unwrap().push(buzz);
    }
    fn awake(&self, awake: bool) {
        self.awake.store(awake, Ordering::SeqCst);
        if !awake {
            self.ends.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn launch_app(&self) {
        self.launches.fetch_add(1, Ordering::SeqCst);
    }
    fn wifi(&self) -> Option<IpAddr> {
        self.wifi
            .load(Ordering::SeqCst)
            .then_some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }
}

// ------------------------------------------------------------- Home Assistant

type Socket = WebSocketStream<TcpStream>;

/// What the fake does, and what it has seen.
#[derive(Default)]
struct Home {
    /// Status and body of the next answers to /auth/token, in turn; then good.
    tokens: Mutex<Vec<(u16, Value)>>,
    refuse: AtomicBool,
    posts: Mutex<Vec<(String, String)>>,
    commands: Mutex<Vec<Value>>,
    /// The sound it got, without the handler.
    sound: Mutex<Vec<u8>>,
    ends: AtomicUsize,
    gets: Mutex<Vec<String>>,
    sockets: AtomicUsize,
    /// Before the websocket is answered.
    delay: Mutex<Duration>,
    closed: AtomicUsize,
    /// Cuts the spoken answer after so many bytes.
    cut: AtomicUsize,
    /// Before a request is answered.
    post_delay: Mutex<Duration>,
}

impl Home {
    fn sound_length(&self) -> usize {
        self.sound.lock().unwrap().len()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Script {
    /// Hears 5 pieces, ends the speech, answers.
    Good,
    /// The same, and wants more the first time.
    GoOn,
    /// Never hears a word.
    Silence,
    /// Hears all until the watch ends it.
    Patient,
    /// No text in it.
    Unclear,
    /// The spoken answer is somewhere else.
    Elsewhere,
    /// The text is spoken while it is written.
    Streaming,
    /// Closes the connection when it comes to this event.
    Lost(&'static str),
    /// The engine hears the end by itself, after more than the silence.
    OwnEnd,
    /// The pipeline has no voice.
    NoVoice,
    /// And it asks.
    NoVoiceGoOn,
    /// The run ends without an answer.
    Nothing,
    /// Says nothing more after this event.
    Stuck(&'static str),
}

async fn home(script: Script) -> (SocketAddr, Arc<Home>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let home = Arc::new(Home::default());
    let seen = home.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(connection(stream, seen.clone(), script));
        }
    });
    (address, home)
}

async fn connection(mut stream: TcpStream, home: Arc<Home>, script: Script) {
    let mut head = [0; 2048];
    let length = stream.peek(&mut head).await.unwrap();
    let head = String::from_utf8_lossy(&head[..length]).into_owned();
    if head.starts_with("GET /api/websocket ") {
        let delay = *home.delay.lock().unwrap();
        sleep(delay).await;
        let Ok(socket) = accept_async(stream).await else {
            return;
        };
        home.sockets.fetch_add(1, Ordering::SeqCst);
        let _ = websocket(socket, &home, script).await;
        home.closed.fetch_add(1, Ordering::SeqCst);
        return;
    }
    let mut request = Vec::new();
    let body = loop {
        let mut part = [0; 2048];
        let length = stream.read(&mut part).await.unwrap();
        if length == 0 {
            return;
        }
        request.extend_from_slice(&part[..length]);
        let text = String::from_utf8_lossy(&request).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        if body.len() >= length {
            break body.to_string();
        }
    };
    let path = head.split(' ').nth(1).unwrap().to_string();
    if head.starts_with("GET ") {
        home.gets.lock().unwrap().push(path);
        let cut = home.cut.load(Ordering::SeqCst);
        let sent = if cut > 0 { &TONE[..cut] } else { TONE };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\n\r\n",
            TONE.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(sent).await;
        return;
    }
    home.posts
        .lock()
        .unwrap()
        .push((path.clone(), body.clone()));
    let delay = *home.post_delay.lock().unwrap();
    sleep(delay).await;
    let mut answer = (200, json!({}));
    if path == "/auth/token" {
        let mut tokens = home.tokens.lock().unwrap();
        answer = if tokens.is_empty() {
            let mut good =
                json!({ "access_token": ACCESS, "token_type": "Bearer", "expires_in": 1800 });
            if body.contains("authorization_code") {
                good["refresh_token"] = json!(REFRESH);
            }
            (200, good)
        } else {
            tokens.remove(0)
        };
    }
    let text = answer.1.to_string();
    let reply = format!(
        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
        answer.0,
        text.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
}

async fn tell(socket: &mut Socket, message: Value) -> Option<()> {
    socket.send(Message::text(message.to_string())).await.ok()
}

async fn ask(socket: &mut Socket) -> Option<Value> {
    loop {
        match socket.next().await?.ok()? {
            Message::Text(text) => return serde_json::from_str(&text).ok(),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

async fn websocket(mut socket: Socket, home: &Home, script: Script) -> Option<()> {
    let socket = &mut socket;
    tell(socket, json!({ "type": "auth_required" })).await?;
    let auth = ask(socket).await?;
    if home.refuse.load(Ordering::SeqCst) || auth["access_token"] != ACCESS {
        tell(socket, json!({ "type": "auth_invalid", "message": "x" })).await?;
        return None;
    }
    tell(socket, json!({ "type": "auth_ok" })).await?;
    let mut command = ask(socket).await?;
    home.commands.lock().unwrap().push(command.clone());
    if matches!(script, Script::NoVoice | Script::NoVoiceGoOn) && command["end_stage"] == "tts" {
        let error = json!({ "code": "validation-error", "message": "x" });
        tell(
            socket,
            json!({ "id": command["id"], "type": "result", "success": false, "error": error }),
        )
        .await?;
        command = ask(socket).await?;
        home.commands.lock().unwrap().push(command.clone());
    }
    let id = command["id"].clone();
    let count = home.commands.lock().unwrap().len();
    if command["type"] == "auth/current_user" {
        tell(
            socket,
            json!({ "id": id, "type": "result", "success": true, "result": { "name": "Someone" } }),
        )
        .await?;
        return None;
    }
    let muted = command["end_stage"] == "intent";
    tell(
        socket,
        json!({ "id": id, "type": "result", "success": true, "result": null }),
    )
    .await?;
    // Another command's event, and a ping, change nothing.
    tell(
        socket,
        json!({ "id": 99, "type": "event", "event": { "type": "error", "data": { "code": "x" } } }),
    )
    .await?;
    socket.send(Message::Ping(Default::default())).await.ok()?;
    let event = async |socket: &mut Socket, kind: &'static str, data: Value| -> Option<()> {
        if script == Script::Lost(kind) {
            return None;
        }
        if matches!(script, Script::Stuck(last) if last == kind) {
            while socket.next().await?.is_ok() {}
            return None;
        }
        tell(
            socket,
            json!({ "id": id, "type": "event", "event": { "type": kind, "data": data } }),
        )
        .await
    };
    let tts = match script {
        Script::Elsewhere => "https://elsewhere.example/api/states",
        _ => "https://elsewhere.example/api/tts_proxy/tone.mp3",
    };
    let mut start = json!({ "conversation_id": "conversation", "runner_data": { "stt_binary_handler_id": HANDLER } });
    if !muted {
        start["tts_output"] = json!({ "url": tts, "mime_type": "audio/mpeg" });
    }
    event(socket, "run-start", start).await?;
    event(
        socket,
        "stt-start",
        json!({ "audio_processing": { "requires_external_vad": script != Script::OwnEnd } }),
    )
    .await?;
    let wanted = match script {
        Script::Patient | Script::Silence => usize::MAX,
        Script::OwnEnd => 70 * 320,
        _ => 5 * 320,
    };
    let mut started = false;
    let before = home.sound_length();
    while home.sound_length() - before < wanted {
        match socket.next().await?.ok()? {
            Message::Binary(data) => {
                assert_eq!(data[0], HANDLER);
                if data.len() == 1 {
                    home.ends.fetch_add(1, Ordering::SeqCst);
                    break;
                }
                home.sound.lock().unwrap().extend_from_slice(&data[1..]);
                if !started && !matches!(script, Script::Silence | Script::OwnEnd) {
                    started = true;
                    event(socket, "stt-vad-start", json!({})).await?;
                }
            }
            Message::Close(_) => return None,
            _ => {}
        }
    }
    if script != Script::OwnEnd {
        event(socket, "stt-vad-end", json!({})).await?;
    }
    if script == Script::Nothing {
        event(socket, "run-end", json!({})).await?;
        return None;
    }
    if script == Script::Unclear {
        event(
            socket,
            "error",
            json!({ "code": "stt-no-text-recognized", "message": "x" }),
        )
        .await?;
        event(socket, "run-end", json!({})).await?;
        return None;
    }
    event(
        socket,
        "stt-end",
        json!({ "stt_output": { "text": " turn it on " } }),
    )
    .await?;
    if script == Script::Streaming {
        event(
            socket,
            "intent-progress",
            json!({ "tts_start_streaming": true }),
        )
        .await?;
        while home.gets.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    }
    event(
        socket,
        "intent-end",
        json!({ "intent_output": {
            "conversation_id": "conversation",
            "continue_conversation": match script { Script::GoOn => count == 1, Script::NoVoiceGoOn => count == 2, _ => false },
            "response": { "speech": { "plain": { "speech": "Done." } } },
        } }),
    )
    .await?;
    if !muted {
        event(
            socket,
            "tts-end",
            json!({ "tts_output": { "url": tts, "mime_type": "audio/mpeg" } }),
        )
        .await?;
    }
    event(socket, "run-end", json!({})).await?;
    while socket.next().await?.is_ok() {
        // What is still under way is read and not looked at.
    }
    None
}

// -------------------------------------------------------------------- a watch

struct Watch {
    engine: Handle,
    state: watch::Receiver<State>,
    sound: Arc<Sound>,
    wrist: Arc<Wrist>,
    home: Arc<Home>,
    address: SocketAddr,
    directory: std::path::PathBuf,
}

const APP: &str = ":1.5";

fn limits() -> Limits {
    Limits {
        connect: Duration::from_millis(800),
        first_sound: Duration::from_millis(300),
        recording: Duration::from_millis(1500),
        silence: Duration::from_millis(500),
        recognition: Duration::from_millis(600),
        answer: Duration::from_millis(700),
        speech: Duration::from_millis(300),
        speaking: Duration::from_millis(1000),
        reading: Duration::from_millis(300),
    }
}

fn parts(limits: Limits, sound: &Arc<Sound>, directory: &std::path::Path) -> Context {
    let net = Net::with_roots(RootCertStore::empty(), limits.connect);
    Context {
        auth: Arc::new(Auth::new(net.clone(), Store::new(directory.into()))),
        net,
        recorder: Arc::new(Fake(sound.clone())),
        player: Arc::new(Speaker(sound.clone())),
        limits,
    }
}

async fn watch_with(script: Script, limits: Limits) -> Watch {
    watch_window(script, limits, Duration::from_millis(1200)).await
}

async fn watch_window(script: Script, limits: Limits, window: Duration) -> Watch {
    let (address, home) = home(script).await;
    let directory = directory();
    Store::new(directory.clone())
        .save(&Credentials {
            host: address.ip().to_string(),
            port: address.port(),
            plain: true,
            client_id: "http://192.0.2.1:1/".into(),
            refresh_token: REFRESH.into(),
            user: "Someone".into(),
        })
        .unwrap();
    let sound = Arc::new(Sound::default());
    let wrist = Arc::new(Wrist::default());
    let context = parts(limits, &sound, &directory);
    let (engine, handle, state) = Engine::new(context, wrist.clone(), window);
    tokio::spawn(engine.serve());
    Watch {
        engine: handle,
        state,
        sound,
        wrist,
        home,
        address,
        directory,
    }
}

async fn watch(script: Script) -> Watch {
    watch_with(script, limits()).await
}

impl Watch {
    fn send(&self, command: Command) {
        self.engine.send(command);
    }

    fn press(&self) {
        self.send(Command::Press);
        self.send(Command::Hello(APP.into()));
    }

    async fn until(&mut self, what: &str, wanted: impl Fn(&State) -> bool) -> State {
        let found = timeout(
            Duration::from_secs(5),
            self.state.wait_for(|state| wanted(state)),
        )
        .await
        .map(|state| state.unwrap().clone());
        found.unwrap_or_else(|_| panic!("{what}: {:?}", self.state.borrow()))
    }

    async fn phase(&mut self, phase: &str) -> State {
        self.until(phase, |state| state.phase == phase).await
    }

    fn ends(&self) -> usize {
        self.wrist.ends.load(Ordering::SeqCst)
    }

    async fn after(&mut self, ends: usize) -> State {
        for _ in 0..1000 {
            if self.ends() > ends {
                return self.phase("idle").await;
            }
            sleep(Duration::from_millis(5)).await;
        }
        panic!("no end: {:?}", self.state.borrow())
    }

    /// A press, and how it ends.
    async fn go(&mut self) -> State {
        let ends = self.ends();
        self.press();
        self.after(ends).await
    }

    async fn settle(&self) {
        sleep(Duration::from_millis(60)).await;
    }

    fn microphones(&self) -> usize {
        self.sound.open.load(Ordering::SeqCst)
    }

    fn commands(&self) -> Vec<Value> {
        self.home.commands.lock().unwrap().clone()
    }

    fn signed_in(&self) -> bool {
        Store::new(self.directory.clone()).load().unwrap().is_some()
    }
}

// ---------------------------------------------------------------------- tests

#[tokio::test]
async fn a_whole_run() {
    let mut watch = watch(Script::Good).await;
    watch.press();
    watch.phase("listening").await;
    assert!(watch.wrist.awake.load(Ordering::SeqCst));
    assert_eq!(watch.microphones(), 1);
    watch.phase("thinking").await;
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    let state = watch.phase("idle").await;
    assert_eq!(
        (state.heard.as_str(), state.answer.as_str(), state.problem),
        ("turn it on", "Done.", "")
    );
    assert_eq!(watch.wrist.launches.load(Ordering::SeqCst), 1);
    assert_eq!(
        *watch.wrist.buzzes.lock().unwrap(),
        [Buzz::Listening, Buzz::Closed]
    );
    assert!(!watch.wrist.awake.load(Ordering::SeqCst));
    // The sound starts with the first piece and has no gaps.
    let sound = watch.home.sound.lock().unwrap().clone();
    for (number, piece) in sound.chunks(320).enumerate() {
        assert_eq!(piece[..2], (number as u16 + 100).to_le_bytes());
    }
    assert_eq!(
        watch.home.ends.load(Ordering::SeqCst),
        0,
        "the fake stopped reading by then"
    );
    // The answer was asked of this Home Assistant and heard to its end.
    assert_eq!(
        *watch.home.gets.lock().unwrap(),
        ["/api/tts_proxy/tone.mp3"]
    );
    assert!(watch.sound.played.load(Ordering::SeqCst) > 20_000);
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 1);
    let command = &watch.commands()[0];
    assert_eq!(command["end_stage"], "tts");
    assert_eq!(command["input"], json!({ "sample_rate": 16000 }));
    assert!(command.get("pipeline").is_none() && command["conversation_id"].is_null());
}

#[tokio::test]
async fn what_is_said_before_the_connection_is_not_lost() {
    let mut watch = watch(Script::Good).await;
    *watch.home.delay.lock().unwrap() = Duration::from_millis(300);
    watch.press();
    watch.phase("listening").await;
    assert_eq!(watch.home.sockets.load(Ordering::SeqCst), 0);
    watch.phase("idle").await;
    let sound = watch.home.sound.lock().unwrap().clone();
    assert!(sound.len() >= 5 * 320);
    assert_eq!(sound[..2], [100, 0]);
    assert_eq!(watch.state.borrow().answer, "Done.");
}

#[tokio::test]
async fn the_conversation_goes_on() {
    let mut watch = watch(Script::Good).await;
    watch.go().await;
    let ends = watch.ends();
    watch.send(Command::Listen);
    watch.after(ends).await;
    let commands = watch.commands();
    assert!(commands[0]["conversation_id"].is_null());
    assert_eq!(commands[1]["conversation_id"], "conversation");
    // One access token was enough.
    assert_eq!(watch.home.posts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn home_assistant_listens_on_after_the_answer_has_been_heard() {
    let mut watch = watch(Script::GoOn).await;
    watch.press();
    watch.phase("speaking").await;
    assert_eq!(watch.microphones(), 0);
    watch.phase("listening").await;
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 1);
    watch.after(0).await;
    watch.settle().await;
    assert_eq!(watch.commands().len(), 2);
    assert_eq!(watch.commands()[1]["conversation_id"], "conversation");
    assert_eq!(watch.sound.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn it_does_not_listen_on_without_the_app() {
    let mut watch = watch(Script::GoOn).await;
    watch.sound.slow.store(true, Ordering::SeqCst);
    watch.press();
    watch.phase("speaking").await;
    watch.send(Command::Gone(APP.into()));
    watch.phase("idle").await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(watch.sound.starts.load(Ordering::SeqCst), 1);
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn muted_means_text_only() {
    let mut watch = watch(Script::Good).await;
    watch.sound.muted.store(true, Ordering::SeqCst);
    let state = watch.go().await;
    assert_eq!(state.answer, "Done.");
    assert_eq!(watch.commands()[0]["end_stage"], "intent");
    assert!(watch.home.gets.lock().unwrap().is_empty());
    assert_eq!(watch.sound.played.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_answer_is_spoken_while_it_is_written() {
    let mut watch = watch(Script::Streaming).await;
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    assert_eq!(watch.home.gets.lock().unwrap().len(), 1);
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_answer_from_elsewhere_is_not_fetched() {
    let mut watch = watch(Script::Elsewhere).await;
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    assert!(watch.home.gets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_spoken_answer_that_breaks_leaves_the_text() {
    let mut watch = watch(Script::Good).await;
    watch.home.cut.store(2000, Ordering::SeqCst);
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    assert!(watch.sound.played.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn no_word_ends_the_recording() {
    let mut watch = watch(Script::Silence).await;
    let state = watch.go().await;
    assert_eq!(state.problem, "no_speech");
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert_eq!(watch.home.closed.load(Ordering::SeqCst), 1);
    assert_eq!(
        *watch.wrist.buzzes.lock().unwrap(),
        [Buzz::Listening, Buzz::Failed]
    );
}

#[tokio::test]
async fn nothing_understood() {
    let mut watch = watch(Script::Unclear).await;
    assert_eq!(watch.go().await.problem, "no_speech");
}

#[tokio::test]
async fn the_recording_has_an_end_of_its_own() {
    let mut watch = watch(Script::Patient).await;
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    assert_eq!(watch.home.ends.load(Ordering::SeqCst), 1);
    let most = limits().recording.as_millis() as usize * 32;
    assert!(watch.home.sound_length() <= most);
}

#[tokio::test]
async fn a_tap_ends_the_recording() {
    let mut watch = watch(Script::Patient).await;
    watch.press();
    watch.phase("listening").await;
    sleep(Duration::from_millis(150)).await;
    watch.send(Command::Finish);
    watch.phase("thinking").await;
    let state = watch.phase("idle").await;
    assert_eq!(state.answer, "Done.");
    assert_eq!(watch.home.ends.load(Ordering::SeqCst), 1);
    assert!(watch.home.sound_length() < limits().recording.as_millis() as usize * 16);
}

#[tokio::test]
async fn a_tap_ends_the_spoken_answer() {
    let mut watch = watch(Script::Good).await;
    watch.sound.slow.store(true, Ordering::SeqCst);
    watch.press();
    watch.phase("speaking").await;
    watch.send(Command::Finish);
    let state = watch.phase("idle").await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    sleep(Duration::from_millis(200)).await;
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_second_press_cancels_at_once() {
    let mut watch = watch(Script::Patient).await;
    watch.press();
    watch.phase("listening").await;
    watch.settle().await;
    watch.send(Command::Press);
    let state = watch.phase("idle").await;
    assert_eq!(state.problem, "");
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert_eq!(watch.home.closed.load(Ordering::SeqCst), 1);
    let length = watch.home.sound_length();
    watch.settle().await;
    assert_eq!(watch.home.sound_length(), length);
}

#[tokio::test]
async fn without_a_window_nothing_is_sent_and_the_recording_ends() {
    let mut watch = watch(Script::Good).await;
    watch.send(Command::Press);
    watch.phase("listening").await;
    let state = watch.phase("idle").await;
    assert_eq!(state.problem, "no_window");
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert!(watch.commands().is_empty());
    assert_eq!(watch.home.sound_length(), 0);
}

#[tokio::test]
async fn the_recording_ends_with_the_app() {
    let mut watch = watch(Script::Patient).await;
    // Another one that leaves the bus is not the app.
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::Gone(":1.6".into()));
    watch.settle().await;
    assert_eq!(watch.microphones(), 1);
    watch.send(Command::Gone(APP.into()));
    watch.phase("idle").await;
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    // And the app cannot ask for a recording when it is not there.
    watch.send(Command::Listen);
    watch.settle().await;
    assert_eq!(watch.state.borrow().phase, "idle");
}

#[tokio::test]
async fn a_connection_lost_in_every_state() {
    for event in [
        "run-start",
        "stt-start",
        "stt-vad-start",
        "stt-vad-end",
        "stt-end",
        "intent-end",
        "tts-end",
        "run-end",
    ] {
        let mut watch = watch(Script::Lost(event)).await;
        let state = watch.go().await;
        assert_eq!(state.problem, "offline", "{event}");
        watch.settle().await;
        assert_eq!(watch.microphones(), 0, "{event}");
        assert_eq!(
            watch.home.sockets.load(Ordering::SeqCst),
            1,
            "{event}: nothing is sent again"
        );
        assert!(watch.signed_in());
    }
}

#[tokio::test]
async fn a_home_assistant_that_says_nothing_in_every_state() {
    for event in [
        "run-start",
        "stt-vad-end",
        "stt-end",
        "intent-end",
        "run-end",
    ] {
        let mut watch = watch(Script::Stuck(event)).await;
        let state = watch.go().await;
        assert_eq!(state.problem, "timeout", "{event}");
        watch.settle().await;
        assert_eq!(watch.microphones(), 0, "{event}");
    }
}

#[tokio::test]
async fn nobody_there() {
    let mut watch = watch(Script::Good).await;
    *watch.home.delay.lock().unwrap() = Duration::from_secs(10);
    assert_eq!(watch.go().await.problem, "offline");
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
}

#[tokio::test]
async fn a_microphone_that_does_not_open_or_gives_nothing() {
    let mut watch = watch(Script::Good).await;
    watch.sound.broken.store(true, Ordering::SeqCst);
    assert_eq!(watch.go().await.problem, "microphone");
    watch.sound.broken.store(false, Ordering::SeqCst);
    watch.sound.silent.store(true, Ordering::SeqCst);
    assert_eq!(watch.go().await.problem, "microphone");
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert_eq!(watch.home.sound_length(), 0);
}

#[tokio::test]
async fn a_sign_in_that_is_over_is_forgotten() {
    let mut watch = watch(Script::Good).await;
    watch
        .home
        .tokens
        .lock()
        .unwrap()
        .push((400, json!({ "error": "invalid_grant" })));
    let state = watch.go().await;
    assert_eq!(state.problem, "signed_out");
    watch
        .until("out", |state| {
            state.sign_in == "out" && state.user.is_empty()
        })
        .await;
    assert!(!watch.signed_in());
    // The next press records nothing and asks nothing.
    let posts = watch.home.posts.lock().unwrap().len();
    let starts = watch.sound.starts.load(Ordering::SeqCst);
    watch.press();
    watch.settle().await;
    assert_eq!(watch.state.borrow().phase, "idle");
    assert_eq!(watch.sound.starts.load(Ordering::SeqCst), starts);
    assert_eq!(watch.home.posts.lock().unwrap().len(), posts);
    assert_eq!(watch.microphones(), 0);
}

#[tokio::test]
async fn other_refusals_keep_the_sign_in() {
    let mut watch = watch(Script::Good).await;
    for (answer, problem) in [
        ((400, json!({ "error": "invalid_request" })), "protocol"),
        ((403, json!({ "error": "access_denied" })), "denied"),
        ((502, json!("<html>")), "offline"),
        ((200, json!({ "access_token": 5 })), "protocol"),
    ] {
        watch.home.tokens.lock().unwrap().push(answer);
        assert_eq!(watch.go().await.problem, problem);
        assert!(watch.signed_in());
    }
    assert_eq!(watch.go().await.answer, "Done.");
}

#[tokio::test]
async fn a_refused_token_is_not_tried_again_and_the_next_one_is_new() {
    let mut watch = watch(Script::Good).await;
    watch.home.refuse.store(true, Ordering::SeqCst);
    assert_eq!(watch.go().await.problem, "signed_out");
    assert_eq!(watch.home.sockets.load(Ordering::SeqCst), 1);
    assert!(watch.signed_in());
    watch.home.refuse.store(false, Ordering::SeqCst);
    assert_eq!(watch.go().await.answer, "Done.");
    let posts = watch.home.posts.lock().unwrap().clone();
    assert_eq!(posts.len(), 2);
    for (path, body) in posts {
        assert_eq!(path, "/auth/token");
        assert!(body.contains("grant_type=refresh_token"));
        assert!(
            body.contains("client_id=http%3A%2F%2F192.0.2.1%3A1%2F"),
            "the one of the sign-in"
        );
    }
}

#[tokio::test]
async fn an_old_token_is_renewed() {
    let mut watch = watch(Script::Good).await;
    let short = json!({ "access_token": ACCESS, "expires_in": 30 });
    watch.home.tokens.lock().unwrap().push((200, short));
    watch.go().await;
    watch.go().await;
    assert_eq!(watch.home.posts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn signing_out_revokes_and_stops() {
    let mut watch = watch(Script::Patient).await;
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::SignOut);
    watch.until("out", |state| state.sign_in == "out").await;
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert!(!watch.signed_in());
    let posts = watch.home.posts.lock().unwrap().clone();
    assert_eq!(
        posts.last().unwrap(),
        &("/auth/revoke".into(), format!("token={REFRESH}"))
    );
}

async fn sign_in_by_phone() -> (State, Arc<Home>, std::path::PathBuf) {
    let (address, home) = home(Script::Good).await;
    let (directory, sound) = (directory(), Arc::new(Sound::default()));
    let wrist = Arc::new(Wrist::default());
    let context = parts(limits(), &sound, &directory);
    let (mut engine, handle, mut state) = Engine::new(context, wrist, Duration::from_millis(400));
    engine.app = Some(APP.into());
    let url = engine.start_sign_in(Origin::plain(address), IpAddr::V4(Ipv4Addr::LOCALHOST));
    tokio::spawn(engine.serve());
    let url = url.await.unwrap();
    let shown = state
        .wait_for(|state| state.sign_in == "code")
        .await
        .unwrap()
        .clone();
    assert_eq!(shown.qr.len(), (shown.qr_size * shown.qr_size) as usize);
    assert!(
        shown.qr_size <= 65,
        "{} modules are too many for the screen",
        shown.qr_size
    );
    let parameter = |name: &str| {
        let (_, query) = url.split_once('?').unwrap();
        let value = query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            .unwrap();
        value.replace("%3A", ":").replace("%2F", "/")
    };
    assert!(url.starts_with(&format!(
        "http://{address}/auth/authorize?response_type=code&"
    )));
    assert_eq!(parameter("code_challenge_method"), "S256");
    let client = parameter("client_id");
    assert_eq!(parameter("redirect_uri"), format!("{client}cb"));
    let watch: SocketAddr = client
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .unwrap();
    // The phone's browser comes with the code.
    let mut browser = TcpStream::connect(watch).await.unwrap();
    let request = format!(
        "GET /cb?code={CODE}&state={} HTTP/1.1\r\n\r\n",
        parameter("state")
    );
    browser.write_all(request.as_bytes()).await.unwrap();
    let state = state
        .wait_for(|state| state.sign_in == "in")
        .await
        .unwrap()
        .clone();
    assert_eq!((state.user.as_str(), state.problem), ("Someone", ""));
    assert!(state.qr.is_empty());
    let (path, body) = home.posts.lock().unwrap()[0].clone();
    assert_eq!(path, "/auth/token");
    let verifier = body
        .split("code_verifier=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    assert_eq!(challenge(verifier), parameter("code_challenge"));
    assert!(body.contains(&format!("code={CODE}")));
    let kept = Store::new(directory.clone()).load().unwrap().unwrap();
    assert_eq!(
        (kept.client_id.as_str(), kept.refresh_token.as_str()),
        (client.as_str(), REFRESH)
    );
    // Nobody listens any more.
    assert!(TcpStream::connect(watch).await.is_err());
    // What the bus tells has no secrets.
    let told = serde_json::to_string(&state).unwrap();
    assert!(!told.contains("SECRET"));
    drop(handle);
    (state, home, directory)
}

#[tokio::test]
async fn a_sign_in_by_the_phone() {
    sign_in_by_phone().await;
}

#[tokio::test]
async fn a_sign_in_that_fails_keeps_nothing() {
    let (address, home) = home(Script::Good).await;
    let (directory, sound) = (directory(), Arc::new(Sound::default()));
    home.refuse.store(true, Ordering::SeqCst);
    let context = parts(limits(), &sound, &directory);
    let (mut engine, _handle, mut state) = Engine::new(
        context,
        Arc::new(Wrist::default()),
        Duration::from_millis(400),
    );
    let url = engine.start_sign_in(Origin::plain(address), IpAddr::V4(Ipv4Addr::LOCALHOST));
    tokio::spawn(engine.serve());
    let url = url.await.unwrap();
    let state_value = url
        .split("state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_string();
    let port: u16 = url
        .split("127.0.0.1%3A")
        .nth(1)
        .unwrap()
        .split("%2F")
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let mut browser = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    browser
        .write_all(format!("GET /cb?code={CODE}&state={state_value} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let shown = state
        .wait_for(|state| state.problem == "signed_out")
        .await
        .unwrap()
        .clone();
    assert_eq!(shown.sign_in, "out");
    assert!(Store::new(directory).load().unwrap().is_none());
    // The token that was already made is ended.
    sleep(Duration::from_millis(100)).await;
    assert!(
        home.posts
            .lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path == "/auth/revoke")
    );
}

#[tokio::test]
async fn a_sign_in_needs_the_app_the_wifi_and_an_address() {
    let mut watch = watch(Script::Good).await;
    watch.send(Command::SignIn("home.example".into()));
    watch.settle().await;
    assert_eq!(watch.state.borrow().problem, "");
    watch.send(Command::Hello(APP.into()));
    watch.send(Command::SignIn("home.example".into()));
    watch
        .until("no wifi", |state| state.problem == "no_wifi")
        .await;
    watch.wrist.wifi.store(true, Ordering::SeqCst);
    watch.send(Command::SignIn("http://home.example".into()));
    watch
        .until("not https", |state| state.problem == "protocol")
        .await;
    watch.send(Command::SignIn("home.example".into()));
    watch.until("code", |state| state.sign_in == "code").await;
    watch.send(Command::CancelSignIn);
    let state = watch.until("back", |state| state.sign_in == "in").await;
    assert!(state.qr.is_empty());
    watch.send(Command::SignIn("home.example".into()));
    watch
        .until("code again", |state| state.sign_in == "code")
        .await;
    watch.send(Command::Gone(APP.into()));
    watch.until("closed", |state| state.sign_in == "in").await;
    let _ = watch.address;
}

/// Everything that is logged, of all tests of this process.
struct Log(Mutex<String>);

impl log::Log for Log {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info || metadata.target().starts_with("assistd")
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {}\n", record.target(), record.args());
            self.0.lock().unwrap().push_str(&line);
        }
    }
    fn flush(&self) {}
}

#[tokio::test]
async fn nothing_secret_is_logged() {
    static LOG: Log = Log(Mutex::new(String::new()));
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let mut good = watch(Script::Good).await;
    good.go().await;
    good.home.refuse.store(true, Ordering::SeqCst);
    good.send(Command::SignOut);
    good.until("out", |state| state.sign_in == "out").await;
    let mut ended = watch(Script::Good).await;
    ended
        .home
        .tokens
        .lock()
        .unwrap()
        .push((400, json!({ "error": "invalid_grant", "x": REFRESH })));
    ended.go().await;
    let mut odd = watch(Script::Good).await;
    odd.home
        .tokens
        .lock()
        .unwrap()
        .push((400, json!({ "error": ACCESS })));
    odd.go().await;
    odd.home
        .tokens
        .lock()
        .unwrap()
        .push((200, json!({ "access_token": [ACCESS] })));
    odd.go().await;
    let mut lost = watch(Script::Lost("tts-end")).await;
    lost.go().await;
    let mut unclear = watch(Script::Unclear).await;
    unclear.go().await;
    let (state, _home, _) = sign_in_by_phone().await;
    assert_eq!(state.user, "Someone");
    let text = LOG.0.lock().unwrap().clone();
    assert!(text.contains("the sign-in is over"), "{text}");
    for secret in ["SECRET", "turn it on", "Done.", "tone.mp3"] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
}

// ------------------------------------------------- what went wrong once before

#[tokio::test]
async fn a_slow_token_does_not_hold_up_a_cancel() {
    let mut watch = watch(Script::Good).await;
    *watch.home.post_delay.lock().unwrap() = Duration::from_millis(700);
    watch.send(Command::Press);
    watch.phase("listening").await;
    watch.send(Command::Hello(APP.into()));
    watch.settle().await;
    let before = Instant::now();
    watch.send(Command::Cancel);
    watch.phase("idle").await;
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert!(before.elapsed() < Duration::from_millis(300));
}

#[tokio::test]
async fn a_sign_out_does_not_wait_for_home_assistant() {
    let mut watch = watch(Script::Good).await;
    *watch.home.post_delay.lock().unwrap() = Duration::from_millis(700);
    let before = Instant::now();
    watch.send(Command::SignOut);
    watch.until("out", |state| state.sign_in == "out").await;
    assert!(before.elapsed() < Duration::from_millis(300));
}

#[tokio::test]
async fn a_sign_out_during_a_renewal_stays_one() {
    let mut watch = watch(Script::Good).await;
    *watch.home.post_delay.lock().unwrap() = Duration::from_millis(200);
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::SignOut);
    watch.until("out", |state| state.sign_in == "out").await;
    sleep(Duration::from_millis(400)).await;
    assert!(!watch.signed_in());
    assert_eq!(watch.state.borrow().sign_in, "out");
}

#[tokio::test]
async fn a_double_press_whose_first_half_closed_the_app_cancels() {
    let mut watch = watch(Script::Patient).await;
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::Gone(APP.into()));
    watch.send(Command::Press);
    watch.phase("idle").await;
    watch.settle().await;
    assert_eq!(watch.sound.starts.load(Ordering::SeqCst), 1);
    // The next one is a press like any other.
    watch.press();
    watch.phase("listening").await;
}

#[tokio::test]
async fn a_press_before_the_old_app_is_gone_starts_a_run() {
    let mut watch = watch(Script::Good).await;
    watch.go().await;
    let ends = watch.ends();
    watch.send(Command::Press);
    // It is still there for a moment, and then is not.
    watch.send(Command::Hello(APP.into()));
    watch.settle().await;
    assert_eq!(watch.commands().len(), 1);
    watch.send(Command::Gone(APP.into()));
    watch.send(Command::Hello(":1.9".into()));
    assert_eq!(watch.after(ends).await.answer, "Done.");
    assert_eq!(watch.commands().len(), 2);
    assert_eq!(watch.wrist.launches.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_press_with_an_app_that_stays_starts_a_run() {
    let limits = limits();
    let mut watch = watch_window(Script::Good, limits, Duration::from_secs(3)).await;
    watch.go().await;
    let (ends, call) = (watch.ends(), watch.state.borrow().call);
    watch.send(Command::Press);
    watch.until("call", |state| state.call == call + 1).await;
    watch.send(Command::Hello(APP.into()));
    assert_eq!(watch.after(ends).await.answer, "Done.");
}

#[tokio::test]
async fn the_display_ends_a_recording_but_not_its_flicker() {
    let mut watch = watch_with(
        Script::Patient,
        Limits {
            recording: Duration::from_secs(5),
            silence: Duration::from_secs(5),
            ..limits()
        },
    )
    .await;
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::Display(false));
    watch.send(Command::Display(true));
    watch.settle().await;
    assert_eq!(watch.microphones(), 1);
    sleep(FLICKER).await;
    watch.send(Command::Display(false));
    watch.phase("idle").await;
    // Both halves of a double press: the first blanked the display.
    watch.send(Command::Press);
    watch.settle().await;
    assert_eq!(watch.microphones(), 0);
    assert_eq!(watch.sound.starts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_display_that_stays_off_ends_the_recording() {
    let long = || Limits {
        recording: Duration::from_secs(5),
        silence: Duration::from_secs(5),
        ..limits()
    };
    let mut watch = watch_with(Script::Patient, long()).await;
    watch.press();
    watch.phase("listening").await;
    watch.send(Command::Display(false));
    sleep(FLICKER + Duration::from_millis(100)).await;
    assert_eq!(watch.microphones(), 0);
    // Pressed in the dark, and it does not come on. It would be told once only.
    sleep(PRESS).await;
    watch.press();
    watch.phase("listening").await;
    sleep(FLICKER + Duration::from_millis(100)).await;
    assert_eq!(watch.microphones(), 0);
    // A tap has no flicker.
    watch.send(Command::Display(true));
    watch.send(Command::Listen);
    watch.phase("listening").await;
    watch.send(Command::Display(false));
    watch.phase("idle").await;
}

#[tokio::test]
async fn a_press_does_not_disturb_a_search() {
    let mut watch = watch(Script::Good).await;
    watch.send(Command::Hello(APP.into()));
    watch.send(Command::SignOut);
    watch.until("out", |state| state.sign_in == "out").await;
    watch.send(Command::Press);
    watch.send(Command::Discover);
    watch
        .until("searching", |state| state.sign_in == "searching")
        .await;
    watch.send(Command::CancelSignIn);
    watch.until("out", |state| state.sign_in == "out").await;
}

#[tokio::test]
async fn a_question_of_a_pipeline_without_a_voice_can_be_read() {
    let mut watch = watch(Script::NoVoiceGoOn).await;
    watch.press();
    watch.until("answer", |state| state.answer == "Done.").await;
    let before = Instant::now();
    watch
        .until("again", |state| state.phase == "listening")
        .await;
    assert!(before.elapsed() > Duration::from_millis(250));
}

#[tokio::test]
async fn an_engine_that_hears_the_end_by_itself() {
    let mut watch = watch(Script::OwnEnd).await;
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
}

#[tokio::test]
async fn a_pipeline_without_a_voice_answers_with_text() {
    let mut watch = watch(Script::NoVoice).await;
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    let commands = watch.commands();
    assert_eq!(
        (&commands[0]["end_stage"], &commands[1]["end_stage"]),
        (&json!("tts"), &json!("intent"))
    );
    assert!(watch.home.gets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_run_without_an_answer_is_none() {
    let mut watch = watch(Script::Nothing).await;
    assert_eq!(watch.go().await.problem, "assist");
}

#[tokio::test]
async fn a_question_that_is_not_spoken_can_be_read() {
    let mut watch = watch(Script::GoOn).await;
    watch.sound.muted.store(true, Ordering::SeqCst);
    watch.press();
    watch.until("answer", |state| state.answer == "Done.").await;
    let before = Instant::now();
    watch
        .until("again", |state| state.phase == "listening")
        .await;
    assert!(before.elapsed() > Duration::from_millis(250));
    assert_eq!(watch.state.borrow().answer, "Done.");
    watch.after(0).await;
    assert_eq!(watch.commands().len(), 2);
}

#[tokio::test]
async fn a_tap_while_it_thinks_does_not_lose_the_answer() {
    let mut watch = watch(Script::Patient).await;
    watch.press();
    watch.phase("listening").await;
    sleep(Duration::from_millis(100)).await;
    watch.send(Command::Finish);
    watch.phase("thinking").await;
    watch.send(Command::Finish);
    watch.phase("idle").await;
    assert_eq!(watch.sound.drained.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_speaker_that_hangs_does_not_keep_the_watch_awake() {
    let mut watch = watch(Script::Good).await;
    watch.sound.stuck.store(true, Ordering::SeqCst);
    let state = watch.go().await;
    assert_eq!((state.answer.as_str(), state.problem), ("Done.", ""));
    assert!(!watch.wrist.awake.load(Ordering::SeqCst));
}

#[tokio::test]
async fn words_go_with_the_app_and_with_the_sign_in() {
    for command in [Command::Gone(APP.into()), Command::SignOut] {
        let mut watch = watch(Script::Good).await;
        watch.go().await;
        watch.send(command);
        watch
            .until("no words", |state| {
                state.heard.is_empty() && state.answer.is_empty()
            })
            .await;
    }
}

#[tokio::test]
async fn the_start_of_the_microphone_is_left_out_and_the_vibration_comes_after_it() {
    let mut watch = watch(Script::Good).await;
    watch.sound.gap.store(15, Ordering::SeqCst);
    let before = Instant::now();
    watch.press();
    watch.phase("listening").await;
    assert!(before.elapsed() > Duration::from_millis(140));
    watch.phase("idle").await;
    assert_eq!(watch.state.borrow().answer, "Done.");
    assert_eq!(watch.home.sound.lock().unwrap()[..2], [100, 0]);
}

#[tokio::test]
async fn a_room_without_any_noise_is_heard_all_the_same() {
    let mut watch = watch_with(
        Script::Silence,
        Limits {
            first_sound: Duration::from_secs(3),
            recording: Duration::from_secs(4),
            silence: Duration::from_secs(2),
            ..limits()
        },
    )
    .await;
    watch.sound.gap.store(1000, Ordering::SeqCst);
    let state = watch.go().await;
    assert_eq!(state.problem, "no_speech");
    assert!(watch.home.sound_length() > 0);
}

#[tokio::test]
async fn a_microphone_that_breaks_in_a_sentence_does_not_end_it() {
    let mut watch = watch(Script::Patient).await;
    watch.sound.breaks.store(true, Ordering::SeqCst);
    let state = watch.go().await;
    assert_eq!((state.problem, state.answer.as_str()), ("microphone", ""));
    watch.settle().await;
    assert_eq!(watch.home.ends.load(Ordering::SeqCst), 0);
    assert_eq!(watch.home.closed.load(Ordering::SeqCst), 1);
}
