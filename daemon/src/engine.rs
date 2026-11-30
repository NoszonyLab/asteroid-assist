//! What the watch does with presses, the app and the runs.

use std::{sync::Arc, time::Duration};

use serde::Serialize;
use tokio::{
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};

use crate::{
    assist::{self, Context, Outcome, Progress, Report, Request},
    auth::{self, Access, Grant, Pending},
    clock, discover,
    listener::Listener,
    net::escape,
    origin::Origin,
    problem::Problem,
};

/// Home Assistant forgets a conversation after five minutes.
const CONVERSATION: Duration = Duration::from_secs(240);
const SIGN_IN: Duration = Duration::from_secs(300);
/// The first half of a double press may close the app, and what the bus says of
/// that and of the press comes in any order. For so long after one of them the
/// other may come.
const PRESS: Duration = Duration::from_millis(700);
/// The display may go off and on with a double press.
const FLICKER: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buzz {
    Listening,
    Closed,
    Failed,
}

/// The watch around the engine.
pub trait Host: Send + Sync {
    /// Must not wait.
    fn buzz(&self, buzz: Buzz);
    /// Keep the watch awake and the way to the network open, or not any more.
    fn awake(&self, awake: bool);
    fn launch_app(&self);
    /// Where the phone can reach the watch.
    fn wifi(&self) -> Option<std::net::IpAddr>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct State {
    /// Another one with every start of the daemon.
    pub epoch: String,
    /// Grows with every change: an older state can come after a newer one.
    pub count: u64,
    /// Grows when the app is asked to say hello.
    pub call: u64,
    /// idle, starting, listening, thinking, speaking
    pub phase: &'static str,
    pub heard: String,
    pub answer: String,
    /// The code of a [`Problem`], or nothing.
    pub problem: &'static str,
    /// unknown, out, searching, code, finishing, in
    pub sign_in: &'static str,
    pub host: String,
    pub user: String,
    /// Addresses that were found.
    pub found: Vec<String>,
    pub qr: String,
    pub qr_size: i32,
}

#[derive(Debug)]
pub enum Command {
    /// The button was pressed twice.
    Press,
    /// The app, by its name on the bus, is there.
    Hello(String),
    /// A name left the bus.
    Gone(String),
    /// What mce tells of the display.
    Display(bool),
    Listen,
    Finish,
    Cancel,
    Discover,
    SignIn(String),
    CancelSignIn,
    SignOut,
}

enum Event {
    Command(Command),
    Progress(u64, Progress),
    Ended(u64, Result<Outcome, Problem>),
    Found(u64, Vec<Origin>),
    Code(u64, Vec<bool>, i32),
    /// Kept by the engine: a sign-in that was cancelled is not.
    SignedIn(u64, Result<(Pending, String), Problem>),
}

pub struct Engine {
    context: Arc<Context>,
    host: Arc<dyn Host>,
    events: mpsc::UnboundedSender<Event>,
    inbox: mpsc::UnboundedReceiver<Event>,
    state: watch::Sender<State>,
    window: Duration,
    /// Counts runs and sign-ins: what an earlier one says is too late.
    number: u64,
    run: Option<Run>,
    signing: Option<JoinHandle<()>>,
    app: Option<String>,
    /// The app that was there at a press. It may be about to close: until then
    /// its hello does not count.
    previous: Option<String>,
    previous_until: Option<Instant>,
    previous_said: bool,
    window_until: Option<Instant>,
    /// When a run ended because the app went or the display did.
    gone: Option<Instant>,
    display: bool,
    /// Until then the display may be off.
    flicker_until: Option<Instant>,
    conversation: Option<(String, Duration)>,
}

struct Run {
    number: u64,
    task: JoinHandle<()>,
    finish: Arc<Notify>,
    present: watch::Sender<bool>,
}

#[derive(Clone)]
pub struct Handle(mpsc::UnboundedSender<Event>);

impl Handle {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(Event::Command(command));
    }

    /// Without an engine: what was sent since the last time.
    #[cfg(test)]
    pub fn recorded() -> (Self, impl FnMut() -> Vec<String>) {
        let (events, mut inbox) = mpsc::unbounded_channel();
        let take = move || {
            std::iter::from_fn(|| inbox.try_recv().ok())
                .filter_map(|event| match event {
                    Event::Command(command) => Some(format!("{command:?}")),
                    _ => None,
                })
                .collect()
        };
        (Self(events), take)
    }
}

impl Engine {
    /// `window` is how long the app may take to show up.
    pub fn new(
        context: Context,
        host: Arc<dyn Host>,
        window: Duration,
    ) -> (Self, Handle, watch::Receiver<State>) {
        let (events, inbox) = mpsc::unbounded_channel();
        let (state, shown) = watch::channel(State {
            phase: "idle",
            sign_in: "unknown",
            epoch: auth::random(6),
            ..State::default()
        });
        let handle = Handle(events.clone());
        let engine = Self {
            context: Arc::new(context),
            host,
            events,
            inbox,
            state,
            window,
            number: 0,
            run: None,
            signing: None,
            app: None,
            previous: None,
            previous_until: None,
            previous_said: false,
            window_until: None,
            gone: None,
            display: true,
            flicker_until: None,
            conversation: None,
        };
        (engine, handle, shown)
    }

    pub async fn serve(mut self) {
        self.show_sign_in();
        loop {
            let until = self.window_until;
            let previous = self.previous_until;
            let flicker = self.flicker_until;
            tokio::select! {
                event = self.inbox.recv() => match event {
                    Some(event) => self.event(event),
                    None => return,
                },
                () = async { sleep_until(until.unwrap_or_else(Instant::now)).await }, if until.is_some() => {
                    self.window_until = None;
                    if self.app.is_none() && self.run.is_some() {
                        self.stop(Some(Problem::NoWindow));
                    }
                }
                () = async { sleep_until(previous.unwrap_or_else(Instant::now)).await }, if previous.is_some() => {
                    self.previous_until = None;
                    // It is still there, so it was not closed.
                    if let Some(name) = self.previous.take()
                        && std::mem::take(&mut self.previous_said)
                    {
                        self.arrive(name);
                    }
                }
                () = async { sleep_until(flicker.unwrap_or_else(Instant::now)).await }, if flicker.is_some() => {
                    self.flicker_until = None;
                    self.check_display();
                }
            }
        }
    }

    /// Nothing is recorded that cannot be seen.
    fn check_display(&mut self) {
        let recording = matches!(self.state.borrow().phase, "starting" | "listening");
        if !self.display && recording {
            self.gone = Some(Instant::now());
            self.stop(None);
        }
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        self.state.send_if_modified(|state| {
            let before = state.clone();
            change(state);
            let changed = *state != before;
            state.count += u64::from(changed);
            changed
        });
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Command(command) => self.command(command),
            Event::Progress(number, progress) if self.current(number) => self.progress(progress),
            Event::Ended(number, result) if self.current(number) => self.ended(result),
            Event::Found(number, found) if number == self.number && self.signing.is_some() => {
                self.signing = None;
                let found = found.iter().map(ToString::to_string).collect();
                self.change(|state| state.found = found);
                self.show_sign_in();
            }
            Event::Code(number, bits, size) if number == self.number && self.signing.is_some() => {
                let bits = bits
                    .iter()
                    .map(|dark| if *dark { '1' } else { '0' })
                    .collect();
                self.change(|state| {
                    state.sign_in = if size > 0 { "code" } else { "finishing" };
                    state.qr = bits;
                    state.qr_size = size;
                });
            }
            Event::SignedIn(number, result) if number == self.number && self.signing.is_some() => {
                self.signing = None;
                self.conversation = None;
                let result = result.and_then(|(pending, user)| pending.keep(user));
                self.change(|state| state.problem = result.err().map_or("", Problem::code));
                self.show_sign_in();
            }
            _ => {}
        }
    }

    fn current(&self, number: u64) -> bool {
        self.run.as_ref().is_some_and(|run| run.number == number)
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Press if self.run.is_some() => self.stop(None),
            Command::Press if self.gone.take().is_some_and(|gone| gone.elapsed() < PRESS) => {
                // The first half of it has cancelled already.
            }
            Command::Press if self.context.auth.who().is_none() => {
                // The app shows how to sign in; nothing is recorded.
                self.host.launch_app();
            }
            Command::Press => {
                if let Some(name) = self.app.take() {
                    self.previous = Some(name);
                    self.previous_until = Some(Instant::now() + PRESS);
                    self.previous_said = false;
                }
                self.host.launch_app();
                self.change(|state| state.call += 1);
                self.listen(false);
                self.flicker_until = Some(Instant::now() + FLICKER);
            }
            Command::Hello(name) if self.previous.as_ref() == Some(&name) => {
                self.previous_said = true;
            }
            Command::Hello(name) => self.arrive(name),
            Command::Gone(name) if self.previous.as_ref() == Some(&name) => {
                self.previous = None;
                self.previous_until = None;
                // It may have been taken for the one to show.
                if self.app.is_none() {
                    self.host.launch_app();
                }
            }
            Command::Gone(name) if self.app.as_ref() == Some(&name) => {
                self.app = None;
                if self.run.is_some() {
                    self.gone = Some(Instant::now());
                }
                // Nothing is recorded or said without a window.
                self.stop(None);
                self.end_sign_in();
                self.forget_words();
            }
            Command::Gone(_) => {}
            Command::Display(on) => {
                self.display = on;
                // Nothing is recorded that cannot be seen.
                if self.flicker_until.is_none() {
                    self.check_display();
                }
            }
            Command::Listen if self.run.is_none() && self.app.is_some() => self.listen(false),
            Command::Listen => {}
            Command::Finish => {
                if let Some(run) = &self.run {
                    run.finish.notify_one();
                }
            }
            Command::Cancel => self.stop(None),
            Command::Discover if self.app.is_some() => self.discover(),
            Command::SignIn(address) if self.app.is_some() => self.sign_in(&address),
            Command::Discover | Command::SignIn(_) => {}
            Command::CancelSignIn => self.end_sign_in(),
            Command::SignOut => {
                self.stop(None);
                self.end_sign_in();
                self.conversation = None;
                let result = self.context.auth.sign_out();
                self.forget_words();
                self.change(|state| state.problem = result.err().map_or("", Problem::code));
                self.show_sign_in();
            }
        }
    }

    fn show_sign_in(&mut self) {
        let who = self.context.auth.who();
        let busy = self.signing.is_some();
        self.change(|state| {
            (state.host, state.user) = who.clone().unwrap_or_default();
            if !busy {
                state.sign_in = if who.is_some() { "in" } else { "out" };
                state.qr.clear();
                state.qr_size = 0;
            }
        });
    }

    /// The app has a window.
    fn arrive(&mut self, name: String) {
        self.app = Some(name);
        self.previous = None;
        self.previous_until = None;
        self.window_until = None;
        if let Some(run) = &self.run {
            run.present.send_replace(true);
        }
        self.show_sign_in();
    }

    fn forget_words(&self) {
        self.change(|state| {
            state.heard.clear();
            state.answer.clear();
        });
    }

    /// `on`: Home Assistant has asked something, which stays to be read.
    fn listen(&mut self, on: bool) {
        self.end_sign_in();
        if self.context.auth.who().is_none() {
            // The app shows how to sign in; nothing is recorded.
            self.change(|state| state.sign_in = "out");
            return;
        }
        self.number += 1;
        let number = self.number;
        let finish = Arc::new(Notify::new());
        let conversation = self
            .conversation
            .take()
            .filter(|(_, since)| clock::now() < *since + CONVERSATION)
            .map(|(id, _)| id);
        self.change(|state| {
            state.phase = "starting";
            if !on {
                state.heard.clear();
                state.answer.clear();
            }
            state.problem = "";
        });
        self.host.awake(true);
        if self.app.is_none() {
            self.window_until = Some(Instant::now() + self.window);
        }
        let (present, seen) = watch::channel(self.app.is_some());
        let request = Request {
            conversation,
            present: seen,
        };
        let (context, events, stop) = (self.context.clone(), self.events.clone(), finish.clone());
        let task = tokio::spawn(async move {
            let said = events.clone();
            let report: Report = Arc::new(move |progress| {
                let _ = said.send(Event::Progress(number, progress));
            });
            let result = assist::run(&context, request, &stop, &report).await;
            let _ = events.send(Event::Ended(number, result));
        });
        self.run = Some(Run {
            number,
            task,
            finish,
            present,
        });
    }

    fn progress(&mut self, progress: Progress) {
        match progress {
            Progress::Listening => {
                self.host.buzz(Buzz::Listening);
                self.change(|state| state.phase = "listening");
            }
            Progress::Thinking => {
                self.host.buzz(Buzz::Closed);
                self.change(|state| state.phase = "thinking");
            }
            Progress::Heard(text) => self.change(|state| {
                state.heard = text;
                state.answer.clear();
            }),
            Progress::Answer(text) => self.change(|state| state.answer = text),
            Progress::Speaking => self.change(|state| state.phase = "speaking"),
        }
    }

    fn ended(&mut self, result: Result<Outcome, Problem>) {
        self.run = None;
        self.flicker_until = None;
        self.window_until = None;
        match result {
            Ok(outcome) => {
                self.conversation = outcome.conversation.map(|id| (id, clock::now()));
                // Home Assistant asked something, and there is a window.
                if outcome.go_on && self.app.is_some() && self.display {
                    self.listen(true);
                    return;
                }
                self.idle("");
            }
            Err(problem) => {
                log::info!("run: {problem}");
                self.host.buzz(Buzz::Failed);
                self.idle(problem.code());
                self.show_sign_in();
            }
        }
    }

    fn idle(&self, problem: &'static str) {
        self.host.awake(false);
        self.change(|state| {
            state.phase = "idle";
            state.problem = problem;
        });
    }

    /// Closes the microphone at once and forgets what was recorded.
    fn stop(&mut self, problem: Option<Problem>) {
        self.window_until = None;
        self.flicker_until = None;
        if let Some(run) = self.run.take() {
            run.task.abort();
            self.host.buzz(if problem.is_some() {
                Buzz::Failed
            } else {
                Buzz::Closed
            });
            self.idle(problem.map_or("", Problem::code));
        }
    }

    fn end_sign_in(&mut self) {
        if let Some(task) = self.signing.take() {
            task.abort();
            self.number += 1;
        }
        self.show_sign_in();
    }

    fn discover(&mut self) {
        self.end_sign_in();
        self.number += 1;
        let (number, events) = (self.number, self.events.clone());
        self.change(|state| {
            state.sign_in = "searching";
            // A problem stays: it may be why the app is here again.
            state.found.clear();
        });
        self.signing = Some(tokio::spawn(async move {
            let _ = events.send(Event::Found(number, discover::discover().await));
        }));
    }

    fn sign_in(&mut self, address: &str) {
        self.stop(None);
        self.end_sign_in();
        let Some(origin) = Origin::parse(address) else {
            self.change(|state| state.problem = Problem::Protocol.code());
            return;
        };
        let Some(wifi) = self.host.wifi() else {
            self.change(|state| state.problem = Problem::NoWifi.code());
            return;
        };
        self.change(|state| state.problem = "");
        self.start_sign_in(origin, wifi);
    }

    fn start_sign_in(
        &mut self,
        origin: Origin,
        wifi: std::net::IpAddr,
    ) -> oneshot::Receiver<String> {
        self.number += 1;
        let (number, events, context) = (self.number, self.events.clone(), self.context.clone());
        // For the tests, which are the phone.
        let (shown, url) = oneshot::channel();
        self.signing = Some(tokio::spawn(async move {
            let show = |bits, size| {
                let _ = events.send(Event::Code(number, bits, size));
            };
            let result =
                match tokio::time::timeout(SIGN_IN, sign_in(&context, origin, wifi, shown, show))
                    .await
                {
                    Ok(result) => result,
                    Err(_) => Err(Problem::Timeout),
                };
            let _ = events.send(Event::SignedIn(number, result));
        }));
        url
    }
}

async fn sign_in(
    context: &Context,
    origin: Origin,
    wifi: std::net::IpAddr,
    shown: oneshot::Sender<String>,
    show: impl Fn(Vec<bool>, i32),
) -> Result<(Pending, String), Problem> {
    let (state, verifier) = (auth::random(16), auth::random(32));
    let listener = Listener::bind((wifi, 0).into(), state.clone())
        .await
        .map_err(|error| {
            log::warn!("sign-in: {error}");
            Problem::NoWifi
        })?;
    let address = listener.address().map_err(|_| Problem::NoWifi)?;
    let client_id = format!("http://{address}/");
    let url = format!(
        "{origin}/auth/authorize?response_type=code&client_id={}&redirect_uri={}&state={state}\
         &code_challenge={}&code_challenge_method=S256",
        escape(&client_id),
        escape(&format!("{client_id}cb")),
        auth::challenge(&verifier),
    );
    let code = qrcodegen::QrCode::encode_text(&url, qrcodegen::QrCodeEcc::Low)
        .map_err(|_| Problem::Protocol)?;
    let size = code.size();
    show(
        (0..size * size)
            .map(|at| code.get_module(at % size, at / size))
            .collect(),
        size,
    );
    let _ = shown.send(url);
    let code = listener.code().await.map_err(|_| Problem::NoWifi)?;
    show(Vec::new(), 0);
    let grant = Grant {
        origin: &origin,
        client_id: &client_id,
        code: &code,
        verifier: &verifier,
    };
    let (token, pending) = context.auth.exchange(&grant).await?;
    let access = Access { origin, token };
    let limit = context.limits.connect * 2;
    let user = assist::user_name(&context.net, &access, limit).await?;
    Ok((pending, user))
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
