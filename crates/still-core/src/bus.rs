//! `Hello` returns the number of the last event in its state. A window drops earlier ones.

use serde::{Deserialize, Serialize};
use still_rest::Session;

use crate::protocol::Saved;

pub const NAME: &str = "net.dunevent.Still.Player";
pub const PATH: &str = "/net/dunevent/Still/Player";
pub const INTERFACE: &str = "net.dunevent.Still.Player1";
/// Raised when a window can't use a service from before a change to the commands or events.
const PROTOCOL: u32 = 1;

/// Exchanged by `Hello`, which has to work between all builds, as does `Quit`.
pub fn build() -> String {
    format!("{}+{PROTOCOL}-{}", env!("CARGO_PKG_VERSION"), env!("STILL_BUILD_TIME"))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Peer {
    Same,
    /// Older, but it understands this build.
    Older,
    Incompatible,
    Newer,
}

/// The version, the protocol, and the time of the build. 0.2.0 and earlier have no protocol.
fn parse_build(build: &str) -> Option<([u64; 3], Option<u32>, u128)> {
    let (version, time) = build.rsplit_once('-')?;
    let (version, protocol) = version.split_once('+').map_or((version, None), |(v, p)| (v, p.parse().ok()));
    let mut numbers = version.split('.').map(|n| n.parse().ok());
    let version = [numbers.next()??, numbers.next()??, numbers.next()??];
    Some((version, protocol, u128::from_str_radix(time, 16).ok()?))
}

fn compare(theirs: &str, ours: &str) -> Peer {
    if theirs == ours {
        return Peer::Same;
    }
    let Some(ours) = parse_build(ours) else { return Peer::Incompatible };
    match parse_build(theirs) {
        Some(theirs) if (theirs.0, theirs.2) > (ours.0, ours.2) => Peer::Newer,
        Some(theirs) if theirs.1 == ours.1 => Peer::Older,
        _ => Peer::Incompatible,
    }
}

pub fn peer(build: &str) -> Peer {
    compare(build, &self::build())
}

/// Whether a window from this build can use this service.
pub fn accepts_window(build: &str) -> bool {
    match peer(build) {
        Peer::Same => true,
        Peer::Newer => parse_build(build).is_some_and(|b| b.1 == Some(PROTOCOL)),
        _ => false,
    }
}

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
    <method name="CanHandOver">
      <arg name="now" type="b" direction="out"/>
    </method>
    <method name="HandOver">
      <arg name="state" type="h" direction="out"/>
    </method>
    <signal name="Event">
      <arg name="number" type="t"/>
      <arg name="event" type="s"/>
    </signal>
  </interface>
</node>"#;

/// What a service passes to the one from the next build. Every later build reads it, so new fields
/// need a default.
#[derive(Serialize, Deserialize)]
pub struct HandedOver {
    pub account: Option<Account>,
    /// Seconds since the cookies were renewed.
    pub renewed: u64,
    pub player: Saved,
}

/// Sent through a file descriptor, since bus monitors show message contents.
#[derive(Serialize, Deserialize)]
pub struct Account {
    pub session: Session,
    pub cdn_cookies: Vec<String>,
}

pub fn encode<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("messages serialize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_builds() {
        let ours = "0.1.10+1-1000";
        assert_eq!(compare(ours, ours), Peer::Same);
        assert_eq!(compare("0.1.9+1-9999", ours), Peer::Older);
        assert_eq!(compare("0.2.0+1-1", ours), Peer::Newer);
        assert_eq!(compare("0.1.10+1-fff", ours), Peer::Older);
        assert_eq!(compare("0.1.10+1-1001", ours), Peer::Newer);
        assert_eq!(compare("0.1.10+2-1001", ours), Peer::Newer);
        assert_eq!(compare("0.1.9+0-1", ours), Peer::Incompatible);
        assert_eq!(compare("0.1.9-1", ours), Peer::Incompatible);
        assert_eq!(compare("", ours), Peer::Incompatible);
        assert_eq!(compare("junk", ours), Peer::Incompatible);
    }

    #[test]
    fn reads_its_own_build() {
        assert!(parse_build(&build()).is_some());
        assert_eq!(peer(&build()), Peer::Same);
    }
}
