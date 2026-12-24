//! Without this, the desktop may offer to stop a windowless Flatpak.

use gio::prelude::*;

pub fn request() {
    if !std::path::Path::new("/.flatpak-info").exists() {
        return;
    }
    glib::spawn_future_local(async {
        if let Err(e) = send_request().await {
            eprintln!("[background] the portal request failed: {e}");
        }
    });
}

async fn send_request() -> Result<(), glib::Error> {
    let connection = gio::bus_get_future(gio::BusType::Session).await?;
    let options = glib::VariantDict::new(None);
    options.insert("reason", "Keep playing while the window is closed");
    options.insert("autostart", false);
    connection
        .call_future(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Background",
            "RequestBackground",
            Some(&glib::Variant::tuple_from_iter(["".to_variant(), options.end()])),
            None,
            gio::DBusCallFlags::NONE,
            -1,
        )
        .await
        .map(|_| ())
}
