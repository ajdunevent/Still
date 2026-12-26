//! Restarting as the version that an update installed.

use gio::prelude::*;
use glib::Variant;

/// Flatpak creates it in the running version once a newer one is installed.
pub const MARKER: &str = "/app/.updated";

const PORTAL: &str = "org.freedesktop.portal.Flatpak";
const PORTAL_PATH: &str = "/org/freedesktop/portal/Flatpak";
const LATEST_VERSION: u32 = 1 << 1;
const TIMEOUT_MS: i32 = 10_000;

pub fn is_flatpak() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

/// Starts a program from the installed version, in a sandbox of its own.
pub async fn start_installed(program: &str, argument: &str) -> Result<(), String> {
    if !is_flatpak() {
        let program = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(program);
        return std::process::Command::new(program).arg(argument).spawn().map(|_| ()).map_err(|e| e.to_string());
    }
    let bytes = |text: &str| [text.as_bytes(), b"\0"].concat();
    let empty = |kind: &str| Variant::parse(Some(glib::VariantTy::new(kind).expect("a valid type")), "{}").expect("an empty dictionary");
    let body = Variant::tuple_from_iter([
        bytes("/").to_variant(),
        vec![bytes(program), bytes(argument)].to_variant(),
        empty("a{uh}"),
        empty("a{ss}"),
        LATEST_VERSION.to_variant(),
        empty("a{sv}"),
    ]);
    let connection = gio::bus_get_future(gio::BusType::Session).await.map_err(|e| e.to_string())?;
    connection
        .call_future(Some(PORTAL), PORTAL_PATH, PORTAL, "Spawn", Some(&body), None, gio::DBusCallFlags::NONE, TIMEOUT_MS)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
