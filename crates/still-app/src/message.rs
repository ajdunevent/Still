use gtk::prelude::*;

thread_local! {
    static SOURCE: adw::Banner = adw::Banner::builder().use_markup(false).build();
}

pub fn source() -> adw::Banner {
    SOURCE.with(Clone::clone)
}

/// A banner that mirrors `source`, for each page to place under its header bar.
pub fn banner() -> adw::Banner {
    let source = source();
    let banner = adw::Banner::builder().use_markup(false).build();
    for property in ["title", "button-label", "revealed"] {
        source.bind_property(property, &banner, property).sync_create().build();
    }
    banner.connect_button_clicked(move |_| source.emit_by_name::<()>("button-clicked", &[]));
    banner
}
