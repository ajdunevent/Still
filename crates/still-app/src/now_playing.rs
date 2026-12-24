use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

const BAR_COUNT: usize = 4;
/// Radians per second.
const BAR_SPEEDS: [f64; BAR_COUNT] = [5.1, 7.3, 4.2, 6.2];
const BAR_OFFSETS: [f64; BAR_COUNT] = [0.0, 1.7, 3.1, 4.6];
/// A fraction of the height.
const MIN_LEVEL: f64 = 0.2;
const BAR_WIDTH: f64 = 3.0;
const BAR_GAP: f64 = 2.5;
const BAR_HEIGHT: f64 = 16.0;
/// Must match the `art-badge` class.
const BADGE_WIDTH: i32 = 30;
const BADGE_HEIGHT: i32 = 26;
const FRAME: i64 = 33_000;
const MAX_STEP: f64 = 0.1;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub guide_id: Option<String>,
    pub program_id: Option<String>,
    pub through: bool,
    pub playing: bool,
    pub waiting: bool,
}

#[derive(Clone, Debug)]
pub enum Mark {
    Guide(String),
    Program(String),
}

impl Mark {
    fn matches(&self, now: &Now) -> bool {
        match self {
            Mark::Guide(id) => now.guide_id.as_ref() == Some(id),
            Mark::Program(id) => now.program_id.as_ref() == Some(id),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Thumbnail,
    Badge,
    Number,
}

type Watcher = (glib::WeakRef<gtk::Widget>, Rc<dyn Fn(&Now)>);

thread_local! {
    static NOW: RefCell<Now> = RefCell::default();
    static WATCHERS: RefCell<Vec<Watcher>> = const { RefCell::new(Vec::new()) };
}

pub fn watch(widget: &impl IsA<gtk::Widget>, f: impl Fn(&Now) + 'static) {
    f(&NOW.with(|n| n.borrow().clone()));
    WATCHERS.with(|w| {
        let mut watchers = w.borrow_mut();
        watchers.retain(|(widget, _)| widget.upgrade().is_some());
        watchers.push((widget.as_ref().downgrade(), Rc::new(f)));
    });
}

pub fn set(now: Now) {
    if NOW.with(|n| *n.borrow() == now) {
        return;
    }
    NOW.with(|n| *n.borrow_mut() = now.clone());
    let watchers = WATCHERS.with(|w| w.borrow().clone());
    for (widget, f) in watchers {
        if widget.upgrade().is_some() {
            f(&now);
        }
    }
}

struct Bars {
    area: glib::WeakRef<gtk::DrawingArea>,
    moving: Cell<bool>,
    phase: Cell<f64>,
    last_frame: Cell<Option<i64>>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
}

impl Bars {
    fn update(self: &Rc<Self>) {
        let Some(area) = self.area.upgrade() else { return };
        let animate = gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        if !(self.moving.get() && animate && area.is_mapped()) {
            if let Some(id) = self.tick.borrow_mut().take() {
                id.remove();
            }
            self.last_frame.set(None);
            return;
        }
        if self.tick.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let id = area.add_tick_callback(move |area, clock| {
            let Some(bars) = weak.upgrade() else { return glib::ControlFlow::Break };
            let time = clock.frame_time();
            let step = time - bars.last_frame.get().unwrap_or(time);
            if bars.last_frame.get().is_some() && step < FRAME {
                return glib::ControlFlow::Continue;
            }
            bars.last_frame.set(Some(time));
            bars.phase.set(bars.phase.get() + (step as f64 / 1e6).min(MAX_STEP));
            if !scrolled_away(area) {
                area.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn draw(&self, area: &gtk::DrawingArea, cr: &gtk::cairo::Context, width: i32, height: i32) {
        let color = area.color();
        cr.set_source_rgba(color.red().into(), color.green().into(), color.blue().into(), color.alpha().into());
        let total = BAR_COUNT as f64 * BAR_WIDTH + (BAR_COUNT - 1) as f64 * BAR_GAP;
        let scale = (width as f64 / total).min(height as f64 / BAR_HEIGHT).min(1.0);
        cr.translate(width as f64 / 2.0, height as f64 / 2.0);
        cr.scale(scale, scale);
        let radius = BAR_WIDTH / 2.0;
        for i in 0..BAR_COUNT {
            let wave = 0.5 + 0.5 * (self.phase.get() * BAR_SPEEDS[i] + BAR_OFFSETS[i]).sin();
            let level = BAR_HEIGHT * (MIN_LEVEL + (1.0 - MIN_LEVEL) * wave);
            let x = i as f64 * (BAR_WIDTH + BAR_GAP) - total / 2.0 + radius;
            let bottom = BAR_HEIGHT / 2.0;
            cr.new_sub_path();
            cr.arc(x, bottom - level + radius, radius, std::f64::consts::PI, 0.0);
            cr.arc(x, bottom - radius, radius, 0.0, std::f64::consts::PI);
            cr.close_path();
        }
        let _ = cr.fill();
    }
}

fn scrolled_away(area: &gtk::DrawingArea) -> bool {
    let mut widget = area.clone().upcast::<gtk::Widget>();
    while let Some(scroller) = widget.ancestor(gtk::ScrolledWindow::static_type()) {
        let Some(b) = area.compute_bounds(&scroller) else { return false };
        let (width, height) = (scroller.width() as f32, scroller.height() as f32);
        if b.x() >= width || b.y() >= height || b.x() + b.width() <= 0.0 || b.y() + b.height() <= 0.0 {
            return true;
        }
        let Some(parent) = scroller.parent() else { break };
        widget = parent;
    }
    false
}

pub fn wrap(child: &impl IsA<gtk::Widget>, mark: Mark, style: Style) -> gtk::Overlay {
    let child = child.as_ref();
    let overlay = gtk::Overlay::builder().child(child).halign(child.halign()).valign(child.valign()).build();
    add(&overlay, mark, style, (style == Style::Number).then_some(child));
    overlay
}

pub fn add(overlay: &gtk::Overlay, mark: Mark, style: Style, replaces: Option<&gtk::Widget>) {
    let area = gtk::DrawingArea::builder().can_target(false).can_focus(false).visible(false).build();
    match style {
        Style::Thumbnail => area.add_css_class("playing-veil"),
        Style::Badge => {
            area.set_css_classes(&["osd", "art-badge"]);
            area.set_content_width(BADGE_WIDTH);
            area.set_content_height(BADGE_HEIGHT);
            area.set_halign(replaces.map_or(gtk::Align::Start, |r| r.halign()));
            area.set_valign(gtk::Align::End);
        }
        Style::Number => {}
    }
    let bars = Rc::new(Bars {
        area: area.downgrade(),
        moving: Cell::new(false),
        phase: Cell::new(0.0),
        last_frame: Cell::new(None),
        tick: RefCell::new(None),
    });
    {
        let bars = bars.clone();
        area.set_draw_func(move |area, cr, width, height| bars.draw(area, cr, width, height));
    }
    for signal in ["map", "unmap"] {
        let bars = Rc::downgrade(&bars);
        area.connect_local(signal, true, move |_| {
            if let Some(bars) = bars.upgrade() {
                bars.update();
            }
            None
        });
    }
    overlay.add_overlay(&area);
    let replaces = replaces.map(|r| r.downgrade());
    let weak = area.downgrade();
    watch(&area, move |now| {
        let Some(area) = weak.upgrade() else { return };
        let active = mark.matches(now);
        bars.moving.set(active && now.playing && !now.waiting);
        area.set_visible(active);
        // Opacity keeps the track number column's width.
        if let Some(replaced) = replaces.as_ref().and_then(|r| r.upgrade()) {
            replaced.set_opacity(if active { 0.0 } else { 1.0 });
        }
        bars.update();
    });
}
