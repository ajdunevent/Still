mod background;
mod takeover;

use std::cell::{Cell, RefCell};
use std::io::{Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime};

use gio::prelude::*;
use still_core::bus::{self, Account, HandedOver, Peer};
use still_core::engine::Engine;
use still_core::protocol::{Command, Event};
use still_core::{local_timezone, mpris, runtime, update};
use still_rest::{Client, DEFAULT_USER_AGENT};

const APP_ID: &str = "net.dunevent.Still";
const APP_PATH: &str = "/net/dunevent/Still";
const START_LIMIT: Duration = Duration::from_secs(30);
const REPORT_LIMIT: Duration = Duration::from_secs(5);
// CloudFront cookies expire after 24 hours. An open window renews them sooner.
const DEVICE_REFRESH: Duration = Duration::from_secs(13 * 3600);
/// Timers stop while the system sleeps, so the clock is checked this often.
const REFRESH_CHECK: Duration = Duration::from_secs(600);
/// Flatpak is still finishing the update when its marker appears.
const SETTLE: Duration = Duration::from_secs(3);
/// Playing again takes longer after a restart, so a short pause doesn't bring one.
const PAUSED_FOR: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(600);

struct Window {
    name: String,
    watch: gio::WatcherId,
    /// From a newer build than this service.
    newer: bool,
}

struct Call {
    sender: String,
    method: String,
    body: glib::Variant,
    invocation: gio::DBusMethodInvocation,
}

struct Service {
    me: Weak<Service>,
    engine: Rc<Engine>,
    connection: gio::DBusConnection,
    main: glib::MainLoop,
    window: RefCell<Option<Window>>,
    events_sent: Cell<u64>,
    refresh: RefCell<Option<glib::JoinHandle<()>>>,
    client: RefCell<Option<Client>>,
    renewed: Rc<Cell<SystemTime>>,
    /// Calls that arrived before the old service handed over.
    early: RefCell<Option<Vec<Call>>>,
    marker: RefCell<Option<gio::FileMonitor>>,
    updated: Cell<bool>,
    restart: RefCell<Option<glib::SourceId>>,
}

fn volume_path() -> PathBuf {
    glib::user_config_dir().join("still").join("volume")
}

fn load_volume() -> f64 {
    let saved = std::fs::read_to_string(volume_path()).ok().and_then(|text| text.trim().parse().ok());
    // Older versions kept it in `settings.json`.
    let old = || {
        let text = std::fs::read_to_string(volume_path().with_file_name("settings.json")).ok()?;
        serde_json::from_str::<serde_json::Value>(&text).ok()?.get("volume")?.as_f64()
    };
    saved.unwrap_or_else(|| {
        let volume = old().unwrap_or(1.0);
        save_volume(volume);
        volume
    })
}

fn save_volume(volume: f64) {
    let path = volume_path();
    let _ = path.parent().map(std::fs::create_dir_all);
    if let Err(e) = std::fs::write(path, volume.to_string()) {
        eprintln!("[service] couldn't save the volume: {e}");
    }
}

impl Service {
    fn new(connection: gio::DBusConnection, main: glib::MainLoop) -> Rc<Self> {
        let engine = Engine::new(None);
        engine.set_volume(load_volume());
        let service = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            engine,
            connection,
            main,
            window: RefCell::default(),
            events_sent: Cell::new(0),
            refresh: RefCell::default(),
            client: RefCell::default(),
            renewed: Rc::new(Cell::new(SystemTime::now())),
            early: RefCell::default(),
            marker: RefCell::default(),
            updated: Cell::new(false),
            restart: RefCell::default(),
        });
        let me = service.me.clone();
        service.engine.connect(move |event| {
            if let Some(service) = me.upgrade() {
                service.on_event(event);
            }
        });
        service
    }

    fn start_mpris(&self) {
        let with = |f: fn(&Rc<Service>)| -> Box<dyn Fn()> {
            let me = self.me.clone();
            Box::new(move || {
                if let Some(service) = me.upgrade() {
                    f(&service);
                }
            })
        };
        mpris::start(
            "still",
            &self.engine,
            mpris::Hooks {
                raise: with(|s| s.raise_window()),
                stop: with(|s| s.engine.stop()),
                quit: with(|s| if s.has_window() { s.send(&Event::Quit) } else { s.quit() }),
            },
        );
    }

    /// The bus gives the name back if the service that replaced this one ends.
    fn own_name(&self, flags: gio::BusNameOwnerFlags, owned: impl Fn() + 'static) {
        let main = self.main.clone();
        let was_owned = Rc::new(Cell::new(false));
        let now_owned = was_owned.clone();
        gio::bus_own_name_on_connection(
            &self.connection,
            bus::NAME,
            flags,
            move |_, _| {
                now_owned.set(true);
                owned();
            },
            move |_, _| {
                if !was_owned.get() {
                    eprintln!("[service] another one is already running");
                    main.quit();
                }
            },
        );
    }

    fn begin(self: &Rc<Self>) {
        still_core::cache::clear_all();
        self.start_mpris();
        self.watch_for_update();
        let me = self.me.clone();
        glib::timeout_add_local_once(START_LIMIT, move || {
            if let Some(service) = me.upgrade().filter(|s| !s.has_window() && !s.engine.is_loaded()) {
                service.quit();
            }
        });
    }

    fn has_window(&self) -> bool {
        self.window.borrow().is_some()
    }

    fn on_event(self: &Rc<Self>, event: &Event) {
        if let Event::Volume { volume, .. } = event {
            save_volume(*volume);
        }
        self.send(event);
        if !self.has_window() && !self.engine.is_loaded() {
            self.quit();
        }
        self.plan_restart();
    }

    fn send(&self, event: &Event) {
        let Some(name) = self.window.borrow().as_ref().map(|w| w.name.clone()) else { return };
        self.events_sent.set(self.events_sent.get() + 1);
        let body = (self.events_sent.get(), bus::encode(event)).to_variant();
        if let Err(e) = self.connection.emit_signal(Some(&name), bus::PATH, bus::INTERFACE, "Event", Some(&body)) {
            eprintln!("[service] couldn't send an event: {e}");
        }
    }

    fn call(self: &Rc<Self>, call: Call) {
        if let Some(early) = &mut *self.early.borrow_mut() {
            early.push(call);
            return;
        }
        let Call { sender, method, body, invocation: call } = call;
        match method.as_str() {
            "Hello" => {
                let window = body.child_value(0).str().unwrap_or_default().to_string();
                let events = if bus::accepts_window(&window) {
                    self.set_window(&sender, bus::peer(&window) == Peer::Newer);
                    self.engine.snapshot()
                } else {
                    Vec::new()
                };
                call.return_value(Some(&(bus::build(), self.events_sent.get(), bus::encode(&events)).to_variant()));
            }
            "Command" => {
                match serde_json::from_str::<Command>(body.child_value(0).str().unwrap_or_default()) {
                    Ok(command) => {
                        if let Command::SetVolume(volume) = command {
                            save_volume(volume);
                        }
                        self.engine.run(command);
                    }
                    Err(e) => eprintln!("[service] couldn't read a command: {e}"),
                }
                call.return_value(None);
            }
            "SignIn" => {
                match call.message().unix_fd_list().ok_or("there's no file descriptor".into()).and_then(|fds| receive(&fds)) {
                    Ok(account) => self.sign_in(account, SystemTime::now()),
                    Err(e) => eprintln!("[service] couldn't read the account: {e}"),
                }
                call.return_value(None);
            }
            "SignOut" => {
                self.stop_refreshing();
                self.engine.set_client(None);
                self.client.take();
                call.return_value(None);
            }
            "Quit" => {
                call.return_value(None);
                self.quit();
            }
            "CanHandOver" => call.return_value(Some(&(self.can_hand_over(),).to_variant())),
            "HandOver" => self.hand_over(call),
            _ => call.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", &method),
        }
    }

    fn set_window(self: &Rc<Self>, name: &str, newer: bool) {
        let me = self.me.clone();
        let watch = gio::bus_watch_name_on_connection(
            &self.connection,
            name,
            gio::BusNameWatcherFlags::NONE,
            |_, _, _| {},
            move |_, name| {
                if let Some(service) = me.upgrade() {
                    service.window_gone(name);
                }
            },
        );
        let old = self.window.replace(Some(Window { name: name.to_string(), watch, newer }));
        if let Some(old) = old {
            gio::bus_unwatch_name(old.watch);
        }
        self.plan_restart();
    }

    fn window_gone(self: &Rc<Self>, name: &str) {
        if self.window.borrow().as_ref().is_none_or(|w| w.name != name) {
            return;
        }
        self.forget_window();
        if self.engine.is_loaded() {
            background::request();
            self.plan_restart();
        } else {
            self.quit();
        }
    }

    fn forget_window(&self) {
        let window = self.window.take();
        if let Some(window) = window {
            gio::bus_unwatch_name(window.watch);
        }
    }

    fn sign_in(&self, account: Account, renewed: SystemTime) {
        self.stop_refreshing();
        let client = match Client::new_with_user_agent(account.session, &local_timezone(), DEFAULT_USER_AGENT) {
            Ok(client) => client,
            Err(e) => {
                eprintln!("[service] couldn't start a client: {e}");
                return;
            }
        };
        client.set_cdn_cookies(&account.cdn_cookies);
        self.engine.set_client(Some(client.clone()));
        *self.client.borrow_mut() = Some(client.clone());
        self.renewed.set(renewed);
        let renewed = self.renewed.clone();
        let task = glib::spawn_future_local(async move {
            loop {
                glib::timeout_future(REFRESH_CHECK).await;
                if renewed.get().elapsed().is_ok_and(|age| age < DEVICE_REFRESH) {
                    continue;
                }
                let client = client.clone();
                match runtime().spawn(async move { client.register_device().await }).await {
                    Ok(Ok(())) => renewed.set(SystemTime::now()),
                    Ok(Err(e)) => eprintln!("[service] couldn't renew the device: {e}"),
                    Err(e) => eprintln!("[service] couldn't renew the device: {e}"),
                }
            }
        });
        *self.refresh.borrow_mut() = Some(task);
    }

    fn stop_refreshing(&self) {
        if let Some(task) = self.refresh.borrow_mut().take() {
            task.abort();
        }
    }

    fn raise_window(&self) {
        let platform_data = glib::VariantDict::new(None).end();
        self.connection.call(
            Some(APP_ID),
            APP_PATH,
            "org.freedesktop.Application",
            "Activate",
            Some(&glib::Variant::tuple_from_iter([platform_data])),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
            |result| {
                if let Err(e) = result {
                    eprintln!("[service] couldn't open the window: {e}");
                }
            },
        );
    }

    fn watch_for_update(&self) {
        if !update::is_flatpak() {
            return;
        }
        let marker = gio::File::for_path(update::MARKER);
        let me = self.me.clone();
        let look = move || {
            if let Some(service) = me.upgrade().filter(|_| std::path::Path::new(update::MARKER).exists()) {
                service.updated.set(true);
                service.plan_restart();
            }
        };
        match marker.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
            Ok(monitor) => {
                let look = look.clone();
                monitor.connect_changed(move |_, _, _, _| look());
                *self.marker.borrow_mut() = Some(monitor);
            }
            Err(e) => eprintln!("[service] couldn't watch for updates: {e}"),
        }
        look();
    }

    /// A window from this build would be left without a service it can use.
    fn can_hand_over(&self) -> bool {
        let window = self.window.borrow();
        self.engine.is_idle() && window.as_ref().map_or(self.engine.is_loaded(), |w| w.newer)
    }

    fn plan_restart(&self) {
        let wanted = self.updated.get() && self.can_hand_over();
        let planned = self.restart.borrow().is_some();
        if wanted && !planned {
            self.restart_in(if self.engine.is_loaded() { PAUSED_FOR } else { SETTLE });
        } else if planned && !wanted {
            let timer = self.restart.take();
            timer.expect("it is planned").remove();
        }
    }

    fn restart_in(&self, delay: Duration) {
        let me = self.me.clone();
        let timer = glib::timeout_add_local_once(delay, move || {
            let Some(service) = me.upgrade() else { return };
            service.restart.take();
            eprintln!("[service] starting the installed version");
            glib::spawn_future_local(async move {
                if let Err(e) = update::start_installed("still-service", takeover::ARGUMENT).await {
                    eprintln!("[service] couldn't start the installed version: {e}");
                }
                if service.restart.borrow().is_none() && service.can_hand_over() {
                    service.restart_in(RETRY);
                }
            });
        });
        *self.restart.borrow_mut() = Some(timer);
    }

    fn hand_over(self: &Rc<Self>, call: gio::DBusMethodInvocation) {
        let account = self.client.borrow().as_ref().map(|client| Account {
            session: client.session().clone(),
            cdn_cookies: client.cdn_cookies(),
        });
        let renewed = self.renewed.get().elapsed().map_or(0, |age| age.as_secs());
        let state = HandedOver { account, renewed, player: self.engine.save() };
        match enclose(&state) {
            Ok(fd) => {
                let body = glib::Variant::tuple_from_iter([glib::variant::Handle(0).to_variant()]);
                call.return_value_with_unix_fd_list(Some(&body), Some(&gio::UnixFDList::from_array([fd])));
            }
            Err(e) => {
                eprintln!("[service] couldn't hand over: {e}");
                call.return_dbus_error("org.freedesktop.DBus.Error.Failed", &e.to_string());
                return;
            }
        }
        self.forget_window();
        self.engine.let_go();
        self.quit();
    }

    fn take(&self, state: HandedOver) {
        let renewed = SystemTime::now() - Duration::from_secs(state.renewed);
        if let Some(account) = state.account {
            self.sign_in(account, renewed);
        }
        self.engine.restore(state.player);
    }

    fn answer_early_calls(self: &Rc<Self>) {
        let early = self.early.take();
        for call in early.into_iter().flatten() {
            self.call(call);
        }
    }

    /// A new window cancels it.
    fn quit(self: &Rc<Self>) {
        self.forget_window();
        self.engine.stop();
        let service = self.clone();
        glib::spawn_future_local(async move {
            let started = std::time::Instant::now();
            while service.engine.is_reporting() && started.elapsed() < REPORT_LIMIT {
                glib::timeout_future(Duration::from_millis(50)).await;
            }
            if !service.has_window() {
                service.main.quit();
            }
        });
    }
}

/// Puts it in memory that only the receiver of the descriptor can read.
fn enclose(value: &impl serde::Serialize) -> std::io::Result<OwnedFd> {
    let mut file = std::fs::File::from(rustix::fs::memfd_create("still", rustix::fs::MemfdFlags::CLOEXEC)?);
    file.write_all(bus::encode(value).as_bytes())?;
    file.rewind()?;
    Ok(file.into())
}

fn receive<T: serde::de::DeserializeOwned>(fds: &gio::UnixFDList) -> Result<T, Box<dyn std::error::Error>> {
    let mut text = String::new();
    std::fs::File::from(fds.get(0)?).read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

fn main() -> std::process::ExitCode {
    let taking_over = std::env::args().nth(1).as_deref() == Some(takeover::ARGUMENT);
    gstreamer::init().expect("GStreamer failed to initialize");
    let connection = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(connection) => connection,
        Err(e) => {
            eprintln!("[service] there's no session bus: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let main = glib::MainLoop::new(None, false);
    let service = Service::new(connection.clone(), main.clone());

    let node = gio::DBusNodeInfo::for_xml(bus::INTROSPECTION).expect("valid introspection data");
    let interface = node.lookup_interface(bus::INTERFACE).expect("the interface is in the data");
    let me = service.me.clone();
    let registered = connection
        .register_object(bus::PATH, &interface)
        .method_call(move |_, sender, _, _, method, body, invocation| {
            if let (Some(service), Some(sender)) = (me.upgrade(), sender) {
                service.call(Call { sender: sender.into(), method: method.into(), body, invocation });
            }
        })
        .build();
    if let Err(e) = registered {
        eprintln!("[service] couldn't register on the session bus: {e}");
        return std::process::ExitCode::FAILURE;
    }
    if taking_over {
        let (service, main) = (service.clone(), main.clone());
        glib::spawn_future_local(async move {
            if let Err(e) = takeover::run(&service).await {
                eprintln!("[service] didn't take over: {e}");
                main.quit();
            }
        });
    } else {
        service.own_name(gio::BusNameOwnerFlags::ALLOW_REPLACEMENT, || {});
        service.begin();
    }
    main.run();
    std::process::ExitCode::SUCCESS
}
