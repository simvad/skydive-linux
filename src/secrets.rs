//! The keys of the providers, in the keyring of the system (KWallet or GNOME Keyring, through the Secret Service).
use std::{
    collections::HashMap,
    sync::{OnceLock, RwLock},
    time::Duration,
};
use futures::StreamExt;
use zbus::{
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
    Connection, MatchRule, MessageStream,
};

const SERVICE: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const APP: &str = "skydive-linux";
/// The person may have to type the password of the keyring.
const PATIENCE: Duration = Duration::from_secs(120);

fn known() -> &'static RwLock<HashMap<String, Option<String>>> {
    static KNOWN: OnceLock<RwLock<HashMap<String, Option<String>>>> = OnceLock::new();
    KNOWN.get_or_init(Default::default)
}

/// What was already read, without waiting.
pub fn cached(provider: &str) -> Option<String> {
    known().read().ok()?.get(provider)?.clone()
}

pub fn remember(provider: &str, key: Option<String>) {
    if let Ok(mut known) = known().write() {
        known.insert(provider.to_owned(), key);
    }
}

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

struct Keyring {
    bus: Connection,
    session: OwnedObjectPath,
}

impl Keyring {
    async fn open() -> zbus::Result<Self> {
        let bus = Connection::session().await?;
        let reply = bus.call_method(Some(SERVICE), ROOT, Some("org.freedesktop.Secret.Service"), "OpenSession", &("plain", Value::from(""))).await?;
        let (_, session): (OwnedValue, OwnedObjectPath) = reply.body().deserialize()?;
        Ok(Self { bus, session })
    }

    async fn service<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, method: &str, body: &B) -> zbus::Result<zbus::Message> {
        self.bus.call_method(Some(SERVICE), ROOT, Some("org.freedesktop.Secret.Service"), method, body).await
    }

    async fn answered(&self, prompt: &OwnedObjectPath) -> zbus::Result<()> {
        if prompt.as_str() == "/" {
            return Ok(());
        }
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.Secret.Prompt")?
            .member("Completed")?
            .path(prompt.as_str())?
            .build();
        let mut answers = MessageStream::for_match_rule(rule, &self.bus, None).await?;
        self.bus.call_method(Some(SERVICE), prompt, Some("org.freedesktop.Secret.Prompt"), "Prompt", &"").await?;
        let answer = answers.next().await.ok_or_else(|| zbus::Error::Failure("no answer".into()))??;
        let (dismissed, _): (bool, OwnedValue) = answer.body().deserialize()?;
        if dismissed { Err(zbus::Error::Failure("dismissed".into())) } else { Ok(()) }
    }

    async fn unlock(&self, what: &[ObjectPath<'_>]) -> zbus::Result<()> {
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = self.service("Unlock", &(what,)).await?.body().deserialize()?;
        self.answered(&prompt).await
    }

    async fn read(&self, provider: &str) -> zbus::Result<Option<String>> {
        let about = HashMap::from([("application", APP), ("provider", provider)]);
        let (open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = self.service("SearchItems", &(about,)).await?.body().deserialize()?;
        let item = match (open.first(), locked.first()) {
            (Some(item), _) => item,
            (None, Some(item)) => {
                self.unlock(&[item.as_ref()]).await?;
                item
            }
            _ => return Ok(None),
        };
        let reply = self.bus.call_method(Some(SERVICE), item, Some("org.freedesktop.Secret.Item"), "GetSecret", &(&self.session,)).await?;
        let (secret,): (Secret,) = reply.body().deserialize()?;
        Ok(String::from_utf8(secret.2).ok().filter(|s| !s.is_empty()))
    }

    async fn write(&self, provider: &str, label: &str, key: &str) -> zbus::Result<()> {
        let collection = ObjectPath::try_from("/org/freedesktop/secrets/aliases/default")?;
        self.unlock(&[collection.as_ref()]).await?;
        let about = HashMap::from([("application", APP), ("provider", provider)]);
        let properties = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(format!("Skydive Linux: {label}"))),
            ("org.freedesktop.Secret.Item.Attributes", Value::from(about)),
        ]);
        let secret = (&self.session, Vec::<u8>::new(), key.as_bytes().to_vec(), "text/plain");
        let reply = self
            .bus
            .call_method(Some(SERVICE), &collection, Some("org.freedesktop.Secret.Collection"), "CreateItem", &(properties, secret, true))
            .await?;
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize()?;
        self.answered(&prompt).await
    }
}

/// Reads the key once; whatever comes of it is remembered.
pub async fn load(provider: &str) {
    if known().read().is_ok_and(|k| k.contains_key(provider)) {
        return;
    }
    let read = async { Keyring::open().await?.read(provider).await };
    // No keyring here is the same as no key in it.
    let key = tokio::time::timeout(PATIENCE, read).await.ok().and_then(Result::ok).flatten();
    remember(provider, key);
}

pub async fn save(provider: &str, label: &str, key: &str) -> Result<(), String> {
    remember(provider, Some(key.to_owned()));
    // Tests never touch the keyring of whoever runs them.
    if cfg!(test) {
        return Ok(());
    }
    let write = async { Keyring::open().await?.write(provider, label, key).await };
    match tokio::time::timeout(PATIENCE, write).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(format!("Could not use the keyring: {e}")),
        Err(_) => Err("The keyring did not answer.".into()),
    }
}
