use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;

use crate::error::ApiError;
use serde_json::Value;

use crate::catalog::{parse_account, parse_filters, parse_terms, Account, Feed, Language, Pack, PlayReport, SearchFilter, Stats};
use crate::scene::{Scene, ScenesResponse};
use crate::model::{Favorites, FavesResponse, Program, ProgramResponse};

const API_BASE: &str = "https://www.calm.com/webapi/authproxy";
const WEB_ORIGIN: &str = "https://www.calm.com";
// Copied from a web app deployment. Needn't track new ones.
const DEVICE_VERSION: &str = "c8cab479-prod-www";
const DEVICE_PLATFORM: &str = "www";
const DEVICE_CAPABILITIES: &str = "v1;signedCookie;streamOnly";
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub token: String,
    pub user_id: String,
    pub device_id: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("token", &"<redacted>")
            .field("user_id", &self.user_id)
            .field("device_id", &self.device_id)
            .finish()
    }
}

impl Session {
    pub fn new_device_id() -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

pub type ByteStream = std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, ApiError>> + Send>>;

#[derive(Clone)]
pub struct Client {
    http: wreq::Client,
    jar: Arc<wreq::cookie::Jar>,
    session: Arc<Session>,
    user_agent: String,
    timezone: String,
}

enum Method {
    Get,
    Post,
    Delete,
}

impl Client {
    pub fn new(session: Session, timezone: &str) -> Result<Self, ApiError> {
        Self::new_with_user_agent(session, timezone, DEFAULT_USER_AGENT)
    }

    /// The TLS fingerprint is Safari's, so the User-Agent should match.
    pub fn new_with_user_agent(session: Session, timezone: &str, user_agent: &str) -> Result<Self, ApiError> {
        let jar = Arc::new(wreq::cookie::Jar::default());
        for (name, value) in [
            ("calm-user-token", session.token.as_str()),
            ("calm-user-id", session.user_id.as_str()),
            ("x-device-id", session.device_id.as_str()),
        ] {
            jar.add(format!("{name}={value}; Domain=www.calm.com; Path=/"), "https://www.calm.com/");
        }
        // wreq's emulation overwrites default_headers, so headers go on each request.
        let http = wreq::Client::builder()
            .cookie_provider(jar.clone())
            .emulation(wreq_util::Emulation::Safari18)
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Some(Duration::from_secs(60)))
            .build()?;
        Ok(Self {
            http,
            jar,
            session: Arc::new(session),
            user_agent: user_agent.to_string(),
            timezone: timezone.to_string(),
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Refreshes the 24-hour CloudFront cookies.
    pub async fn register_device(&self) -> Result<(), ApiError> {
        self.request_raw(Method::Post, "/device", &[], None, "/app", true).await.map(|_| ())
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// `name=value` pairs for streaming video from content.calm.com, set by `register_device`.
    pub fn cdn_cookies(&self) -> Vec<String> {
        self.jar
            .matches("https://content.calm.com/")
            .filter(|c| c.name().starts_with("CloudFront-"))
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect()
    }

    pub fn set_cdn_cookies(&self, cookies: &[String]) {
        for cookie in cookies {
            self.jar.add(format!("{cookie}; Domain=calm.com; Path=/; Secure"), "https://www.calm.com/");
        }
    }

    pub async fn account(&self) -> Result<Account, ApiError> {
        let body = self.request_raw(Method::Get, "/v2/me", &[], None, "/app/profile", false).await?;
        let v: Value = serde_json::from_str(&body).map_err(|e| ApiError::Shape(format!("/v2/me: {e}")))?;
        Ok(parse_account(&v))
    }

    pub async fn stats(&self) -> Result<Stats, ApiError> {
        self.request(Method::Get, "/stats", &[], "/app/profile/stats", false).await
    }

    pub async fn languages(&self) -> Result<Vec<Language>, ApiError> {
        #[derive(serde::Deserialize)]
        struct Response {
            languages: Vec<Language>,
        }
        let resp: Response = self.request(Method::Get, "/language/supported", &[], "/app/profile/language", false).await?;
        Ok(resp.languages)
    }

    /// Applies to the Calm account on every device.
    pub async fn set_language(&self, code: &str) -> Result<(), ApiError> {
        let body = serde_json::json!({ "language": code }).to_string();
        self.request_raw(Method::Post, "/language/active", &[], Some(body), "/app/profile/language", false).await.map(|_| ())
    }

    pub async fn feed(&self, name: &str) -> Result<Feed, ApiError> {
        let path = format!("/packs/feeds/{name}");
        let v: Value = self.request(Method::Get, &path, &[], "/app", true).await?;
        Feed::parse(&v).ok_or_else(|| ApiError::Shape(format!("{path}: no feed")))
    }

    pub async fn class(&self, pack_class: &str) -> Result<Pack, ApiError> {
        let path = format!("/packs/class/{pack_class}");
        let v: Value = self.request(Method::Get, &path, &[], "/app", true).await?;
        Ok(Pack::parse(v.get("pack").unwrap_or(&v)))
    }

    pub async fn search(&self, query: &str, category: &str, duration: &str) -> Result<Pack, ApiError> {
        let v: Value = self
            .request(
                Method::Get,
                "/search/v2",
                &[("query", query), ("category", category), ("duration", duration)],
                "/app/search",
                true,
            )
            .await?;
        Ok(Pack::parse(v.get("pack").unwrap_or(&v)))
    }

    pub async fn search_filters(&self) -> Result<Vec<SearchFilter>, ApiError> {
        let v: Value = self.request(Method::Get, "/search/v2/config", &[], "/app/search", true).await?;
        Ok(parse_filters(&v))
    }

    pub async fn trending_searches(&self) -> Result<Vec<String>, ApiError> {
        let v: Value = self.request(Method::Get, "/search/trending", &[], "/app/search", true).await?;
        Ok(parse_terms(&v))
    }

    pub async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, ApiError> {
        let body = serde_json::json!({ "query": query }).to_string();
        let raw = self.request_raw(Method::Post, "/search/recommend", &[], Some(body), "/app/search", true).await?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| ApiError::Shape(format!("/search/recommend: {e}")))?;
        Ok(parse_terms(&v))
    }

    pub async fn report_play(&self, report: &PlayReport) -> Result<(), ApiError> {
        let body = serde_json::to_string(&[report]).map_err(|e| ApiError::Shape(e.to_string()))?;
        self.request_raw(Method::Post, "/session", &[], Some(body), "/app", true).await.map(|_| ())
    }

    pub async fn share_link(&self, guide_id: &str) -> Result<String, ApiError> {
        let body = serde_json::json!({ "content_identifier": guide_id }).to_string();
        let raw = self.request_raw(Method::Post, "/content/share", &[], Some(body), "/app", true).await?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| ApiError::Shape(format!("/content/share: {e}")))?;
        v.get("url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ApiError::Shape("/content/share: no url".into()))
    }

    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, ApiError> {
        let resp = self.http.get(url).header("User-Agent", &self.user_agent).send().await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(ApiError::Unexpected { status, body: String::new() });
        }
        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn open_range(&self, url: &str, start: u64) -> Result<(Option<u64>, ByteStream), ApiError> {
        use futures_util::StreamExt;
        let resp = self
            .http
            .get(url)
            .header("User-Agent", &self.user_agent)
            .header("Range", format!("bytes={start}-"))
            .timeout(Duration::from_secs(24 * 60 * 60))
            .read_timeout(Duration::from_secs(30))
            .send()
            .await?;
        let status = resp.status().as_u16();
        let total = match status {
            206 => resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit_once('/'))
                .and_then(|(_, total)| total.parse().ok()),
            200 if start == 0 => resp.content_length(),
            _ => return Err(ApiError::Unexpected { status, body: String::new() }),
        };
        let stream = resp.bytes_stream().map(|chunk| chunk.map(|b| b.to_vec()).map_err(ApiError::from));
        Ok((total, Box::pin(stream)))
    }

    pub async fn scenes(&self) -> Result<Vec<Scene>, ApiError> {
        let resp: ScenesResponse = self.request(Method::Get, "/scenes", &[], "/app/scenes", true).await?;
        Ok(resp.into_scenes())
    }

    pub async fn favorites(&self) -> Result<Favorites, ApiError> {
        let ts = timestamp_ms().to_string();
        let resp: FavesResponse = self.request(Method::Get, "/faves", &[("timestamp", &ts)], "/app", false).await?;
        Ok(resp.into_favorites())
    }

    pub async fn set_program_favorite(&self, id: &str, on: bool) -> Result<(), ApiError> {
        let method = if on { Method::Post } else { Method::Delete };
        let body = serde_json::json!({ "program_id": id }).to_string();
        let from = format!("/app/program/{id}");
        self.request_raw(method, "/faves", &[], Some(body), &from, true).await.map(|_| ())
    }

    pub async fn set_guide_favorite(&self, id: &str, on: bool) -> Result<(), ApiError> {
        let method = if on { Method::Post } else { Method::Delete };
        self.request_raw(method, &format!("/programs/guides/{id}/faves"), &[], None, "/app", true).await.map(|_| ())
    }

    pub async fn program(&self, id: &str) -> Result<Program, ApiError> {
        let path = format!("/content/programs/{id}");
        let from = format!("/app/program/{id}");
        let resp: ProgramResponse = self.request(Method::Get, &path, &[], &from, true).await?;
        resp.into_program()
    }

    pub async fn guide(&self, id: &str) -> Result<Program, ApiError> {
        let path = format!("/content/programs/guides/{id}");
        let resp: ProgramResponse = self.request(Method::Get, &path, &[], "/app", true).await?;
        resp.into_program()
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        page: &str,
        capabilities: bool,
    ) -> Result<T, ApiError> {
        let body = self.request_raw(method, path, query, None, page, capabilities).await?;
        serde_json::from_str(&body).map_err(|e| ApiError::Shape(format!("{path}: {e}")))
    }

    async fn request_raw(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<String>,
        page: &str,
        capabilities: bool,
    ) -> Result<String, ApiError> {
        let url = format!("{API_BASE}{path}");
        let page_url = format!("{WEB_ORIGIN}{page}");
        let mut req = match method {
            Method::Get => self.http.get(&url),
            Method::Post => match body {
                Some(body) => self.http.post(&url).header("Content-Type", "application/json").body(body),
                None => self.http.post(&url).header("Content-Length", "0"),
            },
            Method::Delete => match body {
                Some(body) => self.http.delete(&url).header("Content-Type", "application/json").body(body),
                None => self.http.delete(&url),
            },
        };
        if !query.is_empty() {
            req = req.query(query);
        }
        req = req
            .header("User-Agent", &self.user_agent)
            .header("Accept", "application/json, text/plain, */*")
            .header("Accept-Language", "en-US,en;q=0.9")
            .header("Origin", WEB_ORIGIN)
            .header("Referer", &page_url)
            .header("Sec-Fetch-Dest", "empty")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Site", "same-origin")
            .header("x-device-id", &self.session.device_id)
            .header("x-device-version", DEVICE_VERSION)
            .header("x-device-platform", DEVICE_PLATFORM)
            .header("x-client-timezone", &self.timezone)
            .header("x-session-token", &self.session.token)
            .header("x-www-req-from", &page_url);
        if capabilities {
            req = req.header("x-device-capabilities", DEVICE_CAPABILITIES);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let body = resp.text().await?;
        if !(200..300).contains(&status) {
            return Err(ApiError::from_status(status, body));
        }
        Ok(body)
    }
}

fn timestamp_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}
