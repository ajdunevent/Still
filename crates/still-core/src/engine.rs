use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gst::prelude::*;
use gstreamer as gst;
use still_rest::{Client, Guide, PlayReport, Program};

use crate::cache::{OpenError, TrackCache};
use crate::cachesrc::CacheSrc;
use crate::protocol::{Command, Event, Progress, Saved, Sleep, State, Track};
use crate::runtime;

const RESTART_THRESHOLD: Duration = Duration::from_secs(3);
/// Seconds, as on the web.
const COMPLETION_MARGIN: f64 = 10.0;
const BUFFER_AHEAD: Duration = Duration::from_secs(60);
const BUFFER_HIGH: f64 = 0.10;
const BUFFER_LOW: f64 = 0.01;
/// Seconds, or a tenth of the track if that's less.
const PREFETCH_LEAD: f64 = 90.0;
const TICK: Duration = Duration::from_millis(500);
/// How long the sleep timer takes to fade out.
const FADE: f64 = 30.0;
const FADE_STEP: Duration = Duration::from_millis(100);

type Sources = Arc<Mutex<Vec<glib::WeakRef<CacheSrc>>>>;
type Pending = Arc<Mutex<Option<(Arc<TrackCache>, f64)>>>;

pub struct Video {
    pub sink: Option<gst::Element>,
    pub captions: gst::Element,
}

#[derive(Default)]
struct Inner {
    track: Option<Track>,
    loop_on: bool,
    playing: bool,
    loading: bool,
    /// The playbin has no URI yet, so its state can't change.
    opening: bool,
    /// Restored, and not loaded until it plays.
    dormant: bool,
    error: Option<String>,
    buffering: bool,
    reported: bool,
    on_fallback: bool,
    current_cache: Option<Arc<TrackCache>>,
    next_cache: Option<Arc<TrackCache>>,
    next_tried: Option<String>,
    load_generation: u64,
    resume_at: Option<f64>,
}

impl Inner {
    fn guide(&self) -> Option<&Guide> {
        self.track.as_ref().map(Track::guide)
    }
}

/// `None` for a track that didn't start.
fn leaving_report(position: f64, duration: Option<f64>) -> Option<bool> {
    let completed = duration.is_some_and(|d| d > 0.0 && d - position <= COMPLETION_MARGIN);
    (position > 0.0).then_some(completed)
}

fn local_timestamp() -> String {
    glib::DateTime::now_local()
        .and_then(|d| d.format("%Y-%m-%dT%H:%M:%S%:z"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub fn set_playbin_flag(playbin: &gst::Element, nick: &str, on: bool) {
    let flags = playbin.property_value("flags");
    let Some(class) = glib::FlagsClass::with_type(flags.type_()) else { return };
    let Some(builder) = class.builder_with_value(flags) else { return };
    let builder = if on { builder.set_by_nick(nick) } else { builder.unset_by_nick(nick) };
    if let Some(value) = builder.build() {
        playbin.set_property_from_value("flags", &value);
    }
}

#[derive(Clone, Copy)]
enum SleepAt {
    /// On `glib::monotonic_time`'s clock.
    Time(i64),
    TrackEnd,
    ListEnd,
}

fn seconds_until(time: i64) -> f64 {
    (time - glib::monotonic_time()).max(0) as f64 / 1e6
}

/// The sleep timer's gain with `left` seconds to go.
fn fade_gain(left: f64) -> f64 {
    (left / FADE).clamp(0.0, 1.0).powi(2)
}

type Listener = Box<dyn Fn(&Event)>;

pub struct Engine {
    me: Weak<Engine>,
    playbin: gst::Element,
    fade: gst::Element,
    inner: RefCell<Inner>,
    client: RefCell<Option<Client>>,
    scene_id: RefCell<Option<String>>,
    cookies: Arc<Mutex<Vec<String>>>,
    user_agent: Arc<Mutex<String>>,
    /// Slider position. GStreamer gets it cubed, like desktop volume controls.
    volume: Cell<f64>,
    /// Includes the target of an unfinished seek, which GStreamer doesn't report.
    progress: RefCell<Progress>,
    sent_state: RefCell<Option<State>>,
    sent_progress: RefCell<Option<Progress>>,
    listeners: RefCell<Vec<Listener>>,
    reports_sending: Cell<usize>,
    opening_task: RefCell<Option<glib::JoinHandle<()>>>,
    item_task: RefCell<Option<glib::JoinHandle<()>>>,
    ticking: Cell<bool>,
    sleep: Cell<Option<SleepAt>>,
    sleep_task: RefCell<Option<glib::JoinHandle<()>>>,
    bus_watch: RefCell<Option<gst::bus::BusWatchGuard>>,
    pending: Pending,
    staged: Pending,
    gapless_to: Arc<Mutex<Option<String>>>,
    sources: Sources,
}

impl Engine {
    pub fn new(video: Option<Video>) -> Rc<Self> {
        crate::cachesrc::register();
        let playbin = gst::ElementFactory::make("playbin3")
            .build()
            .or_else(|_| gst::ElementFactory::make("playbin").build())
            .expect("GStreamer's playbin is missing");
        match video {
            Some(video) => {
                if let Some(sink) = video.sink {
                    playbin.set_property("video-sink", &sink);
                }
                set_playbin_flag(&playbin, "text", true);
                playbin.set_property("text-sink", video.captions);
            }
            None => {
                set_playbin_flag(&playbin, "video", false);
                set_playbin_flag(&playbin, "text", false);
            }
        }
        // Fading the playbin's volume would change the one that the sound server remembers.
        let fade = gst::ElementFactory::make("volume").build().expect("GStreamer's volume element is missing");
        playbin.set_property("audio-filter", &fade);
        // The "download" flag makes an M4A with its index at the end wait for the entire file,
        // and state changes block on the waiting reads.
        if playbin.find_property("buffer-duration").is_some() {
            playbin.set_property("buffer-duration", BUFFER_AHEAD.as_nanos() as i64);
        }
        if let Some(bin) = playbin.downcast_ref::<gst::Bin>() {
            bin.connect_deep_element_added(|_, _, element| {
                if let Some(pspec) = element.find_property("max-buffering-time") {
                    let ns = BUFFER_AHEAD.as_nanos() as u64;
                    let value = match pspec.value_type() {
                        t if t == u64::static_type() => Some(ns.to_value()),
                        t if t == i64::static_type() => Some((ns as i64).to_value()),
                        _ => None,
                    };
                    if let Some(value) = value {
                        element.set_property_from_value("max-buffering-time", &value);
                    }
                }
                for (name, level) in [("low-watermark", BUFFER_LOW), ("high-watermark", BUFFER_HIGH)] {
                    if element.find_property(name).is_some_and(|p| p.value_type() == f64::static_type()) {
                        element.set_property(name, level);
                    }
                }
            });
        }

        let cookies: Arc<Mutex<Vec<String>>> = Arc::default();
        let user_agent: Arc<Mutex<String>> = Arc::default();
        let pending: Pending = Arc::default();
        let staged: Pending = Arc::default();
        let gapless_to: Arc<Mutex<Option<String>>> = Arc::default();
        let sources: Sources = Arc::default();
        {
            // Runs on a streaming thread.
            let (pending, staged, gapless_to) = (pending.clone(), staged.clone(), gapless_to.clone());
            playbin.connect("about-to-finish", false, move |args| {
                let playbin = args.first()?.get::<gst::Element>().ok()?;
                let next = staged.lock().ok()?.take()?;
                let id = next.0.guide_id.clone();
                *pending.lock().ok()? = Some(next);
                *gapless_to.lock().ok()? = Some(id.clone());
                playbin.set_property("uri", format!("{}://{id}", crate::cachesrc::PROTOCOL));
                None
            });
        }
        {
            let (cookies, user_agent, pending, sources) =
                (cookies.clone(), user_agent.clone(), pending.clone(), sources.clone());
            playbin.connect("source-setup", false, move |args| {
                let source = args.get(1)?.get::<gst::Element>().ok()?;
                if let Some(src) = source.downcast_ref::<CacheSrc>() {
                    let (cache, secs) = pending.lock().ok()?.take()?;
                    src.set_cache(cache, secs);
                    sources.lock().ok()?.push(src.downgrade());
                    return None;
                }
                if source.find_property("cookies").is_some() {
                    let list = cookies.lock().ok()?.clone();
                    source.set_property("cookies", list);
                }
                if source.find_property("user-agent").is_some() {
                    let ua = user_agent.lock().ok()?.clone();
                    if !ua.is_empty() {
                        source.set_property("user-agent", ua);
                    }
                }
                None
            });
        }

        let bus = playbin.bus().expect("playbin has a bus");
        let engine = Rc::new_cyclic(|me| Self {
            me: me.clone(),
            playbin,
            fade,
            inner: RefCell::new(Inner { loop_on: true, ..Default::default() }),
            client: RefCell::default(),
            scene_id: RefCell::default(),
            cookies,
            user_agent,
            volume: Cell::new(1.0),
            progress: RefCell::default(),
            sent_state: RefCell::default(),
            sent_progress: RefCell::default(),
            listeners: RefCell::default(),
            reports_sending: Cell::new(0),
            opening_task: RefCell::default(),
            item_task: RefCell::default(),
            ticking: Cell::new(false),
            sleep: Cell::new(None),
            sleep_task: RefCell::default(),
            bus_watch: RefCell::default(),
            pending,
            staged,
            gapless_to,
            sources,
        });
        let me = engine.me.clone();
        let watch = bus
            .add_watch_local(move |_, message| {
                if let Some(engine) = me.upgrade() {
                    engine.on_bus_message(message);
                }
                glib::ControlFlow::Continue
            })
            .expect("bus watch");
        *engine.bus_watch.borrow_mut() = Some(watch);
        engine
    }

    pub fn connect(&self, f: impl Fn(&Event) + 'static) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    pub fn set_client(&self, client: Option<Client>) {
        *self.client.borrow_mut() = client;
    }

    pub fn run(&self, command: Command) {
        match command {
            Command::Play { program, index, through, pack_id } => self.play(program, index, through, pack_id),
            Command::Open { program, pack_id } => self.open(program, pack_id),
            Command::CancelOpen => self.cancel_open(),
            Command::Toggle => self.toggle(),
            Command::SetPlaying(playing) => self.set_playing(playing),
            Command::Next => self.next(),
            Command::Previous => self.previous(),
            Command::Skip(by) => self.skip(by),
            Command::Seek { secs, serial } => {
                self.progress.borrow_mut().serial = serial;
                self.seek(secs);
                self.send_progress();
            }
            Command::SetLoop(on) => self.set_loop(on),
            Command::SetVolume(volume) => self.apply_volume(volume),
            Command::SetMuted(muted) => self.playbin.set_property("mute", muted),
            Command::SetScene(id) => *self.scene_id.borrow_mut() = id,
            Command::SetSleep(sleep) => self.set_sleep(sleep),
            Command::Stop => self.stop(),
        }
    }

    pub fn snapshot(&self) -> Vec<Event> {
        vec![
            self.volume_event(),
            Event::Track(self.track()),
            Event::State(self.state()),
            Event::Progress(self.progress.borrow().clone()),
            Event::Sleep(self.sleep()),
        ]
    }

    pub fn track(&self) -> Option<Track> {
        self.inner.borrow().track.clone()
    }

    pub fn is_loaded(&self) -> bool {
        self.inner.borrow().track.is_some() || self.item_task.borrow().is_some()
    }

    pub fn is_playing(&self) -> bool {
        self.inner.borrow().playing
    }

    /// Paused, with nothing on its way to or from Calm.
    pub fn is_idle(&self) -> bool {
        let state = self.state();
        !state.playing && !state.waiting && self.item_task.borrow().is_none() && !self.is_reporting()
    }

    pub fn is_reporting(&self) -> bool {
        self.reports_sending.get() > 0
    }

    pub fn state(&self) -> State {
        let inner = self.inner.borrow();
        State {
            playing: inner.playing,
            waiting: inner.loading || inner.buffering,
            loop_on: inner.loop_on,
            can_go_next: inner.track.as_ref().is_some_and(|t| t.through && (t.index + 1 < t.program.guides.len() || inner.loop_on)),
            error: inner.error.clone(),
        }
    }

    pub fn position(&self) -> Option<Duration> {
        if self.inner.borrow().dormant {
            return Some(Duration::from_secs_f64(self.progress.borrow().position));
        }
        self.playbin.query_position::<gst::ClockTime>().map(|t| Duration::from_nanos(t.nseconds()))
    }

    pub fn volume(&self) -> f64 {
        self.volume.get()
    }

    pub fn set_volume(&self, volume: f64) {
        self.apply_volume(volume);
        self.send(self.volume_event());
    }

    fn apply_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        self.volume.set(volume);
        self.playbin.set_property("volume", volume.powi(3));
    }

    fn volume_event(&self) -> Event {
        Event::Volume { volume: self.volume.get(), muted: self.playbin.property::<bool>("mute") }
    }

    fn send(&self, event: Event) {
        for f in self.listeners.borrow().iter() {
            f(&event);
        }
    }

    fn send_state(&self) {
        let state = self.state();
        if self.sent_state.borrow().as_ref() != Some(&state) {
            *self.sent_state.borrow_mut() = Some(state.clone());
            self.send(Event::State(state));
        }
        self.start_ticking();
    }

    fn send_progress(&self) {
        let progress = {
            let mut progress = self.progress.borrow_mut();
            progress.downloaded = self.downloaded(progress.position, progress.duration);
            progress.clone()
        };
        if self.sent_progress.borrow().as_ref() != Some(&progress) {
            *self.sent_progress.borrow_mut() = Some(progress.clone());
            self.send(Event::Progress(progress));
        }
    }

    /// Estimates bytes from time.
    fn downloaded(&self, position: f64, duration: f64) -> Option<f64> {
        let cache = self.inner.borrow().current_cache.clone().filter(|_| duration > 0.0)?;
        let size = cache.size as f64;
        let end = cache.downloaded_end((position / duration * size) as u64)?;
        Some(end as f64 / size * duration)
    }

    fn start_ticking(&self) {
        if self.ticking.get() || !self.needs_tick() {
            return;
        }
        self.ticking.set(true);
        let me = self.me.clone();
        glib::timeout_add_local(TICK, move || {
            let Some(engine) = me.upgrade() else { return glib::ControlFlow::Break };
            if engine.is_playing() {
                engine.update_progress();
            }
            engine.send_progress();
            if engine.needs_tick() {
                glib::ControlFlow::Continue
            } else {
                engine.ticking.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    fn needs_tick(&self) -> bool {
        let inner = self.inner.borrow();
        inner.playing || inner.current_cache.as_ref().is_some_and(|c| !c.is_complete() && !c.has_failed())
    }

    fn sleep(&self) -> Option<Sleep> {
        self.sleep.get().map(|sleep| match sleep {
            SleepAt::Time(time) => Sleep::In(seconds_until(time)),
            SleepAt::TrackEnd => Sleep::TrackEnd,
            SleepAt::ListEnd => Sleep::ListEnd,
        })
    }

    pub fn set_sleep(&self, sleep: Option<Sleep>) {
        if let Some(task) = self.sleep_task.borrow_mut().take() {
            task.abort();
        }
        self.fade.set_property("volume", 1.0);
        self.sleep.set(sleep.map(|sleep| match sleep {
            Sleep::In(secs) => SleepAt::Time(glib::monotonic_time() + (secs * 1e6) as i64),
            Sleep::TrackEnd => SleepAt::TrackEnd,
            Sleep::ListEnd => SleepAt::ListEnd,
        }));
        if let Some(SleepAt::Time(time)) = self.sleep.get() {
            let me = self.me.clone();
            let task = glib::spawn_future_local(async move {
                glib::timeout_future(Duration::from_secs_f64((seconds_until(time) - FADE).max(0.0))).await;
                loop {
                    let Some(engine) = me.upgrade() else { return };
                    let left = seconds_until(time);
                    if left <= 0.0 {
                        // Without this, `set_sleep` would abort the task running it.
                        engine.sleep_task.borrow_mut().take();
                        engine.set_playing(false);
                        engine.set_sleep(None);
                        return;
                    }
                    engine.fade.set_property("volume", fade_gain(left));
                    drop(engine);
                    glib::timeout_future(FADE_STEP).await;
                }
            });
            *self.sleep_task.borrow_mut() = Some(task);
        }
        self.send(Event::Sleep(self.sleep()));
    }

    /// Whether the sleep timer is due when the current track ends.
    fn sleeps_after_track(&self) -> bool {
        match self.sleep.get() {
            Some(SleepAt::TrackEnd) => true,
            Some(SleepAt::ListEnd) => {
                let inner = self.inner.borrow();
                inner.track.as_ref().is_none_or(|t| !t.through || t.index + 1 == t.program.guides.len())
            }
            _ => false,
        }
    }

    pub fn play(&self, program: Rc<Program>, index: usize, through: bool, pack_id: Option<String>) {
        if program.guides.is_empty() {
            return;
        }
        self.cancel_open();
        self.report_leaving();
        {
            let index = index.min(program.guides.len() - 1);
            let mut inner = self.inner.borrow_mut();
            inner.track = Some(Track { program, index, through, pack_id });
            inner.on_fallback = false;
        }
        self.load_current();
    }

    fn open(&self, program: Rc<Program>, pack_id: Option<String>) {
        self.cancel_open();
        let (Some(guide), Some(client)) = (program.guides.first().cloned(), self.client.borrow().clone()) else {
            self.send(Event::Unavailable("Still isn't signed in to Calm.".into()));
            return;
        };
        let me = self.me.clone();
        let task = glib::spawn_future_local(async move {
            let opened = TrackCache::open(client, &guide.id, guide.media_url.as_str()).await;
            let Some(engine) = me.upgrade() else { return };
            // Without this, `play` would abort the task running it.
            engine.item_task.borrow_mut().take();
            match opened {
                Err(OpenError::Unreachable(e)) => {
                    eprintln!("[player] couldn't open {}: {e}", guide.id);
                    engine.send(Event::Unavailable(format!("Couldn't reach Calm to play {}.", guide.title)));
                    return;
                }
                Err(OpenError::Uncacheable(_)) => {}
                Ok(cache) => engine.inner.borrow_mut().next_cache = Some(cache),
            }
            engine.play(program, 0, false, pack_id);
        });
        *self.item_task.borrow_mut() = Some(task);
    }

    fn cancel_open(&self) {
        if let Some(task) = self.item_task.borrow_mut().take() {
            task.abort();
        }
    }

    fn load_current(&self) {
        self.load(true);
    }

    fn load(&self, playing: bool) {
        let (guide, use_fallback, generation) = {
            let mut inner = self.inner.borrow_mut();
            let Some(guide) = inner.guide().cloned() else { return };
            inner.load_generation += 1;
            (guide, inner.on_fallback, inner.load_generation)
        };
        let client = self.client.borrow().clone();
        if let Some(client) = &client {
            *self.cookies.lock().unwrap() = client.cdn_cookies();
            *self.user_agent.lock().unwrap() = client.user_agent().to_string();
        }
        self.clear_staged();
        self.shut_down();
        {
            let mut inner = self.inner.borrow_mut();
            inner.playing = playing;
            inner.loading = true;
            inner.opening = true;
            inner.dormant = false;
            inner.error = None;
            inner.resume_at = None;
            inner.buffering = false;
            inner.reported = false;
        }
        if let Some(task) = self.opening_task.borrow_mut().take() {
            task.abort();
        }

        if guide.is_video || use_fallback {
            self.inner.borrow_mut().current_cache = None;
            self.announce();
            let url = match (&guide.fallback_url, use_fallback) {
                (Some(f), true) => f.to_string(),
                _ => guide.media_url.to_string(),
            };
            self.start_uri(&url);
            return;
        }
        let reuse = {
            let mut inner = self.inner.borrow_mut();
            let next = inner.next_cache.take().filter(|c| c.guide_id == guide.id && !c.has_failed());
            let current = inner.current_cache.take().filter(|c| c.guide_id == guide.id && !c.has_failed());
            inner.next_tried = None;
            next.or(current)
        };
        self.announce();
        if let Some(cache) = reuse {
            self.start_cache(cache);
            return;
        }
        let Some(client) = client else {
            self.fail("Still isn't signed in to Calm.");
            return;
        };
        let me = self.me.clone();
        let task = glib::spawn_future_local(async move {
            let opened = TrackCache::open(client, &guide.id, guide.media_url.as_str()).await;
            let Some(engine) = me.upgrade() else { return };
            // Without this, a later load could abort the task running it.
            engine.opening_task.borrow_mut().take();
            if engine.inner.borrow().load_generation != generation {
                return;
            }
            match opened {
                Ok(cache) => engine.start_cache(cache),
                Err(OpenError::Uncacheable(e)) => {
                    eprintln!("[player] streaming {} directly: {e}", guide.id);
                    engine.start_uri(guide.media_url.as_str());
                }
                Err(OpenError::Unreachable(e)) => {
                    eprintln!("[player] couldn't open {}: {e}", guide.id);
                    engine.fail(&format!("Couldn't reach Calm to play {}.", guide.title));
                }
            }
        });
        *self.opening_task.borrow_mut() = Some(task);
    }

    fn announce(&self) {
        let track = self.track();
        let duration = self.listed_duration().unwrap_or(0.0);
        self.set_progress(0.0, duration);
        self.send(Event::Track(track));
        self.sent_state.borrow_mut().take();
        self.sent_progress.borrow_mut().take();
        self.send_state();
        self.send_progress();
    }

    fn start_uri(&self, url: &str) {
        self.playbin.set_property("uri", url);
        self.inner.borrow_mut().opening = false;
        // Pause may have been pressed while the download was opening.
        let target = if self.is_playing() { gst::State::Playing } else { gst::State::Paused };
        if self.playbin.set_state(target).is_err() {
            self.fail(&format!("Couldn't play {}.", self.title()));
        }
    }

    fn start_cache(&self, cache: Arc<TrackCache>) {
        let secs = self.listed_duration().unwrap_or(0.0);
        let id = cache.guide_id.clone();
        self.inner.borrow_mut().current_cache = Some(cache.clone());
        *self.pending.lock().unwrap() = Some((cache, secs));
        self.start_uri(&format!("{}://{id}", crate::cachesrc::PROTOCOL));
    }

    fn shut_down(&self) {
        for source in self.sources.lock().unwrap().drain(..) {
            if let Some(source) = source.upgrade() {
                source.abandon();
            }
        }
        let _ = self.playbin.set_state(gst::State::Null);
    }

    fn clear_staged(&self) {
        self.staged.lock().unwrap().take();
        self.pending.lock().unwrap().take();
        self.gapless_to.lock().unwrap().take();
    }

    fn on_gapless(&self, guide_id: &str) {
        // The timer may have been set after the switch was arranged.
        let sleeps = self.sleeps_after_track();
        self.report(true);
        {
            let mut inner = self.inner.borrow_mut();
            let Some(track) = &mut inner.track else { return };
            let Some(index) = track.program.guides.iter().position(|g| g.id == guide_id) else { return };
            track.index = index;
            inner.on_fallback = false;
            inner.reported = false;
            inner.current_cache = inner.next_cache.take();
            inner.next_tried = None;
        }
        self.announce();
        if sleeps {
            self.set_playing(false);
            self.set_sleep(None);
        }
    }

    fn fail(&self, text: &str) {
        self.shut_down();
        {
            let mut inner = self.inner.borrow_mut();
            inner.playing = false;
            inner.loading = false;
            inner.opening = false;
            inner.error = Some(text.to_string());
            inner.buffering = false;
            if inner.resume_at.is_none() {
                inner.resume_at = Some(self.progress.borrow().position);
            }
        }
        self.send_state();
    }

    fn has_failed(&self) -> bool {
        self.inner.borrow().error.is_some()
    }

    fn is_unloaded(&self) -> bool {
        self.has_failed() || self.inner.borrow().dormant
    }

    fn set_progress(&self, position: f64, duration: f64) {
        let mut progress = self.progress.borrow_mut();
        progress.position = position;
        if duration > 0.0 {
            progress.duration = duration;
        }
    }

    fn set_loading(&self, loading: bool) {
        self.inner.borrow_mut().loading = loading;
        self.send_state();
    }

    fn update_progress(&self) {
        let Some(position) = self.position().map(|p| p.as_secs_f64()) else { return };
        let duration = self.duration().unwrap_or(0.0);
        self.set_progress(position, duration);
        // The position briefly reads as the end while a demuxer opens the file.
        let downloaded = self.inner.borrow().current_cache.as_ref().is_none_or(|c| c.is_complete());
        if downloaded && duration > 0.0 && duration - position <= PREFETCH_LEAD.min(duration * 0.1) {
            self.prefetch_next();
        }
    }

    fn next_guide(&self) -> Option<Guide> {
        if self.sleeps_after_track() {
            return None;
        }
        let inner = self.inner.borrow();
        let track = inner.track.as_ref().filter(|t| t.through)?;
        let index = if track.index + 1 < track.program.guides.len() {
            track.index + 1
        } else if inner.loop_on {
            0
        } else {
            return None;
        };
        (index != track.index).then(|| track.program.guides[index].clone())
    }

    fn prefetch_next(&self) {
        let next = self.next_guide().filter(|g| !g.is_video);
        let staged_id = self.staged.lock().unwrap().as_ref().map(|(c, _)| c.guide_id.clone());
        if staged_id.is_some() && staged_id != next.as_ref().map(|g| g.id.clone()) {
            self.staged.lock().unwrap().take();
        }
        let Some(guide) = next else { return };
        {
            let inner = self.inner.borrow();
            if inner.next_cache.as_ref().is_some_and(|c| c.guide_id == guide.id) {
                drop(inner);
                self.stage(&guide);
                return;
            }
            if inner.next_tried.as_deref() == Some(guide.id.as_str()) {
                return;
            }
        }
        let Some(client) = self.client.borrow().clone() else { return };
        self.inner.borrow_mut().next_tried = Some(guide.id.clone());
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let opened = TrackCache::open(client, &guide.id, guide.media_url.as_str()).await;
            let Some(engine) = me.upgrade() else { return };
            if engine.inner.borrow().next_tried.as_deref() != Some(guide.id.as_str()) {
                return;
            }
            match opened {
                Ok(cache) => {
                    engine.inner.borrow_mut().next_cache = Some(cache);
                    engine.stage(&guide);
                }
                Err(OpenError::Unreachable(e)) => {
                    eprintln!("[player] couldn't fetch the next track ahead: {e}");
                    engine.inner.borrow_mut().next_tried = None;
                }
                Err(OpenError::Uncacheable(e)) => eprintln!("[player] couldn't fetch the next track ahead: {e}"),
            }
        });
    }

    fn stage(&self, guide: &Guide) {
        let inner = self.inner.borrow();
        let (Some(next), true) = (inner.next_cache.clone(), inner.current_cache.is_some()) else { return };
        let mut staged = self.staged.lock().unwrap();
        if staged.is_none() {
            *staged = Some((next, guide.duration.map_or(0.0, |d| d.as_secs_f64())));
        }
    }

    fn listed_duration(&self) -> Option<f64> {
        self.inner.borrow().guide()?.duration.map(|d| d.as_secs_f64())
    }

    fn duration(&self) -> Option<f64> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|d| d.nseconds() as f64 / 1e9)
            .or_else(|| self.listed_duration())
    }

    fn title(&self) -> String {
        self.inner.borrow().guide().map(|g| g.title.clone()).unwrap_or_default()
    }

    pub fn toggle(&self) {
        let (playing, buffering, opening) = {
            let inner = self.inner.borrow();
            if inner.track.is_none() {
                return;
            }
            (!inner.playing, inner.buffering, inner.opening)
        };
        if playing && self.is_unloaded() {
            let resume_at = self.inner.borrow().resume_at;
            self.load_current();
            if let Some(at) = resume_at.filter(|at| *at > 0.0) {
                self.inner.borrow_mut().resume_at = Some(at);
                self.set_progress(at, 0.0);
                self.send_progress();
            }
            return;
        }
        if !opening {
            let target = if playing && !buffering { gst::State::Playing } else { gst::State::Paused };
            let _ = self.playbin.set_state(target);
        }
        {
            let mut inner = self.inner.borrow_mut();
            inner.playing = playing;
            // A reported track played to its end, so this is another play.
            if playing {
                inner.reported = false;
            }
        }
        self.send_state();
    }

    pub fn set_playing(&self, playing: bool) {
        if self.is_playing() != playing {
            self.toggle();
        }
    }

    pub fn set_loop(&self, on: bool) {
        self.inner.borrow_mut().loop_on = on;
        self.send_state();
    }

    pub fn next(&self) {
        if self.state().can_go_next {
            self.report_leaving();
            self.advance(true);
        }
    }

    fn advance(&self, playing: bool) -> bool {
        let moved = {
            let mut inner = self.inner.borrow_mut();
            inner.on_fallback = false;
            let loop_on = inner.loop_on;
            match &mut inner.track {
                Some(track) if track.through && track.index + 1 < track.program.guides.len() => {
                    track.index += 1;
                    true
                }
                Some(track) if track.through && loop_on => {
                    track.index = 0;
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.load(playing);
        }
        moved
    }

    pub fn previous(&self) {
        let Some(track) = self.track() else { return };
        let restart = self.position().is_some_and(|p| p > RESTART_THRESHOLD);
        if restart || track.index == 0 || !track.through {
            self.seek(0.0);
            return;
        }
        self.report_leaving();
        {
            let mut inner = self.inner.borrow_mut();
            inner.track = Some(Track { index: track.index - 1, ..track });
            inner.on_fallback = false;
        }
        self.load_current();
    }

    fn skip(&self, by: f64) {
        if self.inner.borrow().opening {
            return;
        }
        let (target, end) = {
            let progress = self.progress.borrow();
            (progress.position + by, progress.duration)
        };
        if target >= end && !self.is_unloaded() {
            self.finish_track();
        } else {
            self.seek(target.min(end));
        }
    }

    fn finish_track(&self) {
        self.report(true);
        let sleeps = self.sleeps_after_track();
        if sleeps {
            self.set_sleep(None);
        }
        if !self.advance(!sleeps) {
            let _ = self.playbin.set_state(gst::State::Paused);
            self.inner.borrow_mut().playing = false;
            self.seek(0.0);
            self.send_state();
        }
    }

    pub fn seek(&self, secs: f64) {
        if self.inner.borrow().track.is_none() {
            return;
        }
        let secs = secs.max(0.0);
        // GStreamer reports no position until the seek's data arrives.
        self.set_progress(secs, 0.0);
        if self.is_unloaded() {
            self.inner.borrow_mut().resume_at = Some(secs);
        } else {
            let target = gst::ClockTime::from_nseconds((secs * 1e9) as u64);
            if self.playbin.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, target).is_ok() {
                self.set_loading(true);
            }
        }
        self.send_progress();
    }

    fn on_bus_message(&self, message: &gst::Message) {
        use gst::MessageView;
        match message.view() {
            MessageView::Eos(_) => {
                self.finish_track();
            }
            MessageView::Error(err) => {
                eprintln!("[player] {} ({:?})", err.error(), err.debug());
                if self.try_fallback() {
                    return;
                }
                let title = self.title();
                let lost = self.inner.borrow().current_cache.as_ref().is_some_and(|c| c.has_failed());
                self.fail(&if lost {
                    format!("Lost the connection while playing {title}.")
                } else {
                    format!("Couldn't play {title}: {}", err.error())
                });
            }
            // GStreamer leaves pausing for a refill to the app.
            MessageView::Buffering(b) => {
                let buffering = b.percent() < 100;
                let was_buffering = std::mem::replace(&mut self.inner.borrow_mut().buffering, buffering);
                if buffering != was_buffering {
                    if self.is_playing() {
                        let target = if buffering { gst::State::Paused } else { gst::State::Playing };
                        let _ = self.playbin.set_state(target);
                    }
                    self.send_state();
                }
            }
            MessageView::DurationChanged(_) => {
                self.update_progress();
                self.send_progress();
            }
            MessageView::SegmentDone(_) | MessageView::AsyncDone(_) => {
                self.set_loading(false);
                let resume_at = self.inner.borrow_mut().resume_at.take();
                if let Some(at) = resume_at {
                    self.seek(at);
                }
            }
            MessageView::StreamStart(_) => {
                let switched = self.gapless_to.lock().unwrap().take();
                if let Some(id) = switched {
                    self.on_gapless(&id);
                }
            }
            _ => {}
        }
    }

    fn try_fallback(&self) -> bool {
        let has_fallback = {
            let inner = self.inner.borrow();
            !inner.on_fallback && inner.guide().is_some_and(|g| g.fallback_url.is_some())
        };
        if has_fallback {
            eprintln!("[player] retrying with the MP4 download");
            self.inner.borrow_mut().on_fallback = true;
            self.load_current();
        }
        has_fallback
    }

    fn report_leaving(&self) {
        let resume_at = self.inner.borrow().resume_at;
        let position = resume_at.or_else(|| self.position().map(|p| p.as_secs_f64())).unwrap_or(0.0);
        if let Some(completed) = leaving_report(position, self.duration()) {
            self.report(completed);
        }
    }

    fn report(&self, completed: bool) {
        let report = {
            let mut inner = self.inner.borrow_mut();
            if inner.reported {
                return;
            }
            let Some(track) = inner.track.clone() else { return };
            inner.reported = true;
            let guide = track.guide().clone();
            PlayReport {
                duration: guide.duration.map(|d| d.as_secs_f64()),
                logged_at: local_timestamp(),
                guide_id: guide.id,
                guide_variant_id: guide.variant_id,
                program_id: track.program.id.clone(),
                program_variant_id: track.program.variant_id.clone(),
                pack_id: track.pack_id,
                scene_id: self.scene_id.borrow().clone(),
                was_completed: completed,
            }
        };
        let Some(client) = self.client.borrow().clone() else { return };
        self.reports_sending.set(self.reports_sending.get() + 1);
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let result = runtime().spawn(async move { client.report_play(&report).await }).await;
            if let Some(engine) = me.upgrade() {
                engine.reports_sending.set(engine.reports_sending.get() - 1);
            }
            if let Ok(Err(e)) = result {
                eprintln!("[player] play report failed: {e}");
            }
        });
    }

    pub fn save(&self) -> Saved {
        let position = self.position().map_or(self.progress.borrow().position, |p| p.as_secs_f64());
        let inner = self.inner.borrow();
        Saved {
            track: inner.track.clone(),
            playing: inner.playing,
            loop_on: inner.loop_on,
            muted: self.playbin.property("mute"),
            position: inner.resume_at.unwrap_or(position),
            duration: self.progress.borrow().duration,
            reported: inner.reported,
            scene_id: self.scene_id.borrow().clone(),
            sleep: self.sleep(),
        }
    }

    pub fn restore(&self, saved: Saved) {
        {
            let mut inner = self.inner.borrow_mut();
            inner.dormant = saved.track.is_some();
            inner.track = saved.track;
            inner.loop_on = saved.loop_on;
            inner.reported = saved.reported;
            inner.resume_at = Some(saved.position);
        }
        *self.scene_id.borrow_mut() = saved.scene_id;
        self.playbin.set_property("mute", saved.muted);
        self.set_progress(saved.position, saved.duration);
        self.set_sleep(saved.sleep);
        self.send(Event::Track(self.track()));
        self.send_state();
        self.send_progress();
        if saved.playing {
            self.toggle();
        }
    }

    /// Leaves the track without a report, since the next service goes on with it.
    pub fn let_go(&self) {
        self.inner.borrow_mut().reported = true;
        self.stop();
    }

    pub fn stop(&self) {
        self.cancel_open();
        self.report_leaving();
        self.clear_staged();
        if let Some(task) = self.opening_task.borrow_mut().take() {
            task.abort();
        }
        self.shut_down();
        let was_loaded = {
            let mut inner = self.inner.borrow_mut();
            let (loop_on, load_generation) = (inner.loop_on, inner.load_generation);
            let old = std::mem::replace(&mut *inner, Inner { loop_on, load_generation, ..Default::default() });
            old.track.is_some()
        };
        *self.progress.borrow_mut() = Progress::default();
        if was_loaded {
            self.set_sleep(None);
            self.send(Event::Track(None));
            self.send_state();
            self.send_progress();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fades_to_silence() {
        assert_eq!(fade_gain(3600.0), 1.0);
        assert_eq!(fade_gain(FADE), 1.0);
        assert_eq!(fade_gain(FADE / 2.0), 0.25);
        assert_eq!(fade_gain(0.0), 0.0);
    }

    #[test]
    fn reports_tracks_left_early() {
        let hour = Some(3600.0);
        assert_eq!(leaving_report(0.0, hour), None);
        assert_eq!(leaving_report(2.0, hour), Some(false));
        assert_eq!(leaving_report(3589.0, hour), Some(false));
        assert_eq!(leaving_report(3590.0, hour), Some(true));
        assert_eq!(leaving_report(5.0, None), Some(false));
    }
}
