mod about;
mod art;
mod backdrop;
mod browse;
mod click;
mod corner;
mod favorites;
mod language;
mod message;
mod now_playing;
mod pages;
mod player;
mod preferences;
mod profile;
mod remote;
mod scene;
mod search;
mod secrets;
mod settings;
mod sidebar;
mod sign_in;
mod sleep;
mod theme;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
pub use still_core::runtime;
use still_core::{local_timezone, update};
use still_rest::{Account, ApiError, Client, Session, DEFAULT_USER_AGENT};

use player::Player;
use scene::Scenery;
use secrets::Credentials;
use sidebar::Sidebar;

const APP_ID: &str = "net.dunevent.Still";
const RETRY_DELAY: Duration = Duration::from_secs(30);
// CloudFront cookies expire after 24 hours.
const DEVICE_REFRESH: Duration = Duration::from_secs(12 * 3600);

const CSS: &str = "
picture.art { border-radius: 10px; }
picture.art.round { border-radius: 9999px; }
button.tile { padding: 6px; border-radius: 14px; }
.fullscreen-video { background-color: black; color: white; }
.fullscreen-controls { border-radius: 12px; padding: 6px 12px; }
button.byline { padding: 2px 6px; min-height: 0; font-weight: normal; }
button.byline label { opacity: 0.55; }
button.byline:hover label { opacity: 0.8; }
button.banner-tile { padding: 12px; }
.loading-cover { background-color: rgba(0, 0, 0, 0.55); color: white; border-radius: 10px; }
.playing-veil { background-color: rgba(0, 0, 0, 0.55); color: white; border-radius: 10px; }
.art-badge { border-radius: 6px; margin: 6px; }
image.art-badge { padding: 5px 7px; }
label.art-badge { padding: 0 6px; min-height: 26px; }
.section-name { font-size: 1.1em; }
.sidebar-drawer.floating { background-color: @sidebar_bg_color; box-shadow: 0 0 12px 2px rgba(0, 0, 0, 0.3); }
.scene-choice { padding: 4px; border-radius: 14px; }
.scene-choice:checked { background: none; box-shadow: inset 0 0 0 2px currentColor; }
.volume-row scale { padding: 0; }
.corner-video { border-radius: 12px; background-color: black; box-shadow: 0 2px 12px 2px rgba(0, 0, 0, 0.4); }
.corner-video label.caption-box { opacity: 0; }
.has-corner .page-body, .has-corner preferencespage clamp > box { padding-bottom: 200px; }
scale.track-progress > trough > fill { background-color: alpha(currentColor, 0.3); border-radius: 9999px; }
button.play-program { padding-left: 20px; padding-right: 20px; }
button.large-play { min-width: 56px; min-height: 56px; }
picture.video { background: black; border-radius: 10px; }
label.caption-box { background-color: rgba(0, 0, 0, 0.78); color: white; padding: 4px 10px; border-radius: 6px; font-size: 1.25em; }
";

const QUIT_GRACE: Duration = Duration::from_secs(2);
const PAGE_ART: &str = "still-page-art";

fn page_art(page: &adw::NavigationPage) -> Option<still_rest::Art> {
    // SAFETY: set only by `set_page_art`, with this type.
    unsafe { page.data::<Option<still_rest::Art>>(PAGE_ART).and_then(|p| p.as_ref().clone()) }
}

thread_local! {
    // Signal handlers hold weak references, so the App must be owned here.
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    client: Option<Client>,
    account: Option<Account>,
    retry: Option<glib::SourceId>,
    fresh_sign_in: bool,
    message_action: Option<Rc<dyn Fn()>>,
}

pub struct App {
    window: adw::ApplicationWindow,
    top: gtk::Stack,
    auth: gtk::Stack,
    sign_in_box: gtk::Box,
    offline_page: adw::StatusPage,
    cancel_button: gtk::Button,
    split_view: adw::NavigationSplitView,
    sidebar: Rc<Sidebar>,
    nav: adw::NavigationView,
    content: gtk::Stack,
    player: Rc<Player>,
    pub scenery: Rc<Scenery>,
    browsed_art: RefCell<Option<still_rest::Art>>,
    state: RefCell<State>,
}

fn main() -> glib::ExitCode {
    gstreamer::init().expect("GStreamer failed to initialize");
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::ALLOW_REPLACEMENT)
        .build();
    app.connect_name_lost(|_| match APP.with(|a| a.borrow().clone()) {
        Some(ui) => {
            ui.leave();
            true
        }
        None => false,
    });
    app.connect_startup(|_| {
        let bytes = glib::Bytes::from_static(include_bytes!(concat!(env!("OUT_DIR"), "/still.gresource")));
        gio::resources_register(&gio::Resource::from_data(&bytes).expect("bundled resources are corrupt"));
        let provider = gtk::CssProvider::new();
        provider.load_from_string(&format!("{CSS}{}", scene::CSS));
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
            gtk::IconTheme::for_display(&display).add_resource_path("/net/dunevent/Still/icons");
        }
    });
    app.connect_activate(|app| {
        if let Some(ui) = APP.with(|a| a.borrow().clone()) {
            ui.window.present();
            return;
        }
        let mode = theme::load_mode();
        theme::apply_color_scheme(&mode);
        app.add_action(&theme::new_action(|_| {
            if let Some(ui) = APP.with(|a| a.borrow().clone()) {
                ui.refresh_theme();
            }
        }));
        let ui = App::build(app);
        APP.with(|a| *a.borrow_mut() = Some(ui.clone()));
        ui.window.present();
        ui.start();
    });
    app.run()
}

fn status_spinner() -> gtk::Spinner {
    gtk::Spinner::builder()
        .spinning(true)
        .width_request(32)
        .height_request(32)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build()
}

impl App {
    fn build(app: &adw::Application) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Still")
            .default_width(1100)
            .default_height(760)
            .width_request(360)
            .height_request(294)
            .build();

        let sign_in_button = gtk::Button::builder()
            .label("Sign In")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let welcome = adw::StatusPage::builder()
            .icon_name("net.dunevent.Still")
            .title("Sign In to Calm")
            .description("Still plays your Calm subscription on Linux.")
            .child(&sign_in_button)
            .build();
        let sign_in_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let offline_page = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title("Can't Reach Calm")
            .build();
        let auth = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).vexpand(true).build();
        auth.add_named(&status_spinner(), Some("loading"));
        auth.add_named(&welcome, Some("welcome"));
        auth.add_named(&sign_in_box, Some("sign-in"));
        auth.add_named(&offline_page, Some("offline"));
        let cancel_button = gtk::Button::builder().label("Cancel").visible(false).build();
        let auth_header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Still", "")).build();
        auth_header.pack_start(&cancel_button);
        let auth_view = adw::ToolbarView::new();
        auth_view.add_top_bar(&auth_header);
        auth_view.add_top_bar(&message::banner());
        auth_view.set_content(Some(&auth));

        let nav = adw::NavigationView::new();
        let content = gtk::Stack::builder().transition_type(gtk::StackTransitionType::SlideUpDown).build();
        content.add_named(&nav, Some("browse"));
        let content_page = adw::NavigationPage::builder().title("Still").child(&content).build();
        let split_view = adw::NavigationSplitView::builder()
            .content(&content_page)
            .vexpand(true)
            .build();

        let top = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).vexpand(true).build();
        top.add_named(&auth_view, Some("auth"));
        let main_view = gtk::Overlay::builder().child(&split_view).build();
        top.add_named(&main_view, Some("main"));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&top);

        // The player is built before the App it calls back into.
        let weak_app: Rc<RefCell<std::rc::Weak<App>>> = Rc::new(RefCell::new(std::rc::Weak::new()));
        let upgrade = {
            let weak_app = weak_app.clone();
            move || weak_app.borrow().upgrade()
        };
        let hooks = {
            let (u1, u2, u3, u4, u5, u6, u7, u8, u9) = (
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade.clone(),
                upgrade,
            );
            player::Hooks {
                client: Box::new(move || u1().and_then(|a| a.client())),
                message: Box::new(move |text: &str| {
                    if let Some(a) = u2() {
                        a.set_message(text, None);
                    }
                }),
                message_with_retry: Box::new(|text: &str, retry: Rc<dyn Fn()>| {
                    if let Some(app) = APP.with(|a| a.borrow().clone()) {
                        app.set_message(text, Some(("Try Again", retry)));
                    }
                }),
                show_full: Box::new(move || {
                    if let Some(a) = u3() {
                        a.show_player();
                    }
                }),
                hide_full: Box::new(move || {
                    if let Some(a) = u4() {
                        a.hide_player();
                    }
                }),
                open_program: Box::new(move |id: &str, title: &str, pack_id: Option<String>| {
                    if let Some(a) = u5() {
                        a.hide_player();
                        a.open_program(id, title, pack_id);
                        a.split_view.set_show_content(true);
                    }
                }),
                open_narrator: Box::new(move |id: &str, name: &str| {
                    if let Some(a) = u6() {
                        a.hide_player();
                        a.open_narrator(id, name);
                        a.split_view.set_show_content(true);
                    }
                }),
                outdated: Box::new(|| {
                    if let Some(app) = APP.with(|a| a.borrow().clone()) {
                        app.show_outdated();
                    }
                }),
                raise: Box::new(move || {
                    if let Some(a) = u8() {
                        a.window.present();
                    }
                }),
                quit: Box::new(move || {
                    if let Some(a) = u9() {
                        a.quit();
                    }
                }),
                set_fullscreen: Box::new(move |on: bool| {
                    if let Some(a) = u7() {
                        a.top.set_visible_child_name(if on { "fullscreen" } else { "main" });
                        if on {
                            a.window.fullscreen();
                        } else {
                            a.window.unfullscreen();
                        }
                    }
                }),
            }
        };
        let player = Player::new(hooks);
        content.add_named(&player.page, Some("player"));
        top.add_named(&player.fullscreen_view, Some("fullscreen"));
        root.append(&player.mini);
        main_view.add_overlay(&player.corner.widget);
        let sidebar = Sidebar::new(&split_view, &main_view);
        {
            let main_view = main_view.downgrade();
            player.corner.widget.connect_visible_notify(move |corner| {
                let Some(main_view) = main_view.upgrade() else { return };
                if corner.get_visible() {
                    main_view.add_css_class("has-corner");
                } else {
                    main_view.remove_css_class("has-corner");
                }
            });
        }
        window.set_widget_name(theme::THEMED_WIDGET_NAME);
        let weak = || {
            let weak_app = weak_app.clone();
            move || weak_app.borrow().upgrade()
        };
        let (a1, a2, a3, a4) = (weak(), weak(), weak(), weak());
        let scenery = Scenery::new(scene::Hooks {
            client: Box::new(move || a1()?.client()),
            browsing: Box::new(move || a2().is_some_and(|a| a.top.visible_child_name().as_deref() == Some("main"))),
            video_playing: Box::new(move || a3().is_some_and(|a| a.player.has_video() && a.player.is_playing())),
            sound_allowed: Box::new(move || a4().is_some_and(|a| a.player.allows_scene_sound())),
        });
        window.set_content(Some(&backdrop::wrap(&root, &scenery.widget)));
        scenery.attach(&window, &root);

        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 640sp").expect("valid condition"));
        breakpoint.add_setter(&split_view, "collapsed", Some(&true.to_value()));
        player.add_narrow_setters(&breakpoint);
        window.add_breakpoint(breakpoint);

        let app = Rc::new(Self {
            window,
            top,
            auth,
            sign_in_box,
            offline_page,
            cancel_button,
            split_view,
            sidebar,
            nav,
            content,
            player,
            scenery,
            browsed_art: RefCell::new(None),
            state: RefCell::new(State::default()),
        });
        *weak_app.borrow_mut() = Rc::downgrade(&app);

        {
            let weak = Rc::downgrade(&app);
            app.split_view.connect_show_content_notify(move |sv| {
                if let Some(app) = weak.upgrade() {
                    if sv.is_collapsed() && !sv.shows_content() {
                        app.hide_player();
                    }
                }
            });
        }
        {
            let weak = Rc::downgrade(&app);
            app.top.connect_visible_child_name_notify(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.refresh_theme();
                }
            });
            let weak = Rc::downgrade(&app);
            app.content.connect_visible_child_name_notify(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.refresh_theme();
                }
            });
            let weak = Rc::downgrade(&app);
            app.player.connect_changed(move || {
                if let Some(app) = weak.upgrade() {
                    app.refresh_theme();
                }
            });
            let weak = Rc::downgrade(&app);
            app.nav.connect_visible_page_notify(move |nav| {
                if let Some(app) = weak.upgrade() {
                    let art = nav.visible_page().and_then(|p| page_art(&p));
                    *app.browsed_art.borrow_mut() = art;
                    app.refresh_theme();
                    app.sync_sidebar();
                }
            });
        }
        {
            let weak = Rc::downgrade(&app);
            app.window.connect_close_request(move |window| {
                let Some(app) = weak.upgrade() else { return glib::Propagation::Proceed };
                window.set_visible(false);
                app.close();
                glib::Propagation::Stop
            });
        }
        {
            let weak = Rc::downgrade(&app);
            app.window.connect_fullscreened_notify(move |w| {
                if let Some(app) = weak.upgrade() {
                    if !w.is_fullscreen() && app.player.is_fullscreen() {
                        app.player.set_fullscreen(false);
                    }
                }
            });
            // A focused text field takes the letter first.
            let shortcuts = gtk::ShortcutController::new();
            let weak = Rc::downgrade(&app);
            let toggle = gtk::CallbackAction::new(move |_, _| {
                let Some(app) = weak.upgrade() else { return glib::Propagation::Proceed };
                if app.player.has_video() && (app.player.is_fullscreen() || app.content.visible_child_name().as_deref() == Some("player")) {
                    app.player.toggle_fullscreen();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            for trigger in ["F11", "f"] {
                shortcuts.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(trigger), Some(toggle.clone())));
            }
            let weak = Rc::downgrade(&app);
            let leave = gtk::CallbackAction::new(move |_, _| {
                let Some(app) = weak.upgrade() else { return glib::Propagation::Proceed };
                if app.player.is_fullscreen() {
                    app.player.set_fullscreen(false);
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            shortcuts.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string("Escape"), Some(leave)));
            app.window.add_controller(shortcuts);
        }
        app.build_sidebar();

        {
            let weak = Rc::downgrade(&app);
            sign_in_button.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.set_message("", None);
                    app.open_sign_in();
                }
            });
        }
        {
            let weak = Rc::downgrade(&app);
            app.cancel_button.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.close_sign_in();
                    app.set_message("", None);
                    app.auth.set_visible_child_name("welcome");
                }
            });
        }
        {
            let weak = Rc::downgrade(&app);
            message::source().connect_button_clicked(move |_| {
                let Some(app) = weak.upgrade() else { return };
                let action = app.state.borrow().message_action.clone();
                if let Some(action) = action {
                    action();
                }
            });
        }
        app.add_action(pages::PROFILE, |app| app.show_profile());
        app.add_action(pages::PREFERENCES, |app| app.open_own_page(pages::PREFERENCES, "Preferences", || preferences::page(app)));
        app.add_action(pages::ABOUT, |app| app.open_own_page(pages::ABOUT, "About Still", about::page));
        app.add_action("quit", |app| app.quit());
        if let Some(gtk_app) = app.window.application() {
            gtk_app.set_accels_for_action("win.quit", &["<Control>q"]);
        }
        let (weak, weak2) = (Rc::downgrade(&app), Rc::downgrade(&app));
        favorites::init(favorites::Hooks {
            client: Box::new(move || weak.upgrade().and_then(|a| a.client())),
            error: Box::new(move |e| {
                let Some(app) = weak2.upgrade() else { return };
                match e {
                    ApiError::Unreachable(_) => app.set_message("Couldn't reach Calm to change your favorites.", None),
                    _ => app.set_message(&format!("Couldn't change your favorites: {e}"), None),
                }
                app.handle_api_error(e);
            }),
        });
        app
    }

    fn add_action(self: &Rc<Self>, name: &str, f: fn(&Rc<App>)) {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(app) = weak.upgrade() {
                f(&app);
            }
        });
        self.window.add_action(&action);
    }

    fn close(self: &Rc<Self>) {
        let app = self.clone();
        glib::spawn_future_local(async move {
            while app.player.is_pending() && !app.window.is_visible() {
                glib::timeout_future(Duration::from_millis(100)).await;
            }
            if app.window.is_visible() {
                return;
            }
            if app.player.is_outdated() {
                app.leave();
            } else if app.player.is_loaded() && !app.player.has_video() && settings::get().enable_background_play {
                app.finish(false);
            } else {
                app.quit();
            }
        });
    }

    /// Ends the window without ending the service.
    fn leave(self: &Rc<Self>) {
        self.window.set_visible(false);
        self.player.stop();
        self.finish(true);
    }

    fn show_outdated(&self) {
        let reopen: Rc<dyn Fn()> = Rc::new(|| {
            glib::spawn_future_local(async {
                if let Err(e) = update::start_installed("still", "--gapplication-replace").await {
                    eprintln!("[update] couldn't reopen: {e}");
                    message::source().set_title("Still couldn't reopen. Close it, then open it again.");
                }
            });
        });
        self.show_message("Still was updated. Reopen it to use the new version.", Some(("Reopen", reopen)));
    }

    pub fn quit(self: &Rc<Self>) {
        self.window.set_visible(false);
        self.player.stop();
        let app = self.clone();
        glib::spawn_future_local(async move {
            app.player.quit().await;
            app.finish(true);
        });
    }

    fn finish(self: &Rc<Self>, even_if_reopened: bool) {
        let app = self.clone();
        glib::spawn_future_local(async move {
            let started = std::time::Instant::now();
            while (app.player.is_reporting() || favorites::is_sending()) && started.elapsed() < QUIT_GRACE {
                glib::timeout_future(Duration::from_millis(50)).await;
            }
            if let Some(gtk_app) = app.window.application().filter(|_| even_if_reopened || !app.window.is_visible()) {
                gtk_app.quit();
            }
        });
    }

    pub fn client(&self) -> Option<Client> {
        self.state.borrow().client.clone()
    }

    pub fn account(&self) -> Account {
        self.state.borrow().account.clone().unwrap_or_default()
    }

    pub fn language(&self) -> String {
        self.account().language.unwrap_or_else(|| language::DEFAULT.into())
    }

    pub fn language_changed(self: &Rc<Self>, code: &str) {
        if let Some(account) = &mut self.state.borrow_mut().account {
            account.language = Some(code.to_string());
        }
        self.scenery.forget_list();
        self.update_sidebar();
        let section = self.selected_section().unwrap_or(0);
        let page = self.section_page(section);
        self.replace_browsed(page);
    }

    pub fn player(&self) -> &Rc<Player> {
        &self.player
    }

    pub fn window(&self) -> &adw::ApplicationWindow {
        &self.window
    }

    pub fn show_player(&self) {
        if self.player.current().is_none() && !self.player.is_pending() {
            return;
        }
        self.content.set_visible_child_name("player");
        self.player.set_full_open(true);
        self.split_view.set_show_content(true);
    }

    /// As on the web, a track in the mini player doesn't count.
    pub fn refresh_theme(&self) {
        self.player.set_scene(scene::reported_id());
        let signed_in = matches!(self.top.visible_child_name().as_deref(), Some("main" | "fullscreen"));
        let art = if settings::get().dynamic_theme && signed_in {
            let full = self.content.visible_child_name().as_deref() == Some("player")
                || self.top.visible_child_name().as_deref() == Some("fullscreen");
            match self.player.current().filter(|_| full) {
                Some(program) => program.backdrop.clone().or_else(|| program.art.clone()),
                None => self.browsed_art.borrow().clone(),
            }
        } else {
            None
        };
        match art.as_ref().and_then(|a| a.colors.as_ref().map(|c| (a, c))) {
            Some((art, colors)) => {
                theme::apply(colors, Some(art.url(still_rest::ArtSize::List)));
                self.scenery.set_shown(false);
            }
            None if signed_in && scene::is_on() => {
                theme::apply(&scene::colors(), None);
                self.scenery.set_shown(true);
            }
            None => {
                theme::clear();
                self.scenery.set_shown(false);
            }
        }
    }

    pub fn set_page_art(&self, widget: &impl IsA<gtk::Widget>, art: Option<still_rest::Art>) {
        let Some(page) = widget.ancestor(adw::NavigationPage::static_type()).and_downcast::<adw::NavigationPage>() else {
            return;
        };
        // SAFETY: read back only by `page_art`, with this type.
        unsafe { page.set_data(PAGE_ART, art.clone()) };
        if self.nav.visible_page().as_ref() == Some(&page) {
            *self.browsed_art.borrow_mut() = art;
            self.refresh_theme();
        }
    }

    pub fn hide_player(&self) {
        self.content.set_visible_child_name("browse");
        self.player.set_full_open(false);
    }

    pub fn set_message(self: &Rc<Self>, text: &str, action: Option<(&str, Rc<dyn Fn()>)>) {
        if !self.player.is_outdated() {
            self.show_message(text, action);
        }
    }

    fn show_message(&self, text: &str, action: Option<(&str, Rc<dyn Fn()>)>) {
        let banner = message::source();
        banner.set_title(text);
        match action {
            Some((label, f)) => {
                banner.set_button_label(Some(label));
                self.state.borrow_mut().message_action = Some(f);
            }
            None => {
                banner.set_button_label(None);
                self.state.borrow_mut().message_action = None;
            }
        }
        banner.set_revealed(!text.is_empty());
    }

    pub fn handle_api_error(self: &Rc<Self>, error: &ApiError) {
        if error.needs_sign_in() && self.state.borrow().client.is_some() {
            self.connect_failed(ApiError::Unauthorized { status: 401 });
        }
    }

    fn start(self: &Rc<Self>) {
        self.top.set_visible_child_name("auth");
        self.auth.set_visible_child_name("loading");
        let app = self.clone();
        glib::spawn_future_local(async move {
            match runtime().spawn(secrets::load_session()).await {
                Ok(Ok(Some(session))) => app.connect(session),
                Ok(Ok(None)) => app.auth.set_visible_child_name("welcome"),
                Ok(Err(e)) => {
                    app.auth.set_visible_child_name("welcome");
                    app.set_message(&format!("Couldn't open the keyring: {e}"), None);
                }
                Err(e) => {
                    app.auth.set_visible_child_name("welcome");
                    app.set_message(&format!("Couldn't open the keyring: {e}"), None);
                }
            }
        });
    }

    fn cancel_retry(&self) {
        if let Some(id) = self.state.borrow_mut().retry.take() {
            id.remove();
        }
    }

    fn connect(self: &Rc<Self>, session: Session) {
        self.cancel_retry();
        self.state.borrow_mut().session = Some(session.clone());
        if self.state.borrow().client.is_none() {
            self.top.set_visible_child_name("auth");
            self.auth.set_visible_child_name("loading");
        }
        let app = self.clone();
        glib::spawn_future_local(async move {
            let timezone = local_timezone();
            let result = runtime()
                .spawn(async move {
                    let client = Client::new_with_user_agent(session, &timezone, DEFAULT_USER_AGENT)?;
                    client.register_device().await?;
                    let mut account = client.account().await.ok();
                    let mut matched = None;
                    let user = client.session().user_id.clone();
                    if let Some(account) = &mut account {
                        if settings::get().language_checked_for.as_ref() != Some(&user) {
                            match language::match_system(&client, account).await {
                                Ok(language) => {
                                    matched = language;
                                    settings::update(|s| s.language_checked_for = Some(user));
                                }
                                Err(e) => eprintln!("[language] couldn't match the system's: {e}"),
                            }
                        }
                    }
                    Ok::<_, ApiError>((client, account, matched))
                })
                .await;
            match result {
                Ok(Ok((client, account, matched))) => {
                    app.connected(client, account);
                    if let Some(language) = matched {
                        app.show_language_matched(&language);
                    }
                }
                Ok(Err(e)) => app.connect_failed(e),
                Err(e) => app.connect_failed(ApiError::Unexpected { status: 0, body: e.to_string() }),
            }
        });
    }

    fn show_language_matched(self: &Rc<Self>, language: &still_rest::Language) {
        let weak = Rc::downgrade(self);
        let change: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(app) = weak.upgrade() {
                app.set_message("", None);
                app.show_profile();
            }
        });
        let text = format!("Your Calm account is now set to {}, to match this device.", language.title);
        self.set_message(&text, Some(("Change", change)));
    }

    fn connected(self: &Rc<Self>, client: Client, account: Option<Account>) {
        let first = self.state.borrow().client.is_none();
        {
            let mut state = self.state.borrow_mut();
            state.fresh_sign_in = false;
            state.client = Some(client.clone());
            if account.is_some() {
                state.account = account;
            }
        }
        self.player.set_client(Some(client.clone()));
        art::set_client(Some(client));
        favorites::load();
        self.update_sidebar();
        self.set_message("", None);
        self.top.set_visible_child_name("main");
        if first {
            self.show_section(0);
            self.split_view.set_show_content(false);
            if self.player.is_loaded() {
                self.show_player();
            }
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(DEVICE_REFRESH, move || {
            let Some(app) = weak.upgrade() else { return };
            app.state.borrow_mut().retry = None;
            let session = app.state.borrow().session.clone();
            if let Some(session) = session {
                app.connect(session);
            }
        });
        self.state.borrow_mut().retry = Some(id);
    }

    fn connect_failed(self: &Rc<Self>, error: ApiError) {
        let had_client = self.state.borrow().client.is_some();
        let fresh = std::mem::take(&mut self.state.borrow_mut().fresh_sign_in);
        if error.needs_sign_in() {
            self.state.borrow_mut().client = None;
            art::set_client(None);
            favorites::clear();
            self.player.stop();
            self.player.set_client(None);
            self.hide_player();
            self.top.set_visible_child_name("auth");
            if fresh {
                eprintln!("[still] new session rejected: {error}");
                self.auth.set_visible_child_name("welcome");
                let retry: Rc<dyn Fn()> = {
                    let weak = Rc::downgrade(self);
                    Rc::new(move || {
                        if let Some(app) = weak.upgrade() {
                            app.set_message("", None);
                            app.open_sign_in();
                        }
                    })
                };
                self.set_message(
                    &format!("Signed in, but Calm rejected the new session ({error})."),
                    Some(("Try Again", retry)),
                );
            } else {
                self.set_message("Calm ended the session. Sign in again to continue.", None);
                self.open_sign_in();
            }
            return;
        }
        let retry: Rc<dyn Fn()> = {
            let weak = Rc::downgrade(self);
            Rc::new(move || {
                let Some(app) = weak.upgrade() else { return };
                let session = app.state.borrow().session.clone();
                if let Some(session) = session {
                    app.set_message("Connecting…", None);
                    app.connect(session);
                }
            })
        };
        // The current client's cookies may be valid.
        if !had_client {
            self.top.set_visible_child_name("auth");
            self.auth.set_visible_child_name("offline");
        }
        match &error {
            ApiError::Unreachable(_) => {
                eprintln!("[still] {error}");
                self.offline_page.set_description(Some("Check your connection."));
                self.set_message("Couldn't reach Calm. Trying again in 30 seconds.", Some(("Retry Now", retry.clone())));
                let weak = Rc::downgrade(self);
                let id = glib::timeout_add_local_once(RETRY_DELAY, move || {
                    if let Some(app) = weak.upgrade() {
                        app.state.borrow_mut().retry = None;
                        retry();
                    }
                });
                self.state.borrow_mut().retry = Some(id);
            }
            _ => {
                self.offline_page.set_description(None);
                self.set_message(&error.to_string(), Some(("Retry", retry)));
            }
        }
    }

    fn open_sign_in(self: &Rc<Self>) {
        self.cancel_retry();
        self.top.set_visible_child_name("auth");
        self.auth.set_visible_child_name("loading");
        let app = self.clone();
        glib::spawn_future_local(async move {
            let prefill = match runtime().spawn(secrets::load_credentials()).await {
                Ok(Ok(creds)) => creds,
                _ => None,
            };
            let weak = Rc::downgrade(&app);
            let web_view = sign_in::build(DEFAULT_USER_AGENT, prefill, move |harvest| {
                if let Some(app) = weak.upgrade() {
                    app.signed_in(harvest);
                }
            });
            app.close_sign_in();
            app.sign_in_box.append(&web_view);
            app.cancel_button.set_visible(true);
            app.auth.set_visible_child_name("sign-in");
        });
    }

    fn close_sign_in(&self) {
        while let Some(child) = self.sign_in_box.first_child() {
            self.sign_in_box.remove(&child);
        }
        self.cancel_button.set_visible(false);
    }

    fn signed_in(self: &Rc<Self>, harvest: sign_in::Harvest) {
        self.close_sign_in();
        let device_id = self
            .state
            .borrow()
            .session
            .as_ref()
            .map(|s| s.device_id.clone())
            .unwrap_or_else(Session::new_device_id);
        let session = Session { token: harvest.token, user_id: harvest.user_id, device_id };
        self.state.borrow_mut().fresh_sign_in = true;
        self.connect(session.clone());
        let credentials: Option<Credentials> = harvest.credentials;
        let app = self.clone();
        glib::spawn_future_local(async move {
            let saved = runtime()
                .spawn(async move {
                    secrets::save_session(&session).await?;
                    if let Some(creds) = credentials {
                        secrets::save_credentials(&creds).await?;
                    }
                    Ok::<_, oo7::Error>(())
                })
                .await;
            match saved {
                Ok(Ok(())) => {}
                Ok(Err(e)) => app.set_message(&format!("Signed in, but couldn't save to the keyring: {e}"), None),
                Err(e) => app.set_message(&format!("Signed in, but couldn't save to the keyring: {e}"), None),
            }
        });
    }

    pub fn logout(self: &Rc<Self>) {
        self.cancel_retry();
        self.player.stop();
        self.player.set_client(None);
        self.hide_player();
        {
            let mut state = self.state.borrow_mut();
            state.client = None;
            state.session = None;
            state.account = None;
        }
        art::set_client(None);
        favorites::clear();
        self.scenery.forget_list();
        self.scenery.update();
        self.close_sign_in();
        self.top.set_visible_child_name("auth");
        self.auth.set_visible_child_name("welcome");
        self.set_message("Logging out…", None);
        let app = self.clone();
        glib::spawn_future_local(async move {
            match runtime().spawn(secrets::delete_all()).await {
                Ok(Ok(())) => app.set_message("Logged out. Your Calm session and password were removed from this device.", None),
                Ok(Err(e)) => app.set_message(&format!("Logged out, but couldn't clear the keyring: {e}"), None),
                Err(e) => app.set_message(&format!("Logged out, but couldn't clear the keyring: {e}"), None),
            }
        });
    }
}
