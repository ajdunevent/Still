use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use still_core::retry;
use still_rest::{ApiError, ArtSize, Client, Guide, Display, Item, ItemKind, Pack, Program};

use crate::now_playing::{self, Mark, Style};
use crate::{art, favorites, App};

struct Section {
    feed: &'static str,
    icon: &'static str,
    /// Languages Calm shows this section in; `None` for all.
    only: Option<&'static [&'static str]>,
}

impl Section {
    fn offered_in(&self, language: &str) -> bool {
        self.only.is_none_or(|only| only.contains(&language))
    }
}

const SECTIONS: [Section; 8] = [
    Section { feed: "home-web", icon: "go-home-symbolic", only: None },
    Section { feed: "meditate", icon: "brain-symbolic", only: None },
    Section { feed: "sleep", icon: "weather-clear-night-symbolic", only: None },
    Section { feed: "music", icon: "audio-x-generic-symbolic", only: None },
    Section { feed: "collection-calm-for-work", icon: "box-symbolic", only: None },
    Section { feed: "wisdom", icon: "emoji-objects-symbolic", only: Some(&["en"]) },
    Section { feed: "kids", icon: "face-smile-big-symbolic", only: None },
    Section { feed: "movement", icon: "walking-symbolic", only: Some(&["en", "de", "fr"]) },
];

/// Calm's names for `SECTIONS`, in the same order.
fn section_titles(language: &str) -> [&'static str; SECTIONS.len()] {
    match language {
        "de" => ["Home", "Meditation", "Schlaf", "Musik", "Für die Arbeit", "Weisheit", "Calm für Kinder", "Bewegung"],
        "es" => ["Inicio", "Meditar", "Dormir", "Música", "Para el trabajo", "Sabiduría", "Niños Calm", "Movimiento"],
        "fr" => ["Accueil", "Méditer", "Dormir", "Musique", "Au travail", "Sagesse", "Petits Calm", "Mouvement"],
        "it" => ["Home", "Medita", "Dormire", "Musica", "Per il lavoro", "Saggezza", "Calm Kids", "Movimento"],
        "ja" => ["ホーム", "瞑想", "眠る", "音楽", "仕事向け", "知恵", "Calmキッズ", "ムーブメント"],
        "ko" => ["홈", "명상", "수면", "음악", "업무용", "Wisdom", "Calm 키즈", "운동"],
        "pl" => ["Pulpit", "Medytacja", "Sen", "Muzyka", "Do pracy", "Mądrość", "Calm dla dzieci", "Ruch"],
        "pt" => ["Início", "Meditações", "Dormir", "Música", "Para o trabalho", "Sabedoria", "Crianças Calm", "Movimento"],
        "zh" => ["首頁", "冥想", "睡眠", "音樂", "工作版", "智慧", "Calm Kids", "運動"],
        _ => ["Home", "Meditate", "Sleep", "Music", "For Work", "Wisdom", "Calm Kids", "Movement"],
    }
}

pub fn search_title(language: &str) -> &'static str {
    match language {
        "de" => "Suchen",
        "es" => "Búsqueda",
        "fr" => "Recherche",
        "it" => "Cerca",
        "ja" => "検索",
        "ko" => "검색",
        "pl" => "Wyszukiwanie",
        "pt" => "Pesquisa",
        "zh" => "搜尋",
        _ => "Search",
    }
}

pub const SEARCH_ROW: usize = 1;

fn section_row(section: usize) -> usize {
    if section < SEARCH_ROW { section } else { section + 1 }
}

fn row_section(row: usize) -> Option<usize> {
    match row.cmp(&SEARCH_ROW) {
        std::cmp::Ordering::Less => Some(row),
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(row - 1),
    }
}

const CAROUSEL_LIMIT: usize = 24;
const TILE: i32 = 150;
const BANNER_W: i32 = 280;
const BANNER_H: i32 = 158;

pub struct Shell {
    stack: gtk::Stack,
    status: adw::StatusPage,
    retry: gtk::Button,
    retry_handler: RefCell<Option<glib::SignalHandlerId>>,
    slow: gtk::Label,
    slow_timer: RefCell<Option<glib::SourceId>>,
    task: RefCell<Option<glib::JoinHandle<()>>>,
}

const SLOW: Duration = Duration::from_secs(8);

impl Drop for Shell {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(timer) = self.slow_timer.take() {
            timer.remove();
        }
    }
}

impl Shell {
    pub fn new(title: &str, header_end: Option<&gtk::Widget>) -> (adw::NavigationPage, Rc<Self>) {
        let spinner = gtk::Spinner::builder()
            .spinning(true)
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let retry = gtk::Button::builder()
            .label("Try Again")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let status = adw::StatusPage::builder()
            .icon_name("dialog-warning-symbolic")
            .title("Couldn't Load This")
            .child(&retry)
            .build();
        let stack = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).build();
        let slow = gtk::Label::builder().label("Still trying to reach Calm…").css_classes(["dim-label"]).opacity(0.0).build();
        let waiting = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(18).valign(gtk::Align::Center).build();
        waiting.append(&spinner);
        waiting.append(&slow);
        stack.add_named(&waiting, Some("loading"));
        stack.add_named(&status, Some("error"));
        let header = adw::HeaderBar::new();
        if let Some(w) = header_end {
            header.pack_end(w);
        }
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&crate::message::banner());
        toolbar.set_content(Some(&stack));
        let page = adw::NavigationPage::builder().title(title).child(&toolbar).build();
        let shell = Rc::new(Shell {
            stack,
            status,
            retry,
            retry_handler: RefCell::new(None),
            slow,
            slow_timer: RefCell::new(None),
            task: RefCell::new(None),
        });
        // SAFETY: read back only with this type.
        unsafe { page.set_data("still-shell", shell.clone()) };
        (page, shell)
    }

    pub fn loading(&self) {
        self.stack.set_visible_child_name("loading");
        self.stop_waiting();
        let slow = self.slow.downgrade();
        let timer = glib::timeout_add_local_full(SLOW, glib::Priority::DEFAULT, move || {
            if let Some(slow) = slow.upgrade() {
                slow.set_opacity(1.0);
            }
            glib::ControlFlow::Continue
        });
        *self.slow_timer.borrow_mut() = Some(timer);
    }

    fn stop_waiting(&self) {
        self.slow.set_opacity(0.0);
        if let Some(timer) = self.slow_timer.take() {
            timer.remove();
        }
    }

    fn load<T, F, Fut>(self: &Rc<Self>, request: F, done: impl FnOnce(&Rc<Self>, Result<T, ApiError>) + 'static)
    where
        T: Send + 'static,
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        self.loading();
        let weak = Rc::downgrade(self);
        let task = glib::spawn_future_local(async move {
            let result = retry::persist(request).await;
            let Some(shell) = weak.upgrade() else { return };
            // Without this, `done` could abort the task running it.
            shell.task.take();
            shell.stop_waiting();
            done(&shell, result);
        });
        if let Some(old) = self.task.replace(Some(task)) {
            old.abort();
        }
    }

    pub fn set(&self, content: &impl IsA<gtk::Widget>) {
        if let Some(old) = self.stack.child_by_name("content") {
            self.stack.remove(&old);
        }
        self.stack.add_named(content, Some("content"));
        self.stack.set_visible_child_name("content");
    }

    pub fn fail(&self, error: &ApiError, retry: impl Fn() + 'static) {
        self.status.set_description(Some(&glib::markup_escape_text(&describe(error))));
        self.stack.set_visible_child_name("error");
        if let Some(old) = self.retry_handler.borrow_mut().take() {
            self.retry.disconnect(old);
        }
        let id = self.retry.connect_clicked(move |_| retry());
        self.retry_handler.replace(Some(id));
    }
}

pub fn describe(error: &ApiError) -> String {
    match error {
        ApiError::Unreachable(_) => "Calm can't be reached. Check your connection.".into(),
        _ => error.to_string(),
    }
}

pub fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    child.as_ref().add_css_class("page-body");
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(child)
        .build()
}

pub fn byline_button(text: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .child(&gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).build())
        .css_classes(["flat", "byline"])
        .build();
    set_byline(&button, text);
    button
}

pub fn set_byline(button: &gtk::Button, text: &str) {
    if let Some(label) = button.child().and_downcast::<gtk::Label>() {
        label.set_label(text);
    }
}

fn feed_header(image: &still_rest::Art, title: &str) -> gtk::Widget {
    let head = gtk::Box::builder().spacing(18).build();
    let picture = art::picture(120, 120);
    picture.add_css_class("round");
    art::load(&picture, image.url(ArtSize::List));
    head.append(&art::framed(&picture, 120, 120));
    head.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .wrap(true)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .css_classes(["title-1"])
            .build(),
    );
    head.upcast()
}

async fn fetch_guide(client: Client, guide_id: &str) -> Result<Program, ApiError> {
    let id = guide_id.to_string();
    retry::persist(move || {
        let (client, id) = (client.clone(), id.clone());
        async move { client.guide(&id).await }
    })
    .await
}

fn dim(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["dim-label"]).build()
}

fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .margin_top(18)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build()
}

fn item_subtitle(item: &Item) -> Option<String> {
    item.subtitle.clone().or_else(|| item.narrator.clone()).or_else(|| item.content_type.clone())
}

fn typed_subtitle(item: &Item) -> Option<String> {
    let subtitle = item_subtitle(item);
    match (&subtitle, &item.content_type) {
        (Some(sub), Some(kind)) if sub != kind => Some(format!("{sub} · {kind}")),
        _ => subtitle,
    }
}

fn format_icon(item: &Item) -> Option<(&'static str, &'static str)> {
    match item.kind {
        ItemKind::Guide { .. } if item.is_video => Some(("camera-video-symbolic", "Video")),
        ItemKind::Guide { .. } => Some(("speaker-symbolic", "Audio")),
        ItemKind::Program { .. } => Some(("playlist-symbolic", "Program")),
        ItemKind::Feed { .. } | ItemKind::Pack { .. } | ItemKind::Narrator { .. } => Some(("go-next-symbolic", "Open")),
        ItemKind::Url { .. } => Some(("adw-external-link-symbolic", "Open in Browser")),
        ItemKind::Text { .. } | ItemKind::Other(_) => None,
    }
}

fn add_badges(overlay: &gtk::Overlay, item: &Item, round: bool) {
    let start = if round { gtk::Align::Center } else { gtk::Align::Start };
    let icon = format_icon(item).filter(|(icon, _)| !(round && *icon == "go-next-symbolic")).map(|(icon, name)| {
        gtk::Image::builder()
            .icon_name(icon)
            .tooltip_text(name)
            .halign(start)
            .valign(gtk::Align::End)
            .css_classes(["osd", "art-badge"])
            .build()
    });
    if let Some(icon) = &icon {
        overlay.add_overlay(icon);
    }
    if let Some(mark) = mark(item) {
        now_playing::add(overlay, mark, Style::Badge, icon.as_ref().map(|i| i.upcast_ref()));
    }
    if let Some(duration) = item.duration.filter(|d| *d > 0.0) {
        let label = gtk::Label::builder()
            .label(format_duration(duration))
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .css_classes(["osd", "art-badge", "caption", "numeric"])
            .build();
        overlay.add_overlay(&label);
    }
}

fn playable(item: &Item) -> bool {
    !matches!(item.kind, ItemKind::Text { .. } | ItemKind::Other(_))
}

fn mark(item: &Item) -> Option<Mark> {
    match &item.kind {
        ItemKind::Guide { guide_id, .. } => Some(Mark::Guide(guide_id.clone())),
        ItemKind::Program { program_id } => Some(Mark::Program(program_id.clone())),
        _ => None,
    }
}

const UNSUPPORTED: &str = "Still can't open this kind of item yet";

pub fn carousel_controls(header: &gtk::Box, scroller: &gtk::ScrolledWindow) {
    let prev = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").css_classes(["flat", "circular"]).build();
    let next = gtk::Button::builder().icon_name("go-next-symbolic").tooltip_text("More").css_classes(["flat", "circular"]).build();
    let buttons = gtk::Box::builder().spacing(6).build();
    buttons.append(&prev);
    buttons.append(&next);
    header.append(&buttons);

    let adj = scroller.hadjustment();
    let update = {
        let (prev, next, buttons) = (prev.clone(), next.clone(), buttons.clone());
        move |adj: &gtk::Adjustment| {
            let end = adj.upper() - adj.page_size();
            buttons.set_visible(end > 1.0);
            prev.set_sensitive(adj.value() > 1.0);
            next.set_sensitive(adj.value() < end - 1.0);
        }
    };
    let u = update.clone();
    adj.connect_value_changed(move |a| u(a));
    let u = update.clone();
    adj.connect_changed(move |a| u(a));
    update(&adj);

    let jump = |forward: bool, adj: gtk::Adjustment, scroller: gtk::ScrolledWindow| {
        move |_: &gtk::Button| {
            let step = adj.page_size() * 0.9;
            let end = (adj.upper() - adj.page_size()).max(0.0);
            let to = if forward { adj.value() + step } else { adj.value() - step }.clamp(0.0, end);
            let target = adw::PropertyAnimationTarget::new(&adj, "value");
            let animation = adw::TimedAnimation::builder()
                .widget(&scroller)
                .value_from(adj.value())
                .value_to(to)
                .duration(250)
                .target(&target)
                .build();
            animation.play();
        }
    };
    prev.connect_clicked(jump(false, adj.clone(), scroller.clone()));
    next.connect_clicked(jump(true, adj.clone(), scroller.clone()));

    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    let inner = scroller.clone();
    wheel.connect_scroll(move |controller, dx, dy| {
        if dx.abs() > dy.abs() {
            return glib::Propagation::Proceed;
        }
        let Some(outer) = inner.parent().and_then(|p| p.ancestor(gtk::ScrolledWindow::static_type())) else {
            return glib::Propagation::Stop;
        };
        let Ok(outer) = outer.downcast::<gtk::ScrolledWindow>() else { return glib::Propagation::Stop };
        let vadj = outer.vadjustment();
        let delta = if controller.unit() == gtk::gdk::ScrollUnit::Wheel {
            dy * vadj.page_size().powf(2.0 / 3.0)
        } else {
            dy
        };
        vadj.set_value(vadj.value() + delta);
        glib::Propagation::Stop
    });
    scroller.add_controller(wheel);
}

pub fn format_duration(secs: f64) -> String {
    let mins = (secs / 60.0).round() as u64;
    if mins >= 60 && mins % 60 == 0 {
        format!("{} hr", mins / 60)
    } else if mins >= 60 {
        format!("{} hr {} min", mins / 60, mins % 60)
    } else {
        format!("{} min", mins.max(1))
    }
}

impl App {
    pub fn build_sidebar(self: &Rc<Self>) {
        for (i, section) in SECTIONS.iter().enumerate() {
            if i == SEARCH_ROW {
                self.sidebar.add_row("system-search-symbolic");
            }
            self.sidebar.add_row(section.icon);
        }
        self.update_sidebar();
        let weak = Rc::downgrade(self);
        self.sidebar.list.connect_row_activated(move |_, row| {
            let Some(app) = weak.upgrade() else { return };
            match row_section(row.index() as usize) {
                Some(section) => app.show_section(section),
                None => app.open_search(),
            }
        });
    }

    pub fn update_sidebar(&self) {
        let language = self.language();
        self.sidebar.set_row(SEARCH_ROW, search_title(&language), true);
        for (i, (section, title)) in SECTIONS.iter().zip(section_titles(&language)).enumerate() {
            self.sidebar.set_row(section_row(i), title, section.offered_in(&language));
        }
    }

    pub fn selected_section(&self) -> Option<usize> {
        row_section(self.sidebar.current())
    }

    pub fn section_page(self: &Rc<Self>, index: usize) -> adw::NavigationPage {
        let language = self.language();
        let index = if SECTIONS.get(index).is_some_and(|s| s.offered_in(&language)) { index } else { 0 };
        self.sidebar.set_current(section_row(index));
        self.feed_page(section_titles(&language)[index], SECTIONS[index].feed)
    }

    pub fn show_section(self: &Rc<Self>, index: usize) {
        let page = self.section_page(index);
        self.nav.replace(&[page]);
        self.sidebar.chosen();
        self.hide_player();
        self.split_view.set_show_content(true);
    }

    pub fn feed_page(self: &Rc<Self>, title: &str, feed: &str) -> adw::NavigationPage {
        let (page, shell) = Shell::new(title, None);
        self.load_feed(shell, feed.to_string());
        page
    }

    fn load_feed(self: &Rc<Self>, shell: Rc<Shell>, feed: String) {
        let Some(client) = self.client() else { return };
        let (app, wanted) = (self.clone(), feed.clone());
        let request = move || {
            let (client, feed) = (client.clone(), wanted.clone());
            async move { client.feed(&feed).await }
        };
        shell.load(request, move |shell, result| match result {
            Ok(f) => {
                let body = column();
                if let Some(art) = &f.image {
                    body.append(&feed_header(art, f.title.as_deref().unwrap_or_default()));
                }
                for pack in &f.packs {
                    if let Some(w) = app.build_pack(pack) {
                        body.append(&w);
                    }
                }
                let view = scrolled(&adw::Clamp::builder().maximum_size(1400).child(&body).build());
                shell.set(&view);
                app.set_page_art(&view, f.image.clone());
            }
            Err(e) => {
                app.handle_api_error(&e);
                let (app2, shell2) = (Rc::downgrade(&app), Rc::downgrade(shell));
                shell.fail(&e, move || {
                    if let (Some(a), Some(s)) = (app2.upgrade(), shell2.upgrade()) {
                        a.load_feed(s, feed.clone());
                    }
                });
            }
        });
    }

    fn section_header(self: &Rc<Self>, pack: &Pack) -> gtk::Box {
        let header = gtk::Box::builder().spacing(12).build();
        let title = gtk::Label::builder()
            .label(pack.title.as_deref().unwrap_or(""))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["title-4"])
            .build();
        if let Some(t) = &pack.title {
            title.set_tooltip_text(Some(t));
        }
        header.append(&title);
        if pack.has_full_list() {
            let see_all = gtk::Button::builder().label("See All").css_classes(["flat"]).build();
            let weak = Rc::downgrade(self);
            let (class, name) = (pack.pack_class.clone().unwrap_or_default(), pack.title.clone().unwrap_or_default());
            see_all.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.open_class(&name, &class);
                }
            });
            header.append(&see_all);
        }
        header
    }

    fn build_pack(self: &Rc<Self>, pack: &Pack) -> Option<gtk::Widget> {
        let pack_id = pack.id.clone();
        match &pack.display {
            Display::Link => {
                let class = pack.pack_class.clone()?;
                let title = pack.title.clone().unwrap_or_else(|| "See All".into());
                let row = adw::ActionRow::builder().title(glib::markup_escape_text(&title)).activatable(true).build();
                if let Some(total) = pack.total {
                    row.set_subtitle(&format!("{total} items"));
                }
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                let weak = Rc::downgrade(self);
                row.connect_activated(move |_| {
                    if let Some(app) = weak.upgrade() {
                        app.open_class(&title, &class);
                    }
                });
                let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
                list.append(&row);
                Some(list.upcast())
            }
            _ if pack.items.is_empty() => None,
            Display::Paragraph => {
                let texts: Vec<&str> = pack
                    .items
                    .iter()
                    .filter_map(|item| match &item.kind {
                        ItemKind::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if texts.is_empty() {
                    return None;
                }
                let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
                if pack.title.is_some() {
                    section.append(&self.section_header(pack));
                }
                for text in texts {
                    section.append(&gtk::Label::builder().label(text).xalign(0.0).wrap(true).selectable(true).build());
                }
                Some(section.upcast())
            }
            Display::Grid => {
                let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
                // Calm's total counts more than a grid holds.
                if let Some(title) = &pack.title {
                    section.append(&gtk::Label::builder().label(title).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["title-4"]).build());
                }
                let grid = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .column_spacing(12)
                    .row_spacing(18)
                    .min_children_per_line(1)
                    .max_children_per_line(12)
                    .valign(gtk::Align::Start)
                    .build();
                for item in &pack.items {
                    let child = gtk::FlowBoxChild::builder()
                        .child(&self.tile(item, pack_id.as_deref(), false, false))
                        .halign(gtk::Align::Start)
                        .valign(gtk::Align::Start)
                        .focusable(false)
                        .build();
                    grid.append(&child);
                }
                section.append(&grid);
                Some(section.upcast())
            }
            Display::Row => {
                let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
                if pack.title.is_some() {
                    section.append(&self.section_header(pack));
                }
                section.append(&self.item_list(&pack.items, pack_id.as_deref(), false));
                Some(section.upcast())
            }
            Display::Banner => {
                let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
                if pack.title.is_some() && pack.items.len() > 1 {
                    section.append(&self.section_header(pack));
                }
                for item in &pack.items {
                    section.append(&self.banner(item, pack_id.as_deref()));
                }
                Some(section.upcast())
            }
            display => {
                let wide = *display == Display::BannerCarousel;
                let section = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
                let header = self.section_header(pack);
                section.append(&header);
                let row = gtk::Box::builder().spacing(12).halign(gtk::Align::Start).build();
                for item in pack.items.iter().take(CAROUSEL_LIMIT) {
                    row.append(&self.tile(item, pack_id.as_deref(), wide, *display == Display::RoundedCarousel));
                }
                let scroller = gtk::ScrolledWindow::builder()
                    .vscrollbar_policy(gtk::PolicyType::Never)
                    .hscrollbar_policy(gtk::PolicyType::External)
                    .child(&row)
                    .build();
                carousel_controls(&header, &scroller);
                section.append(&scroller);
                Some(section.upcast())
            }
        }
    }

    fn tile(self: &Rc<Self>, item: &Item, pack_id: Option<&str>, wide: bool, round: bool) -> gtk::Widget {
        let (w, h) = if wide { (BANNER_W, BANNER_H) } else { (TILE, TILE) };
        let picture = art::picture(w, h);
        if round {
            picture.add_css_class("round");
        }
        if let Some(a) = &item.image {
            art::load(&picture, a.url(if wide { ArtSize::Banner } else { ArtSize::List }));
        }
        // Without this, wide art widens the tile.
        let framed = art::framed(&picture, w, h);
        let overlay = gtk::Overlay::builder().child(&framed).build();
        add_badges(&overlay, item, round);
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(w).build();
        content.append(&overlay);
        let title = gtk::Label::builder()
            .label(&item.title)
            .xalign(0.0)
            .wrap(true)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(1)
            .hexpand(true)
            .build();
        // Tiles are measured at unconstrained width, so wrapped titles need two lines reserved.
        let (_, two_lines) = title.create_pango_layout(Some("Ag\nAg")).pixel_size();
        title.set_height_request(two_lines);
        title.set_valign(gtk::Align::Start);
        content.append(&title);
        if let Some(sub) = item_subtitle(item) {
            let label = gtk::Label::builder()
                .label(sub)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(1)
                .css_classes(["dim-label", "caption"])
                .build();
            content.append(&label);
        }
        let button = gtk::Button::builder().child(&content).css_classes(["flat", "tile"]).valign(gtk::Align::Start).build();
        self.wire_item(&button, item, pack_id);
        button.upcast()
    }

    fn banner(self: &Rc<Self>, item: &Item, pack_id: Option<&str>) -> gtk::Widget {
        let picture = art::picture(BANNER_W / 2, BANNER_H / 2);
        if let Some(a) = &item.image {
            art::load(&picture, a.url(ArtSize::List));
        }
        let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).valign(gtk::Align::Center).hexpand(true).build();
        text.append(&gtk::Label::builder().label(&item.title).xalign(0.0).wrap(true).css_classes(["heading"]).build());
        if let Some(sub) = item_subtitle(item) {
            text.append(&gtk::Label::builder().label(sub).xalign(0.0).wrap(true).css_classes(["dim-label"]).build());
        }
        let content = gtk::Box::builder().spacing(12).build();
        if item.image.is_some() {
            let overlay = gtk::Overlay::builder().child(&picture).build();
            add_badges(&overlay, item, false);
            content.append(&overlay);
        }
        content.append(&text);
        let button = gtk::Button::builder().child(&content).css_classes(["card", "banner-tile"]).build();
        self.wire_item(&button, item, pack_id);
        button.upcast()
    }

    pub fn item_list(self: &Rc<Self>, items: &[Item], pack_id: Option<&str>, show_types: bool) -> gtk::ListBox {
        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .build();
        for item in items {
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&item.title)).activatable(playable(item)).build();
            if let Some(sub) = if show_types { typed_subtitle(item) } else { item_subtitle(item) } {
                row.set_subtitle(&glib::markup_escape_text(&sub));
            }
            let picture = art::picture(48, 48);
            picture.set_valign(gtk::Align::Center);
            if let Some(a) = &item.image {
                art::load(&picture, a.url(ArtSize::Thumb));
            }
            let clamp = adw::Clamp::builder().maximum_size(48).tightening_threshold(48).child(&picture).build();
            match mark(item) {
                Some(mark) => {
                    clamp.set_valign(gtk::Align::Center);
                    row.add_prefix(&now_playing::wrap(&clamp, mark, Style::Thumbnail));
                }
                None => row.add_prefix(&clamp),
            }
            if let Some(d) = item.duration.filter(|d| *d > 0.0) {
                row.add_suffix(&gtk::Label::builder().label(format_duration(d)).css_classes(["dim-label", "caption"]).build());
            }
            if let Some((icon, name)) = format_icon(item) {
                row.add_suffix(&gtk::Image::builder().icon_name(icon).tooltip_text(name).css_classes(["dim-label"]).build());
            }
            if !playable(item) {
                row.set_sensitive(false);
                row.set_tooltip_text(Some(UNSUPPORTED));
            }
            let weak = Rc::downgrade(self);
            let (item, pack_id) = (item.clone(), pack_id.map(str::to_string));
            row.connect_activated(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.activate_item(&item, pack_id.clone());
                }
            });
            list.append(&row);
        }
        list
    }

    fn wire_item(self: &Rc<Self>, button: &gtk::Button, item: &Item, pack_id: Option<&str>) {
        if !playable(item) {
            button.set_sensitive(false);
            button.set_tooltip_text(Some(UNSUPPORTED));
            return;
        }
        let weak = Rc::downgrade(self);
        let (item, pack_id) = (item.clone(), pack_id.map(str::to_string));
        button.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.activate_item(&item, pack_id.clone());
            }
        });
    }

    pub fn activate_item(self: &Rc<Self>, item: &Item, pack_id: Option<String>) {
        self.set_message("", None);
        match &item.kind {
            ItemKind::Guide { guide_id, .. } => self.play_guide(item.clone(), guide_id.clone(), pack_id),
            ItemKind::Program { program_id } => self.open_program(program_id, &item.title, pack_id),
            ItemKind::Feed { feed_id } => {
                let page = self.feed_page(&item.title, feed_id);
                self.nav.push(&page);
            }
            ItemKind::Pack { pack_class } => self.open_class(&item.title, pack_class),
            ItemKind::Narrator { narrator_id } => self.open_narrator(narrator_id, &item.title),
            ItemKind::Url { url } => {
                gtk::UriLauncher::new(url).launch(Some(&self.window), gtk::gio::Cancellable::NONE, |_| {});
            }
            ItemKind::Text { .. } | ItemKind::Other(_) => {}
        }
    }

    fn play_guide(self: &Rc<Self>, item: Item, guide_id: String, pack_id: Option<String>) {
        if self.player.toggle_if_loaded(&guide_id) {
            return;
        }
        let Some(client) = self.client() else { return };
        let retry: Rc<dyn Fn()> = {
            let (weak, item, id, pack_id) = (Rc::downgrade(self), item.clone(), guide_id.clone(), pack_id.clone());
            Rc::new(move || {
                if let Some(app) = weak.upgrade() {
                    app.set_message("", None);
                    app.play_guide(item.clone(), id.clone(), pack_id.clone());
                }
            })
        };
        let app = self.clone();
        let tile = item.clone();
        let id = guide_id.clone();
        let task = glib::spawn_future_local(async move {
            match fetch_guide(client, &guide_id).await {
                Ok(mut program) => {
                    if program.art.is_none() {
                        program.art = tile.image.clone();
                    }
                    app.player.open(Rc::new(program), pack_id);
                }
                Err(e) => {
                    if e.needs_sign_in() {
                        app.player.cancel_pending();
                        app.handle_api_error(&e);
                        return;
                    }
                    app.player.fail_pending(&match &e {
                        ApiError::Unreachable(_) => format!("Couldn't reach Calm to play {}.", tile.title),
                        _ => format!("Couldn't play {}: {e}", tile.title),
                    });
                }
            }
        });
        let program_id = match &item.kind {
            ItemKind::Guide { program_id, .. } => program_id.as_deref(),
            _ => None,
        };
        self.player.begin_pending(&item, &id, program_id, task, retry);
    }

    pub fn open_narrator(self: &Rc<Self>, narrator_id: &str, name: &str) {
        let page = self.feed_page(name, &format!("narrator-{narrator_id}"));
        self.nav.push(&page);
    }

    pub fn open_class(self: &Rc<Self>, title: &str, pack_class: &str) {
        let (page, shell) = Shell::new(title, None);
        self.nav.push(&page);
        self.load_class(shell, pack_class.to_string());
    }

    fn load_class(self: &Rc<Self>, shell: Rc<Shell>, class: String) {
        let Some(client) = self.client() else { return };
        let (app, wanted) = (self.clone(), class.clone());
        let request = move || {
            let (client, class) = (client.clone(), wanted.clone());
            async move { client.class(&class).await }
        };
        shell.load(request, move |shell, result| match result {
            Ok(pack) => {
                let body = column();
                if pack.items.is_empty() {
                    body.append(&adw::StatusPage::builder().title("Nothing Here Yet").build());
                } else {
                    body.append(&app.item_list(&pack.items, pack.id.as_deref(), false));
                }
                shell.set(&scrolled(&adw::Clamp::builder().maximum_size(900).child(&body).build()));
            }
            Err(e) => {
                app.handle_api_error(&e);
                let (app2, shell2) = (Rc::downgrade(&app), Rc::downgrade(shell));
                shell.fail(&e, move || {
                    if let (Some(a), Some(s)) = (app2.upgrade(), shell2.upgrade()) {
                        a.load_class(s, class.clone());
                    }
                });
            }
        });
    }

    pub fn open_program(self: &Rc<Self>, program_id: &str, title: &str, pack_id: Option<String>) {
        let (page, shell) = Shell::new(title, None);
        self.nav.push(&page);
        self.load_program(shell, program_id.to_string(), pack_id);
    }

    fn load_program(self: &Rc<Self>, shell: Rc<Shell>, id: String, pack_id: Option<String>) {
        let Some(client) = self.client() else { return };
        let (app, wanted) = (self.clone(), id.clone());
        let request = move || {
            let (client, id) = (client.clone(), wanted.clone());
            async move { client.program(&id).await }
        };
        shell.load(request, move |shell, result| match result {
            Ok(program) => {
                let art = program.backdrop.clone().or_else(|| program.art.clone());
                let view = app.program_view(Rc::new(program), pack_id);
                shell.set(&view);
                app.set_page_art(&view, art);
            }
            Err(e) => {
                app.handle_api_error(&e);
                let (app2, shell2) = (Rc::downgrade(&app), Rc::downgrade(shell));
                shell.fail(&e, move || {
                    if let (Some(a), Some(s)) = (app2.upgrade(), shell2.upgrade()) {
                        a.load_program(s, id.clone(), pack_id.clone());
                    }
                });
            }
        });
    }

    fn program_view(self: &Rc<Self>, program: Rc<Program>, pack_id: Option<String>) -> gtk::Widget {
        let body = column();
        let head = gtk::Box::builder().spacing(18).build();
        let picture = art::picture(160, 160);
        picture.set_valign(gtk::Align::Start);
        if let Some(a) = &program.art {
            art::load(&picture, a.url(ArtSize::List));
        }
        head.append(&art::framed(&picture, 160, 160));
        let text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).valign(gtk::Align::Center).hexpand(true).build();
        text.append(&gtk::Label::builder().label(&program.title).xalign(0.0).wrap(true).css_classes(["title-2"]).build());
        let byline = gtk::Box::builder().spacing(2).halign(gtk::Align::Start).build();
        match (&program.narrator_id, &program.narrator) {
            (Some(id), Some(name)) => {
                let button = byline_button(name);
                button.set_margin_start(-6);
                let weak = Rc::downgrade(self);
                let (id, name) = (id.clone(), name.clone());
                button.connect_clicked(move |_| {
                    if let Some(app) = weak.upgrade() {
                        app.open_narrator(&id, &name);
                    }
                });
                byline.append(&button);
            }
            (None, Some(name)) => {
                let label = dim(name);
                label.set_margin_end(4);
                byline.append(&label);
            }
            _ => {}
        }
        if let Some(kind) = &program.content_type {
            if byline.first_child().is_some() {
                let dot = dim("·");
                dot.set_margin_end(4);
                byline.append(&dot);
            }
            byline.append(&dim(kind));
        }
        if byline.first_child().is_some() {
            text.append(&byline);
        }
        let actions = gtk::Box::builder().spacing(6).margin_top(6).build();
        if program.plays_through() {
            let labels = gtk::Stack::new();
            for name in ["Play", "Pause"] {
                labels.add_named(&gtk::Label::new(Some(name)), Some(name));
            }
            let play = gtk::Button::builder().child(&labels).css_classes(["pill", "suggested-action", "play-program"]).build();
            let id = program.id.clone();
            let weak_play = play.downgrade();
            now_playing::watch(&play, move |now| {
                let playing = now.playing && now.through && now.program_id.as_ref() == Some(&id);
                let name = if playing { "Pause" } else { "Play" };
                labels.set_visible_child_name(name);
                if let Some(play) = weak_play.upgrade() {
                    play.update_property(&[gtk::accessible::Property::Label(name)]);
                }
            });
            let weak = Rc::downgrade(self);
            let (program, pack_id) = (program.clone(), pack_id.clone());
            play.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    if !app.player.toggle_if_through(&program.id) {
                        app.player.play(program.clone(), 0, true, pack_id.clone());
                    }
                }
            });
            actions.append(&play);
        }
        actions.append(&favorites::heart(Some(favorites::Target::Program(program.id.clone()))));
        text.append(&actions);
        head.append(&text);
        body.append(&head);
        if let Some(desc) = program.description.as_deref().filter(|d| !d.is_empty()) {
            body.append(&gtk::Label::builder().label(desc).xalign(0.0).wrap(true).build());
        }

        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .build();
        let through = program.plays_through();
        let artist = |guide: &Guide| guide.narrator.as_ref().map(|(_, name)| name.clone()).or_else(|| program.narrator.clone());
        let mixed_artists = program.guides.iter().any(|g| artist(g) != program.narrator);
        for (index, guide) in program.guides.iter().enumerate() {
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&guide.title)).activatable(true).build();
            if let Some(artist) = artist(guide).filter(|_| mixed_artists) {
                row.set_subtitle(&glib::markup_escape_text(&artist));
            }
            let number = gtk::Label::builder()
                .label((index + 1).to_string())
                .width_chars(2)
                .valign(gtk::Align::Center)
                .css_classes(["dim-label", "numeric"])
                .build();
            row.add_prefix(&now_playing::wrap(&number, Mark::Guide(guide.id.clone()), Style::Number));
            if let Some(d) = guide.duration {
                row.add_suffix(&gtk::Label::builder().label(format_duration(d.as_secs_f64())).css_classes(["dim-label", "caption"]).build());
            }
            if guide.is_video {
                row.add_suffix(&gtk::Image::from_icon_name("camera-video-symbolic"));
            }
            let weak = Rc::downgrade(self);
            let (program, pack_id) = (program.clone(), pack_id.clone());
            row.connect_activated(move |_| {
                if let Some(app) = weak.upgrade() {
                    if !app.player.toggle_if_loaded(&program.guides[index].id) {
                        app.player.play(program.clone(), index, through, pack_id.clone());
                    }
                }
            });
            row.add_suffix(&favorites::heart(Some(favorites::Target::Guide(guide.id.clone()))));
            list.append(&row);
        }
        body.append(&list);
        scrolled(&adw::Clamp::builder().maximum_size(900).child(&body).build()).upcast()
    }
}
