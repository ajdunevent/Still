use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use gstreamer as gst;
use gstreamer::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, glib};
use still_rest::{Client, Scene};

use crate::{art, player, runtime, settings};

const DEFAULT_SCENE: &str = "ZFlV8dbxPd";
const IDLE_AFTER: Duration = Duration::from_secs(15);
const FADE: Duration = Duration::from_millis(300);
const RETRY: Duration = Duration::from_secs(30);

pub const CSS: &str = "
.scene { opacity: 0; transition: opacity 300ms ease-out; }
.scene.shown, window.idle .scene { opacity: 1; }
.scene-gradient { opacity: 0.9; transition: opacity 300ms ease-out; }
window.idle .scene-gradient { opacity: 0; }
.scene-dim { background-color: rgba(0, 0, 0, 0.18); }
.over-scene { transition: opacity 300ms ease-out; }
window.idle .over-scene { opacity: 0; }
";

fn gradient(id: &str) -> (&'static str, &'static str) {
    match id {
        "KRenfJ2WcN" | "oJJuiLglvc" | "YxyG1Gmmrn" | "ZTzt5VUKLR" | "BLjapx8l1" | "BXSpAYWDTQ" | "xMe8wBlA0"
        | "zja8JNEaS6" | "6wR4PIYRLZ" => ("#3b6d3a", "#05493d"),
        "PaiBU-QKR3" | "lSC95pRkNc" | "Jzc622sfOd" => ("#843f6a", "#4f366f"),
        "p9Kb0nj05" | "8PliUgmUUp" | "3wb9A8A3B" | "CsIvVSPOrN" | "t5vo6FcfAq" | "ujxeUXRD7M" | "dFOvOCZToC"
        | "dqP8CcrmNd" | "PKoI2dY4uC" => ("#7e5606", "#81381e"),
        _ => ("#156494", "#2f2f7e"),
    }
}

fn chosen() -> String {
    settings::get().scene_id.unwrap_or_else(|| DEFAULT_SCENE.into())
}

/// Saved as "fancy", its former name.
pub fn is_on() -> bool {
    crate::theme::mode() == "fancy"
}

pub fn reported_id() -> Option<String> {
    is_on().then(chosen)
}

/// Lighter first.
pub fn colors() -> (String, String) {
    let (top, bottom) = gradient(&chosen());
    let rgb = |c| crate::theme::parse_hex_rgb(c).expect("a color");
    let ((r1, g1, b1), (r2, g2, b2)) = (rgb(top), rgb(bottom));
    let mid = |a: u8, b: u8| (a as u16 + b as u16) / 2;
    (top.into(), format!("#{:02x}{:02x}{:02x}", mid(r1, r2), mid(g1, g2), mid(b1, b2)))
}

fn gradient_texture(id: &str) -> gdk::Texture {
    const ROWS: usize = 256;
    let (top, bottom) = gradient(id);
    let rgb = |c| crate::theme::parse_hex_rgb(c).expect("a color");
    let ((r1, g1, b1), (r2, g2, b2)) = (rgb(top), rgb(bottom));
    let mut bytes = Vec::with_capacity(ROWS * 4);
    for row in 0..ROWS {
        let t = row as f32 / (ROWS - 1) as f32;
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        bytes.extend_from_slice(&[mix(r1, r2), mix(g1, g2), mix(b1, b2), 255]);
    }
    gdk::MemoryTexture::new(1, ROWS as i32, gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(bytes), 4).upcast()
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("still").join("scenes")
}

async fn download(client: Client, url: String, path: PathBuf) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let partial = path.with_extension("part");
    let mut file = std::fs::File::create(&partial).map_err(|e| e.to_string())?;
    let (total, mut stream) = client.open_range(&url, 0).await.map_err(|e| e.to_string())?;
    let mut size = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        size += chunk.len() as u64;
        std::io::Write::write_all(&mut file, &chunk).map_err(|e| e.to_string())?;
    }
    if total.is_some_and(|total| total != size) {
        return Err("the download was cut short".into());
    }
    std::fs::rename(&partial, &path).map_err(|e| e.to_string())
}

fn new_playbin(video: bool) -> gst::Element {
    let playbin = gst::ElementFactory::make("playbin3")
        .build()
        .or_else(|_| gst::ElementFactory::make("playbin").build())
        .expect("GStreamer's playbin is missing");
    still_core::engine::set_playbin_flag(&playbin, "video", video);
    still_core::engine::set_playbin_flag(&playbin, "audio", !video);
    still_core::engine::set_playbin_flag(&playbin, "text", false);
    playbin
}

const OVERLAP: f64 = 1.5;
const CUE: f64 = 5.0;
/// Seconds of sound the server holds when a gain changes.
const OUTPUT_BUFFER: f64 = 0.25;
const FADE_STEP: Duration = Duration::from_millis(25);

struct Deck {
    playbin: gst::Element,
    /// The playbin's volume is the sound server's, which remembers it for the app.
    gain: Option<gst::Element>,
}

impl Deck {
    fn new() -> Self {
        let playbin = new_playbin(false);
        let output = Self::output();
        if let Err(e) = &output {
            eprintln!("[scene] no fading: {e}");
        }
        let gain = output.ok().map(|(bin, gain)| {
            playbin.set_property("audio-sink", &bin);
            gain
        });
        Self { playbin, gain }
    }

    /// As the playbin's `audio-filter`, it acted a second early.
    fn output() -> Result<(gst::Bin, gst::Element), glib::BoolError> {
        let convert = gst::ElementFactory::make("audioconvert").build()?;
        let gain = gst::ElementFactory::make("volume").build()?;
        let sink = gst::ElementFactory::make("autoaudiosink").build()?;
        let bin = gst::Bin::new();
        bin.add_many([&convert, &gain, &sink])?;
        gst::Element::link_many([&convert, &gain, &sink])?;
        let pad = convert.static_pad("sink").ok_or_else(|| glib::bool_error!("audioconvert has no sink pad"))?;
        bin.add_pad(&gst::GhostPad::with_target(&pad)?)?;
        Ok((bin, gain))
    }

    fn set_gain(&self, gain: f64) {
        if let Some(element) = &self.gain {
            element.set_property("volume", gain);
        }
    }

    fn set_state(&self, state: gst::State) {
        let _ = self.playbin.set_state(state);
    }

    fn is_loaded(&self) -> bool {
        let (_, current, pending) = self.playbin.state(gst::ClockTime::ZERO);
        current.max(pending) > gst::State::Ready
    }

    fn left(&self) -> Option<f64> {
        let duration = self.playbin.query_duration::<gst::ClockTime>()?;
        let position = self.playbin.query_position::<gst::ClockTime>()?;
        Some(duration.saturating_sub(position).nseconds() as f64 / 1e9)
    }
}

/// Without a crossfade, AAC's silent first samples leave a gap.
struct Sound {
    decks: [Deck; 2],
    live: Cell<usize>,
    playing: Cell<bool>,
    volume: Cell<f64>,
    path: RefCell<Option<PathBuf>>,
    failed: Cell<Option<Instant>>,
    timer: RefCell<Option<glib::SourceId>>,
    watches: RefCell<Vec<gst::bus::BusWatchGuard>>,
}

impl Sound {
    fn new() -> Rc<Self> {
        let sound = Rc::new(Self {
            decks: [Deck::new(), Deck::new()],
            live: Cell::new(0),
            playing: Cell::new(false),
            volume: Cell::new(1.0),
            path: RefCell::new(None),
            failed: Cell::new(None),
            timer: RefCell::new(None),
            watches: RefCell::default(),
        });
        for (index, deck) in sound.decks.iter().enumerate() {
            let weak = Rc::downgrade(&sound);
            let watch = deck.playbin.bus().and_then(|bus| {
                bus.add_watch_local(move |_, message| {
                    if let Some(sound) = weak.upgrade() {
                        match message.view() {
                            gst::MessageView::AsyncDone(_) => sound.step(),
                            gst::MessageView::Eos(_) if index == sound.live.get() => sound.swap(),
                            gst::MessageView::Error(e) => {
                                eprintln!("[scene] {}: {:?}", e.error(), e.debug());
                                sound.failed.set(Some(Instant::now()));
                                sound.unload();
                            }
                            _ => {}
                        }
                    }
                    glib::ControlFlow::Continue
                })
                .ok()
            });
            sound.watches.borrow_mut().extend(watch);
        }
        sound
    }

    fn load(self: &Rc<Self>, path: PathBuf) {
        let resting = self.failed.get().is_some_and(|at| at.elapsed() < RETRY);
        if resting || self.path.borrow().as_ref() == Some(&path) {
            return;
        }
        let Ok(uri) = glib::filename_to_uri(&path, None) else { return };
        self.unload();
        for deck in &self.decks {
            deck.playbin.set_property("uri", uri.as_str());
        }
        self.path.replace(Some(path));
        self.apply();
    }

    fn unload(&self) {
        self.timer.take().map(glib::SourceId::remove);
        for deck in &self.decks {
            deck.set_state(gst::State::Null);
        }
        self.path.replace(None);
    }

    fn set_playing(self: &Rc<Self>, playing: bool) {
        if self.playing.replace(playing) != playing {
            self.apply();
        }
    }

    fn set_volume(self: &Rc<Self>, volume: f64) {
        if self.volume.replace(volume) != volume {
            self.step();
        }
    }

    fn apply(self: &Rc<Self>) {
        if self.path.borrow().is_none() {
            return;
        }
        if self.playing.get() {
            self.decks[self.live.get()].set_state(gst::State::Playing);
        } else {
            for deck in self.decks.iter().filter(|d| d.is_loaded()) {
                deck.set_state(gst::State::Paused);
            }
        }
        self.step();
    }

    fn swap(self: &Rc<Self>) {
        self.decks[self.live.get()].set_state(gst::State::Null);
        self.live.set(1 - self.live.get());
        self.apply();
    }

    fn step(self: &Rc<Self>) {
        self.timer.take().map(glib::SourceId::remove);
        let (live, next) = (&self.decks[self.live.get()], &self.decks[1 - self.live.get()]);
        let volume = self.volume.get();
        let left = live.left();
        if left.is_none_or(|left| left > OVERLAP) {
            live.set_gain(volume);
        }
        if !self.playing.get() || self.path.borrow().is_none() {
            return;
        }
        let Some(left) = left else { return };
        let wait = if left > CUE {
            Duration::from_secs_f64(left - CUE)
        } else if left > OVERLAP {
            if !next.is_loaded() {
                next.set_gain(0.0);
                next.set_state(gst::State::Paused);
            }
            Duration::from_secs_f64(left - OVERLAP)
        } else if left > 0.01 {
            let through = ((OVERLAP - left) / (OVERLAP - OUTPUT_BUFFER)).min(1.0);
            let (into, out_of) = (through * std::f64::consts::FRAC_PI_2).sin_cos();
            live.set_gain(volume * out_of);
            next.set_gain(volume * into);
            next.set_state(gst::State::Playing);
            FADE_STEP
        } else {
            self.swap();
            return;
        };
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(wait, move || {
            if let Some(sound) = weak.upgrade() {
                sound.timer.take();
                sound.step();
            }
        });
        self.timer.replace(Some(timer));
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        for deck in &self.decks {
            deck.set_state(gst::State::Null);
        }
    }
}

struct Looper {
    playbin: gst::Element,
    playing: Cell<bool>,
    path: RefCell<Option<PathBuf>>,
    on_ready: RefCell<Option<Box<dyn Fn()>>>,
    is_ready: Cell<bool>,
    /// The next preroll is a new file's, which needs a segment seek to loop.
    fresh: Cell<bool>,
    failed: Cell<Option<Instant>>,
    watch: RefCell<Option<gst::bus::BusWatchGuard>>,
}

impl Looper {
    fn new() -> Rc<Self> {
        let playbin = new_playbin(true);
        let looper = Rc::new(Self {
            playbin,
            playing: Cell::new(false),
            path: RefCell::new(None),
            on_ready: RefCell::new(None),
            is_ready: Cell::new(false),
            fresh: Cell::new(false),
            failed: Cell::new(None),
            watch: RefCell::new(None),
        });
        let weak = Rc::downgrade(&looper);
        let watch = looper.playbin.bus().and_then(|bus| {
            bus.add_watch_local(move |_, message| {
                if let Some(looper) = weak.upgrade() {
                    looper.on_message(message);
                }
                glib::ControlFlow::Continue
            })
            .ok()
        });
        looper.watch.replace(watch);
        looper
    }

    /// Segment seeks loop without a gap; the first one has to flush.
    fn rewind(&self, flush: bool) {
        let mut flags = gst::SeekFlags::SEGMENT;
        if flush {
            flags |= gst::SeekFlags::FLUSH;
        }
        if let Err(e) = self.playbin.seek_simple(flags, gst::ClockTime::ZERO) {
            eprintln!("[scene] couldn't loop: {e}");
        }
    }

    fn on_message(&self, message: &gst::Message) {
        use gst::MessageView;
        match message.view() {
            MessageView::AsyncDone(_) => {
                if self.fresh.replace(false) {
                    self.rewind(true);
                } else if !self.is_ready.replace(true) {
                    if let Some(on_ready) = self.on_ready.borrow().as_ref() {
                        on_ready();
                    }
                }
            }
            MessageView::SegmentDone(_) => self.rewind(false),
            MessageView::Eos(_) => self.rewind(true),
            MessageView::Error(e) => {
                eprintln!("[scene] {}: {:?}", e.error(), e.debug());
                self.failed.set(Some(Instant::now()));
                self.unload();
            }
            _ => {}
        }
    }

    fn load(&self, path: PathBuf) {
        let resting = self.failed.get().is_some_and(|at| at.elapsed() < RETRY);
        if resting || self.path.borrow().as_ref() == Some(&path) {
            return;
        }
        let Ok(uri) = glib::filename_to_uri(&path, None) else { return };
        let _ = self.playbin.set_state(gst::State::Null);
        self.playbin.set_property("uri", uri.as_str());
        self.path.replace(Some(path));
        self.fresh.set(true);
        self.is_ready.set(false);
        self.failed.set(None);
        self.set_state();
    }

    fn unload(&self) {
        let _ = self.playbin.set_state(gst::State::Null);
        self.path.replace(None);
        self.is_ready.set(false);
    }

    fn set_playing(&self, playing: bool) {
        if self.playing.replace(playing) != playing {
            self.set_state();
        }
    }

    fn set_state(&self) {
        if self.path.borrow().is_some() {
            let _ = self.playbin.set_state(if self.playing.get() { gst::State::Playing } else { gst::State::Paused });
        }
    }
}

impl Drop for Looper {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

pub struct Hooks {
    pub client: Box<dyn Fn() -> Option<Client>>,
    pub browsing: Box<dyn Fn() -> bool>,
    pub video_playing: Box<dyn Fn() -> bool>,
    pub sound_allowed: Box<dyn Fn() -> bool>,
}

type Listed = Box<dyn FnOnce(Result<Vec<Scene>, String>)>;

pub struct Scenery {
    pub widget: gtk::Overlay,
    picture: gtk::Picture,
    gradient: gtk::Picture,
    paintable: Option<gdk::Paintable>,
    video: Rc<Looper>,
    sound: Rc<Sound>,
    window: OnceCell<glib::WeakRef<adw::ApplicationWindow>>,
    content: OnceCell<gtk::Widget>,
    hooks: Hooks,
    scenes: RefCell<Vec<Scene>>,
    loaded: RefCell<Option<String>>,
    shown: Cell<bool>,
    previews: Cell<u32>,
    covers: RefCell<Vec<glib::WeakRef<gtk::Revealer>>>,
    idle: Cell<bool>,
    touched: Cell<Instant>,
    pointer: Cell<(f64, f64)>,
    idle_timer: RefCell<Option<glib::SourceId>>,
    hide_timer: RefCell<Option<glib::SourceId>>,
    waiting: RefCell<Option<Vec<Listed>>>,
    fetching: RefCell<Option<glib::JoinHandle<()>>>,
}

impl Scenery {
    pub fn new(hooks: Hooks) -> Rc<Self> {
        let layer = || {
            gtk::Picture::builder().can_shrink(true).hexpand(true).vexpand(true).content_fit(gtk::ContentFit::Cover).build()
        };
        let picture = layer();
        let gradient = layer();
        gradient.set_content_fit(gtk::ContentFit::Fill);
        gradient.add_css_class("scene-gradient");
        let dim = gtk::Box::builder().css_classes(["scene-dim"]).build();
        let widget = gtk::Overlay::builder().child(&picture).can_target(false).css_classes(["scene"]).build();
        widget.add_overlay(&gradient);
        widget.add_overlay(&dim);

        let video = Looper::new();
        let (sink, paintable) = player::video_sink(&picture);
        if let Some(sink) = sink {
            video.playbin.set_property("video-sink", &sink);
        }
        picture.set_paintable(gdk::Paintable::NONE);
        let scenery = Rc::new(Self {
            widget,
            picture,
            gradient,
            paintable,
            video,
            sound: Sound::new(),
            window: OnceCell::new(),
            content: OnceCell::new(),
            hooks,
            scenes: RefCell::default(),
            loaded: RefCell::new(None),
            shown: Cell::new(false),
            previews: Cell::new(0),
            covers: RefCell::default(),
            idle: Cell::new(false),
            touched: Cell::new(Instant::now()),
            pointer: Cell::new((0.0, 0.0)),
            idle_timer: RefCell::new(None),
            hide_timer: RefCell::new(None),
            waiting: RefCell::new(None),
            fetching: RefCell::new(None),
        });
        let weak = Rc::downgrade(&scenery);
        scenery.video.on_ready.replace(Some(Box::new(move || {
            if let Some(s) = weak.upgrade() {
                art::forget(&s.picture);
                if s.paintable.is_some() {
                    s.picture.set_paintable(s.paintable.as_ref());
                }
                s.update();
            }
        })));
        scenery
    }

    pub fn attach(self: &Rc<Self>, window: &adw::ApplicationWindow, content: &impl IsA<gtk::Widget>) {
        content.add_css_class("over-scene");
        let _ = self.window.set(window.downgrade());
        let _ = self.content.set(content.clone().upcast());
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        events.connect_event(move |_, event| {
            let Some(s) = weak.upgrade() else { return glib::Propagation::Proceed };
            match event.event_type() {
                // GTK sends these when widgets move under a resting pointer.
                gdk::EventType::MotionNotify => {
                    let at = event.position().unwrap_or_default();
                    if s.pointer.replace(at) == at {
                        return glib::Propagation::Proceed;
                    }
                }
                gdk::EventType::ButtonPress
                | gdk::EventType::TouchBegin
                | gdk::EventType::TouchUpdate
                | gdk::EventType::Scroll
                | gdk::EventType::KeyPress => {}
                _ => return glib::Propagation::Proceed,
            }
            s.touched.set(Instant::now());
            let was_idle = s.idle.get();
            s.set_idle(false);
            if was_idle && event.event_type() == gdk::EventType::KeyPress {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        window.add_controller(events);
        let weak = Rc::downgrade(self);
        window.connect_suspended_notify(move |_| {
            if let Some(s) = weak.upgrade() {
                s.update();
            }
        });
        let weak = Rc::downgrade(self);
        window.connect_visible_notify(move |_| {
            if let Some(s) = weak.upgrade() {
                s.touched.set(Instant::now());
                s.set_idle(false);
                s.update();
            }
        });
    }

    pub fn set_shown(self: &Rc<Self>, shown: bool) {
        self.shown.set(shown);
        self.update();
    }

    pub fn update(self: &Rc<Self>) {
        let on = is_on() && self.hooks.client.as_ref()().is_some();
        if !on {
            self.set_idle(false);
            self.widget.remove_css_class("shown");
            self.hide_timer.take().map(glib::SourceId::remove);
            self.fetching.take().inspect(|t| t.abort());
            self.video.unload();
            self.sound.unload();
            self.loaded.replace(None);
            return;
        }
        let browsing = self.hooks.browsing.as_ref()();
        if self.idle.get() && (!browsing || self.hooks.video_playing.as_ref()()) {
            self.set_idle(false);
        }
        self.load();
        if self.shown.get() {
            self.widget.add_css_class("shown");
        } else {
            self.widget.remove_css_class("shown");
        }

        let settings = settings::get();
        let window = self.window.get().and_then(|w| w.upgrade());
        let open = window.as_ref().is_some_and(|w| w.is_visible());
        let seen = window.as_ref().is_some_and(|w| w.is_visible() && !w.is_suspended())
            && browsing
            && (self.shown.get() || self.idle.get() || self.previews.get() > 0);
        self.hide_timer.take().map(glib::SourceId::remove);
        if seen {
            self.video.set_playing(settings.scene_animate);
        } else if self.video.playing.get() {
            let weak = Rc::downgrade(self);
            let timer = glib::timeout_add_local_once(FADE, move || {
                if let Some(s) = weak.upgrade() {
                    s.hide_timer.take();
                    s.video.set_playing(false);
                }
            });
            self.hide_timer.replace(Some(timer));
        }
        self.sound.set_volume(settings.scene_volume.clamp(0.0, 1.0).powi(3));
        self.sound.set_playing(open && settings.scene_sound && self.hooks.sound_allowed.as_ref()());
        let loading = !self.video.is_ready.get() && self.video.failed.get().is_none();
        for cover in self.covers.borrow().iter().filter_map(|c| c.upgrade()) {
            cover.set_reveal_child(loading);
        }
        self.watch_for_idle();
    }

    fn load(self: &Rc<Self>) {
        let id = chosen();
        let settings = settings::get();
        if self.loaded.borrow().as_ref() != Some(&id) {
            self.loaded.replace(Some(id.clone()));
            self.fetching.take().inspect(|t| t.abort());
            self.video.unload();
            self.sound.unload();
            self.gradient.set_paintable(Some(&gradient_texture(&id)));
            self.show_still();
        }
        let (video, sound) = (cache_dir().join(format!("{id}.mp4")), cache_dir().join(format!("{id}.m4a")));
        let sound_wanted = settings.scene_sound;
        if self.hooks.video_playing.as_ref()() && !self.shown.get() && self.previews.get() == 0 {
            self.video.unload();
        } else if video.exists() {
            self.video.load(video.clone());
        }
        if sound_wanted && sound.exists() {
            self.sound.load(sound.clone());
        }
        let missing = !video.exists() || (sound_wanted && !sound.exists());
        if !missing || self.fetching.borrow().is_some() {
            return;
        }
        let Some(scene) = self.scenes.borrow().iter().find(|s| s.id == id).cloned() else {
            self.list(|_| {});
            return;
        };
        let Some(client) = self.hooks.client.as_ref()() else { return };
        let weak = Rc::downgrade(self);
        let task = glib::spawn_future_local(async move {
            let keep = id.clone();
            let result = runtime()
                .spawn(async move {
                    for entry in std::fs::read_dir(cache_dir()).into_iter().flatten().flatten() {
                        if !entry.file_name().to_string_lossy().starts_with(&format!("{keep}.")) {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                    download(client.clone(), scene.video_url, video).await?;
                    match scene.sound_url.filter(|_| sound_wanted) {
                        Some(url) => download(client, url, sound).await,
                        None => Ok(()),
                    }
                })
                .await;
            let failed = match result {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e),
                Err(e) => Some(e.to_string()),
            };
            if let Some(e) = &failed {
                eprintln!("[scene] couldn't download {id}: {e}");
                if let Some(s) = weak.upgrade() {
                    s.load_video();
                }
                glib::timeout_future(RETRY).await;
            }
            if let Some(s) = weak.upgrade() {
                s.fetching.take();
                s.update();
            }
        });
        self.fetching.replace(Some(task));
    }

    fn load_video(&self) {
        let video = cache_dir().join(format!("{}.mp4", chosen()));
        if video.exists() {
            self.video.load(video);
        }
    }

    pub fn list(self: &Rc<Self>, done: impl FnOnce(Result<Vec<Scene>, String>) + 'static) {
        if !self.scenes.borrow().is_empty() {
            done(Ok(self.scenes.borrow().clone()));
            return;
        }
        let Some(client) = self.hooks.client.as_ref()() else { return };
        if let Some(waiting) = self.waiting.borrow_mut().as_mut() {
            waiting.push(Box::new(done));
            return;
        }
        self.waiting.replace(Some(vec![Box::new(done)]));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let request = move || {
                let client = client.clone();
                async move { client.scenes().await }
            };
            let result = still_core::retry::persist(request).await.map_err(|e| e.to_string());
            let Some(s) = weak.upgrade() else { return };
            let waiting = s.waiting.take().unwrap_or_default();
            match &result {
                Ok(scenes) => {
                    s.scenes.replace(scenes.clone());
                    if s.loaded.borrow().is_some() && s.picture.paintable().is_none() {
                        s.show_still();
                    }
                    if !scenes.is_empty() {
                        s.update();
                    }
                }
                Err(e) => eprintln!("[scene] couldn't list the scenes: {e}"),
            }
            for done in waiting {
                done(result.clone());
            }
        });
    }

    fn show_still(&self) {
        let id = chosen();
        let still = self.scenes.borrow().iter().find(|s| s.id == id).and_then(|s| s.still_url.clone());
        art::load(&self.picture, still);
    }

    pub fn forget_list(&self) {
        self.scenes.borrow_mut().clear();
    }

    pub fn chosen(&self) -> String {
        chosen()
    }

    pub fn preview(self: &Rc<Self>) -> gtk::Overlay {
        let preview = gtk::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Cover)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["art"])
            .build();
        self.picture.bind_property("paintable", &preview, "paintable").sync_create().build();
        for (by, map) in [(1, true), (-1, false)] {
            let weak = Rc::downgrade(self);
            let count = move |_: &gtk::Picture| {
                if let Some(s) = weak.upgrade() {
                    s.previews.set(s.previews.get().saturating_add_signed(by));
                    s.update();
                }
            };
            if map {
                preview.connect_map(count);
            } else {
                preview.connect_unmap(count);
            }
        }
        let cover = player::loading_cover(40);
        self.covers.borrow_mut().retain(|c| c.upgrade().is_some());
        self.covers.borrow_mut().push(cover.downgrade());
        let overlay = gtk::Overlay::builder().child(&preview).build();
        overlay.add_overlay(&cover);
        overlay
    }

    fn set_idle(self: &Rc<Self>, idle: bool) {
        if self.idle.replace(idle) == idle {
            return;
        }
        if let Some(content) = self.content.get() {
            content.set_can_target(!idle);
        }
        if let Some(window) = self.window.get().and_then(|w| w.upgrade()) {
            if idle {
                window.add_css_class("idle");
            } else {
                window.remove_css_class("idle");
            }
        }
        self.update();
    }

    fn watch_for_idle(self: &Rc<Self>) {
        let wanted = settings::get().scene_when_idle && is_on() && self.video.is_ready.get() && !self.idle.get();
        if !wanted {
            self.idle_timer.take().map(glib::SourceId::remove);
            return;
        }
        if self.idle_timer.borrow().is_some() {
            return;
        }
        let wait = IDLE_AFTER.saturating_sub(self.touched.get().elapsed()).max(Duration::from_millis(500));
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(wait, move || {
            let Some(s) = weak.upgrade() else { return };
            s.idle_timer.take();
            let open = s.window.get().and_then(|w| w.upgrade()).is_some_and(|w| w.is_visible() && !w.is_suspended());
            let may = open && s.video.is_ready.get() && s.hooks.browsing.as_ref()() && !s.hooks.video_playing.as_ref()();
            if may && s.touched.get().elapsed() >= IDLE_AFTER {
                s.set_idle(true);
            } else {
                s.watch_for_idle();
            }
        });
        self.idle_timer.replace(Some(timer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_gradient_parses() {
        for id in ["ZFlV8dbxPd", "KRenfJ2WcN", "PaiBU-QKR3", "p9Kb0nj05", "unknown"] {
            let (top, bottom) = gradient(id);
            assert!(crate::theme::parse_hex_rgb(top).is_some() && crate::theme::parse_hex_rgb(bottom).is_some());
        }
    }
}
