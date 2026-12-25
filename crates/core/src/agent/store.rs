//! What the agent remembers, in one directory that only this user can read.
//!
//! The commands of `roamer agent` and the running service share these files.
//! The service reads them for every request, so a change counts at once.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::SystemTime,
};

use roamer_protocol::{
    files::PrivateDirectory,
    identity::{Fingerprint, Identity},
    message::AppId,
    pairing::{Code, Offer, Rejected},
    video::Settings,
};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use crate::agent::windows::account::Account;
use crate::state::StoreError;

/// A paired client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub fingerprint: Fingerprint,
    /// What the client calls itself. Only for showing to the owner.
    pub name: String,
}

/// Who moves the windows that the user drags, and snaps them to the edges of the
/// screen. The compositor takes the same names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Snapping {
    Host,
    #[default]
    Client,
}

impl Snapping {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Client => "client",
        }
    }
}

const CLIENTS: &str = "clients.json";
const PUBLISHED: &str = "published.json";
const OFFER: &str = "pairing.json";
#[cfg(windows)]
const ACCOUNT: &str = "account.json";
#[cfg(windows)]
const STREAMING: &str = "streaming.json";
const ENCODER: &str = "encoder.json";
const ENCODER_SETTINGS: &str = "encoder-settings.json";
const SNAPPING: &str = "snapping.json";

#[derive(Debug, Clone)]
pub struct Store(PrivateDirectory);

impl Store {
    pub fn open(directory: &Path) -> Result<Self, StoreError> {
        Ok(Self(PrivateDirectory::open(directory)?))
    }

    pub fn identity(&self) -> Result<Identity, StoreError> {
        Ok(self.0.identity()?)
    }

    pub fn published(&self) -> Result<BTreeSet<AppId>, StoreError> {
        Ok(self.0.read(PUBLISHED)?)
    }

    /// Returns false if the app was already published.
    pub fn publish(&self, app: AppId) -> Result<bool, StoreError> {
        let add = |apps: &mut BTreeSet<AppId>| apps.insert(app);
        Ok(self.0.update(PUBLISHED, add)?)
    }

    /// Returns false if the app was not published.
    pub fn unpublish(&self, app: &AppId) -> Result<bool, StoreError> {
        let remove = |apps: &mut BTreeSet<AppId>| apps.remove(app);
        Ok(self.0.update(PUBLISHED, remove)?)
    }

    /// The Windows account that runs the apps.
    #[cfg(windows)]
    pub fn account(&self) -> Result<Option<Account>, StoreError> {
        Ok(self.0.read(ACCOUNT)?)
    }

    #[cfg(windows)]
    pub fn set_account(&self, account: Account) -> Result<(), StoreError> {
        let set = |stored: &mut Option<Account>| *stored = Some(account);
        Ok(self.0.update(ACCOUNT, set)?)
    }

    /// Whether the owner lets clients use apps without the Windows password.
    #[cfg(windows)]
    pub fn streaming(&self) -> Result<bool, StoreError> {
        Ok(self.0.read(STREAMING)?)
    }

    #[cfg(windows)]
    pub fn set_streaming(&self, allowed: bool) -> Result<(), StoreError> {
        let set = |stored: &mut bool| *stored = allowed;
        Ok(self.0.update(STREAMING, set)?)
    }

    /// The encoder for video that the owner has chosen. Without one, the first
    /// that works is used.
    pub fn encoder(&self) -> Result<Option<String>, StoreError> {
        Ok(self.0.read(ENCODER)?)
    }

    pub fn set_encoder(&self, encoder: Option<String>) -> Result<(), StoreError> {
        let set = |stored: &mut Option<String>| *stored = encoder;
        Ok(self.0.update(ENCODER, set)?)
    }

    /// How that encoder does its work.
    pub fn encoder_settings(&self) -> Result<Settings, StoreError> {
        Ok(self.0.read(ENCODER_SETTINGS)?)
    }

    pub fn set_encoder_settings(&self, settings: Settings) -> Result<(), StoreError> {
        let set = |stored: &mut Settings| *stored = settings;
        Ok(self.0.update(ENCODER_SETTINGS, set)?)
    }

    pub fn snapping(&self) -> Result<Snapping, StoreError> {
        Ok(self.0.read(SNAPPING)?)
    }

    pub fn set_snapping(&self, snapping: Snapping) -> Result<(), StoreError> {
        let set = |stored: &mut Snapping| *stored = snapping;
        Ok(self.0.update(SNAPPING, set)?)
    }

    pub fn clients(&self) -> Result<Vec<Client>, StoreError> {
        let clients: BTreeMap<String, Client> = self.0.read(CLIENTS)?;
        Ok(clients.into_values().collect())
    }

    pub fn is_paired(&self, client: Fingerprint) -> Result<bool, StoreError> {
        let clients: BTreeMap<String, Client> = self.0.read(CLIENTS)?;
        Ok(clients.contains_key(&client.to_string()))
    }

    /// Returns false if the client was not paired.
    pub fn unpair(&self, client: &str) -> Result<bool, StoreError> {
        let remove = |clients: &mut BTreeMap<String, Client>| clients.remove(client).is_some();
        Ok(self.0.update(CLIENTS, remove)?)
    }

    /// Makes a new code. An older one stops working.
    pub fn offer_pairing(&self) -> Result<Code, StoreError> {
        let code = Code::generate();
        let offer = Offer::new(&code, SystemTime::now())?;
        self.0.update(OFFER, |stored| *stored = Some(offer))?;
        Ok(code)
    }

    /// What is left of the last code: nothing once a client has paired with it.
    pub fn offer(&self) -> Result<Option<Offer>, StoreError> {
        Ok(self.0.read(OFFER)?)
    }

    /// Takes one attempt off the current code and returns it.
    pub fn use_attempt(&self) -> Result<Offer, StoreError> {
        self.0.update(OFFER, |stored: &mut Option<Offer>| {
            let offer = stored.as_mut().ok_or(Rejected)?;
            offer.use_attempt(SystemTime::now())?;
            Ok(offer.clone())
        })?
    }

    /// Pairs a client that proved to know the code, and uses the code up.
    ///
    /// Fails if the code was used, replaced or expired in the meantime.
    pub fn complete_pairing(&self, used: &Offer, client: Client) -> Result<(), StoreError> {
        self.0.update(OFFER, |stored: &mut Option<Offer>| {
            let current = stored.take_if(|offer| offer.is_same(used));
            let current = current.ok_or(Rejected)?;
            // The last attempt may be the right one, so only the time counts here.
            if current.is_expired(SystemTime::now()) {
                return Err(StoreError::from(Rejected));
            }
            Ok(())
        })??;
        self.0
            .update(CLIENTS, |clients: &mut BTreeMap<String, Client>| {
                clients.insert(client.fingerprint.to_string(), client);
            })?;
        Ok(())
    }
}
