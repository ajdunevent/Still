use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, glib};

use crate::{pages, settings};

const MIN_WIDTH: f64 = 200.0;
const MAX_WIDTH: f64 = 260.0;
const WIDTH_FRACTION: f64 = 0.25;
const ICONS_WIDTH: i32 = 67;
const SLIDE_MS: u32 = 200;
const HOVER_DELAY: Duration = Duration::from_millis(200);
const LEAVE_DELAY: Duration = Duration::from_millis(300);

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Clip {
        pub child: OnceCell<gtk::Widget>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Clip {
        const NAME: &'static str = "StillClip";
        type Type = super::Clip;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Clip {
        fn dispose(&self) {
            if let Some(child) = self.child.get() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Clip {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = self.child.get() else { return (0, 0, -1, -1) };
            let (min, natural, _, _) = child.measure(orientation, -1);
            match orientation {
                gtk::Orientation::Horizontal => (0, natural, -1, -1),
                _ => (min, natural, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            if let Some(child) = self.child.get() {
                let (min, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                child.allocate(width.max(min), height, -1, None);
            }
        }
    }

    #[derive(Default)]
    pub struct Body {
        pub parts: OnceCell<super::BodyParts>,
        pub open: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Body {
        const NAME: &'static str = "StillSidebarBody";
        type Type = super::Body;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Body {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Body {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let Some(parts) = self.parts.get() else { return (0, 0, -1, -1) };
            let short = parts.short(self.open.get());
            let (scroller, _, _, _) = parts.scroller.measure(orientation, -1);
            let (last, _, _, _) = short.measure(orientation, -1);
            match orientation {
                gtk::Orientation::Horizontal => {
                    let min = scroller.max(last).max(parts.rows.measure(orientation, -1).0);
                    (min, min, -1, -1)
                }
                _ => {
                    let (sections, rows) = (natural_height(&parts.sections), natural_height(&parts.rows));
                    (scroller + last, sections + rows, -1, -1)
                }
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let Some(parts) = self.parts.get() else { return };
            let rows = natural_height(&parts.rows);
            let gap = rows / parts.rows.observe_children().n_items().max(1) as i32;
            let last = if natural_height(&parts.sections) + gap + rows <= height {
                parts.rows.upcast_ref::<gtk::Widget>()
            } else {
                parts.short(self.open.get())
            };
            for part in [parts.rows.upcast_ref::<gtk::Widget>(), parts.tools.upcast_ref(), parts.more.upcast_ref()] {
                part.set_child_visible(part == last);
            }
            let last_height = natural_height(last);
            parts.scroller.allocate(width, (height - last_height).max(0), -1, None);
            let below = gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(0.0, (height - last_height) as f32));
            last.allocate(width, last_height, -1, Some(below));
        }
    }

    fn natural_height(widget: &impl IsA<gtk::Widget>) -> i32 {
        widget.measure(gtk::Orientation::Vertical, -1).1
    }
}

pub struct BodyParts {
    scroller: gtk::ScrolledWindow,
    sections: gtk::ListBox,
    rows: gtk::ListBox,
    tools: gtk::Box,
    more: gtk::Button,
}

impl BodyParts {
    fn short(&self, open: bool) -> &gtk::Widget {
        if open { self.tools.upcast_ref() } else { self.more.upcast_ref() }
    }
}

glib::wrapper! {
    pub struct Body(ObjectSubclass<imp::Body>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Body {
    fn new(parts: BodyParts) -> Self {
        let body: Self = glib::Object::new();
        parts.scroller.set_parent(&body);
        parts.rows.set_parent(&body);
        parts.tools.set_parent(&body);
        parts.more.set_parent(&body);
        let _ = body.imp().parts.set(parts);
        body
    }

    fn set_open(&self, open: bool) {
        if self.imp().open.replace(open) != open {
            self.queue_resize();
        }
    }
}

glib::wrapper! {
    pub struct Clip(ObjectSubclass<imp::Clip>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Clip {
    fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let clip: Self = glib::Object::builder().property("overflow", gtk::Overflow::Hidden).build();
        child.set_parent(&clip);
        let _ = clip.imp().child.set(child.clone().upcast());
        clip
    }
}

/// Tag, icon, name, and action.
const ITEMS: [(&str, &str, &str, &str); 4] = [
    (pages::PROFILE, "avatar-default-symbolic", "Profile", "win.profile"),
    (pages::PREFERENCES, "emblem-system-symbolic", "Preferences", "win.preferences"),
    (pages::ABOUT, "help-about-symbolic", "About Still", "win.about"),
    ("quit", "application-exit-symbolic", "Quit", "win.quit"),
];

pub struct Sidebar {
    pub list: gtk::ListBox,
    rows: gtk::ListBox,
    tools: Vec<gtk::Button>,
    more: gtk::Button,
    header: adw::HeaderBar,
    toggle: gtk::Button,
    pin: gtk::ToggleButton,
    view: adw::ToolbarView,
    body: Body,
    drawer: adw::Bin,
    clip: Clip,
    page: adw::NavigationPage,
    space: gtk::Box,
    overlay: gtk::Overlay,
    split_view: adw::NavigationSplitView,
    names: RefCell<Vec<gtk::Label>>,
    fading: RefCell<Vec<gtk::Widget>>,
    current: Cell<usize>,
    own: Cell<Option<usize>>,
    peeking: Cell<bool>,
    inside: Cell<bool>,
    /// Closed by hand. Hovering won't reopen it until the pointer leaves.
    dismissed: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    /// Both from 0 to 1.
    openness: Cell<f64>,
    room: Cell<f64>,
    icons_width: Cell<i32>,
    animation: OnceCell<adw::TimedAnimation>,
    from: Cell<(f64, f64)>,
    to: Cell<(f64, f64)>,
}

fn new_row(icon: &str) -> (gtk::ListBoxRow, gtk::Label, Clip) {
    let name = gtk::Label::builder()
        .xalign(0.0)
        .margin_start(14)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["section-name"])
        .build();
    let clip = Clip::new(&name);
    clip.set_hexpand(true);
    let row = gtk::Box::builder().margin_top(9).margin_bottom(9).margin_start(6).build();
    row.append(&gtk::Image::builder().icon_name(icon).pixel_size(24).build());
    row.append(&clip);
    (gtk::ListBoxRow::builder().child(&row).build(), name, clip)
}

fn tool(icon: &str, name: &str) -> gtk::Button {
    gtk::Button::builder()
        .child(&gtk::Image::builder().icon_name(icon).pixel_size(20).build())
        .tooltip_text(name)
        .css_classes(["flat"])
        .build()
}

fn from_touch(controller: &impl IsA<gtk::EventController>) -> bool {
    controller.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen)
}

impl Sidebar {
    pub fn new(split_view: &adw::NavigationSplitView, overlay: &gtk::Overlay) -> Rc<Self> {
        let list = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .css_classes(["undershoot-bottom"])
            .child(&list)
            .build();

        let toggle = gtk::Button::builder().margin_start(8).build();
        let pin = gtk::ToggleButton::builder()
            .icon_name("view-pin-symbolic")
            .tooltip_text("Keep Sidebar Open")
            .active(settings::get().sidebar_pinned)
            .margin_end(8)
            .build();
        let title = Clip::new(&adw::WindowTitle::new("Still", ""));
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&toggle);
        header.pack_end(&pin);
        let mut fading: Vec<gtk::Widget> = vec![title.upcast(), pin.clone().upcast()];

        let rows = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let row_of_tools =
            gtk::Box::builder().spacing(6).margin_top(6).margin_bottom(6).margin_start(12).margin_end(8).build();
        let mut tools = Vec::new();
        for (i, (_, icon, name, action)) in ITEMS.into_iter().enumerate() {
            let (row, label, clip) = new_row(icon);
            label.set_label(name);
            rows.append(&row);
            fading.push(clip.upcast());
            let button = tool(icon, name);
            button.set_action_name(Some(action));
            if i == ITEMS.len() - 1 {
                button.set_hexpand(true);
                button.set_halign(gtk::Align::End);
            }
            row_of_tools.append(&button);
            tools.push(button);
        }
        rows.connect_row_activated(|rows, row| {
            if let Some((_, _, _, action)) = ITEMS.get(row.index() as usize) {
                let _ = rows.activate_action(action, None);
            }
        });
        let more = tool("emblem-system-symbolic", "Show More");
        more.set_halign(gtk::Align::Start);
        more.set_margin_top(6);
        more.set_margin_bottom(6);
        more.set_margin_start(12);

        let body = Body::new(BodyParts {
            scroller: scroller.clone(),
            sections: list.clone(),
            rows: rows.clone(),
            tools: row_of_tools,
            more: more.clone(),
        });
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        let banner = crate::message::banner();
        split_view.bind_property("collapsed", &banner, "visible").sync_create().build();
        view.add_top_bar(&banner);
        view.set_content(Some(&body));

        let drawer = adw::Bin::new();
        let clip = Clip::new(&drawer);
        clip.add_css_class("sidebar-drawer");
        overlay.add_overlay(&clip);
        let page = adw::NavigationPage::builder().title("Still").build();
        split_view.set_sidebar(Some(&page));
        split_view.set_sidebar_width_fraction(WIDTH_FRACTION);

        let sidebar = Rc::new(Self {
            list,
            rows,
            tools,
            more,
            header,
            toggle,
            pin,
            view,
            body,
            drawer,
            clip,
            page,
            space: gtk::Box::new(gtk::Orientation::Vertical, 0),
            overlay: overlay.clone(),
            split_view: split_view.clone(),
            names: RefCell::default(),
            fading: RefCell::new(fading),
            current: Cell::new(0),
            own: Cell::new(None),
            peeking: Cell::new(false),
            inside: Cell::new(false),
            dismissed: Cell::new(false),
            timer: RefCell::new(None),
            openness: Cell::new(1.0),
            room: Cell::new(1.0),
            icons_width: Cell::new(ICONS_WIDTH),
            animation: OnceCell::new(),
            from: Cell::new((1.0, 1.0)),
            to: Cell::new((1.0, 1.0)),
        });
        sidebar.connect(&scroller);
        sidebar.update(false);
        sidebar
    }

    fn connect(self: &Rc<Self>, scroller: &gtk::ScrolledWindow) {
        let weak = Rc::downgrade(self);
        let target = adw::CallbackAnimationTarget::new(move |t| {
            if let Some(s) = weak.upgrade() {
                let ((o1, r1), (o2, r2)) = (s.from.get(), s.to.get());
                s.show(o1 + (o2 - o1) * t, r1 + (r2 - r1) * t);
            }
        });
        let _ = self.animation.set(adw::TimedAnimation::new(&self.split_view, 0.0, 1.0, SLIDE_MS, target));

        let weak = Rc::downgrade(self);
        self.split_view.connect_collapsed_notify(move |_| {
            if let Some(s) = weak.upgrade() {
                s.peeking.set(false);
                s.update(false);
                s.mark_current();
                let weak = Rc::downgrade(&s);
                glib::timeout_add_local_once(Duration::ZERO, move || {
                    if let Some(s) = weak.upgrade() {
                        s.mark_current();
                    }
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.overlay.connect_get_child_position(move |overlay, child| {
            let s = weak.upgrade()?;
            if child != s.clip.upcast_ref::<gtk::Widget>() {
                return None;
            }
            let width = if s.openness.get() == s.room.get() {
                s.space.width()
            } else {
                let closed = s.icons_width.get() as f64;
                (closed + (s.open_width(overlay.width()) - closed) * s.openness.get()).round() as i32
            };
            Some(gdk::Rectangle::new(0, 0, width, overlay.height()))
        });
        // The icons' width isn't known until the style is.
        let weak = Rc::downgrade(self);
        self.clip.connect_map(move |_| {
            if let Some(s) = weak.upgrade() {
                s.measure_icons();
                s.show(s.openness.get(), s.room.get());
            }
        });
        let weak = Rc::downgrade(self);
        self.clip.connect_unmap(move |_| {
            if let Some(s) = weak.upgrade() {
                s.cancel_timer();
                s.inside.set(false);
                s.dismissed.set(false);
                s.peeking.set(false);
                if !s.split_view.is_collapsed() {
                    s.update(false);
                }
            }
        });

        let weak = Rc::downgrade(self);
        self.toggle.connect_clicked(move |_| {
            let Some(s) = weak.upgrade() else { return };
            if s.is_open() {
                s.dismissed.set(s.inside.get());
                s.peek(false);
                s.pin.set_active(false);
            } else {
                s.peek(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.pin.connect_toggled(move |pin| {
            settings::update(|settings| settings.sidebar_pinned = pin.is_active());
            let Some(s) = weak.upgrade() else { return };
            if !pin.is_active() && s.inside.get() && !s.dismissed.get() {
                s.peeking.set(true);
            }
            s.update(true);
        });
        let weak = Rc::downgrade(self);
        self.more.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.peek(true);
            }
        });

        for widget in [scroller.upcast_ref::<gtk::Widget>(), self.rows.upcast_ref()] {
            let motion = gtk::EventControllerMotion::new();
            let weak = Rc::downgrade(self);
            motion.connect_enter(move |motion, _, _| {
                if let Some(s) = weak.upgrade().filter(|s| !from_touch(motion) && !s.dismissed.get()) {
                    s.peek_soon(true);
                }
            });
            let weak = Rc::downgrade(self);
            motion.connect_leave(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.cancel_timer();
                }
            });
            widget.add_controller(motion);
        }
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_enter(move |motion, _, _| {
            if let Some(s) = weak.upgrade().filter(|_| !from_touch(motion)) {
                s.inside.set(true);
                s.cancel_timer();
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(s) = weak.upgrade().filter(|s| s.inside.get()) {
                s.inside.set(false);
                s.dismissed.set(false);
                s.peek_soon(false);
            }
        });
        self.clip.add_controller(motion);

        let tap = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(self);
        tap.connect_pressed(move |tap, _, _, _| {
            let Some(s) = weak.upgrade().filter(|s| s.peeking.get()) else { return };
            if from_touch(tap) {
                tap.set_state(gtk::EventSequenceState::Claimed);
            }
            s.peek(false);
        });
        self.split_view.add_controller(tap);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| match weak.upgrade().filter(|s| s.peeking.get()) {
            Some(s) if key == gdk::Key::Escape => {
                s.dismissed.set(s.inside.get());
                s.peek(false);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        self.clip.add_controller(keys);
    }

    pub fn add_row(&self, icon: &str) {
        let (row, name, clip) = new_row(icon);
        clip.set_opacity(self.openness.get());
        self.list.append(&row);
        self.names.borrow_mut().push(name);
        self.fading.borrow_mut().push(clip.upcast());
    }

    pub fn set_row(&self, index: usize, name: &str, visible: bool) {
        if let Some(label) = self.names.borrow().get(index) {
            label.set_label(name);
        }
        if let Some(row) = self.list.row_at_index(index as i32) {
            row.set_visible(visible);
        }
    }

    pub fn current(&self) -> usize {
        self.current.get()
    }

    pub fn set_current(&self, row: usize) {
        self.current.set(row);
    }

    pub fn show_current(&self, own_page: Option<&str>) {
        self.own.set(own_page.and_then(|page| ITEMS.iter().position(|(tag, ..)| *tag == page)));
        self.mark_current();
    }

    fn mark_current(&self) {
        let own = self.own.get();
        let mark = |button: &gtk::Button, on: bool| {
            if on {
                button.set_state_flags(gtk::StateFlags::CHECKED, false);
            } else {
                button.unset_state_flags(gtk::StateFlags::CHECKED);
            }
        };
        for (i, button) in self.tools.iter().enumerate() {
            mark(button, own == Some(i));
        }
        mark(&self.more, own.is_some());
        self.rows.select_row(own.and_then(|i| self.rows.row_at_index(i as i32)).as_ref());
        let row = if own.is_none() { self.list.row_at_index(self.current.get() as i32) } else { None };
        self.list.select_row(row.as_ref());
    }

    pub fn chosen(self: &Rc<Self>) {
        if self.peeking.get() && !self.inside.get() {
            self.peek(false);
        }
    }

    fn is_open(&self) -> bool {
        self.peeking.get() || self.pin.is_active()
    }

    fn cancel_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    fn peek(&self, peek: bool) {
        self.cancel_timer();
        if self.peeking.replace(peek) != peek {
            self.update(true);
        }
    }

    fn peek_soon(self: &Rc<Self>, peek: bool) {
        self.cancel_timer();
        if self.peeking.get() == peek {
            return;
        }
        let weak = Rc::downgrade(self);
        let delay = if peek { HOVER_DELAY } else { LEAVE_DELAY };
        let timer = glib::timeout_add_local_once(delay, move || {
            if let Some(s) = weak.upgrade() {
                s.timer.take();
                s.peek(peek);
            }
        });
        self.timer.replace(Some(timer));
    }

    fn sp(&self, px: f64) -> f64 {
        adw::LengthUnit::Sp.from_px(px, Some(&self.split_view.settings()))
    }

    fn open_width(&self, window: i32) -> f64 {
        let width = self.sp(window as f64 * WIDTH_FRACTION).clamp(MIN_WIDTH, MAX_WIDTH);
        adw::LengthUnit::Sp.to_px(width, Some(&self.split_view.settings()))
    }

    /// The pin shows when open. Counting it shifts the page.
    fn measure_icons(&self) {
        let pin = self.pin.is_visible();
        self.pin.set_visible(false);
        self.icons_width.set(ICONS_WIDTH.max(self.header.measure(gtk::Orientation::Horizontal, -1).0));
        self.pin.set_visible(pin);
    }

    fn update(&self, animate: bool) {
        let Some(animation) = self.animation.get() else { return };
        animation.pause();
        let page = self.split_view.is_collapsed();
        self.header.set_show_end_title_buttons(page);
        self.toggle.set_visible(!page);
        let target = if page { (1.0, 1.0) } else { (self.is_open() as u8 as f64, self.pin.is_active() as u8 as f64) };
        if page == self.drawer.child().is_some() {
            // A list selects the row that focus lands on.
            if let Some(root) = self.split_view.root() {
                root.set_focus(gtk::Widget::NONE);
            }
        }
        if page && self.drawer.child().is_some() {
            self.drawer.set_child(gtk::Widget::NONE);
            self.page.set_child(Some(&self.view));
        } else if !page && self.drawer.child().is_none() {
            self.page.set_child(Some(&self.space));
            self.drawer.set_child(Some(&self.view));
        }
        self.clip.set_visible(!page);
        let open = target.0 == 1.0;
        self.toggle.set_icon_name(if open { "menu-collapse-symbolic" } else { "open-menu-symbolic" });
        self.toggle.set_tooltip_text(Some(if open { "Close Sidebar" } else { "Open Sidebar" }));
        if animate && !page {
            self.from.set((self.openness.get(), self.room.get()));
            self.to.set(target);
            animation.reset();
            animation.play();
        } else {
            self.show(target.0, target.1);
        }
    }

    fn show(&self, openness: f64, room: f64) {
        self.openness.set(openness);
        self.room.set(room);
        for widget in self.fading.borrow().iter() {
            widget.set_opacity(openness);
        }
        self.pin.set_visible(openness > 0.0 && !self.split_view.is_collapsed());
        self.body.set_open(openness > 0.0);
        if openness > room {
            self.clip.add_css_class("floating");
        } else {
            self.clip.remove_css_class("floating");
        }
        let (min, max) = if room >= 1.0 {
            (MIN_WIDTH, MAX_WIDTH)
        } else {
            let closed = self.icons_width.get() as f64;
            let width = self.sp(closed + (self.open_width(self.split_view.width()) - closed) * room);
            (width, width)
        };
        self.split_view.set_min_sidebar_width(min);
        self.split_view.set_max_sidebar_width(max);
        self.overlay.queue_allocate();
    }
}
