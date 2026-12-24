use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::App;

pub const PROFILE: &str = "profile";
pub const PREFERENCES: &str = "preferences";
pub const ABOUT: &str = "about";

fn is_own(page: &adw::NavigationPage) -> bool {
    page.tag().is_some_and(|tag| [PROFILE, PREFERENCES, ABOUT].contains(&tag.as_str()))
}

pub fn link_row(title: &str, subtitle: &str, url: &'static str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).subtitle(subtitle).activatable(true).build();
    row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
    row.connect_activated(move |row| {
        let window = row.root().and_downcast::<gtk::Window>();
        let row = row.clone();
        gtk::UriLauncher::new(url).launch(window.as_ref(), gio::Cancellable::NONE, move |result| {
            if let Err(e) = result {
                eprintln!("[link] couldn't open the browser: {e}");
                row.set_subtitle("Couldn't open your browser");
            }
        });
    });
    row
}

impl App {
    pub fn open_own_page(self: &Rc<Self>, tag: &str, title: &str, build: impl FnOnce() -> adw::PreferencesPage) {
        if self.nav.visible_page().and_then(|p| p.tag()).as_deref() != Some(tag) {
            let header = adw::HeaderBar::new();
            let view = adw::ToolbarView::new();
            view.add_top_bar(&header);
            view.add_top_bar(&crate::message::banner());
            view.set_content(Some(&build()));
            let page = adw::NavigationPage::builder().title(title).tag(tag).child(&view).build();
            if self.split_view.is_collapsed() {
                self.nav.replace(&[page]);
            } else if self.nav.visible_page().is_some_and(|p| is_own(&p)) {
                let mut pages: Vec<_> = self.nav_pages().into_iter().filter(|p| !is_own(p)).collect();
                pages.push(page);
                self.nav.replace(&pages);
            } else {
                self.nav.push(&page);
            }
        }
        self.sidebar.chosen();
        self.hide_player();
        self.split_view.set_show_content(true);
    }

    fn nav_pages(&self) -> Vec<adw::NavigationPage> {
        self.nav.navigation_stack().iter::<glib::Object>().flatten().filter_map(|o| o.downcast().ok()).collect()
    }

    pub fn replace_browsed(&self, page: adw::NavigationPage) {
        let pages = self.nav_pages();
        match pages.last().filter(|p| is_own(p)) {
            Some(_) if pages.len() == 1 => {}
            Some(own) => self.nav.replace(&[page, own.clone()]),
            None => self.nav.replace(&[page]),
        }
    }

    pub fn sync_sidebar(&self) {
        let own = self.nav.visible_page().filter(is_own).and_then(|p| p.tag());
        self.sidebar.show_current(own.as_deref());
    }
}
