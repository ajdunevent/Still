use std::collections::HashMap;

use still_rest::Session;
use tokio::sync::Mutex;

// oo7 refuses a write when another handle changed the keyring file since it was read.
static KEYRING_LOCK: Mutex<()> = Mutex::const_new(());

const ATTR_APP: &str = "application";
const SESSION_APP: &str = "still-session";
const CREDENTIALS_APP: &str = "still-credentials";
const ATTR_EMAIL: &str = "email";

#[derive(Clone)]
pub struct Credentials {
    pub email: String,
    pub password: String,
}

pub async fn load_session() -> oo7::Result<Option<Session>> {
    let _guard = KEYRING_LOCK.lock().await;
    let keyring = oo7::Keyring::new().await?;
    let Some(item) = keyring.search_items(&[(ATTR_APP, SESSION_APP)]).await?.into_iter().next() else {
        return Ok(None);
    };
    let secret = item.secret().await?;
    let session: Option<Session> = serde_json::from_slice(secret.as_bytes()).ok();
    // Sessions saved by older builds hold `%2B`.
    Ok(session.map(|mut s| {
        s.token = crate::sign_in::percent_decode(&s.token);
        s
    }))
}

pub async fn save_session(session: &Session) -> oo7::Result<()> {
    let json = serde_json::to_string(session).unwrap_or_default();
    let _guard = KEYRING_LOCK.lock().await;
    let keyring = oo7::Keyring::new().await?;
    keyring
        .create_item("Still · Calm session", &[(ATTR_APP, SESSION_APP)], json, true)
        .await
}

pub async fn load_credentials() -> oo7::Result<Option<Credentials>> {
    let _guard = KEYRING_LOCK.lock().await;
    let keyring = oo7::Keyring::new().await?;
    let Some(item) = keyring.search_items(&[(ATTR_APP, CREDENTIALS_APP)]).await?.into_iter().next() else {
        return Ok(None);
    };
    let attributes: HashMap<String, String> = item.attributes().await?;
    let Some(email) = attributes.get(ATTR_EMAIL).cloned() else { return Ok(None) };
    let secret = item.secret().await?;
    let password = String::from_utf8_lossy(secret.as_bytes()).into_owned();
    Ok(Some(Credentials { email, password }))
}

pub async fn save_credentials(creds: &Credentials) -> oo7::Result<()> {
    let _guard = KEYRING_LOCK.lock().await;
    let keyring = oo7::Keyring::new().await?;
    // Replace matches identical attributes, so a changed email leaves the old item behind.
    let _ = keyring.delete(&[(ATTR_APP, CREDENTIALS_APP)]).await;
    keyring
        .create_item(
            "Still · Calm account",
            &[(ATTR_APP, CREDENTIALS_APP), (ATTR_EMAIL, creds.email.as_str())],
            creds.password.as_str(),
            true,
        )
        .await
}

pub async fn delete_all() -> oo7::Result<()> {
    let _guard = KEYRING_LOCK.lock().await;
    let keyring = oo7::Keyring::new().await?;
    keyring.delete(&[(ATTR_APP, SESSION_APP)]).await?;
    keyring.delete(&[(ATTR_APP, CREDENTIALS_APP)]).await
}
