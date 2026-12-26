use std::cell::{Cell, RefCell};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::gio::prelude::*;
use gtk::{gio, glib};
use still_core::bus::{self, Account, Peer};
use still_core::protocol::{Command, Event};
use still_core::update;
use still_rest::Client;

const HELLO_TIMEOUT_MS: i32 = 10_000;
const HELLO_ATTEMPTS: u32 = 3;
const REPLACE_LIMIT: Duration = Duration::from_secs(10);
const QUIT_TIMEOUT_MS: i32 = 1_000;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Down,
    Connecting,
    Ready,
    /// The service is from a newer build.
    Outdated,
}

enum Failure {
    Outdated,
    Other(String),
}

pub struct Remote {
    me: Weak<Remote>,
    connection: RefCell<Option<gio::DBusConnection>>,
    phase: Cell<Phase>,
    waiting: RefCell<Vec<Command>>,
    client: RefCell<Option<Client>>,
    last_event: Cell<u64>,
    early_events: RefCell<Vec<(u64, String)>>,
    leaving: Cell<bool>,
    on_event: Box<dyn Fn(Event)>,
    on_error: Box<dyn Fn(&str)>,
    on_outdated: Box<dyn Fn()>,
}

impl Remote {
    pub fn new(
        on_event: impl Fn(Event) + 'static,
        on_error: impl Fn(&str) + 'static,
        on_outdated: impl Fn() + 'static,
    ) -> Rc<Self> {
        let remote = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            connection: RefCell::default(),
            phase: Cell::new(Phase::Down),
            waiting: RefCell::default(),
            client: RefCell::default(),
            last_event: Cell::new(0),
            early_events: RefCell::default(),
            leaving: Cell::new(false),
            on_event: Box::new(on_event),
            on_error: Box::new(on_error),
            on_outdated: Box::new(on_outdated),
        });
        remote.connect();
        remote
    }

    pub fn send(&self, command: Command) {
        match self.phase.get() {
            Phase::Ready => self.call("Command", Some(&(bus::encode(&command),).to_variant())),
            Phase::Outdated => {
                if matches!(command, Command::Play { .. } | Command::Open { .. }) {
                    (self.on_event)(Event::Unavailable(String::new()));
                }
            }
            _ => {
                self.waiting.borrow_mut().push(command);
                self.connect();
            }
        }
    }

    pub fn is_outdated(&self) -> bool {
        self.phase.get() == Phase::Outdated
    }

    pub fn set_client(&self, client: Option<Client>) {
        *self.client.borrow_mut() = client;
        if self.phase.get() == Phase::Ready {
            self.send_client();
        }
    }

    pub async fn quit(&self) {
        self.leaving.set(true);
        let connection = self.connection.borrow().clone();
        let Some(connection) = connection else { return };
        let flags = gio::DBusCallFlags::NO_AUTO_START;
        let _ = connection
            .call_future(Some(bus::NAME), bus::PATH, bus::INTERFACE, "Quit", None, None, flags, QUIT_TIMEOUT_MS)
            .await;
    }

    fn call(&self, method: &'static str, body: Option<&glib::Variant>) {
        let connection = self.connection.borrow().clone();
        let Some(connection) = connection else { return };
        connection.call(
            Some(bus::NAME),
            bus::PATH,
            bus::INTERFACE,
            method,
            body,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            move |result| {
                if let Err(e) = result {
                    eprintln!("[player] the service didn't take {method}: {e}");
                }
            },
        );
    }

    fn send_client(&self) {
        let client = self.client.borrow().clone();
        let Some(client) = client else {
            self.call("SignOut", None);
            return;
        };
        let account = Account { session: client.session().clone(), cdn_cookies: client.cdn_cookies() };
        let connection = self.connection.borrow().clone();
        let (Ok((mut ours, theirs)), Some(connection)) = (UnixStream::pair(), connection) else { return };
        // Fits in the socket's buffer. A larger write would block.
        if let Err(e) = ours.write_all(bus::encode(&account).as_bytes()) {
            eprintln!("[player] couldn't pass on the account: {e}");
            return;
        }
        connection.call_with_unix_fd_list(
            Some(bus::NAME),
            bus::PATH,
            bus::INTERFACE,
            "SignIn",
            Some(&glib::Variant::tuple_from_iter([glib::variant::Handle(0).to_variant()])),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            Some(&gio::UnixFDList::from_array([theirs])),
            gio::Cancellable::NONE,
            |result| {
                if let Err(e) = result {
                    eprintln!("[player] the service didn't take the account: {e}");
                }
            },
        );
    }

    fn connect(&self) {
        if self.phase.get() != Phase::Down || self.leaving.get() {
            return;
        }
        self.phase.set(Phase::Connecting);
        let Some(remote) = self.me.upgrade() else { return };
        glib::spawn_future_local(async move {
            match remote.say_hello().await {
                Ok((number, events)) => remote.ready(number, &events),
                Err(Failure::Outdated) => {
                    eprintln!("[player] the service is from a newer build");
                    remote.phase.set(Phase::Outdated);
                    remote.waiting.borrow_mut().clear();
                    (remote.on_event)(Event::Track(None));
                    (remote.on_outdated)();
                }
                Err(Failure::Other(e)) => {
                    eprintln!("[player] couldn't reach the service: {e}");
                    remote.phase.set(Phase::Down);
                    remote.waiting.borrow_mut().clear();
                    (remote.on_event)(Event::Track(None));
                    (remote.on_error)(&format!("Still's player didn't start: {e}"));
                }
            }
        });
    }

    fn ready(&self, number: u64, events: &str) {
        self.last_event.set(number);
        self.phase.set(Phase::Ready);
        if self.client.borrow().is_some() {
            self.send_client();
        }
        match serde_json::from_str::<Vec<Event>>(events) {
            Ok(events) => events.into_iter().for_each(|e| (self.on_event)(e)),
            Err(e) => eprintln!("[player] couldn't read the service's state: {e}"),
        }
        for (number, event) in self.early_events.take() {
            self.receive(number, &event);
        }
        for command in self.waiting.take() {
            self.send(command);
        }
    }

    fn receive(&self, number: u64, event: &str) {
        if self.phase.get() != Phase::Ready {
            self.early_events.borrow_mut().push((number, event.to_string()));
            return;
        }
        if number <= self.last_event.get() {
            return;
        }
        self.last_event.set(number);
        match serde_json::from_str(event) {
            Ok(event) => (self.on_event)(event),
            Err(e) => eprintln!("[player] couldn't read an event: {e}"),
        }
    }

    fn lost(&self) {
        self.early_events.borrow_mut().clear();
        if self.phase.get() != Phase::Ready || self.leaving.get() {
            return;
        }
        eprintln!("[player] the service went away; looking for the next one");
        self.phase.set(Phase::Down);
        self.connect();
    }

    async fn bus(&self) -> Result<gio::DBusConnection, glib::Error> {
        if let Some(connection) = self.connection.borrow().clone() {
            return Ok(connection);
        }
        let connection = gio::bus_get_future(gio::BusType::Session).await?;
        let me = self.me.clone();
        let subscription = connection.subscribe_to_signal(
            None,
            Some(bus::INTERFACE),
            Some("Event"),
            Some(bus::PATH),
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if let (Some(remote), Some((number, event))) = (me.upgrade(), signal.parameters.get::<(u64, String)>()) {
                    remote.receive(number, &event);
                }
            },
        );
        // Dropping it unsubscribes.
        std::mem::forget(subscription);
        let me = self.me.clone();
        gio::bus_watch_name_on_connection(
            &connection,
            bus::NAME,
            gio::BusNameWatcherFlags::NONE,
            |_, _, _| {},
            move |_, _| {
                if let Some(remote) = me.upgrade() {
                    remote.lost();
                }
            },
        );
        *self.connection.borrow_mut() = Some(connection.clone());
        Ok(connection)
    }

    async fn say_hello(&self) -> Result<(u64, String), Failure> {
        let connection = self.bus().await.map_err(|e| Failure::Other(e.message().to_string()))?;
        let mut error = String::new();
        for attempt in 0..HELLO_ATTEMPTS {
            if attempt > 0 {
                glib::timeout_future(Duration::from_millis(300)).await;
            }
            match hello(&connection).await {
                Ok((build, number, events)) => {
                    match bus::peer(&build) {
                        Peer::Same => return Ok((number, events)),
                        // It restarts by itself at a moment that isn't noticed.
                        Peer::Older if update::is_flatpak() => return Ok((number, events)),
                        Peer::Newer => return Err(Failure::Outdated),
                        _ => {}
                    }
                    eprintln!("[player] replacing the service from build {build}");
                    error = "another version is still running".into();
                    let flags = gio::DBusCallFlags::NO_AUTO_START;
                    let _ = connection
                        .call_future(Some(bus::NAME), bus::PATH, bus::INTERFACE, "Quit", None, None, flags, -1)
                        .await;
                    until_gone(&connection).await;
                }
                Err(e) if e.matches(gio::DBusError::ServiceUnknown) || e.matches(gio::DBusError::NameHasNoOwner) => {
                    error = spawn_service().err().map_or_else(|| e.message().to_string(), |e| e.to_string());
                }
                // A quitting service causes this.
                Err(e) => error = e.message().to_string(),
            }
        }
        Err(Failure::Other(error))
    }
}

async fn hello(connection: &gio::DBusConnection) -> Result<(String, u64, String), glib::Error> {
    let reply = connection
        .call_future(
            Some(bus::NAME),
            bus::PATH,
            bus::INTERFACE,
            "Hello",
            Some(&(bus::build(),).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            HELLO_TIMEOUT_MS,
        )
        .await?;
    reply.get().ok_or_else(|| glib::Error::new(gio::DBusError::InvalidArgs, "the reply made no sense"))
}

/// The bus can't start builds that aren't installed.
fn spawn_service() -> std::io::Result<()> {
    let program = std::env::current_exe()?.with_file_name("still-service");
    std::process::Command::new(program).spawn().map(|_| ())
}

async fn until_gone(connection: &gio::DBusConnection) {
    let started = std::time::Instant::now();
    while started.elapsed() < REPLACE_LIMIT {
        let owned = connection
            .call_future(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(bus::NAME,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                -1,
            )
            .await;
        if owned.is_ok_and(|v| v.get() == Some((false,))) {
            return;
        }
        glib::timeout_future(Duration::from_millis(100)).await;
    }
}
