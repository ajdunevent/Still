//! `Hello` returns the number of the last event in its state. A window drops earlier ones.

use serde::{Deserialize, Serialize};
use still_rest::Session;

pub const NAME: &str = "net.dunevent.Still.Player";
pub const PATH: &str = "/net/dunevent/Still/Player";
pub const INTERFACE: &str = "net.dunevent.Still.Player1";
/// Differs with every build. `Hello` and `Quit` must work between builds.
pub const BUILD: &str = env!("STILL_BUILD");

pub const INTROSPECTION: &str = r#"
<node>
  <interface name="net.dunevent.Still.Player1">
    <method name="Hello">
      <arg name="build" type="s" direction="in"/>
      <arg name="build" type="s" direction="out"/>
      <arg name="number" type="t" direction="out"/>
      <arg name="events" type="s" direction="out"/>
    </method>
    <method name="Command">
      <arg name="command" type="s" direction="in"/>
    </method>
    <method name="SignIn">
      <arg name="account" type="h" direction="in"/>
    </method>
    <method name="SignOut"/>
    <method name="Quit"/>
    <signal name="Event">
      <arg name="number" type="t"/>
      <arg name="event" type="s"/>
    </signal>
  </interface>
</node>"#;

/// Sent through a file descriptor, since bus monitors show message contents.
#[derive(Serialize, Deserialize)]
pub struct Account {
    pub session: Session,
    pub cdn_cookies: Vec<String>,
}

pub fn encode<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("messages serialize")
}
