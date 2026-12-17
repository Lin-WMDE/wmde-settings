// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the list of network profiles and which one is on, kept in the user's config.

use std::collections::HashMap;

use cosmic_config::{ConfigGet, ConfigSet};
use nmrs::raw::zvariant::{OwnedValue, Value};
use serde::{Deserialize, Serialize};

use super::super::backend::{self, Error, RawSettings};

const CONFIG_ID: &str = "fun.wmde.NetworkProfiles";

/// `user.data` key of a connection that belongs to one profile; its value is the profile's id.
/// Connections without it belong to every profile.
pub const PROFILE_KEY: &str = "fun.wmde.network-profile";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// The uuid of the VPN that stays on while the profile is on.
    #[serde(default)]
    pub vpn: Option<String>,
    /// Nothing but the local network goes out except through the VPN.
    #[serde(default)]
    pub vpn_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profiles {
    pub list: Vec<Profile>,
    /// The id of the profile that is on.
    pub active: Option<String>,
}

impl Profiles {
    pub fn get(&self, id: &str) -> Option<&Profile> {
        self.list.iter().find(|profile| profile.id == id)
    }

    pub fn active(&self) -> Option<&Profile> {
        self.get(self.active.as_deref()?)
    }
}

fn config() -> Option<cosmic_config::Config> {
    cosmic_config::Config::new(CONFIG_ID, 1)
        .inspect_err(|why| tracing::error!(?why, "network profiles config"))
        .ok()
}

pub fn load() -> Profiles {
    let Some(config) = config() else {
        return Profiles::default();
    };

    let list: Vec<Profile> = config.get("profiles").unwrap_or_default();
    let active = config
        .get::<Option<String>>("active")
        .ok()
        .flatten()
        .filter(|id| list.iter().any(|profile| &profile.id == id));

    Profiles { list, active }
}

pub fn save(profiles: &Profiles) -> Result<(), String> {
    let config = config().ok_or_else(|| "no config".to_owned())?;
    config
        .set("profiles", &profiles.list)
        .and_then(|()| config.set("active", &profiles.active))
        .map_err(|why| format!("{why:?}"))
}

/// Gives a new connection to the profile that is on, if there is one: what is made while a
/// profile is on belongs to it.
pub fn mark(settings: &mut RawSettings) -> Result<(), Error> {
    match load().active {
        Some(id) => set_mark(settings, &id),
        None => Ok(()),
    }
}

/// Puts the profile mark into the `user.data` of a new connection, next to what is there.
pub fn set_mark(settings: &mut RawSettings, profile: &str) -> Result<(), Error> {
    let user = settings.entry("user".to_owned()).or_default();
    let mut data: HashMap<String, String> = user
        .get("data")
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::try_from(data).ok())
        .unwrap_or_default();
    data.insert(PROFILE_KEY.to_owned(), profile.to_owned());
    user.insert("data".to_owned(), owned_data(data)?);
    Ok(())
}

pub fn owned_data(data: HashMap<String, String>) -> Result<OwnedValue, Error> {
    backend::owned(Value::from(data))
}

/// A fresh profile id.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
mod tests {
    use super::super::super::backend::section;
    use super::*;

    #[test]
    fn the_mark_joins_other_user_data() {
        let data = HashMap::from([("fun.wmde.bridge-source".to_owned(), "x".to_owned())]);
        let mut settings = RawSettings::from([(
            "user".to_owned(),
            section([("data", Value::from(data))]).unwrap(),
        )]);
        set_mark(&mut settings, "p1").unwrap();

        let data: HashMap<String, String> =
            HashMap::try_from(settings["user"]["data"].try_clone().unwrap()).unwrap();
        assert_eq!(data["fun.wmde.bridge-source"], "x");
        assert_eq!(data[PROFILE_KEY], "p1");

        let mut empty = RawSettings::new();
        set_mark(&mut empty, "p2").unwrap();
        let data: HashMap<String, String> =
            HashMap::try_from(empty["user"]["data"].try_clone().unwrap()).unwrap();
        assert_eq!(data[PROFILE_KEY], "p2");
    }
}
