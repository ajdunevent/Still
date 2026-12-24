use adw::prelude::*;

use crate::pages::link_row;

fn note(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder().label(text).wrap(true).justify(gtk::Justification::Center).margin_top(12).css_classes([class]).build()
}

pub fn page() -> adw::PreferencesPage {
    let identity = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    identity.append(&gtk::Image::builder().icon_name(crate::APP_ID).pixel_size(128).build());
    identity.append(&gtk::Label::builder().label("Still").css_classes(["title-1"]).build());
    identity.append(&gtk::Label::new(Some("Still contributors")));
    identity.append(&gtk::Label::builder().label(env!("CARGO_PKG_VERSION")).css_classes(["dim-label", "numeric"]).build());
    identity.append(&note("Still your mind. An unofficial Calm client for Linux.", "body"));
    let about = adw::PreferencesGroup::new();
    about.add(&identity);

    let links = adw::PreferencesGroup::new();
    links.add(&link_row("Website", "", "https://dev.dunevent.net/aj/Still"));
    links.add(&link_row("Report an Issue", "", "https://dev.dunevent.net/aj/Still/issues"));
    links.add(&link_row("Donate", "", "https://dunevent.net/donate"));

    let legal = adw::PreferencesGroup::builder().title("Legal").build();
    legal.add(&link_row(
        "GNU General Public License, version 3 or later",
        "© 2026 Still contributors. Still comes with absolutely no warranty.",
        "https://www.gnu.org/licenses/gpl-3.0.html",
    ));
    legal.add(&note("Not affiliated with, authorized by, sponsored by, or endorsed by Calm.com, Inc.", "dim-label"));

    let page = adw::PreferencesPage::new();
    page.add(&about);
    page.add(&links);
    page.add(&legal);
    page
}
