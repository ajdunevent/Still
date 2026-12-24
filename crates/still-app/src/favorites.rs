use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::glib;
use still_rest::{ApiError, Client, Favorite};

use crate::runtime;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Program(String),
    Guide(String),
}

#[derive(Default)]
struct Store {
    favorites: HashSet<Target>,
    loaded: bool,
    loading: bool,
    sending: HashSet<Target>,
    hearts: Vec<Heart>,
    /// Bumped at logout to drop answers for the last account.
    generation: u64,
}

struct Heart {
    button: glib::WeakRef<gtk::Button>,
    target: Option<Target>,
}

pub struct Hooks {
    pub client: Box<dyn Fn() -> Option<Client>>,
    pub error: Box<dyn Fn(&ApiError)>,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::default();
    static HOOKS: RefCell<Option<Rc<Hooks>>> = const { RefCell::new(None) };
}

pub fn init(hooks: Hooks) {
    HOOKS.with(|h| *h.borrow_mut() = Some(Rc::new(hooks)));
}

fn hooks() -> Option<Rc<Hooks>> {
    HOOKS.with(|h| h.borrow().clone())
}

fn with<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    STORE.with(|s| f(&mut s.borrow_mut()))
}

pub fn heart(target: Option<Target>) -> gtk::Button {
    let button = gtk::Button::builder().valign(gtk::Align::Center).css_classes(["flat", "circular"]).build();
    with(|s| {
        s.hearts.retain(|h| h.button.upgrade().is_some());
        s.hearts.push(Heart { button: button.downgrade(), target: None });
    });
    button.connect_clicked(|button| {
        let target = with(|s| {
            s.hearts.iter().find(|h| h.button.upgrade().as_ref() == Some(button)).and_then(|h| h.target.clone())
        });
        if let Some(target) = target {
            toggle(target);
        }
    });
    set_target(&button, target);
    button
}

pub fn set_target(button: &gtk::Button, target: Option<Target>) {
    let load = with(|s| {
        let load = target.is_some() && !s.loaded && !s.loading;
        if let Some(heart) = s.hearts.iter_mut().find(|h| h.button.upgrade().as_ref() == Some(button)) {
            heart.target = target;
        }
        load
    });
    refresh();
    if load {
        self::load();
    }
}

fn refresh() {
    let hearts: Vec<(gtk::Button, bool, bool)> = with(|s| {
        s.hearts
            .iter()
            .filter_map(|h| {
                let on = h.target.as_ref().is_some_and(|t| s.favorites.contains(t));
                Some((h.button.upgrade()?, h.target.is_some() && s.loaded, on))
            })
            .collect()
    });
    for (button, active, on) in hearts {
        button.set_sensitive(active);
        button.set_icon_name(if on { "heart-filled-symbolic" } else { "heart-outline-symbolic" });
        button.set_tooltip_text(Some(if on { "Remove from Favorites" } else { "Add to Favorites" }));
    }
}

pub fn load() {
    let Some(client) = hooks().and_then(|h| (h.client)()) else { return };
    let generation = with(|s| {
        s.loading = true;
        s.generation
    });
    glib::spawn_future_local(async move {
        let result = runtime().spawn(async move { client.favorites().await }).await;
        if with(|s| s.generation) != generation {
            return;
        }
        with(|s| s.loading = false);
        match result {
            Ok(Ok(favorites)) => {
                let mut loaded: HashSet<Target> = favorites
                    .items
                    .into_iter()
                    .map(|f| match f {
                        Favorite::Program { id, .. } => Target::Program(id),
                        Favorite::Guide { id, .. } => Target::Guide(id),
                    })
                    .collect();
                with(|s| {
                    // What's being sent is newer than Calm's answer.
                    for target in &s.sending {
                        if s.favorites.contains(target) {
                            loaded.insert(target.clone());
                        } else {
                            loaded.remove(target);
                        }
                    }
                    s.favorites = loaded;
                    s.loaded = true;
                });
                refresh();
            }
            Ok(Err(e)) => eprintln!("[favorites] couldn't load: {e}"),
            Err(e) => eprintln!("[favorites] couldn't load: {e}"),
        }
    });
}

fn set(target: &Target, on: bool) {
    with(|s| {
        if on {
            s.favorites.insert(target.clone());
        } else {
            s.favorites.remove(target);
        }
    });
    refresh();
}

fn toggle(target: Target) {
    let on = !with(|s| s.favorites.contains(&target));
    set(&target, on);
    // One at a time per item, or quick clicks can arrive out of order.
    if !with(|s| s.sending.insert(target.clone())) {
        return;
    }
    let generation = with(|s| s.generation);
    glib::spawn_future_local(async move {
        loop {
            let on = with(|s| s.favorites.contains(&target));
            let Some(hooks) = hooks() else { return };
            let Some(client) = (hooks.client)() else { return };
            let sent = target.clone();
            let result = runtime()
                .spawn(async move {
                    match &sent {
                        Target::Program(id) => client.set_program_favorite(id, on).await,
                        Target::Guide(id) => client.set_guide_favorite(id, on).await,
                    }
                })
                .await
                .unwrap_or_else(|e| Err(ApiError::Unreachable(e.to_string())));
            if with(|s| s.generation) != generation {
                return;
            }
            match result {
                Ok(()) if with(|s| s.favorites.contains(&target)) != on => continue,
                Ok(()) => {
                    with(|s| s.sending.remove(&target));
                }
                Err(e) => {
                    with(|s| s.sending.remove(&target));
                    set(&target, !on);
                    (hooks.error)(&e);
                }
            }
            return;
        }
    });
}

pub fn is_sending() -> bool {
    with(|s| !s.sending.is_empty())
}

pub fn clear() {
    with(|s| {
        s.favorites.clear();
        s.sending.clear();
        s.loaded = false;
        s.loading = false;
        s.generation += 1;
    });
    refresh();
}
