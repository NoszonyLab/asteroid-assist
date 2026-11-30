//! Looks for Home Assistant in the network.

use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::time::{Instant, timeout_at};

use crate::origin::Origin;

const SERVICE: &str = "_home-assistant._tcp.local.";
const LIMIT: Duration = Duration::from_secs(4);
const MOST: usize = 5;

struct Search(ServiceDaemon);

impl Drop for Search {
    fn drop(&mut self) {
        // Its thread would go on otherwise.
        let _ = self.0.shutdown();
    }
}

/// The external addresses that are announced. The network is not trusted: the
/// user sees the address and confirms it.
pub async fn discover() -> Vec<Origin> {
    let mut found = Vec::new();
    let search = || -> mdns_sd::Result<_> {
        let daemon = Search(ServiceDaemon::new()?);
        let events = daemon.0.browse(SERVICE)?;
        Ok((daemon, events))
    };
    let (_daemon, events) = match search() {
        Ok(search) => search,
        Err(error) => {
            log::info!("discovery: {error}");
            return found;
        }
    };
    let end = Instant::now() + LIMIT;
    while let Ok(Ok(event)) = timeout_at(end, events.recv_async()).await {
        if let ServiceEvent::ServiceResolved(service) = event
            && let Some(origin) = service
                .get_property_val_str("external_url")
                .and_then(Origin::parse)
            && !found.contains(&origin)
            && found.len() < MOST
        {
            found.push(origin);
        }
    }
    found
}
