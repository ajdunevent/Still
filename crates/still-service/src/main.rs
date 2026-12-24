mod background;

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime};

use gio::prelude::*;
use still_core::bus::{self, Account};
use still_core::engine::Engine;
use still_core::protocol::{Command, Event};
use still_core::{local_timezone, mpris, runtime};
use still_rest::{Client, DEFAULT_USER_AGENT};

const APP_ID: &str = "net.dunevent.Still";
const APP_PATH: &str = "/net/dunevent/Still";
const START_LIMIT: Duration = Duration::from_secs(30);
const REPORT_LIMIT: Duration = Duration::from_secs(5);
// CloudFront cookies expire after 24 hours. An open window renews them sooner.
const DEVICE_REFRESH: Duration = Duration::from_secs(13 * 3600);
/// Timers stop while the system sleeps, so the clock is checked this often.
const REFRESH_CHECK: Duration = Duration::from_secs(600);

struct Window {
    name: String,
    watch: gio::WatcherId,
}

struct Service {
    me: Weak<Service>,
    engine: Rc<Engine>,
    connection: gio::DBusConnection,
    main: glib::MainLoop,
    window: RefCell<Option<Window>>,
    events_sent: Cell<u64>,
    refresh: RefCell<Option<glib::JoinHandle<()>>>,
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
        });
        let me = service.me.clone();
        service.engine.connect(move |event| {
            if let Some(service) = me.upgrade() {
                service.on_event(event);
            }
        });
        let with = |f: fn(&Rc<Service>)| -> Box<dyn Fn()> {
            let me = service.me.clone();
            Box::new(move || {
                if let Some(service) = me.upgrade() {
                    f(&service);
                }
            })
        };
        mpris::start(
            "still",
            &service.engine,
            mpris::Hooks {
                raise: with(|s| s.raise_window()),
                stop: with(|s| s.engine.stop()),
                quit: with(|s| if s.has_window() { s.send(&Event::Quit) } else { s.quit() }),
            },
        );
        service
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
    }

    fn send(&self, event: &Event) {
        let Some(name) = self.window.borrow().as_ref().map(|w| w.name.clone()) else { return };
        self.events_sent.set(self.events_sent.get() + 1);
        let body = (self.events_sent.get(), bus::encode(event)).to_variant();
        if let Err(e) = self.connection.emit_signal(Some(&name), bus::PATH, bus::INTERFACE, "Event", Some(&body)) {
            eprintln!("[service] couldn't send an event: {e}");
        }
    }

    fn call(self: &Rc<Self>, sender: &str, method: &str, body: &glib::Variant, call: gio::DBusMethodInvocation) {
        match method {
            "Hello" => {
                let events = if body.child_value(0).str() == Some(bus::BUILD) {
                    self.set_window(sender);
                    self.engine.snapshot()
                } else {
                    Vec::new()
                };
                call.return_value(Some(&(bus::BUILD, self.events_sent.get(), bus::encode(&events)).to_variant()));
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
                match read_account(&call) {
                    Ok(account) => self.sign_in(account),
                    Err(e) => eprintln!("[service] couldn't read the account: {e}"),
                }
                call.return_value(None);
            }
            "SignOut" => {
                self.stop_refreshing();
                self.engine.set_client(None);
                call.return_value(None);
            }
            "Quit" => {
                call.return_value(None);
                self.quit();
            }
            _ => call.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method),
        }
    }

    fn set_window(self: &Rc<Self>, name: &str) {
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
        let old = self.window.replace(Some(Window { name: name.to_string(), watch }));
        if let Some(old) = old {
            gio::bus_unwatch_name(old.watch);
        }
    }

    fn window_gone(self: &Rc<Self>, name: &str) {
        if self.window.borrow().as_ref().is_none_or(|w| w.name != name) {
            return;
        }
        self.forget_window();
        if self.engine.is_loaded() {
            background::request();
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

    fn sign_in(&self, account: Account) {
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
        let task = glib::spawn_future_local(async move {
            let mut renewed = SystemTime::now();
            loop {
                glib::timeout_future(REFRESH_CHECK).await;
                if renewed.elapsed().is_ok_and(|age| age < DEVICE_REFRESH) {
                    continue;
                }
                let client = client.clone();
                match runtime().spawn(async move { client.register_device().await }).await {
                    Ok(Ok(())) => renewed = SystemTime::now(),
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

fn read_account(call: &gio::DBusMethodInvocation) -> Result<Account, Box<dyn std::error::Error>> {
    let fds = call.message().unix_fd_list().ok_or("there's no file descriptor")?;
    let mut stream = UnixStream::from(fds.get(0)?);
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut text = String::new();
    stream.read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

fn main() -> std::process::ExitCode {
    gstreamer::init().expect("GStreamer failed to initialize");
    let connection = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(connection) => connection,
        Err(e) => {
            eprintln!("[service] there's no session bus: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    still_core::cache::clear_all();
    let main = glib::MainLoop::new(None, false);
    let service = Service::new(connection.clone(), main.clone());

    let node = gio::DBusNodeInfo::for_xml(bus::INTROSPECTION).expect("valid introspection data");
    let interface = node.lookup_interface(bus::INTERFACE).expect("the interface is in the data");
    let me = service.me.clone();
    let registered = connection
        .register_object(bus::PATH, &interface)
        .method_call(move |_, sender, _, _, method, body, call| {
            if let (Some(service), Some(sender)) = (me.upgrade(), sender) {
                service.call(sender, method, &body, call);
            }
        })
        .build();
    if let Err(e) = registered {
        eprintln!("[service] couldn't register on the session bus: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let lost = main.clone();
    let _owner = gio::bus_own_name_on_connection(
        &connection,
        bus::NAME,
        gio::BusNameOwnerFlags::NONE,
        |_, _| {},
        move |_, _| {
            eprintln!("[service] another one is already running");
            lost.quit();
        },
    );
    let me = service.me.clone();
    glib::timeout_add_local_once(START_LIMIT, move || {
        if let Some(service) = me.upgrade().filter(|s| !s.has_window() && !s.engine.is_loaded()) {
            service.quit();
        }
    });
    main.run();
    std::process::ExitCode::SUCCESS
}
