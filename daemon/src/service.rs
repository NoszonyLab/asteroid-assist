//! `org.asteroidos.Assist1`, for the app.

use futures_util::StreamExt as _;
use tokio::sync::watch;
use zbus::{Connection, fdo, interface, message::Header, object_server::SignalEmitter};

use crate::engine::{Command, Handle, State};

pub const NAME: &str = "org.asteroidos.Assist";
const PATH: &str = "/org/asteroidos/Assist";

struct Assist {
    engine: Handle,
    state: watch::Receiver<State>,
}

fn json(state: &State) -> String {
    serde_json::to_string(state).expect("only texts and numbers")
}

/// The state is JSON: the QML side reads it with one call.
/// One call after the other, as they come.
#[interface(name = "org.asteroidos.Assist1", spawn = false)]
impl Assist {
    fn get_state(&self) -> String {
        json(&self.state.borrow())
    }

    /// The app has a window. What follows is ended when it leaves the bus.
    fn hello(&self, #[zbus(header)] header: Header<'_>) {
        if let Some(sender) = header.sender() {
            self.engine.send(Command::Hello(sender.to_string()));
        }
    }

    fn listen(&self) {
        self.engine.send(Command::Listen);
    }

    fn finish(&self) {
        self.engine.send(Command::Finish);
    }

    fn cancel(&self) {
        self.engine.send(Command::Cancel);
    }

    fn discover(&self) {
        self.engine.send(Command::Discover);
    }

    fn sign_in(&self, address: String) {
        self.engine.send(Command::SignIn(address));
    }

    fn cancel_sign_in(&self) {
        self.engine.send(Command::CancelSignIn);
    }

    fn sign_out(&self) {
        self.engine.send(Command::SignOut);
    }

    #[zbus(signal)]
    async fn state_changed(emitter: &SignalEmitter<'_>, state: &str) -> zbus::Result<()>;
}

pub async fn serve(engine: Handle, state: watch::Receiver<State>) -> zbus::Result<Connection> {
    let bus = Connection::session().await?;
    serve_on(&bus, engine, state).await?;
    Ok(bus)
}

pub async fn serve_on(
    bus: &Connection,
    engine: Handle,
    state: watch::Receiver<State>,
) -> zbus::Result<()> {
    bus.object_server()
        .at(PATH, Assist { engine, state })
        .await?;
    bus.request_name(NAME).await
}

/// Tells the app of changes.
pub async fn announce(bus: Connection, mut state: watch::Receiver<State>) -> zbus::Result<()> {
    let emitter = SignalEmitter::new(&bus, PATH)?;
    while state.changed().await.is_ok() {
        let now = json(&state.borrow_and_update());
        Assist::state_changed(&emitter, &now).await?;
    }
    Ok(())
}

/// Tells the engine of names that leave the bus.
pub async fn departures(bus: Connection, engine: Handle) -> zbus::Result<()> {
    let names = fdo::DBusProxy::new(&bus).await?;
    let mut changes = names.receive_name_owner_changed().await?;
    while let Some(change) = changes.next().await {
        let change = change.args()?;
        if change.new_owner().is_none() {
            engine.send(Command::Gone(change.name().to_string()));
        }
    }
    Err(zbus::Error::Failure("the bus is gone".into()))
}
