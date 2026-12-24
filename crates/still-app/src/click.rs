use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib};

pub struct Actions {
    pub click: Box<dyn Fn()>,
    /// `None` treats a tap like a click.
    pub tap: Option<Box<dyn Fn()>>,
    pub double: Box<dyn Fn()>,
}

pub fn connect(widget: &impl IsA<gtk::Widget>, actions: Actions) {
    let gesture = gtk::GestureClick::new();
    let waiting: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let pressed_at = Rc::new(Cell::new(Instant::now()));
    {
        let (waiting, pressed_at) = (waiting.clone(), pressed_at.clone());
        gesture.connect_pressed(move |_, n, _, _| {
            pressed_at.set(Instant::now());
            if n > 1 {
                if let Some(id) = waiting.take() {
                    id.remove();
                }
            }
        });
    }
    let actions = Rc::new(actions);
    gesture.connect_released(move |gesture, n, _, _| match n {
        1 => {
            let touch = gesture.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
            if let Some(tap) = actions.tap.as_ref().filter(|_| touch) {
                tap();
                return;
            }
            let limit = gtk::Settings::default().map_or(400, |s| s.gtk_double_click_time());
            let left = Duration::from_millis(limit.max(0) as u64).saturating_sub(pressed_at.get().elapsed());
            let (actions, slot) = (actions.clone(), waiting.clone());
            let id = glib::timeout_add_local_once(left, move || {
                slot.take();
                (actions.click)();
            });
            if let Some(old) = waiting.replace(Some(id)) {
                old.remove();
            }
        }
        2 => (actions.double)(),
        _ => {}
    });
    widget.add_controller(gesture);
}
