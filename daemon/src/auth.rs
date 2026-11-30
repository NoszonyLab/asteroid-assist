//! The tokens of Home Assistant.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::{
    clock,
    net::Net,
    origin::Origin,
    problem::Problem,
    store::{Credentials, Store},
};

/// A token is not used in its last minute.
const MARGIN: Duration = Duration::from_secs(60);

pub fn random(bytes: usize) -> String {
    let mut data = vec![0; bytes];
    getrandom::fill(&mut data).expect("the kernel has randomness");
    URL_SAFE_NO_PAD.encode(data)
}

/// What PKCE shows first, of the verifier that is shown last.
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// What a sign-in needs at its end, in memory only.
pub struct Grant<'a> {
    pub origin: &'a Origin,
    pub client_id: &'a str,
    pub code: &'a str,
    pub verifier: &'a str,
}

/// Where to connect, and with what.
pub struct Access {
    pub origin: Origin,
    pub token: String,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

#[derive(Default)]
struct Kept {
    credentials: Option<Credentials>,
    access: Option<(String, Duration)>,
}

pub struct Auth {
    net: Net,
    store: Store,
    /// Never held while waiting for anything.
    kept: Mutex<Kept>,
    /// One renewal at a time.
    renewal: tokio::sync::Mutex<()>,
}

impl Auth {
    pub fn new(net: Net, store: Store) -> Self {
        let credentials = store.load().unwrap_or_else(|error| {
            log::warn!("sign-in: {error}");
            None
        });
        Self {
            net,
            store,
            kept: Mutex::new(Kept {
                credentials,
                access: None,
            }),
            renewal: Default::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Host and user, if somebody is signed in.
    pub fn who(&self) -> Option<(String, String)> {
        let kept = self.kept();
        let who = kept.credentials.as_ref()?;
        Some((origin(who).name(), who.user.clone()))
    }

    pub async fn access(&self) -> Result<Access, Problem> {
        let _one = self.renewal.lock().await;
        let credentials = {
            let kept = self.kept();
            let credentials = kept.credentials.clone().ok_or(Problem::SignedOut)?;
            if let Some((token, until)) = &kept.access
                && clock::now() + MARGIN < *until
            {
                return Ok(Access {
                    origin: origin(&credentials),
                    token: token.clone(),
                });
            }
            credentials
        };
        let origin = origin(&credentials);
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", credentials.refresh_token.as_str()),
            ("client_id", credentials.client_id.as_str()),
        ];
        let (status, body) = self.net.post(&origin, "/auth/token", &form).await?;
        let mut kept = self.kept();
        // Somebody signed out, or in, in the meantime.
        if kept.credentials.as_ref() != Some(&credentials) {
            return Err(Problem::SignedOut);
        }
        if status == 200 {
            let tokens: Tokens = serde_json::from_slice(&body).map_err(|_| Problem::Protocol)?;
            kept.access = Some((
                tokens.access_token.clone(),
                clock::now() + Duration::from_secs(tokens.expires_in),
            ));
            return Ok(Access {
                origin,
                token: tokens.access_token,
            });
        }
        match error_of(&body).as_str() {
            "invalid_grant" => {
                log::info!("the sign-in is over");
                *kept = Kept::default();
                self.store.delete().map_err(|error| storage(&error))?;
                Err(Problem::SignedOut)
            }
            "access_denied" => Err(Problem::Denied),
            _ => {
                log::warn!("token: status {status}");
                Err(if status >= 500 {
                    Problem::Offline
                } else {
                    Problem::Protocol
                })
            }
        }
    }

    /// The access token was refused: the next one is a new one.
    pub fn forget_access(&self) {
        self.kept().access = None;
    }

    /// Makes tokens of a code: an access token, and a sign-in that is ended
    /// unless it is kept.
    pub async fn exchange(
        self: &Arc<Self>,
        grant: &Grant<'_>,
    ) -> Result<(String, Pending), Problem> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", grant.code),
            ("client_id", grant.client_id),
            ("code_verifier", grant.verifier),
        ];
        let (status, body) = self.net.post(grant.origin, "/auth/token", &form).await?;
        if status != 200 {
            log::warn!("code: status {status}");
            return Err(if error_of(&body) == "access_denied" {
                Problem::Denied
            } else {
                Problem::Protocol
            });
        }
        let tokens: Tokens = serde_json::from_slice(&body).map_err(|_| Problem::Protocol)?;
        let refresh_token = tokens.refresh_token.ok_or(Problem::Protocol)?;
        let credentials = Credentials {
            host: grant.origin.host.clone(),
            port: grant.origin.port,
            #[cfg(test)]
            plain: grant.origin.plain,
            client_id: grant.client_id.into(),
            refresh_token,
            user: String::new(),
        };
        let pending = Pending {
            auth: self.clone(),
            credentials: Some(credentials),
        };
        Ok((tokens.access_token, pending))
    }

    /// The watch is signed out at once, also if Home Assistant cannot be told.
    pub fn sign_out(self: &Arc<Self>) -> Result<(), Problem> {
        let before = {
            let mut kept = self.kept();
            self.store.delete().map_err(|error| storage(&error))?;
            std::mem::take(&mut *kept).credentials
        };
        if let Some(before) = before {
            self.revoke(before);
        }
        Ok(())
    }

    fn revoke(self: &Arc<Self>, credentials: Credentials) {
        let net = self.net.clone();
        tokio::spawn(async move {
            let form = [("token", credentials.refresh_token.as_str())];
            if let Err(problem) = net.post(&origin(&credentials), "/auth/revoke", &form).await {
                log::info!("revoke: {problem}");
            }
        });
    }
}

/// A sign-in that is not kept yet.
pub struct Pending {
    auth: Arc<Auth>,
    credentials: Option<Credentials>,
}

impl Pending {
    /// The sign-in that was before is ended at its Home Assistant.
    pub fn keep(mut self, user: String) -> Result<(), Problem> {
        let Some(credentials) = &self.credentials else {
            return Ok(());
        };
        let credentials = Credentials {
            user,
            ..credentials.clone()
        };
        let before = {
            let mut kept = self.auth.kept();
            self.auth
                .store
                .save(&credentials)
                .map_err(|error| storage(&error))?;
            kept.access = None;
            kept.credentials.replace(credentials)
        };
        self.credentials = None;
        if let Some(before) = before {
            self.auth.revoke(before);
        }
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(credentials) = self.credentials.take() {
            self.auth.revoke(credentials);
        }
    }
}

fn origin(credentials: &Credentials) -> Origin {
    Origin {
        host: credentials.host.clone(),
        port: credentials.port,
        #[cfg(test)]
        plain: credentials.plain,
    }
}

fn storage(error: &std::io::Error) -> Problem {
    log::warn!("sign-in: {error}");
    Problem::Storage
}

fn error_of(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Answer {
        error: String,
    }
    serde_json::from_slice::<Answer>(body)
        .map(|answer| answer.error)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_of_rfc_7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(random(32).len(), 43);
        assert_ne!(random(16), random(16));
    }
}
