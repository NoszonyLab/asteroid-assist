//! Over a real bus of its own. Needs dbus-daemon.

use std::{
    io::{BufRead as _, BufReader},
    net::IpAddr,
    process::{Child, Command as Process, Stdio},
    sync::Arc,
    time::Duration,
};

use rustls::RootCertStore;
use tokio::time::{sleep, timeout};
use zbus::{Connection, connection::Builder};

use crate::{
    assist::{Context, Limits},
    auth::Auth,
    engine::{Buzz, Engine, Host, State},
    net::Net,
    pulse::Pulse,
    service,
    store::{Store, tests::directory},
    system,
};

struct Bus(Child, String);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Bus {
    fn start() -> Self {
        let mut child = Process::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self(child, address.trim().to_string())
    }

    async fn connect(&self) -> Connection {
        Builder::address(self.1.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
    }
}

#[derive(Default)]
struct Wrist(std::sync::atomic::AtomicUsize);

impl Host for Wrist {
    fn buzz(&self, _: Buzz) {}
    fn awake(&self, _: bool) {}
    fn launch_app(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn wifi(&self) -> Option<IpAddr> {
        Some(IpAddr::from([127, 0, 0, 1]))
    }
}

async fn press(from: &Connection, argument: &str) {
    tell(from, "power_button_trigger", argument).await;
}

async fn tell(from: &Connection, member: &str, argument: &str) {
    from.emit_signal(
        None::<&str>,
        "/com/nokia/mce/signal",
        "com.nokia.mce.signal",
        member,
        &argument,
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn the_button_and_the_app() {
    let bus = Bus::start();
    let net = Net::with_roots(RootCertStore::empty(), Duration::from_secs(1));
    let context = Context {
        auth: Arc::new(Auth::new(net.clone(), Store::new(directory()))),
        net,
        recorder: Arc::new(Pulse::default()),
        player: Arc::new(Pulse::default()),
        limits: Limits::default(),
    };
    let wrist = Arc::new(Wrist::default());
    let (engine, handle, state) = Engine::new(context, wrist.clone(), Duration::from_secs(1));
    let mut shown = state.clone();
    tokio::spawn(engine.serve());
    let connection = bus.connect().await;
    service::serve_on(&connection, handle.clone(), state.clone())
        .await
        .unwrap();
    tokio::spawn(service::announce(connection.clone(), state));
    tokio::spawn(service::departures(connection.clone(), handle.clone()));
    tokio::spawn(system::button(connection, handle));
    sleep(Duration::from_millis(200)).await;
    let presses = || wrist.0.load(std::sync::atomic::Ordering::SeqCst);

    // Anybody can send the signal, with or without an owner of the name.
    let stranger = bus.connect().await;
    press(&stranger, "assist").await;
    let mce = bus.connect().await;
    mce.request_name("com.nokia.mce").await.unwrap();
    press(&stranger, "assist").await;
    press(&mce, "double-tap").await;
    assert_eq!(presses(), 0);
    press(&mce, "assist").await;
    assert_eq!(presses(), 1);
    // mce starts again, and is somebody else.
    drop(mce);
    sleep(Duration::from_millis(100)).await;
    let mce = bus.connect().await;
    mce.request_name("com.nokia.mce").await.unwrap();
    press(&mce, "assist").await;
    assert_eq!(presses(), 2);

    let app = bus.connect().await;
    let call = async |method: &str, argument: Option<&str>| {
        let (path, name) = ("/org/asteroidos/Assist", Some("org.asteroidos.Assist"));
        let interface = Some("org.asteroidos.Assist1");
        match argument {
            Some(argument) => {
                app.call_method(name, path, interface, method, &argument)
                    .await
            }
            None => app.call_method(name, path, interface, method, &()).await,
        }
        .unwrap()
    };
    call("Hello", None).await;
    let told: String = call("GetState", None).await.body().deserialize().unwrap();
    assert!(told.contains("\"sign_in\":\"out\""), "{told}");
    call("SignIn", Some("home.example")).await;
    let mut until = async |wanted: &str| {
        let found = timeout(
            Duration::from_secs(3),
            shown.wait_for(|state: &State| state.sign_in == wanted),
        )
        .await;
        assert!(found.is_ok(), "{wanted}");
    };
    until("code").await;
    // The sign-in ends with the app.
    app.close().await.unwrap();
    until("out").await;
}

#[tokio::test]
async fn the_display() {
    let bus = Bus::start();
    let (handle, mut commands) = crate::engine::Handle::recorded();
    let connection = bus.connect().await;
    tokio::spawn(system::display(connection, handle));
    sleep(Duration::from_millis(200)).await;
    let (stranger, mce) = (bus.connect().await, bus.connect().await);
    mce.request_name("com.nokia.mce").await.unwrap();
    tell(&stranger, "display_status_ind", "off").await;
    assert!(commands().is_empty());
    for state in ["off", "dimmed", "on"] {
        tell(&mce, "display_status_ind", state).await;
    }
    assert_eq!(
        commands(),
        ["Display(false)", "Display(true)", "Display(true)"]
    );
}
