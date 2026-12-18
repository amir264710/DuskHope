//! Saved connections. Profiles (name, address, nickname) live in a small JSON file;
//! passwords go to the OS keychain (Keychain / Credential Manager / Secret Service),
//! never to disk in clear text. All keychain calls happen off the UI thread.

use std::{fs, path::PathBuf, sync::mpsc::Sender, thread};

use serde::{Deserialize, Serialize};

const SERVICE: &str = "DuskHope";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Dusk,
    TeamSpeak,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Dusk => "DuskHope",
            Kind::TeamSpeak => "TeamSpeak",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Profile {
    #[serde(default)]
    pub kind: Kind,
    pub name: String,
    pub address: String,
    pub nickname: String,
}

impl Profile {
    pub fn id(&self) -> String {
        let base = format!("{}|{}", self.address.trim(), self.nickname.trim());
        match self.kind {
            Kind::Dusk => base,
            Kind::TeamSpeak => format!("ts:{base}"),
        }
    }
    pub fn title(&self) -> &str {
        if self.name.trim().is_empty() { &self.address } else { &self.name }
    }
}

fn path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("DuskHope").join("profiles.json")
}

pub fn load() -> Vec<Profile> {
    fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(profiles: &[Profile]) {
    let p = path();
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(t) = serde_json::to_string_pretty(profiles) {
        let _ = fs::write(p, t);
    }
}

pub enum KeyMsg {
    Loaded(String, String),
    Failed(String),
}

/// Fetch all saved passwords in the background.
pub fn load_passwords(ids: Vec<String>, tx: Sender<KeyMsg>) {
    thread::spawn(move || {
        for id in ids {
            match keyring::Entry::new(SERVICE, &id).and_then(|e| e.get_password()) {
                Ok(pw) => {
                    let _ = tx.send(KeyMsg::Loaded(id, pw));
                }
                Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    let _ = tx.send(KeyMsg::Failed(format!("keychain: {e}")));
                    return;
                }
            }
        }
    });
}

/// Store (or clear, when empty) a password in the background.
pub fn set_password(id: String, password: String, tx: Sender<KeyMsg>) {
    thread::spawn(move || {
        let r = keyring::Entry::new(SERVICE, &id).and_then(|e| {
            if password.is_empty() {
                match e.delete_credential() {
                    Err(keyring::Error::NoEntry) => Ok(()),
                    r => r,
                }
            } else {
                e.set_password(&password)
            }
        });
        if let Err(e) = r {
            let _ = tx.send(KeyMsg::Failed(format!("password not saved: {e}")));
        }
    });
}

pub fn delete_password(id: String) {
    thread::spawn(move || {
        if let Ok(e) = keyring::Entry::new(SERVICE, &id) {
            let _ = e.delete_credential();
        }
    });
}
