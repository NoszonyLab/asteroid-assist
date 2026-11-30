//! The watch: the button, vibration, staying awake, the app.

use std::{collections::HashMap, net::IpAddr, sync::Arc, time::Duration};

use futures_util::StreamExt as _;
use tokio::{process::Command, sync::watch, time::sleep};
use zbus::{Connection, MatchRule, MessageStream, message::Type, zvariant::Value};

use crate::{
    engine::{self, Buzz, Handle, Host},
    wifi,
};

const RETRY: Duration = Duration::from_secs(5);
const MCE: &str = "com.nokia.mce";
const MCE_PATH: &str = "/com/nokia/mce/request";
const MCE_REQUEST: &str = "com.nokia.mce.request";
/// What mce is configured to say on a double press.
const ARGUMENT: &str = "assist";
const SESSION: &str = "assistd";
const APP: &str = "asteroid-assist";
/// mce forgets a session that is not renewed after a minute or so.
const RENEW: Duration = Duration::from_secs(20);

pub struct Watch {
    bus: Connection,
    awake: watch::Sender<bool>,
}

impl Watch {
    pub fn new(bus: Connection) -> Arc<Self> {
        let (awake, wanted) = watch::channel(false);
        tokio::spawn(keep_awake(bus.clone(), wanted));
        Arc::new(Self { bus, awake })
    }
}

impl Host for Watch {
    fn buzz(&self, buzz: Buzz) {
        let event = match buzz {
            Buzz::Listening => "notif_strong",
            Buzz::Closed | Buzz::Failed => "press",
        };
        let bus = self.bus.clone();
        tokio::spawn(async move {
            let properties: HashMap<&str, Value> = HashMap::new();
            let played = bus
                .call_method(
                    Some("com.nokia.NonGraphicFeedback1.Backend"),
                    "/com/nokia/NonGraphicFeedback1",
                    Some("com.nokia.NonGraphicFeedback1"),
                    "Play",
                    &(event, properties),
                )
                .await;
            if let Err(error) = played {
                log::warn!("vibration: {error}");
            }
        });
    }

    fn awake(&self, awake: bool) {
        let _ = self.awake.send_replace(awake);
    }

    fn launch_app(&self) {
        tokio::spawn(async {
            match Command::new(APP).kill_on_drop(false).spawn() {
                Ok(mut child) => {
                    let _ = child.wait().await;
                }
                Err(error) => log::warn!("{APP}: {error}"),
            }
        });
    }

    fn wifi(&self) -> Option<IpAddr> {
        wifi::address()
    }
}

async fn keep_awake(bus: Connection, mut wanted: watch::Receiver<bool>) {
    let mce = async |member: &str| {
        let called = bus
            .call_method(Some(MCE), MCE_PATH, Some(MCE_REQUEST), member, &SESSION)
            .await;
        if let Err(error) = called {
            log::warn!("{member}: {error}");
        }
    };
    // phone-link may not be installed, and Wi-Fi needs none of it.
    let link = async |member: &str| {
        let called = bus
            .call_method(
                Some("org.asteroidos.PhoneLink"),
                "/org/asteroidos/PhoneLink",
                Some("org.asteroidos.PhoneLink1"),
                member,
                &(),
            )
            .await;
        if let Err(error) = called {
            log::debug!("{member}: {error}");
        }
    };
    loop {
        if wanted.wait_for(|awake| *awake).await.is_err() {
            return;
        }
        mce("req_cpu_keepalive_start").await;
        link("Acquire").await;
        loop {
            tokio::select! {
                ended = async { wanted.wait_for(|awake| !*awake).await.is_err() } => {
                    if ended {
                        return;
                    }
                    break;
                }
                () = sleep(RENEW) => mce("req_cpu_keepalive_start").await,
            }
        }
        link("Release").await;
        mce("req_cpu_keepalive_stop").await;
    }
}

/// Tells the engine whether the display is on.
pub async fn display(bus: Connection, engine: Handle) {
    loop {
        if let Err(error) = watch_display(&bus, &engine).await {
            log::warn!("display: {error}");
        }
        sleep(RETRY).await;
    }
}

async fn watch_display(bus: &Connection, engine: &Handle) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(MCE)?
        .path("/com/nokia/mce/signal")?
        .interface("com.nokia.mce.signal")?
        .member("display_status_ind")?
        .build();
    let mut signals = MessageStream::for_match_rule(rule, bus, Some(16)).await?;
    while let Some(message) = signals.next().await {
        let message = message?;
        if is_mce(bus, &message).await? {
            let body = message.body();
            let state: &str = body.deserialize().unwrap_or_default();
            engine.send(engine::Command::Display(state != "off"));
        }
    }
    Ok(())
}

async fn is_mce(bus: &Connection, message: &zbus::Message) -> zbus::Result<bool> {
    let names = zbus::fdo::DBusProxy::new(bus).await?;
    let owner = match names.get_name_owner(MCE.try_into()?).await {
        Ok(owner) => owner,
        Err(zbus::fdo::Error::NameHasNoOwner(_)) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let header = message.header();
    Ok(header.sender().is_some_and(|sender| *sender == *owner))
}

/// Waits for the double press that mce tells of. Anybody may send such a
/// signal; only the one of mce counts.
pub async fn button(bus: Connection, engine: Handle) {
    loop {
        if let Err(error) = listen(&bus, &engine).await {
            log::warn!("button: {error}");
        }
        sleep(RETRY).await;
    }
}

async fn listen(bus: &Connection, engine: &Handle) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(MCE)?
        .path("/com/nokia/mce/signal")?
        .interface("com.nokia.mce.signal")?
        .member("power_button_trigger")?
        .add_arg(ARGUMENT)?
        .build();
    let mut signals = MessageStream::for_match_rule(rule, bus, Some(4)).await?;
    while let Some(message) = signals.next().await {
        let message = message?;
        let body = message.body();
        let argument: &str = body.deserialize().unwrap_or_default();
        if argument == ARGUMENT && is_mce(bus, &message).await? {
            engine.send(engine::Command::Press);
        }
    }
    Ok(())
}
