use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use webkit6::prelude::*;

use crate::secrets::Credentials;

const START_URL: &str = "https://www.calm.com/auth/login?connection=Calm-Username-Password-Authentication";
const COOKIE_URI: &str = "https://www.calm.com/";
const TOKEN_COOKIE: &str = "calm-user-token";
const USER_ID_COOKIE: &str = "calm-user-id";
const MESSAGE_HANDLER: &str = "stillCredentials";

pub struct Harvest {
    pub token: String,
    pub user_id: String,
    pub credentials: Option<Credentials>,
}

const CAPTURE_JS: &str = r#"
(function() {
  document.addEventListener('submit', function(e) {
    try {
      var u = e.target.querySelector('input[name="username"]');
      var p = e.target.querySelector('input[name="password"]');
      if (u && p && u.value && p.value) {
        window.webkit.messageHandlers.stillCredentials.postMessage(
          JSON.stringify({ u: u.value, p: p.value })
        );
      }
    } catch (err) {}
  }, true);
})();
"#;

/// WebKit returns cookie values as sent, and Calm percent-encodes the token (`+` as `%2B`).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()).replace("</", "<\\/")
}

fn prefill_js(creds: &Credentials) -> String {
    format!(
        r#"
(function() {{
  var tries = 0;
  var timer = setInterval(function() {{
    tries++;
    var u = document.querySelector('input[name="username"]');
    var p = document.querySelector('input[name="password"]');
    if (u && p) {{
      clearInterval(timer);
      if (!u.value) {{ u.value = {email}; u.dispatchEvent(new Event('input', {{ bubbles: true }})); }}
      if (!p.value) {{ p.value = {password}; p.dispatchEvent(new Event('input', {{ bubbles: true }})); }}
    }} else if (tries > 60) {{
      clearInterval(timer);
    }}
  }}, 250);
}})();
"#,
        email = js_string(&creds.email),
        password = js_string(&creds.password),
    )
}

pub fn build(
    user_agent: &str,
    prefill: Option<Credentials>,
    on_done: impl Fn(Harvest) + 'static,
) -> webkit6::WebView {
    let content = webkit6::UserContentManager::new();
    let auth_pages = ["https://oneid.calm.com/*"];
    content.add_script(&webkit6::UserScript::new(
        CAPTURE_JS,
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::End,
        &auth_pages,
        &[],
    ));
    if let Some(creds) = &prefill {
        content.add_script(&webkit6::UserScript::new(
            &prefill_js(creds),
            webkit6::UserContentInjectedFrames::TopFrame,
            webkit6::UserScriptInjectionTime::End,
            &auth_pages,
            &[],
        ));
    }

    let captured: Rc<RefCell<Option<Credentials>>> = Rc::new(RefCell::new(None));
    content.register_script_message_handler(MESSAGE_HANDLER, None);
    {
        let captured = captured.clone();
        content.connect_script_message_received(Some(MESSAGE_HANDLER), move |_, value| {
            let raw = value.to_str().to_string();
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let (Some(u), Some(p)) = (parsed["u"].as_str(), parsed["p"].as_str()) {
                    *captured.borrow_mut() = Some(Credentials { email: u.into(), password: p.into() });
                }
            }
        });
    }

    let network_session = webkit6::NetworkSession::new_ephemeral();
    let settings = webkit6::Settings::builder().user_agent(user_agent).build();
    let web_view = webkit6::WebView::builder()
        .user_content_manager(&content)
        .network_session(&network_session)
        .settings(&settings)
        .vexpand(true)
        .hexpand(true)
        .build();

    let done = Rc::new(Cell::new(false));
    let checking = Rc::new(Cell::new(false));
    let on_done = Rc::new(on_done);
    let check = {
        let done = done.clone();
        let web_view = web_view.downgrade();
        move || {
            if done.get() || checking.get() {
                return;
            }
            let Some(cookies) = network_session.cookie_manager() else { return };
            checking.set(true);
            let done = done.clone();
            let checking = checking.clone();
            let captured = captured.clone();
            let on_done = on_done.clone();
            let web_view = web_view.clone();
            glib::spawn_future_local(async move {
                let found = cookies.cookies_future(COOKIE_URI).await.unwrap_or_default();
                checking.set(false);
                let mut token = None;
                let mut user_id = None;
                for mut c in found {
                    match c.name().as_deref() {
                        Some(TOKEN_COOKIE) => token = c.value().map(|v| percent_decode(&v)),
                        Some(USER_ID_COOKIE) => user_id = c.value().map(|v| percent_decode(&v)),
                        _ => {}
                    }
                }
                let (Some(token), Some(user_id)) = (token, user_id) else { return };
                if done.replace(true) {
                    return;
                }
                if let Some(web_view) = web_view.upgrade() {
                    web_view.stop_loading();
                }
                on_done(Harvest { token, user_id, credentials: captured.borrow_mut().take() });
            });
        }
    };
    let check = Rc::new(check);

    {
        let check = check.clone();
        web_view.connect_load_changed(move |_, event| {
            if event == webkit6::LoadEvent::Finished {
                check();
            }
        });
    }
    {
        let done = done.clone();
        let retries = Cell::new(0u32);
        web_view.connect_load_failed(move |web_view, _, uri, error| {
            eprintln!("[sign-in] load failed for {uri}: {error}");
            if done.get() || !error.matches(webkit6::NetworkError::Cancelled) || retries.get() >= 2 {
                return false;
            }
            retries.set(retries.get() + 1);
            let web_view = web_view.downgrade();
            let uri = uri.to_string();
            glib::timeout_add_local_once(Duration::from_millis(500), move || {
                if let Some(web_view) = web_view.upgrade() {
                    web_view.load_uri(&uri);
                }
            });
            true
        });
    }
    {
        let done = done.clone();
        let web_view_weak = web_view.downgrade();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            if done.get() || web_view_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            check();
            glib::ControlFlow::Continue
        });
    }

    web_view.load_uri(START_URL);
    web_view
}

#[cfg(test)]
mod tests {
    use super::percent_decode;

    #[test]
    fn decodes_token() {
        assert_eq!(percent_decode("x%2BAL%2fz"), "x+AL/z");
        assert_eq!(percent_decode("abc%2B"), "abc+");
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("bad%zz%"), "bad%zz%");
        assert_eq!(percent_decode("%é"), "%é");
    }
}
