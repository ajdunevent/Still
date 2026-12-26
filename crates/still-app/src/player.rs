use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gtk::{gdk, glib};
use still_core::engine::{self, Engine};
use still_core::mpris;
use still_core::protocol::{Command, Event, Progress, State, Track};
use still_rest::{ArtSize, Client, Item, Program};

use crate::browse::{byline_button, set_byline};
use crate::corner::Corner;
use crate::now_playing::{self, Now};
use crate::remote::Remote;
use crate::sleep::SleepTimer;
use crate::{art, click, favorites, runtime};

const SKIP: f64 = 15.0;
const FS_CONTROLS_TIMEOUT: Duration = Duration::from_secs(3);
thread_local! {
    static VIDEO_PICTURES: RefCell<Vec<glib::WeakRef<gtk::Picture>>> = const { RefCell::new(Vec::new()) };
    static CAPTION: RefCell<Option<glib::WeakRef<gtk::Label>>> = const { RefCell::new(None) };
    static CAPTION_SERIAL: Cell<u64> = const { Cell::new(0) };
    static CAPTIONS_ON: Cell<bool> = const { Cell::new(false) };
    static CURRENT_CUE: RefCell<Option<(String, Option<std::time::Instant>)>> = const { RefCell::new(None) };
}

fn set_captions_on(on: bool) {
    CAPTIONS_ON.with(|c| c.set(on));
    let cue = CURRENT_CUE.with(|c| c.borrow().clone());
    match cue {
        Some((text, until)) if on => {
            let left = until.map(|u| u.saturating_duration_since(std::time::Instant::now()));
            if left.is_none_or(|l| !l.is_zero()) {
                show_caption(Some(text), left);
            }
        }
        _ => {
            if let Some(label) = CAPTION.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade())) {
                label.set_visible(false);
            }
        }
    }
}

fn show_caption(text: Option<String>, duration: Option<Duration>) {
    let Some(label) = CAPTION.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade())) else { return };
    let serial = CAPTION_SERIAL.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    CURRENT_CUE.with(|c| {
        *c.borrow_mut() = text.clone().map(|t| (t, duration.map(|d| std::time::Instant::now() + d)));
    });
    let Some(text) = text.filter(|_| CAPTIONS_ON.with(|c| c.get())) else {
        label.set_visible(false);
        return;
    };
    if gtk::pango::parse_markup(&text, '\0').is_ok() {
        label.set_markup(&text);
    } else {
        label.set_text(&text);
    }
    label.set_visible(true);
    if let Some(duration) = duration {
        glib::timeout_add_local_once(duration, move || {
            if CAPTION_SERIAL.with(|s| s.get()) == serial {
                label.set_visible(false);
            }
        });
    }
}

/// GStreamer's overlay takes video frames off the GPU path.
fn caption_sink() -> gst::Element {
    let sink = gst_app::AppSink::builder()
        .caps(&gst::Caps::builder("text/x-raw").build())
        .sync(true)
        .build();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(|sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let duration = buffer.duration().map(|d| Duration::from_nanos(d.nseconds()));
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let text = String::from_utf8_lossy(map.as_slice()).into_owned();
                glib::MainContext::default().invoke(move || show_caption(Some(text), duration));
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    sink.upcast()
}

pub struct Hooks {
    pub client: Box<dyn Fn() -> Option<Client>>,
    pub message: Box<dyn Fn(&str)>,
    pub message_with_retry: Box<dyn Fn(&str, Rc<dyn Fn()>)>,
    pub show_full: Box<dyn Fn()>,
    pub hide_full: Box<dyn Fn()>,
    /// Program id, title, and the pack it was played from.
    pub open_program: Box<dyn Fn(&str, &str, Option<String>)>,
    /// Narrator id and name.
    pub open_narrator: Box<dyn Fn(&str, &str)>,
    pub raise: Box<dyn Fn()>,
    pub quit: Box<dyn Fn()>,
    pub set_fullscreen: Box<dyn Fn(bool)>,
    /// The service is from a newer build, so only video plays.
    pub outdated: Box<dyn Fn()>,
}

#[derive(Default)]
struct View {
    track: Option<Track>,
    state: State,
    progress: Progress,
    volume: f64,
    muted: bool,
    /// Older progress would pull the bar back.
    seek_serial: u64,
    scene_id: Option<String>,
    pending: Option<PendingItem>,
}

/// Dropping it cancels the request for its details.
struct PendingItem {
    task: Option<glib::JoinHandle<()>>,
    guide_id: String,
    program_id: Option<String>,
    retry: Rc<dyn Fn()>,
}

impl Drop for PendingItem {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Remote,
    Local,
}

#[derive(Clone, Copy, PartialEq)]
enum VideoPlace {
    Player,
    Fullscreen,
    Corner,
}

struct ProgressRow {
    scale: gtk::Scale,
    position: gtk::Label,
    duration: gtk::Label,
}

struct NowPlaying {
    title: gtk::Label,
    play: gtk::Button,
    next: gtk::Button,
    volume: gtk::MenuButton,
    progress: ProgressRow,
}

struct Extra {
    back: gtk::Button,
    forward: gtk::Button,
    stop: gtk::Button,
    heart: gtk::Button,
}

impl Extra {
    fn new() -> Self {
        Self {
            back: skip_button("skip-back-15-symbolic", "Back 15 Seconds"),
            forward: skip_button("skip-forward-15-symbolic", "Forward 15 Seconds"),
            stop: icon_button("media-playback-stop-symbolic", "Stop"),
            heart: favorites::heart(None),
        }
    }
}

pub struct Player {
    pub mini: gtk::Revealer,
    pub page: adw::ToolbarView,
    remote: Rc<Remote>,
    local: OnceCell<Rc<Engine>>,
    active: Cell<Source>,
    /// Cleared by a video, so a late answer can't replace it.
    awaiting_remote: Cell<bool>,
    client: RefCell<Option<Client>>,
    caught_up: Cell<bool>,
    video: gtk::Picture,
    video_paintable: OnceCell<gdk::Paintable>,
    media_stack: gtk::Stack,
    mini_ui: NowPlaying,
    full_ui: NowPlaying,
    fs_ui: NowPlaying,
    mini_top: gtk::Box,
    mini_extra: Extra,
    full_extra: Extra,
    fs_extra: Extra,
    fs_buttons: gtk::CenterBox,
    mini_art: gtk::Picture,
    full_art: gtk::Picture,
    pub fullscreen_view: gtk::Overlay,
    fs_slot: gtk::Box,
    fs_controls: gtk::Revealer,
    fs_hide: RefCell<Option<glib::SourceId>>,
    fullscreen: Cell<bool>,
    video_frame: gtk::AspectFrame,
    video_overlay: gtk::Overlay,
    pub corner: Rc<Corner>,
    sleep: Rc<SleepTimer>,
    video_place: Cell<VideoPlace>,
    fullscreen_button: gtk::Button,
    mini_subtitle: gtk::Label,
    byline: gtk::Box,
    program_link: gtk::Button,
    byline_dot: gtk::Label,
    artist_link: gtk::Button,
    artist_plain: gtk::Label,
    prev_button: gtk::Button,
    loop_button: gtk::ToggleButton,
    share_button: gtk::Button,
    captions_button: gtk::ToggleButton,
    loading_covers: [gtk::Revealer; 3],
    volume_scales: Vec<gtk::Scale>,
    mute_buttons: Vec<gtk::ToggleButton>,
    full_open: Cell<bool>,
    view: RefCell<View>,
    updating: Cell<bool>,
    listeners: RefCell<Vec<Box<dyn Fn()>>>,
    hooks: Hooks,
    self_ref: std::rc::Weak<Player>,
}

const VIDEO_MIN_WIDTH: i32 = 320;
const ART_MIN: i32 = 200;

fn sizer(width: i32, height: i32) -> gtk::Picture {
    gtk::Picture::builder().paintable(&gdk::Paintable::new_empty(width, height)).can_shrink(true).hexpand(true).build()
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build()
}

fn skip_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = icon_button(icon, tooltip);
    button.set_child(Some(&gtk::Image::builder().icon_name(icon).pixel_size(22).build()));
    button
}

fn volume_icon(volume: f64, muted: bool) -> &'static str {
    if muted || volume <= 0.0 {
        "audio-volume-muted-symbolic"
    } else if volume < 0.34 {
        "audio-volume-low-symbolic"
    } else if volume < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

fn progress_row(compact: bool) -> (gtk::Box, ProgressRow) {
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
    scale.set_hexpand(true);
    scale.add_css_class("track-progress");
    scale.set_restrict_to_fill_level(false);
    scale.set_fill_level(0.0);
    let classes: &[&str] = if compact { &["numeric", "caption", "dim-label"] } else { &["numeric", "caption"] };
    let position = gtk::Label::builder().label("0:00").css_classes(classes.to_vec()).build();
    let duration = gtk::Label::builder().label("0:00").css_classes(classes.to_vec()).build();
    let row = gtk::Box::builder().spacing(6).build();
    row.append(&position);
    row.append(&scale);
    row.append(&duration);
    (row, ProgressRow { scale, position, duration })
}

/// `AdwSpinner` 1.9 freezes when first shown inside a revealer that is opening.
fn spinner(size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(size)
        .content_height(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .hexpand(true)
        .build();
    area.set_draw_func(|area, cr, width, height| {
        let line = (width as f64 / 10.0).max(3.0);
        let (x, y, radius) = (width as f64 / 2.0, height as f64 / 2.0, (width as f64 - line) / 2.0);
        let turns = area.frame_clock().map_or(0.0, |c| (c.frame_time() % 1_000_000) as f64 / 1e6);
        let start = turns * std::f64::consts::TAU;
        cr.set_line_width(line);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
        cr.arc(x, y, radius, 0.0, std::f64::consts::TAU);
        let _ = cr.stroke();
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.arc(x, y, radius, start, start + std::f64::consts::FRAC_PI_2);
        let _ = cr.stroke();
    });
    area.connect_map(|area| {
        area.add_tick_callback(|area, _| {
            area.queue_draw();
            if area.is_mapped() { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    });
    area
}

pub fn loading_cover(spinner_size: i32) -> gtk::Revealer {
    let shade = gtk::Box::builder().css_classes(["loading-cover"]).build();
    shade.append(&spinner(spinner_size));
    gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::Crossfade)
        .child(&shade)
        .can_target(false)
        .build()
}

fn volume_menu() -> (gtk::MenuButton, gtk::Scale, gtk::ToggleButton) {
    let scale = gtk::Scale::with_range(gtk::Orientation::Vertical, 0.0, 1.0, 0.05);
    scale.set_inverted(true);
    scale.set_height_request(140);
    let mute = gtk::ToggleButton::builder()
        .icon_name("audio-volume-muted-symbolic")
        .tooltip_text("Mute")
        .css_classes(["flat", "circular"])
        .halign(gtk::Align::Center)
        .build();
    let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    column.append(&scale);
    column.append(&mute);
    let popover = gtk::Popover::builder().child(&column).build();
    let button = gtk::MenuButton::builder()
        .icon_name("audio-volume-high-symbolic")
        .tooltip_text("Volume")
        .popover(&popover)
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    (button, scale, mute)
}

pub fn video_sink(picture: &gtk::Picture) -> (Option<gst::Element>, Option<gdk::Paintable>) {
    if let Ok(sink) = gst::ElementFactory::make("gtk4paintablesink").build() {
        let paintable = sink.property::<gdk::Paintable>("paintable");
        picture.set_paintable(Some(&paintable));
        return (Some(sink), Some(paintable));
    }
    let slot = VIDEO_PICTURES.with(|v| {
        v.borrow_mut().push(picture.downgrade());
        v.borrow().len() - 1
    });
    let caps = gst_video::VideoCapsBuilder::new().format(gst_video::VideoFormat::Rgba).build();
    let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(1).drop(true).build();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let info = sample
                    .caps()
                    .and_then(|c| gst_video::VideoInfo::from_caps(c).ok())
                    .ok_or(gst::FlowError::Error)?;
                let buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;
                let map = buffer.into_mapped_buffer_readable().map_err(|_| gst::FlowError::Error)?;
                let bytes = glib::Bytes::from_owned(map);
                let (width, height, stride) = (info.width() as i32, info.height() as i32, info.stride()[0] as usize);
                glib::MainContext::default().invoke(move || {
                    let Some(picture) = VIDEO_PICTURES.with(|v| v.borrow().get(slot).and_then(|w| w.upgrade())) else {
                        return;
                    };
                    let texture = gdk::MemoryTexture::new(width, height, gdk::MemoryFormat::R8g8b8a8, &bytes, stride);
                    picture.set_paintable(Some(&texture));
                });
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    (Some(sink.upcast()), None)
}

fn on_control(widget: &gtk::Widget) -> bool {
    [gtk::Button::static_type(), gtk::MenuButton::static_type(), gtk::Scale::static_type()]
        .into_iter()
        .any(|kind| widget.type_().is_a(kind) || widget.ancestor(kind).is_some())
}

impl Player {
    pub fn new(hooks: Hooks) -> Rc<Self> {
        let video = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .hexpand(true)
            .vexpand(true)
            .css_classes(["video"])
            .build();

        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(classes.to_vec())
                .build()
        };

        let (mini_volume, mini_scale, mini_mute) = volume_menu();
        let (mini_progress_row, mini_progress) = progress_row(true);
        let mini_art = art::picture(44, 44);
        let mini_ui = NowPlaying {
            title: label(&[]),
            play: icon_button("media-playback-start-symbolic", "Play"),
            next: icon_button("media-skip-forward-symbolic", "Next"),
            volume: mini_volume,
            progress: mini_progress,
        };
        let mini_text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).valign(gtk::Align::Center).build();
        mini_text.append(&mini_ui.title);
        let mini_subtitle = label(&["dim-label", "caption"]);
        mini_text.append(&mini_subtitle);
        let mini_info = gtk::Box::builder().spacing(10).hexpand(true).build();
        let mini_cover = loading_cover(28);
        let mini_art_overlay = gtk::Overlay::builder().child(&art::framed(&mini_art, 44, 44)).build();
        mini_art_overlay.add_overlay(&mini_cover);
        mini_info.append(&mini_art_overlay);
        mini_info.append(&mini_text);
        let mini_top = gtk::Box::builder().spacing(4).homogeneous(true).build();
        mini_top.append(&mini_info);
        let mini_transport = gtk::Box::builder().spacing(4).halign(gtk::Align::Center).build();
        let mini_end = gtk::Box::builder().spacing(4).halign(gtk::Align::End).build();
        let mini_extra = Extra::new();
        mini_transport.append(&mini_extra.back);
        mini_transport.append(&mini_ui.play);
        mini_transport.append(&mini_extra.forward);
        mini_transport.append(&mini_ui.next);
        mini_transport.append(&mini_extra.stop);
        let sleep = SleepTimer::new();
        mini_end.append(sleep.mini());
        mini_end.append(&mini_extra.heart);
        mini_end.append(&mini_ui.volume);
        mini_top.append(&mini_transport);
        mini_top.append(&mini_end);
        let mini_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_start(10)
            .margin_end(10)
            .margin_top(4)
            .margin_bottom(2)
            .build();
        mini_box.append(&mini_top);
        mini_box.append(&mini_progress_row);
        let mini_outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        mini_outer.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        mini_outer.append(&mini_box);
        let mini = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .child(&mini_outer)
            .reveal_child(false)
            .build();

        let (full_volume, full_scale, full_mute) = volume_menu();
        let (full_progress_row, full_progress) = progress_row(false);
        let full_art = art::picture(280, 280);
        let full_ui = NowPlaying {
            title: gtk::Label::builder()
                .wrap(true)
                .justify(gtk::Justification::Center)
                .hexpand(true)
                .css_classes(["title-4"])
                .build(),
            play: icon_button("media-playback-start-symbolic", "Play"),
            next: icon_button("media-skip-forward-symbolic", "Next"),
            volume: full_volume,
            progress: full_progress,
        };
        full_ui.play.remove_css_class("flat");
        full_ui.play.add_css_class("suggested-action");
        full_ui.play.add_css_class("large-play");

        let media_stack = gtk::Stack::builder().vhomogeneous(false).hhomogeneous(false).build();
        full_art.set_size_request(-1, -1);
        let art_overlay = gtk::Overlay::builder().child(&sizer(720, 720)).build();
        art_overlay.add_overlay(&full_art);
        let art_cover = loading_cover(48);
        art_overlay.add_overlay(&art_cover);
        let art_frame = gtk::AspectFrame::builder()
            .ratio(1.0)
            .obey_child(false)
            .hexpand(true)
            .width_request(ART_MIN)
            .height_request(ART_MIN)
            .child(&art_overlay)
            .build();
        media_stack.add_named(&art_frame, Some("art"));
        let caption = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .margin_bottom(14)
            .margin_start(24)
            .margin_end(24)
            .visible(false)
            .css_classes(["caption-box"])
            .build();
        CAPTION.with(|c| *c.borrow_mut() = Some(caption.downgrade()));
        // The stream's paintable can report a tiny size.
        let video_overlay = gtk::Overlay::builder().child(&sizer(1920, 1080)).build();
        video_overlay.add_overlay(&video);
        let video_cover = loading_cover(48);
        video_overlay.add_overlay(&video_cover);
        video_overlay.add_overlay(&caption);
        let video_frame = gtk::AspectFrame::builder()
            .ratio(16.0 / 9.0)
            .obey_child(false)
            .hexpand(true)
            .width_request(VIDEO_MIN_WIDTH)
            .height_request(VIDEO_MIN_WIDTH * 9 / 16)
            .child(&video_overlay)
            .build();
        media_stack.add_named(&video_frame, Some("video"));

        let prev_button = icon_button("media-skip-backward-symbolic", "Previous");
        let transport = gtk::Box::builder().spacing(18).halign(gtk::Align::Center).build();
        let full_extra = Extra::new();
        transport.append(&prev_button);
        transport.append(&full_extra.back);
        transport.append(&full_ui.play);
        transport.append(&full_extra.forward);
        transport.append(&full_ui.next);

        let loop_button = gtk::ToggleButton::builder()
            .icon_name("media-playlist-repeat-symbolic")
            .tooltip_text("Loop")
            .active(true)
            .css_classes(["flat", "circular"])
            .build();
        let captions_button = gtk::ToggleButton::builder()
            .icon_name("media-view-subtitles-symbolic")
            .tooltip_text("Captions")
            .css_classes(["flat", "circular"])
            .visible(false)
            .build();
        let share_button = icon_button("send-to-symbolic", "Copy Share Link");
        let extras = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).build();
        extras.append(&full_extra.stop);
        extras.append(&loop_button);
        extras.append(&captions_button);
        let fullscreen_button = icon_button("view-fullscreen-symbolic", "Fullscreen");
        fullscreen_button.set_visible(false);
        extras.append(&fullscreen_button);
        let bottom_row = gtk::CenterBox::new();
        bottom_row.set_start_widget(Some(sleep.full()));
        bottom_row.set_center_widget(Some(&extras));
        bottom_row.set_end_widget(Some(&full_ui.volume));

        let (fs_volume, fs_scale, fs_mute) = volume_menu();
        let (fs_progress_row, fs_progress) = progress_row(false);
        let fs_ui = NowPlaying {
            title: gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["heading"]).build(),
            play: icon_button("media-playback-start-symbolic", "Play"),
            next: icon_button("media-skip-forward-symbolic", "Next"),
            volume: fs_volume,
            progress: fs_progress,
        };
        let fs_prev = icon_button("media-skip-backward-symbolic", "Previous");
        let fs_captions = gtk::ToggleButton::builder()
            .icon_name("media-view-subtitles-symbolic")
            .tooltip_text("Captions")
            .css_classes(["flat", "circular"])
            .build();
        captions_button.bind_property("active", &fs_captions, "active").bidirectional().sync_create().build();
        let fs_exit = icon_button("view-restore-symbolic", "Leave Fullscreen");
        let fs_buttons = gtk::CenterBox::new();
        let fs_transport = gtk::Box::builder().spacing(12).halign(gtk::Align::Center).build();
        let fs_extra = Extra::new();
        fs_transport.append(&fs_prev);
        fs_transport.append(&fs_extra.back);
        fs_transport.append(&fs_ui.play);
        fs_transport.append(&fs_extra.forward);
        fs_transport.append(&fs_ui.next);
        fs_transport.append(&fs_extra.stop);
        let fs_end = gtk::Box::builder().spacing(6).halign(gtk::Align::Center).build();
        fs_end.append(&fs_extra.heart);
        fs_end.append(&fs_captions);
        fs_end.append(sleep.fullscreen());
        fs_end.append(&fs_ui.volume);
        fs_end.append(&fs_exit);
        fs_buttons.set_start_widget(Some(&fs_ui.title));
        fs_buttons.set_center_widget(Some(&fs_transport));
        fs_buttons.set_end_widget(Some(&fs_end));
        let fs_panel = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(18)
            .margin_end(18)
            .margin_bottom(18)
            .css_classes(["osd", "toolbar", "fullscreen-controls"])
            .build();
        fs_panel.append(&fs_progress_row);
        fs_panel.append(&fs_buttons);
        let fs_controls = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::Crossfade)
            .valign(gtk::Align::End)
            .child(&fs_panel)
            .reveal_child(true)
            .build();
        let fs_slot = gtk::Box::builder().hexpand(true).vexpand(true).build();
        let fullscreen_view = gtk::Overlay::builder().child(&fs_slot).css_classes(["fullscreen-video"]).build();
        fullscreen_view.add_overlay(&fs_controls);
        let fs_banner = crate::message::banner();
        fs_banner.set_valign(gtk::Align::Start);
        fullscreen_view.add_overlay(&fs_banner);
        {
            let prev = prev_button.clone();
            fs_prev.connect_clicked(move |_| prev.emit_clicked());
            let exit = fullscreen_button.clone();
            fs_exit.connect_clicked(move |_| exit.emit_clicked());
        }

        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .valign(gtk::Align::Center)
            .build();
        column.append(&media_stack);
        let title_row = gtk::Box::builder().spacing(6).build();
        full_extra.heart.set_valign(gtk::Align::Center);
        share_button.set_valign(gtk::Align::Center);
        title_row.append(&full_extra.heart);
        title_row.append(&full_ui.title);
        title_row.append(&share_button);
        column.append(&title_row);
        let byline = gtk::Box::builder().spacing(2).halign(gtk::Align::Center).build();
        let program_link = byline_button("");
        let byline_dot = gtk::Label::builder().label("·").css_classes(["dim-label"]).build();
        let artist_link = byline_button("");
        let artist_plain = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim-label"]).build();
        for w in [program_link.upcast_ref::<gtk::Widget>(), byline_dot.upcast_ref(), artist_link.upcast_ref(), artist_plain.upcast_ref()] {
            byline.append(w);
        }
        column.append(&byline);
        column.append(&full_progress_row);
        column.append(&transport);
        column.append(&bottom_row);
        let clamp = adw::Clamp::builder().maximum_size(720).child(&column).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();

        let collapse = icon_button("go-down-symbolic", "Hide Player");
        let header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Now Playing", "")).build();
        header.pack_start(&collapse);
        let page = adw::ToolbarView::new();
        page.add_top_bar(&header);
        page.add_top_bar(&crate::message::banner());
        page.set_content(Some(&scroller));

        let player = Rc::new_cyclic(|me: &std::rc::Weak<Self>| Self {
            self_ref: me.clone(),
            mini,
            page,
            remote: {
                let (on_event, on_error, on_outdated) = (me.clone(), me.clone(), me.clone());
                Remote::new(
                    move |event| {
                        if let Some(p) = on_event.upgrade() {
                            p.on_event(Source::Remote, &event);
                        }
                    },
                    move |text| {
                        if let Some(p) = on_error.upgrade() {
                            p.on_event(Source::Remote, &Event::Unavailable(text.to_string()));
                            (p.hooks.message)(text);
                        }
                    },
                    move || {
                        if let Some(p) = on_outdated.upgrade() {
                            (p.hooks.outdated)();
                        }
                    },
                )
            },
            local: OnceCell::new(),
            active: Cell::new(Source::Remote),
            awaiting_remote: Cell::new(false),
            client: RefCell::default(),
            caught_up: Cell::new(false),
            video,
            video_paintable: OnceCell::new(),
            media_stack,
            mini_ui,
            full_ui,
            fs_ui,
            mini_top,
            mini_extra,
            full_extra,
            fs_extra,
            fs_buttons,
            mini_art,
            full_art,
            fullscreen_view,
            fs_slot,
            fs_controls,
            fs_hide: RefCell::new(None),
            fullscreen: Cell::new(false),
            video_frame: video_frame.clone(),
            video_overlay: video_overlay.clone(),
            corner: Corner::new(),
            sleep,
            video_place: Cell::new(VideoPlace::Player),
            fullscreen_button: fullscreen_button.clone(),
            mini_subtitle,
            byline,
            program_link,
            byline_dot,
            artist_link,
            artist_plain,
            prev_button,
            loop_button,
            share_button,
            captions_button,
            loading_covers: [mini_cover, art_cover, video_cover],
            volume_scales: vec![mini_scale, full_scale, fs_scale],
            mute_buttons: vec![mini_mute, full_mute, fs_mute],
            full_open: Cell::new(false),
            view: RefCell::default(),
            updating: Cell::new(false),
            listeners: RefCell::new(Vec::new()),
            hooks,
        });
        player.wire(&mini_outer, &collapse);
        player
    }

    fn wire(self: &Rc<Self>, mini_bar: &gtk::Box, collapse: &gtk::Button) {
        let weak = Rc::downgrade(self);
        let with = move |f: fn(&Rc<Player>)| {
            let weak = weak.clone();
            move || {
                if let Some(p) = weak.upgrade() {
                    f(&p);
                }
            }
        };

        let open = with(|p| (p.hooks.show_full)());
        let click = gtk::GestureClick::new();
        click.connect_released(move |gesture, _, x, y| {
            // A disabled button lets clicks through to the bar.
            let hit = gesture.widget().and_then(|bar| bar.pick(x, y, gtk::PickFlags::INSENSITIVE));
            if hit.is_some_and(|w| !on_control(&w)) {
                open();
            }
        });
        for (button, which) in [(&self.program_link, "program"), (&self.artist_link, "narrator")] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.open_link(which);
                }
            });
        }
        mini_bar.add_controller(click);
        mini_bar.set_cursor_from_name(Some("pointer"));
        let extra = &self.mini_extra;
        for control in [&extra.back, &self.mini_ui.play, &extra.forward, &self.mini_ui.next, &extra.stop, &extra.heart] {
            control.set_cursor_from_name(Some("default"));
        }
        self.mini_ui.volume.set_cursor_from_name(Some("default"));
        self.sleep.mini().set_cursor_from_name(Some("default"));
        let weak = self.self_ref.clone();
        self.sleep.connect_chosen(move |sleep| {
            if let Some(p) = weak.upgrade() {
                p.send(Command::SetSleep(sleep));
            }
        });
        self.mini_ui.progress.scale.set_cursor_from_name(Some("default"));

        let hide = with(|p| (p.hooks.hide_full)());
        collapse.connect_clicked(move |_| hide());

        let toggle_fullscreen = with(|p| p.toggle_fullscreen());
        self.fullscreen_button.connect_clicked(move |_| toggle_fullscreen());
        {
            let motion = gtk::EventControllerMotion::new();
            let weak = Rc::downgrade(self);
            let last = Cell::new((f64::NAN, f64::NAN));
            motion.connect_motion(move |_, x, y| {
                let (lx, ly) = last.replace((x, y));
                // Motion can be reported without movement, as when the controls appear.
                if (x - lx).abs() < 2.0 && (y - ly).abs() < 2.0 {
                    return;
                }
                if let Some(p) = weak.upgrade() {
                    p.show_fs_controls();
                }
            });
            self.fullscreen_view.add_controller(motion);
            click::connect(
                &self.fs_slot,
                click::Actions {
                    click: Box::new(with(|p| {
                        p.toggle();
                        p.show_fs_controls();
                    })),
                    tap: Some(Box::new(with(|p| p.show_fs_controls()))),
                    double: Box::new(with(|p| p.set_fullscreen(false))),
                },
            );
            click::connect(
                &self.video_frame,
                click::Actions {
                    click: Box::new(with(|p| p.toggle())),
                    tap: None,
                    double: Box::new(with(|p| p.set_fullscreen(true))),
                },
            );
        }

        for ui in [&self.mini_ui, &self.full_ui, &self.fs_ui] {
            let toggle = with(|p| p.toggle());
            ui.play.connect_clicked(move |_| toggle());
            let next = with(|p| p.next());
            ui.next.connect_clicked(move |_| next());
            let weak = Rc::downgrade(self);
            ui.progress.scale.connect_value_changed(move |scale| {
                let Some(p) = weak.upgrade() else { return };
                if !p.updating.get() {
                    p.seek(scale.value());
                }
            });
        }
        for extra in [&self.mini_extra, &self.full_extra, &self.fs_extra] {
            let back = with(|p| p.skip(-SKIP));
            extra.back.connect_clicked(move |_| back());
            let forward = with(|p| p.skip(SKIP));
            extra.forward.connect_clicked(move |_| forward());
            let stop = with(|p| p.stop());
            extra.stop.connect_clicked(move |_| stop());
        }
        let toggle = with(|p| p.toggle());
        self.corner.play.connect_clicked(move |_| toggle());
        let stop = with(|p| p.stop());
        self.corner.close.connect_clicked(move |_| stop());
        let restore = with(|p| (p.hooks.show_full)());
        self.corner.restore.connect_clicked(move |_| restore());
        let prev = with(|p| p.previous());
        self.prev_button.connect_clicked(move |_| prev());
        let share = with(|p| p.share());
        self.share_button.connect_clicked(move |_| share());

        for scale in &self.volume_scales {
            let weak = Rc::downgrade(self);
            scale.connect_value_changed(move |scale| {
                let Some(p) = weak.upgrade() else { return };
                if !p.updating.get() {
                    p.set_volume(scale.value());
                }
            });
        }
        for mute in &self.mute_buttons {
            let weak = Rc::downgrade(self);
            mute.connect_toggled(move |b| {
                let Some(p) = weak.upgrade() else { return };
                if !p.updating.get() {
                    p.set_muted(b.is_active());
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.loop_button.connect_toggled(move |b| {
                if let Some(p) = weak.upgrade() {
                    if !p.updating.get() {
                        p.send(Command::SetLoop(b.is_active()));
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.captions_button.connect_toggled(move |b| {
                if weak.upgrade().is_some() {
                    set_captions_on(b.is_active());
                }
            });
        }

    }

    pub fn has_video(&self) -> bool {
        self.view.borrow().track.as_ref().is_some_and(|t| t.guide().is_video)
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.get()
    }

    pub fn toggle_fullscreen(&self) {
        self.set_fullscreen(!self.fullscreen.get());
    }

    pub fn set_fullscreen(&self, on: bool) {
        if on == self.fullscreen.get() || (on && !self.has_video()) {
            return;
        }
        self.fullscreen.set(on);
        if on {
            self.arrange();
            (self.hooks.set_fullscreen)(true);
            self.show_fs_controls();
        } else {
            if let Some(id) = self.fs_hide.borrow_mut().take() {
                id.remove();
            }
            self.fullscreen_view.set_cursor(None);
            (self.hooks.set_fullscreen)(false);
            self.arrange();
        }
    }

    fn show_fs_controls(&self) {
        if !self.fullscreen.get() {
            return;
        }
        self.fs_controls.set_reveal_child(true);
        self.fullscreen_view.set_cursor(None);
        if let Some(id) = self.fs_hide.borrow_mut().take() {
            id.remove();
        }
        let weak = self.self_ref.clone();
        let id = glib::timeout_add_local_once(FS_CONTROLS_TIMEOUT, move || {
            let Some(p) = weak.upgrade() else { return };
            p.fs_hide.borrow_mut().take();
            let menu_open = p.sleep.fullscreen().is_active() || p.fs_ui.volume.is_active();
            if p.fullscreen.get() && p.is_playing() && !menu_open {
                p.fs_controls.set_reveal_child(false);
                p.fullscreen_view.set_cursor_from_name(Some("none"));
            } else {
                p.show_fs_controls();
            }
        });
        *self.fs_hide.borrow_mut() = Some(id);
    }

    pub fn add_narrow_setters(&self, breakpoint: &adw::Breakpoint) {
        let extra = &self.mini_extra;
        for button in [&extra.back, &extra.forward, &extra.stop, &extra.heart] {
            breakpoint.add_setter(button, "visible", Some(&false.to_value()));
        }
        breakpoint.add_setter(&self.mini_top, "homogeneous", Some(&false.to_value()));
        breakpoint.add_setter(&self.fs_buttons, "orientation", Some(&gtk::Orientation::Vertical.to_value()));
        self.corner.add_narrow_setters(breakpoint);
    }

    fn set_heart(&self, guide_id: Option<&str>) {
        for extra in [&self.mini_extra, &self.full_extra, &self.fs_extra] {
            favorites::set_target(&extra.heart, guide_id.map(|id| favorites::Target::Guide(id.to_string())));
        }
    }

    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    fn notify(&self) {
        for f in self.listeners.borrow().iter() {
            f();
        }
    }

    pub fn current(&self) -> Option<Rc<Program>> {
        self.view.borrow().track.as_ref().map(|t| t.program.clone())
    }

    pub fn allows_scene_sound(&self) -> bool {
        let view = self.view.borrow();
        match &view.track {
            Some(track) => view.state.playing && !track.guide().is_video && track.program.mixes_with_scene,
            None => true,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.view.borrow().state.playing
    }

    pub fn set_full_open(&self, open: bool) {
        self.full_open.set(open);
        self.arrange();
    }

    fn arrange(&self) {
        let browsing = !self.full_open.get() && !self.fullscreen.get();
        let video = self.has_video() && !self.is_pending();
        self.mini.set_reveal_child(browsing && !video && self.is_loaded());
        let place = if self.fullscreen.get() {
            VideoPlace::Fullscreen
        } else if browsing && video {
            VideoPlace::Corner
        } else {
            VideoPlace::Player
        };
        let old = self.video_place.replace(place);
        if old == place {
            return;
        }
        match old {
            VideoPlace::Player => self.video_frame.set_child(None::<&gtk::Widget>),
            VideoPlace::Fullscreen => self.fs_slot.remove(&self.video_overlay),
            VideoPlace::Corner => self.corner.set_video(None),
        }
        match place {
            VideoPlace::Player => self.video_frame.set_child(Some(&self.video_overlay)),
            VideoPlace::Fullscreen => self.fs_slot.append(&self.video_overlay),
            VideoPlace::Corner => self.corner.set_video(Some(&self.video_overlay)),
        }
    }

    fn set_volume(&self, volume: f64) {
        self.send_to_both(Command::SetVolume(volume));
        let muted = self.view.borrow().muted;
        self.show_volume(volume, muted);
    }

    fn set_muted(&self, muted: bool) {
        self.send_to_both(Command::SetMuted(muted));
        let volume = self.view.borrow().volume;
        self.show_volume(volume, muted);
    }

    fn show_volume(&self, volume: f64, muted: bool) {
        {
            let mut view = self.view.borrow_mut();
            (view.volume, view.muted) = (volume, muted);
        }
        self.updating.set(true);
        for scale in &self.volume_scales {
            scale.set_value(volume);
        }
        for button in &self.mute_buttons {
            button.set_active(muted);
        }
        self.updating.set(false);
        let icon = volume_icon(volume, muted);
        for ui in [&self.mini_ui, &self.full_ui, &self.fs_ui] {
            ui.volume.set_icon_name(icon);
        }
    }

    fn send(&self, command: Command) {
        match self.active.get() {
            Source::Remote => self.remote.send(command),
            Source::Local => self.local().run(command),
        }
    }

    fn send_to_both(&self, command: Command) {
        if let Some(local) = self.local.get() {
            local.run(command.clone());
        }
        self.remote.send(command);
    }

    fn local(&self) -> &Rc<Engine> {
        self.local.get_or_init(|| {
            let (sink, paintable) = video_sink(&self.video);
            if let Some(paintable) = paintable {
                let _ = self.video_paintable.set(paintable);
            }
            let engine = Engine::new(Some(engine::Video { sink, captions: caption_sink() }));
            engine.set_client(self.client.borrow().clone());
            {
                let view = self.view.borrow();
                engine.set_volume(view.volume);
                engine.run(Command::SetMuted(view.muted));
                engine.run(Command::SetScene(view.scene_id.clone()));
            }
            let weak = self.self_ref.clone();
            engine.connect(move |event| {
                if let Some(p) = weak.upgrade() {
                    p.on_event(Source::Local, event);
                }
            });
            let with = |f: fn(&Player)| -> Box<dyn Fn()> {
                let weak = self.self_ref.clone();
                Box::new(move || {
                    if let Some(p) = weak.upgrade() {
                        f(&p);
                    }
                })
            };
            mpris::start(
                "still.video",
                &engine,
                mpris::Hooks {
                    raise: with(|p| (p.hooks.raise)()),
                    stop: with(|p| p.stop()),
                    quit: with(|p| (p.hooks.quit)()),
                },
            );
            engine
        })
    }

    fn activate(&self, source: Source) {
        if self.active.replace(source) == source {
            return;
        }
        match source {
            Source::Local => {
                self.awaiting_remote.set(false);
                self.remote.send(Command::Stop);
            }
            Source::Remote => self.local().stop(),
        }
        if let Some(sleep) = self.sleep.get() {
            self.send(Command::SetSleep(Some(sleep)));
        }
    }

    pub fn set_scene(&self, id: Option<String>) {
        if self.view.borrow().scene_id != id {
            self.view.borrow_mut().scene_id = id.clone();
            self.send_to_both(Command::SetScene(id));
        }
    }

    pub fn set_client(&self, client: Option<Client>) {
        if let Some(local) = self.local.get() {
            local.set_client(client.clone());
        }
        *self.client.borrow_mut() = client.clone();
        self.remote.set_client(client);
    }

    pub async fn quit(&self) {
        self.remote.quit().await;
    }

    fn on_event(&self, source: Source, event: &Event) {
        if source == Source::Remote && matches!(event, Event::Track(Some(_))) && self.awaiting_remote.take() {
            self.activate(Source::Remote);
        }
        let shared = matches!(event, Event::Volume { .. } | Event::Unavailable(_) | Event::Quit);
        if source != self.active.get() && !shared {
            return;
        }
        match event {
            Event::Track(track) => {
                show_caption(None, None);
                let had_track = self.view.borrow().track.is_some();
                {
                    let mut view = self.view.borrow_mut();
                    view.track = track.clone();
                    view.seek_serial = 0;
                    let arrived = track.as_ref().map(|t| t.guide().id.as_str());
                    if view.pending.as_ref().is_some_and(|p| arrived == Some(p.guide_id.as_str())) {
                        view.pending = None;
                    }
                }
                if self.is_pending() {
                    return;
                }
                match track {
                    Some(track) => {
                        self.show_current();
                        if track.guide().is_video || !self.caught_up.get() {
                            (self.hooks.show_full)();
                        }
                    }
                    None if had_track => self.show_empty(),
                    None => {}
                }
                self.caught_up.set(true);
            }
            Event::State(state) => {
                let old = std::mem::replace(&mut self.view.borrow_mut().state, state.clone());
                self.updating.set(true);
                self.loop_button.set_active(state.loop_on);
                self.updating.set(false);
                self.update_buttons();
                self.notify();
                if old.error != state.error && !self.is_pending() {
                    match &state.error {
                        Some(text) => {
                            let weak = self.self_ref.clone();
                            let retry = move || {
                                if let Some(p) = weak.upgrade() {
                                    (p.hooks.message)("");
                                    p.send(Command::SetPlaying(true));
                                }
                            };
                            (self.hooks.message_with_retry)(text, Rc::new(retry));
                        }
                        None => (self.hooks.message)(""),
                    }
                }
            }
            Event::Progress(progress) => {
                if progress.serial < self.view.borrow().seek_serial {
                    return;
                }
                self.view.borrow_mut().progress = progress.clone();
                if !self.is_pending() {
                    self.show_progress();
                }
            }
            Event::Volume { volume, muted } => {
                self.show_volume(*volume, *muted);
                match (source, self.local.get()) {
                    (Source::Local, _) => {
                        self.remote.send(Command::SetVolume(*volume));
                        self.remote.send(Command::SetMuted(*muted));
                    }
                    (Source::Remote, Some(local)) => {
                        local.run(Command::SetVolume(*volume));
                        local.run(Command::SetMuted(*muted));
                    }
                    _ => {}
                }
            }
            Event::Unavailable(text) => self.fail_pending(text),
            Event::Sleep(sleep) => self.sleep.set(*sleep),
            Event::Quit => (self.hooks.quit)(),
        }
    }

    pub fn begin_pending(&self, item: &Item, guide_id: &str, program_id: Option<&str>, task: glib::JoinHandle<()>, retry: Rc<dyn Fn()>) {
        let art = item.image.as_ref();
        let subtitle = item.narrator.as_deref().or(item.subtitle.as_deref()).unwrap_or_default();
        self.remote.send(Command::CancelOpen);
        self.send(Command::SetPlaying(false));
        self.set_fullscreen(false);
        self.view.borrow_mut().pending = Some(PendingItem {
            task: Some(task),
            guide_id: guide_id.to_string(),
            program_id: program_id.map(str::to_string),
            retry,
        });
        for ui in [&self.mini_ui, &self.full_ui, &self.fs_ui] {
            ui.title.set_label(&item.title);
        }
        self.mini_subtitle.set_label(subtitle);
        self.mini_subtitle.set_visible(!subtitle.is_empty());
        self.byline.set_visible(false);
        art::load(&self.mini_art, art.map(|a| a.url(ArtSize::Thumb)));
        art::load(&self.full_art, art.map(|a| a.url(ArtSize::Player)));
        self.media_stack.set_visible_child_name("art");
        self.captions_button.set_visible(false);
        self.fullscreen_button.set_visible(false);
        self.loop_button.set_visible(false);
        self.sleep.set_in_list(false);
        self.share_button.set_sensitive(false);
        self.set_heart(None);
        self.set_progress(&Progress { duration: item.duration.unwrap_or(0.0), ..Default::default() });
        self.arrange();
        self.update_buttons();
        self.notify();
    }

    /// Without this, the pending task could abort itself.
    fn keep_pending_task(&self) {
        if let Some(pending) = &mut self.view.borrow_mut().pending {
            pending.task = None;
        }
    }

    pub fn open(&self, program: Rc<Program>, pack_id: Option<String>) {
        self.keep_pending_task();
        if program.guides.first().is_some_and(|g| !g.is_video) {
            self.awaiting_remote.set(true);
            self.remote.send(Command::Open { program, pack_id });
        } else {
            self.play(program, 0, false, pack_id);
        }
    }

    pub fn cancel_pending(&self) {
        self.keep_pending_task();
        self.view.borrow_mut().pending = None;
        if self.is_loaded() {
            self.show_current();
            self.show_progress();
        } else {
            (self.hooks.hide_full)();
            self.update_buttons();
        }
    }

    pub fn fail_pending(&self, text: &str) {
        let Some(retry) = self.view.borrow().pending.as_ref().map(|p| p.retry.clone()) else { return };
        self.cancel_pending();
        (self.hooks.message_with_retry)(text, retry);
    }

    pub fn is_pending(&self) -> bool {
        self.view.borrow().pending.is_some()
    }

    pub fn play(&self, program: Rc<Program>, index: usize, through: bool, pack_id: Option<String>) {
        self.view.borrow_mut().pending = None;
        if program.guides.is_empty() {
            self.cancel_pending();
            (self.hooks.message)("There's nothing playable in this program.");
            return;
        }
        (self.hooks.message)("");
        let index = index.min(program.guides.len() - 1);
        let video = program.guides[index].is_video || (through && program.guides.iter().any(|g| g.is_video));
        let command = Command::Play { program, index, through, pack_id };
        if video {
            self.activate(Source::Local);
            self.local().run(command);
        } else {
            self.awaiting_remote.set(true);
            self.remote.send(command);
        }
    }

    fn show_current(&self) {
        let Some(track) = self.view.borrow().track.clone() else { return };
        let (program, guide) = (&track.program, track.guide());
        let title = guide.title.clone();
        let narrator = guide
            .narrator
            .clone()
            .or_else(|| program.narrator_id.clone().zip(program.narrator.clone()));
        let narrator_name = narrator.as_ref().map(|(_, n)| n.clone()).or_else(|| program.narrator.clone());
        let show_program = guide.title.trim() != program.title.trim();
        let plain: Vec<&str> =
            [show_program.then_some(program.title.as_str()), narrator_name.as_deref()].into_iter().flatten().collect();
        let plain = plain.join(" · ");
        self.mini_ui.title.set_label(&title);
        self.mini_subtitle.set_label(&plain);
        self.mini_subtitle.set_visible(!plain.is_empty());
        self.full_ui.title.set_label(&title);
        self.fs_ui.title.set_label(&title);
        set_byline(&self.program_link, &program.title);
        self.program_link.set_visible(show_program);
        if let Some(name) = &narrator_name {
            set_byline(&self.artist_link, name);
            self.artist_plain.set_label(name);
        }
        self.artist_link.set_visible(narrator.is_some());
        self.artist_plain.set_visible(narrator.is_none() && narrator_name.is_some());
        self.byline_dot.set_visible(show_program && narrator_name.is_some());
        self.byline.set_visible(!plain.is_empty());
        art::load(&self.mini_art, program.art.as_ref().map(|a| a.url(ArtSize::Thumb)));
        art::load(&self.full_art, program.art.as_ref().map(|a| a.url(ArtSize::Player)));
        if guide.is_video {
            // The sink draws into no other paintable.
            if let Some(p) = self.video_paintable.get() {
                self.video.set_paintable(Some(p));
            }
        } else if self.video_paintable.get().is_none() {
            self.video.set_paintable(None::<&gdk::Paintable>);
        }
        self.media_stack.set_visible_child_name(if guide.is_video { "video" } else { "art" });
        self.captions_button.set_visible(guide.is_video);
        self.fullscreen_button.set_visible(guide.is_video);
        if !guide.is_video {
            self.set_fullscreen(false);
        }
        self.share_button.set_sensitive(guide.shareable);
        self.set_heart(Some(&guide.id));
        self.loop_button.set_visible(track.through);
        self.sleep.set_in_list(track.through);
        self.arrange();
        self.update_buttons();
        self.notify();
    }

    fn show_empty(&self) {
        self.set_fullscreen(false);
        (self.hooks.message)("");
        (self.hooks.hide_full)();
        self.set_heart(None);
        self.sleep.set(None);
        self.arrange();
        self.update_buttons();
        self.notify();
    }

    fn show_progress(&self) {
        let progress = self.view.borrow().progress.clone();
        self.set_progress(&progress);
    }

    fn set_progress(&self, progress: &Progress) {
        self.updating.set(true);
        for ui in [&self.mini_ui, &self.full_ui, &self.fs_ui] {
            let row = &ui.progress;
            if progress.duration > 0.0 {
                row.scale.set_range(0.0, progress.duration);
            }
            row.scale.set_value(progress.position);
            row.position.set_label(&format_time(progress.position));
            row.duration.set_label(&format_time(progress.duration));
            row.scale.set_show_fill_level(progress.downloaded.is_some());
            row.scale.set_fill_level(progress.downloaded.unwrap_or(0.0));
        }
        self.updating.set(false);
    }

    fn update_buttons(&self) {
        let playing = self.is_playing();
        let (icon, tip) = if playing {
            ("media-playback-pause-symbolic", "Pause")
        } else {
            ("media-playback-start-symbolic", "Play")
        };
        let pending = self.is_pending();
        let can_next = !pending && self.view.borrow().state.can_go_next;
        self.prev_button.set_sensitive(!pending);
        self.corner.play.set_icon_name(icon);
        self.corner.play.set_tooltip_text(Some(tip));
        for ui in [&self.mini_ui, &self.full_ui, &self.fs_ui] {
            ui.play.set_icon_name(icon);
            ui.play.set_tooltip_text(Some(tip));
            ui.next.set_sensitive(can_next);
            ui.play.set_sensitive(!pending);
            ui.progress.scale.set_sensitive(!pending);
        }
        for extra in [&self.mini_extra, &self.full_extra, &self.fs_extra] {
            extra.back.set_sensitive(!pending);
            extra.forward.set_sensitive(!pending);
        }
        self.mini_ui.next.set_visible(can_next);
        self.update_loading_covers();
        now_playing::set(self.now());
    }

    fn now(&self) -> Now {
        let view = self.view.borrow();
        if let Some(pending) = &view.pending {
            return Now {
                guide_id: Some(pending.guide_id.clone()),
                program_id: pending.program_id.clone(),
                waiting: true,
                ..Default::default()
            };
        }
        let Some(track) = &view.track else { return Now::default() };
        Now {
            guide_id: Some(track.guide().id.clone()),
            program_id: Some(track.program.id.clone()),
            through: track.through,
            playing: view.state.playing,
            waiting: view.state.waiting,
        }
    }

    pub fn toggle_if_loaded(&self, guide_id: &str) -> bool {
        if self.now().guide_id.as_deref() != Some(guide_id) {
            return false;
        }
        self.toggle();
        if self.is_playing() && self.has_video() {
            (self.hooks.show_full)();
        }
        true
    }

    pub fn toggle_if_through(&self, program_id: &str) -> bool {
        let now = self.now();
        let loaded = now.through && now.program_id.as_deref() == Some(program_id);
        if loaded {
            self.toggle();
        }
        loaded
    }

    fn is_waiting(&self) -> bool {
        let view = self.view.borrow();
        view.pending.is_some() || (view.state.playing && view.state.waiting)
    }

    fn update_loading_covers(&self) {
        let waiting = self.is_waiting();
        if waiting == self.loading_covers[0].reveals_child() {
            return;
        }
        let weak = self.self_ref.clone();
        let delay = Duration::from_millis(if waiting { 200 } else { 400 });
        glib::timeout_add_local_once(delay, move || {
            let Some(p) = weak.upgrade() else { return };
            if p.is_waiting() == waiting {
                for cover in &p.loading_covers {
                    cover.set_reveal_child(waiting);
                }
            }
        });
    }

    pub fn toggle(&self) {
        if !self.is_pending() {
            self.send(Command::Toggle);
        }
    }

    fn next(&self) {
        self.send(Command::Next);
    }

    fn previous(&self) {
        self.send(Command::Previous);
    }

    fn skip(&self, by: f64) {
        show_caption(None, None);
        self.send(Command::Skip(by));
    }

    fn seek(&self, secs: f64) {
        show_caption(None, None);
        let serial = {
            let mut view = self.view.borrow_mut();
            view.seek_serial = view.seek_serial.max(view.progress.serial) + 1;
            view.progress.position = secs;
            view.seek_serial
        };
        self.show_progress();
        self.send(Command::Seek { secs, serial });
    }

    fn open_link(&self, which: &str) {
        let Some(track) = self.view.borrow().track.clone() else { return };
        let program = &track.program;
        match which {
            "program" => (self.hooks.open_program)(&program.id, &program.title, track.pack_id.clone()),
            "narrator" => {
                let narrator = track
                    .guide()
                    .narrator
                    .clone()
                    .or_else(|| program.narrator_id.clone().zip(program.narrator.clone()));
                if let Some((id, name)) = narrator {
                    (self.hooks.open_narrator)(&id, &name);
                }
            }
            _ => {}
        }
    }

    fn share(self: &Rc<Self>) {
        let Some(guide_id) = self.view.borrow().track.as_ref().map(|t| t.guide().id.clone()) else { return };
        let Some(client) = (self.hooks.client)() else { return };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime().spawn(async move { client.share_link(&guide_id).await }).await;
            let Some(p) = weak.upgrade() else { return };
            match result {
                Ok(Ok(url)) => {
                    if let Some(display) = gdk::Display::default() {
                        display.clipboard().set_text(&url);
                    }
                    (p.hooks.message)("Share link copied to the clipboard.");
                }
                Ok(Err(e)) => (p.hooks.message)(&format!("Couldn't get a share link: {e}")),
                Err(e) => (p.hooks.message)(&format!("Couldn't get a share link: {e}")),
            }
        });
    }

    pub fn is_reporting(&self) -> bool {
        self.local.get().is_some_and(|l| l.is_reporting())
    }

    pub fn is_outdated(&self) -> bool {
        self.remote.is_outdated()
    }

    /// Includes an item being fetched.
    pub fn is_loaded(&self) -> bool {
        self.view.borrow().track.is_some() || self.is_pending()
    }

    pub fn stop(&self) {
        self.view.borrow_mut().pending = None;
        self.awaiting_remote.set(false);
        self.remote.send(Command::Stop);
        if let Some(local) = self.local.get() {
            local.stop();
        }
        self.view.borrow_mut().track = None;
        self.view.borrow_mut().state = State::default();
        self.show_empty();
    }
}
