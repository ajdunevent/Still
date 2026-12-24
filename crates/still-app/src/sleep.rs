use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;
use still_core::protocol::Sleep;

const TIMES: [(f64, &str); 5] = [
    (900.0, "15 minutes"),
    (1800.0, "30 minutes"),
    (2700.0, "45 minutes"),
    (3600.0, "1 hour"),
    (7200.0, "2 hours"),
];

#[derive(Clone, Copy)]
enum Running {
    /// On `glib::monotonic_time`'s clock.
    Until(i64),
    TrackEnd,
    ListEnd,
}

/// The time left, briefly and in words.
fn describe(running: Running) -> (String, String) {
    let micros = match running {
        Running::Until(time) => time - glib::monotonic_time(),
        Running::TrackEnd => return ("End".into(), "end of track".into()),
        Running::ListEnd => return ("End".into(), "end of list".into()),
    };
    time_left(micros.max(0) as f64 / 1e6)
}

fn time_left(secs: f64) -> (String, String) {
    let secs = secs.ceil() as u64;
    if secs < 60 {
        return (format!("{secs}s"), format!("{secs} seconds left"));
    }
    let minutes = secs.div_ceil(60);
    let short = match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m:02}m"),
    };
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    (short, format!("{minutes} {unit} left"))
}

struct Menu {
    button: gtk::MenuButton,
    time: gtk::Label,
    list_end: gtk::Button,
    choices: Vec<(gtk::Button, Option<Sleep>)>,
}

impl Menu {
    fn new() -> Self {
        let choice = |label: &str| gtk::Button::builder().label(label).css_classes(["flat"]).build();
        let list_end = choice("End of List");
        let mut choices = vec![(choice("End of Track"), Some(Sleep::TrackEnd)), (list_end.clone(), Some(Sleep::ListEnd))];
        choices.extend(TIMES.iter().map(|(secs, label)| (choice(label), Some(Sleep::In(*secs)))));
        choices.push((choice("Off"), None));

        let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).build();
        let popover = gtk::Popover::builder().child(&column).build();
        for (button, sleep) in &choices {
            if sleep.is_none() {
                column.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            column.append(button);
            let popover = popover.clone();
            button.connect_clicked(move |_| popover.popdown());
        }
        let time = gtk::Label::builder().css_classes(["numeric"]).visible(false).build();
        let content = gtk::Box::builder().spacing(6).halign(gtk::Align::Center).build();
        content.append(&gtk::Image::from_icon_name("sleep-timer-symbolic"));
        content.append(&time);
        let button = gtk::MenuButton::builder()
            .child(&content)
            .popover(&popover)
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        Self { button, time, list_end, choices }
    }
}

/// The buttons in the mini player, the full player, and fullscreen. The mini player's shows while
/// the timer runs.
pub struct SleepTimer {
    menus: [Menu; 3],
    running: Cell<Option<Running>>,
    ticking: Cell<bool>,
}

impl SleepTimer {
    pub fn new() -> Rc<Self> {
        let timer = Rc::new(Self {
            menus: [Menu::new(), Menu::new(), Menu::new()],
            running: Cell::new(None),
            ticking: Cell::new(false),
        });
        timer.set(None);
        timer
    }

    pub fn mini(&self) -> &gtk::MenuButton {
        &self.menus[0].button
    }

    pub fn full(&self) -> &gtk::MenuButton {
        &self.menus[1].button
    }

    pub fn fullscreen(&self) -> &gtk::MenuButton {
        &self.menus[2].button
    }

    pub fn connect_chosen(&self, f: impl Fn(Option<Sleep>) + 'static) {
        let f = Rc::new(f);
        for (button, sleep) in self.menus.iter().flat_map(|m| &m.choices) {
            let (f, sleep) = (f.clone(), *sleep);
            button.connect_clicked(move |_| f(sleep));
        }
    }

    pub fn set_in_list(&self, in_list: bool) {
        for menu in &self.menus {
            menu.list_end.set_visible(in_list);
        }
    }

    pub fn get(&self) -> Option<Sleep> {
        self.running.get().map(|running| match running {
            Running::Until(time) => Sleep::In((time - glib::monotonic_time()).max(0) as f64 / 1e6),
            Running::TrackEnd => Sleep::TrackEnd,
            Running::ListEnd => Sleep::ListEnd,
        })
    }

    pub fn set(self: &Rc<Self>, sleep: Option<Sleep>) {
        self.running.set(sleep.map(|sleep| match sleep {
            Sleep::In(secs) => Running::Until(glib::monotonic_time() + (secs * 1e6) as i64),
            Sleep::TrackEnd => Running::TrackEnd,
            Sleep::ListEnd => Running::ListEnd,
        }));
        self.show();
        if matches!(self.running.get(), Some(Running::Until(_))) && !self.ticking.replace(true) {
            let weak = Rc::downgrade(self);
            glib::timeout_add_local(Duration::from_secs(1), move || {
                let Some(timer) = weak.upgrade() else { return glib::ControlFlow::Break };
                if !matches!(timer.running.get(), Some(Running::Until(_))) {
                    timer.ticking.set(false);
                    return glib::ControlFlow::Break;
                }
                timer.show();
                glib::ControlFlow::Continue
            });
        }
    }

    fn show(&self) {
        let text = self.running.get().map(describe);
        let tooltip = text.as_ref().map_or("Sleep Timer".to_string(), |(_, long)| format!("Sleep Timer: {long}"));
        for menu in &self.menus {
            menu.button.set_tooltip_text(Some(&tooltip));
        }
        self.mini().set_visible(text.is_some());
        for menu in &self.menus[1..] {
            menu.time.set_visible(text.is_some());
            menu.time.set_label(text.as_ref().map_or("", |(short, _)| short));
            if text.is_some() {
                menu.button.remove_css_class("circular");
            } else {
                menu.button.add_css_class("circular");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_time_left_up() {
        assert_eq!(time_left(7200.0).0, "2h 00m");
        assert_eq!(time_left(3601.0).0, "1h 01m");
        assert_eq!(time_left(900.0), ("15m".into(), "15 minutes left".into()));
        assert_eq!(time_left(60.0), ("1m".into(), "1 minute left".into()));
        assert_eq!(time_left(12.3), ("13s".into(), "13 seconds left".into()));
    }
}
