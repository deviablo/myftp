use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

/// Where passwords are kept, by [`crate::Server::secret`].
#[async_trait]
pub trait Secrets: Send + Sync {
    async fn get(&self, id: &str) -> Option<String>;
    /// `false` if it could not be kept. The password then has to be asked for again next time.
    async fn set(&self, id: &str, name: &str, secret: &str) -> bool;
    /// `false` if it may still be there.
    async fn remove(&self, id: &str) -> bool;
}

/// The keyring of the desktop, or the portal inside of a sandbox.
pub struct Keyring {
    app: String,
    /// For desktops without a keyring: at least until the app is closed.
    now: Memory,
}

impl Keyring {
    pub fn new(app: impl Into<String>) -> Keyring {
        Keyring { app: app.into(), now: Memory::default() }
    }

    async fn open(&self) -> Option<oo7::Keyring> {
        let keyring = oo7::Keyring::new().await.ok()?;
        keyring.unlock().await.ok()?;
        Some(keyring)
    }
}

#[async_trait]
impl Secrets for Keyring {
    async fn get(&self, id: &str) -> Option<String> {
        if let Some(secret) = self.now.get(id).await {
            return Some(secret);
        }
        let found = self.open().await?.search_items(&vec![("app", self.app.as_str()), ("server", id)]).await.ok()?;
        let secret = found.first()?.secret().await.ok()?;
        String::from_utf8(secret.to_vec()).ok()
    }

    async fn set(&self, id: &str, name: &str, secret: &str) -> bool {
        let kept = match self.open().await {
            Some(k) => k.create_item(&format!("My FTP: {name}"), &vec![("app", self.app.as_str()), ("server", id)], secret, true).await.is_ok(),
            None => false,
        };
        if kept {
            self.now.remove(id).await;
        } else {
            self.now.set(id, name, secret).await;
        }
        kept
    }

    async fn remove(&self, id: &str) -> bool {
        self.now.remove(id).await;
        // Without a keyring, there is nothing in it.
        let Ok(keyring) = oo7::Keyring::new().await else { return true };
        keyring.unlock().await.is_ok() && keyring.delete(&vec![("app", self.app.as_str()), ("server", id)]).await.is_ok()
    }
}

/// Forgets everything at the end. For demonstrations and tests.
#[derive(Default)]
pub struct Memory(Mutex<HashMap<String, String>>);

#[async_trait]
impl Secrets for Memory {
    async fn get(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().get(id).cloned()
    }

    async fn set(&self, id: &str, _: &str, secret: &str) -> bool {
        self.0.lock().unwrap().insert(id.into(), secret.into());
        true
    }

    async fn remove(&self, id: &str) -> bool {
        self.0.lock().unwrap().remove(id);
        true
    }
}
