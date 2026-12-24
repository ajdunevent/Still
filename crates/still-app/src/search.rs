use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use still_rest::SearchFilter;

use crate::browse::{search_title, SEARCH_ROW};
use crate::App;

struct SearchPage {
    entry: gtk::SearchEntry,
    category: gtk::DropDown,
    duration: gtk::DropDown,
    filters: RefCell<Vec<SearchFilter>>,
    stack: gtk::Stack,
    results: gtk::Box,
    trending: gtk::FlowBox,
    status: adw::StatusPage,
    generation: Cell<u64>,
    task: RefCell<Option<glib::JoinHandle<()>>>,
}

fn dropdown(any: &str) -> gtk::DropDown {
    let model = gtk::StringList::new(&[any]);
    gtk::DropDown::builder().model(&model).build()
}

impl SearchPage {
    fn option_id(&self, dropdown: &gtk::DropDown, filter_id: &str) -> String {
        let index = dropdown.selected() as usize;
        if index == 0 {
            return String::new();
        }
        self.filters
            .borrow()
            .iter()
            .find(|f| f.id == filter_id)
            .and_then(|f| f.options.get(index - 1))
            .map(|(id, _)| id.clone())
            .unwrap_or_default()
    }
}

impl App {
    pub fn open_search(self: &Rc<Self>) {
        self.sidebar.set_current(SEARCH_ROW);
        self.sidebar.chosen();
        self.hide_player();
        self.split_view.set_show_content(true);
        if let Some(page) = self.nav.find_page("search") {
            self.nav.pop_to_page(&page);
            // SAFETY: set below with this type.
            if let Some(s) = unsafe { page.data::<Rc<SearchPage>>("still-search") } {
                let s = unsafe { s.as_ref() };
                s.entry.grab_focus();
            }
            return;
        }
        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Search Calm")
            .hexpand(true)
            .search_delay(400)
            .build();
        let category = dropdown("Any Category");
        let duration = dropdown("Any Length");
        let filters_row = gtk::Box::builder().spacing(12).build();
        filters_row.append(&category);
        filters_row.append(&duration);

        let trending = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(6)
            .row_spacing(6)
            .max_children_per_line(6)
            .valign(gtk::Align::Start)
            .build();
        let trending_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
        trending_box.append(&gtk::Label::builder().label("Trending").xalign(0.0).css_classes(["title-4"]).build());
        trending_box.append(&trending);

        let spinner = gtk::Spinner::builder().spinning(true).halign(gtk::Align::Center).width_request(32).height_request(32).build();
        let results = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        let status = adw::StatusPage::builder().icon_name("system-search-symbolic").title("No Results").build();
        let stack = gtk::Stack::builder().vhomogeneous(false).build();
        stack.add_named(&trending_box, Some("trending"));
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&results, Some("results"));
        stack.add_named(&status, Some("empty"));

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        body.append(&filters_row);
        body.append(&stack);
        let scroller = crate::browse::scrolled(&adw::Clamp::builder().maximum_size(900).child(&body).build());

        let header = adw::HeaderBar::builder().title_widget(&entry).build();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&crate::message::banner());
        toolbar.set_content(Some(&scroller));
        let page = adw::NavigationPage::builder().title(search_title(&self.language())).tag("search").child(&toolbar).build();

        let search = Rc::new(SearchPage {
            entry: entry.clone(),
            category: category.clone(),
            duration: duration.clone(),
            filters: RefCell::new(Vec::new()),
            stack,
            results,
            trending,
            status,
            generation: Cell::new(0),
            task: RefCell::new(None),
        });
        // SAFETY: read back only with this type.
        unsafe { page.set_data("still-search", search.clone()) };

        {
            let (app, s) = (Rc::downgrade(self), Rc::downgrade(&search));
            entry.connect_search_changed(move |_| {
                if let (Some(app), Some(s)) = (app.upgrade(), s.upgrade()) {
                    app.run_search(&s);
                }
            });
        }
        for dd in [&category, &duration] {
            let (app, s) = (Rc::downgrade(self), Rc::downgrade(&search));
            dd.connect_selected_notify(move |_| {
                if let (Some(app), Some(s)) = (app.upgrade(), s.upgrade()) {
                    app.run_search(&s);
                }
            });
        }

        self.nav.replace(&[page]);
        entry.grab_focus();
        self.load_search_extras(search);
    }

    fn load_search_extras(self: &Rc<Self>, search: Rc<SearchPage>) {
        let Some(client) = self.client() else { return };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let other = client.clone();
            let filters = still_core::retry::persist(move || {
                let client = client.clone();
                async move { client.search_filters().await }
            });
            let trending = still_core::retry::persist(move || {
                let client = other.clone();
                async move { client.trending_searches().await }
            });
            let (filters, trending) = futures_util::join!(filters, trending);
            if let Ok(filters) = filters {
                for f in &filters {
                    let dd = match f.id.as_str() {
                        "category" => &search.category,
                        "duration" => &search.duration,
                        _ => continue,
                    };
                    if let Some(model) = dd.model().and_downcast::<gtk::StringList>() {
                        for (_, title) in &f.options {
                            model.append(title);
                        }
                    }
                }
                *search.filters.borrow_mut() = filters;
            }
            for term in trending.unwrap_or_default() {
                let chip = gtk::Button::builder().label(&term).halign(gtk::Align::Start).css_classes(["pill", "small"]).build();
                let (entry, weak) = (search.entry.clone(), weak.clone());
                chip.connect_clicked(move |_| {
                    if weak.upgrade().is_some() {
                        entry.set_text(&term);
                    }
                });
                search.trending.append(&chip);
            }
        });
    }

    fn run_search(self: &Rc<Self>, search: &Rc<SearchPage>) {
        let query = search.entry.text().trim().to_string();
        let generation = search.generation.get() + 1;
        search.generation.set(generation);
        if query.is_empty() {
            search.stack.set_visible_child_name("trending");
            return;
        }
        let Some(client) = self.client() else { return };
        let category = search.option_id(&search.category, "category");
        let duration = search.option_id(&search.duration, "duration");
        search.stack.set_visible_child_name("loading");
        let holder = search;
        let (app, search) = (self.clone(), search.clone());
        let task = glib::spawn_future_local(async move {
            let request = move || {
                let (client, query, category, duration) =
                    (client.clone(), query.clone(), category.clone(), duration.clone());
                async move { client.search(&query, &category, &duration).await }
            };
            let result = still_core::retry::persist(request).await;
            if search.generation.get() != generation {
                return;
            }
            match result {
                Ok(pack) => {
                    while let Some(child) = search.results.first_child() {
                        search.results.remove(&child);
                    }
                    if pack.items.is_empty() {
                        search.status.set_title("No Results");
                        search.status.set_description(None);
                        search.stack.set_visible_child_name("empty");
                    } else {
                        search.results.append(&app.item_list(&pack.items, pack.id.as_deref(), true));
                        search.stack.set_visible_child_name("results");
                    }
                }
                Err(e) => {
                    app.handle_api_error(&e);
                    search.status.set_title("Couldn't Search");
                    search.status.set_description(Some(&glib::markup_escape_text(&crate::browse::describe(&e))));
                    search.stack.set_visible_child_name("empty");
                }
            }
        });
        if let Some(old) = holder.task.replace(Some(task)) {
            old.abort();
        }
    }
}
