use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use crate::click;

const WIDTH: i32 = 320;
const NARROW_WIDTH: i32 = 200;
const CONTROLS_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Corner {
    pub widget: gtk::Overlay,
    pub play: gtk::Button,
    pub restore: gtk::Button,
    pub close: gtk::Button,
    slot: adw::Clamp,
    controls: gtk::Revealer,
    hide: RefCell<Option<glib::SourceId>>,
    hovered: Cell<bool>,
}

fn button(icon: &str, tooltip: &str, halign: gtk::Align, valign: gtk::Align) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .halign(halign)
        .valign(valign)
        .css_classes(["osd", "circular"])
        .build()
}

impl Corner {
    pub fn new() -> Rc<Self> {
        let slot = adw::Clamp::builder().maximum_size(WIDTH).tightening_threshold(WIDTH).build();
        let restore = button("go-up-symbolic", "Show Player", gtk::Align::Start, gtk::Align::Start);
        let close = button("window-close-symbolic", "Stop", gtk::Align::End, gtk::Align::Start);
        let play = button("media-playback-pause-symbolic", "Pause", gtk::Align::Start, gtk::Align::End);
        let buttons = gtk::Overlay::builder()
            .child(&gtk::Box::builder().hexpand(true).vexpand(true).build())
            .margin_start(8)
            .margin_end(8)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        for b in [&restore, &close, &play] {
            buttons.add_overlay(b);
        }
        let controls = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::Crossfade)
            .child(&buttons)
            .build();
        let widget = gtk::Overlay::builder()
            .child(&slot)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(18)
            .margin_bottom(18)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["corner-video"])
            .visible(false)
            .build();
        widget.add_overlay(&controls);
        let corner = Rc::new(Self {
            widget,
            play,
            restore,
            close,
            slot,
            controls,
            hide: RefCell::new(None),
            hovered: Cell::new(false),
        });
        corner.wire();
        corner
    }

    fn wire(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_enter(move |_, _, _| {
            if let Some(c) = weak.upgrade() {
                c.hovered.set(true);
                c.controls.set_reveal_child(true);
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(c) = weak.upgrade() {
                c.hovered.set(false);
                c.hide_controls();
            }
        });
        self.widget.add_controller(motion);

        let (play, restore, weak) = (self.play.downgrade(), self.restore.downgrade(), Rc::downgrade(self));
        let press = |button: glib::WeakRef<gtk::Button>| {
            move || {
                if let Some(button) = button.upgrade() {
                    button.emit_clicked();
                }
            }
        };
        click::connect(
            &self.widget,
            click::Actions {
                click: Box::new(press(play)),
                tap: Some(Box::new(move || {
                    let Some(c) = weak.upgrade() else { return };
                    if c.controls.reveals_child() {
                        c.hide_controls();
                    } else {
                        c.show_controls_briefly();
                    }
                })),
                double: Box::new(press(restore)),
            },
        );
    }

    fn cancel_hide(&self) {
        if let Some(id) = self.hide.borrow_mut().take() {
            id.remove();
        }
    }

    fn hide_controls(&self) {
        self.cancel_hide();
        self.controls.set_reveal_child(false);
    }

    fn show_controls_briefly(self: &Rc<Self>) {
        self.cancel_hide();
        self.controls.set_reveal_child(true);
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(CONTROLS_TIMEOUT, move || {
            let Some(c) = weak.upgrade() else { return };
            c.hide.borrow_mut().take();
            if !c.hovered.get() {
                c.controls.set_reveal_child(false);
            }
        });
        *self.hide.borrow_mut() = Some(id);
    }

    pub fn set_video(&self, video: Option<&gtk::Overlay>) {
        self.slot.set_child(video);
        self.widget.set_visible(video.is_some());
        if video.is_none() {
            self.hovered.set(false);
            self.hide_controls();
        }
    }

    pub fn add_narrow_setters(&self, breakpoint: &adw::Breakpoint) {
        breakpoint.add_setter(&self.slot, "maximum-size", Some(&NARROW_WIDTH.to_value()));
        breakpoint.add_setter(&self.slot, "tightening-threshold", Some(&NARROW_WIDTH.to_value()));
        breakpoint.add_setter(&self.widget, "margin-end", Some(&12.to_value()));
        breakpoint.add_setter(&self.widget, "margin-bottom", Some(&12.to_value()));
    }
}
