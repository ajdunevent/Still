//! Continuing for the service from before an update.

use std::error::Error;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gio::prelude::*;
use still_core::bus::{self, HandedOver};

use crate::{receive, Service, REPORT_LIMIT};

pub const ARGUMENT: &str = "--take-over";
const TIMEOUT_MS: i32 = 5_000;

async fn ask_bus(connection: &gio::DBusConnection, method: &str, name: &str) -> Result<glib::Variant, glib::Error> {
    let bus = "org.freedesktop.DBus";
    let body = (name,).to_variant();
    let flags = gio::DBusCallFlags::NONE;
    connection.call_future(Some(bus), "/org/freedesktop/DBus", bus, method, Some(&body), None, flags, TIMEOUT_MS).await
}

/// Fails if the old service has quit, which leaves nothing to continue.
pub async fn run(service: &Rc<Service>) -> Result<(), Box<dyn Error>> {
    let connection = &service.connection;
    let (old,) = ask_bus(connection, "GetNameOwner", bus::NAME).await?.get::<(String,)>().ok_or("no owner")?;
    let flags = gio::DBusCallFlags::NO_AUTO_START;
    let ready = connection
        .call_future(Some(&old), bus::PATH, bus::INTERFACE, "CanHandOver", None, None, flags, TIMEOUT_MS)
        .await?;
    if ready.get() != Some((true,)) {
        return Err("the old service is busy".into());
    }

    service.early.replace(Some(Vec::new()));
    let (owned, is_owned) = futures_channel::oneshot::channel();
    let owned = std::cell::Cell::new(Some(owned));
    service.own_name(gio::BusNameOwnerFlags::ALLOW_REPLACEMENT | gio::BusNameOwnerFlags::REPLACE, move || {
        if let Some(owned) = owned.take() {
            let _ = owned.send(());
        }
    });
    is_owned.await?;
    let (_, fds) = connection
        .call_with_unix_fd_list_future(
            Some(&old),
            bus::PATH,
            bus::INTERFACE,
            "HandOver",
            None,
            None,
            flags,
            TIMEOUT_MS,
            gio::UnixFDList::NONE,
        )
        .await?;
    let state: HandedOver = receive(&fds.ok_or("there's no file descriptor")?)?;

    // It owns the MPRIS name until it ends.
    let asked = Instant::now();
    while asked.elapsed() < REPORT_LIMIT && ask_bus(connection, "NameHasOwner", &old).await?.get() == Some((true,)) {
        glib::timeout_future(Duration::from_millis(20)).await;
    }
    service.begin();
    service.take(state);
    service.answer_early_calls();
    Ok(())
}
