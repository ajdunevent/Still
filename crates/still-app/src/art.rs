use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use gtk::{gdk, glib, prelude::*};
use still_rest::Client;
use tokio::sync::Semaphore;

use crate::runtime;

thread_local! {
    static CLIENT: RefCell<Option<Client>> = const { RefCell::new(None) };
    static CACHE: RefCell<HashMap<String, gdk::Texture>> = RefCell::new(HashMap::new());
    static WAITING: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Picture>>>> = RefCell::new(HashMap::new());
}

fn fetch_limit() -> &'static Semaphore {
    static LIMIT: OnceLock<Semaphore> = OnceLock::new();
    LIMIT.get_or_init(|| Semaphore::new(6))
}

pub fn set_client(client: Option<Client>) {
    CLIENT.with(|c| *c.borrow_mut() = client);
}

const RETRIES: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10), Duration::from_secs(20)];
const WANTED: &str = "still-art-url";

/// An earlier load may finish late.
fn wanted(picture: &gtk::Picture, url: &str) -> bool {
    // SAFETY: set only in `load`, with this type.
    unsafe { picture.data::<String>(WANTED).is_some_and(|u| u.as_ref() == url) }
}

async fn fetch(client: &Client, url: &str) -> Option<Vec<u8>> {
    let (client, url) = (client.clone(), url.to_string());
    runtime()
        .spawn(async move {
            let _permit = fetch_limit().acquire().await.ok()?;
            client.fetch_bytes(&url).await.ok()
        })
        .await
        .ok()
        .flatten()
}

pub fn load(picture: &gtk::Picture, url: impl Into<Option<String>>) {
    let Some(url) = url.into() else {
        // SAFETY: read back only in `wanted`, with this type.
        unsafe { picture.set_data(WANTED, String::new()) };
        picture.set_paintable(None::<&gdk::Paintable>);
        return;
    };
    if !wanted(picture, &url) {
        picture.set_paintable(None::<&gdk::Paintable>);
    }
    // SAFETY: read back only in `wanted`, with this type.
    unsafe { picture.set_data(WANTED, url.clone()) };
    if let Some(texture) = CACHE.with(|c| c.borrow().get(&url).cloned()) {
        picture.set_paintable(Some(&texture));
        return;
    }
    let already_loading = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        let entry = w.entry(url.clone()).or_default();
        entry.push(picture.downgrade());
        entry.len() > 1
    });
    if already_loading {
        return;
    }
    let Some(client) = CLIENT.with(|c| c.borrow().clone()) else { return };
    glib::spawn_future_local(async move {
        let mut bytes = fetch(&client, &url).await;
        for wait in RETRIES {
            if bytes.is_some() {
                break;
            }
            glib::timeout_future(wait).await;
            let needed = WAITING.with(|w| w.borrow().get(&url).is_some_and(|p| p.iter().any(|p| p.upgrade().is_some())));
            if !needed {
                break;
            }
            bytes = fetch(&client, &url).await;
        }
        let waiting = WAITING.with(|w| w.borrow_mut().remove(&url)).unwrap_or_default();
        let Some(bytes) = bytes else { return };
        let Ok(texture) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) else { return };
        for picture in waiting.iter().filter_map(|w| w.upgrade()).filter(|p| wanted(p, &url)) {
            picture.set_paintable(Some(&texture));
        }
        CACHE.with(|c| c.borrow_mut().insert(url, texture));
    });
}

pub fn forget(picture: &gtk::Picture) {
    // SAFETY: read back only in `wanted`, with this type.
    unsafe { picture.set_data(WANTED, String::new()) };
}

pub async fn texture(url: String) -> Option<gdk::Texture> {
    if let Some(texture) = CACHE.with(|c| c.borrow().get(&url).cloned()) {
        return Some(texture);
    }
    let client = CLIENT.with(|c| c.borrow().clone())?;
    let bytes = fetch(&client, &url).await?;
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()?;
    CACHE.with(|c| c.borrow_mut().insert(url, texture.clone()));
    Some(texture)
}

pub fn picture(width: i32, height: i32) -> gtk::Picture {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .width_request(width)
        .height_request(height)
        .css_classes(["art"])
        .overflow(gtk::Overflow::Hidden)
        .build();
    picture.set_can_shrink(true);
    picture
}

/// A `Picture` asks for its image's natural size.
pub fn framed(picture: &gtk::Picture, width: i32, height: i32) -> gtk::Widget {
    let inner = adw::Clamp::builder()
        .orientation(gtk::Orientation::Vertical)
        .maximum_size(height)
        .tightening_threshold(height)
        .child(picture)
        .build();
    adw::Clamp::builder()
        .maximum_size(width)
        .tightening_threshold(width)
        .child(&inner)
        .valign(gtk::Align::Center)
        .build()
        .upcast()
}
