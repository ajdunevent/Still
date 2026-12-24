use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use still_rest::{Language, Stats};

use crate::{pages, runtime, App};

const ACCOUNT_SETTINGS_URL: &str = "https://accounts.calm.com";

fn format_time(seconds: f64) -> String {
    let minutes = (seconds.max(0.0) / 60.0) as u64;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn format_days(n: u64) -> String {
    if n == 1 { "1 day".into() } else { format!("{n} days") }
}

struct Remote {
    group: adw::PreferencesGroup,
    status: adw::ActionRow,
    spinner: gtk::Spinner,
    retry: gtk::Button,
}

impl Remote {
    fn new(group: adw::PreferencesGroup) -> Rc<Self> {
        let status = adw::ActionRow::new();
        let spinner = gtk::Spinner::builder().valign(gtk::Align::Center).build();
        let retry = gtk::Button::builder().label("Try Again").valign(gtk::Align::Center).build();
        status.add_suffix(&spinner);
        status.add_suffix(&retry);
        group.add(&status);
        Rc::new(Self { group, status, spinner, retry })
    }

    fn loading(&self) {
        self.status.set_title("Loading…");
        self.status.set_subtitle("");
        self.spinner.set_visible(true);
        self.spinner.set_spinning(true);
        self.retry.set_visible(false);
    }

    fn fail(&self, title: &str, error: &str) {
        self.status.set_title(title);
        self.status.set_subtitle(&glib::markup_escape_text(error));
        self.spinner.set_visible(false);
        self.spinner.set_spinning(false);
        self.retry.set_visible(true);
    }

    fn done(&self) {
        self.group.remove(&self.status);
    }
}

fn add_stats(group: &adw::PreferencesGroup, stats: &Stats) {
    for (title, value) in [
        ("Current Streak", format_days(stats.current_streak)),
        ("Longest Streak", format_days(stats.maximum_streak)),
        ("Mindful Days", stats.total_distinct_days.to_string()),
        ("Sessions", stats.total_sessions.to_string()),
        ("Mindful Time", format_time(stats.total_duration)),
    ] {
        let row = adw::ActionRow::builder().title(title).build();
        row.add_suffix(&gtk::Label::builder().label(value).css_classes(["numeric"]).build());
        group.add(&row);
    }
}

impl App {
    pub fn show_profile(self: &Rc<Self>) {
        self.open_own_page(pages::PROFILE, "Profile", || self.profile_page());
    }

    fn profile_page(self: &Rc<Self>) -> adw::PreferencesPage {
        let account = self.account();
        let page = adw::PreferencesPage::new();

        let who = adw::PreferencesGroup::new();
        let identity = adw::ActionRow::builder().use_markup(false).build();
        match (account.name, account.email) {
            (Some(name), email) => {
                identity.set_title(&name);
                identity.set_subtitle(email.as_deref().unwrap_or_default());
            }
            (None, email) => identity.set_title(email.as_deref().unwrap_or("Calm Account")),
        }
        identity.add_prefix(&gtk::Image::from_icon_name("avatar-default-symbolic"));
        who.add(&identity);
        page.add(&who);

        let stats = adw::PreferencesGroup::builder().title("My Stats").build();
        page.add(&stats);
        self.load_stats(Remote::new(stats));

        let calm = adw::PreferencesGroup::builder().title("Calm").build();
        calm.add(&pages::link_row(
            "Account Settings",
            "Change your name, email, and password in your browser",
            ACCOUNT_SETTINGS_URL,
        ));
        page.add(&calm);
        self.load_languages(Remote::new(calm));

        let logout = gtk::Button::builder()
            .label("Log Out")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "destructive-action"])
            .build();
        let weak = Rc::downgrade(self);
        logout.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.logout();
            }
        });
        let leave = adw::PreferencesGroup::new();
        leave.add(&logout);
        page.add(&leave);
        page
    }

    fn load_stats(self: &Rc<Self>, remote: Rc<Remote>) {
        let Some(client) = self.client() else { return };
        remote.loading();
        let app = self.clone();
        glib::spawn_future_local(async move {
            let error = match runtime().spawn(async move { client.stats().await }).await {
                Ok(Ok(stats)) => {
                    remote.done();
                    add_stats(&remote.group, &stats);
                    return;
                }
                Ok(Err(e)) => {
                    app.handle_api_error(&e);
                    e.to_string()
                }
                Err(e) => e.to_string(),
            };
            remote.fail("Couldn't Load Your Stats", &error);
            app.retry_once(&remote, App::load_stats);
        });
    }

    fn load_languages(self: &Rc<Self>, remote: Rc<Remote>) {
        let Some(client) = self.client() else { return };
        remote.loading();
        let app = self.clone();
        glib::spawn_future_local(async move {
            let error = match runtime().spawn(async move { client.languages().await }).await {
                Ok(Ok(languages)) => {
                    remote.done();
                    remote.group.add(&app.language_row(languages));
                    return;
                }
                Ok(Err(e)) => {
                    app.handle_api_error(&e);
                    e.to_string()
                }
                Err(e) => e.to_string(),
            };
            remote.fail("Couldn't Load the Languages", &error);
            app.retry_once(&remote, App::load_languages);
        });
    }

    fn retry_once(self: &Rc<Self>, remote: &Rc<Remote>, load: fn(&Rc<App>, Rc<Remote>)) {
        let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
        let (app, weak, slot) = (Rc::downgrade(self), Rc::downgrade(remote), handler.clone());
        let id = remote.retry.connect_clicked(move |button| {
            if let Some(id) = slot.take() {
                button.disconnect(id);
            }
            if let (Some(app), Some(remote)) = (app.upgrade(), weak.upgrade()) {
                load(&app, remote);
            }
        });
        handler.replace(Some(id));
    }

    fn language_row(self: &Rc<Self>, languages: Vec<Language>) -> adw::ComboRow {
        const SUBTITLE: &str = "For Calm's content, on all your devices";
        let titles: Vec<&str> = languages.iter().map(|l| l.title.as_str()).collect();
        let active = languages.iter().position(|l| l.is_active).map_or(gtk::INVALID_LIST_POSITION, |i| i as u32);
        let row = adw::ComboRow::builder()
            .title("Language")
            .subtitle(SUBTITLE)
            .model(&gtk::StringList::new(&titles))
            .selected(active)
            .build();
        let current = Cell::new(active);
        let current = Rc::new(current);
        let weak = Rc::downgrade(self);
        row.connect_selected_notify(move |row| {
            let selected = row.selected();
            if selected == current.get() {
                return;
            }
            let (Some(app), Some(language)) = (weak.upgrade(), languages.get(selected as usize)) else { return };
            let Some(client) = app.client() else { return };
            let code = language.code.clone();
            row.set_sensitive(false);
            row.set_subtitle("Changing…");
            let (row, current) = (row.clone(), current.clone());
            glib::spawn_future_local(async move {
                let sent = code.clone();
                let result = runtime().spawn(async move { client.set_language(&sent).await }).await;
                match result {
                    Ok(Ok(())) => {
                        current.set(selected);
                        row.set_subtitle(SUBTITLE);
                        app.language_changed(&code);
                    }
                    failed => {
                        row.set_subtitle("Couldn't change the language");
                        row.set_selected(current.get());
                        match failed {
                            Ok(Err(e)) => {
                                eprintln!("[profile] couldn't change the language: {e}");
                                app.handle_api_error(&e);
                            }
                            Err(e) => eprintln!("[profile] couldn't change the language: {e}"),
                            Ok(Ok(())) => unreachable!(),
                        }
                    }
                }
                row.set_sensitive(true);
            });
        });
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_time() {
        assert_eq!(format_time(0.0), "0 min");
        assert_eq!(format_time(119.0), "1 min");
        assert_eq!(format_time(7200.0), "2 h");
        assert_eq!(format_time(15134.0), "4 h 12 min");
    }
}
