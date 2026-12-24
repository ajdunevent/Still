use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, glib};

const FADE_MS: u32 = 250;
pub const ART_OPACITY: f64 = 0.20;
const BLUR_SIZE: usize = 250;
/// In texels.
const BLUR_RADIUS: usize = 14;
const BLUR_PASSES: usize = 3;
const SCRIM_TOP: f32 = 0.10;
const SCRIM_BOTTOM: f32 = 0.10;
pub const SCRIM_MEAN: f64 = ((SCRIM_TOP + SCRIM_BOTTOM) / 2.0) as f64;

struct Crossfade {
    stack: gtk::Stack,
    pictures: [gtk::Picture; 2],
    next: std::cell::Cell<usize>,
    shown: std::cell::Cell<bool>,
}

impl Crossfade {
    fn new() -> Self {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(FADE_MS)
            .hexpand(true)
            .vexpand(true)
            .can_target(false)
            .build();
        stack.add_named(&gtk::Box::new(gtk::Orientation::Vertical, 0), Some("empty"));
        let pictures = [0, 1].map(|i| {
            let picture = gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Cover)
                .can_shrink(true)
                .hexpand(true)
                .vexpand(true)
                .build();
            stack.add_named(&picture, Some(&format!("p{i}")));
            picture
        });
        stack.set_visible_child_name("empty");
        Self { stack, pictures, next: std::cell::Cell::new(0), shown: std::cell::Cell::new(false) }
    }

    /// A fade to or from the empty page shows the desktop behind the window.
    fn show(&self, texture: Option<&gdk::Texture>) {
        let fade = self.shown.get() && texture.is_some();
        self.stack.set_transition_type(if fade {
            gtk::StackTransitionType::Crossfade
        } else {
            gtk::StackTransitionType::None
        });
        self.shown.set(texture.is_some());
        match texture {
            Some(texture) => {
                let index = self.next.get();
                self.pictures[index].set_paintable(Some(texture));
                self.stack.set_visible_child_name(&format!("p{index}"));
                self.next.set(1 - index);
            }
            None => self.stack.set_visible_child_name("empty"),
        }
    }
}

struct Instance {
    color: Crossfade,
    scrim: gtk::Picture,
    art: Crossfade,
}

fn scrim_texture() -> gdk::Texture {
    const ROWS: usize = 64;
    let mut bytes = Vec::with_capacity(ROWS * 4);
    for row in 0..ROWS {
        let alpha = SCRIM_TOP + (SCRIM_BOTTOM - SCRIM_TOP) * row as f32 / (ROWS - 1) as f32;
        bytes.extend_from_slice(&[0, 0, 0, (alpha * 255.0).round() as u8]);
    }
    gdk::MemoryTexture::new(1, ROWS as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from_owned(bytes), 4).upcast()
}

#[derive(Default)]
struct State {
    instances: Vec<Weak<Instance>>,
    color: Option<gdk::Texture>,
    art: Option<gdk::Texture>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static ART_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn refresh(instance: &Instance, state: &State) {
    instance.color.show(state.color.as_ref());
    instance.scrim.set_visible(state.color.is_some());
    instance.art.show(if state.color.is_some() { state.art.as_ref() } else { None });
}

fn refresh_all() {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.instances.retain(|weak| weak.strong_count() > 0);
        for instance in state.instances.iter().filter_map(Weak::upgrade) {
            refresh(&instance, &state);
        }
    });
}

pub fn wrap(child: &impl IsA<gtk::Widget>, scene: &impl IsA<gtk::Widget>) -> gtk::Widget {
    let scrim = gtk::Picture::builder()
        .paintable(&scrim_texture())
        .content_fit(gtk::ContentFit::Fill)
        .can_shrink(true)
        .can_target(false)
        .visible(false)
        .build();
    let instance = Rc::new(Instance { color: Crossfade::new(), scrim, art: Crossfade::new() });
    instance.art.stack.set_opacity(ART_OPACITY);

    let overlay = gtk::Overlay::builder().overflow(gtk::Overflow::Hidden).build();
    overlay.set_child(Some(&instance.color.stack));
    overlay.add_overlay(&instance.art.stack);
    overlay.add_overlay(&instance.scrim);
    overlay.add_overlay(scene);
    overlay.add_overlay(child);
    overlay.set_measure_overlay(child, true);

    STATE.with(|state| {
        let mut state = state.borrow_mut();
        refresh(&instance, &state);
        state.instances.push(Rc::downgrade(&instance));
    });
    // SAFETY: never read back.
    unsafe { overlay.set_data("still-backdrop", instance) };
    overlay.upcast()
}

pub fn set_color(color: Option<(u8, u8, u8)>) {
    let texture = color.map(|(r, g, b)| {
        let bytes = glib::Bytes::from_owned([b, g, r, 255u8]);
        gdk::MemoryTexture::new(1, 1, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, 4).upcast()
    });
    STATE.with(|state| state.borrow_mut().color = texture);
    refresh_all();
}

pub fn set_art(url: Option<String>) {
    let generation = ART_GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    let Some(url) = url else {
        STATE.with(|state| state.borrow_mut().art = None);
        refresh_all();
        return;
    };
    glib::spawn_future_local(async move {
        let texture = crate::art::texture(url).await.and_then(|t| blur(&t));
        if ART_GENERATION.with(std::cell::Cell::get) != generation {
            return;
        }
        STATE.with(|state| state.borrow_mut().art = texture);
        refresh_all();
    });
}

fn blur(texture: &gdk::Texture) -> Option<gdk::Texture> {
    let (width, height) = (texture.width() as usize, texture.height() as usize);
    if width == 0 || height == 0 {
        return None;
    }
    let stride = width * 4;
    let mut data = vec![0u8; stride * height];
    texture.download(&mut data, stride);

    let n = BLUR_SIZE;
    let mut small = vec![0f32; n * n * 4];
    for y in 0..n {
        let (y0, y1) = (y * height / n, ((y + 1) * height / n).max(y * height / n + 1));
        for x in 0..n {
            let (x0, x1) = (x * width / n, ((x + 1) * width / n).max(x * width / n + 1));
            let mut sum = [0f32; 4];
            for sy in y0..y1.min(height) {
                for sx in x0..x1.min(width) {
                    let at = sy * stride + sx * 4;
                    for c in 0..4 {
                        sum[c] += f32::from(data[at + c]);
                    }
                }
            }
            let count = ((y1.min(height) - y0) * (x1.min(width) - x0)).max(1) as f32;
            for c in 0..4 {
                small[(y * n + x) * 4 + c] = sum[c] / count;
            }
        }
    }

    let mut scratch = vec![0f32; n * n * 4];
    for _ in 0..BLUR_PASSES {
        box_pass(&small, &mut scratch, n, true);
        box_pass(&scratch, &mut small, n, false);
    }

    let bytes: Vec<u8> = small.iter().map(|v| v.round().clamp(0.0, 255.0) as u8).collect();
    let bytes = glib::Bytes::from_owned(bytes);
    Some(gdk::MemoryTexture::new(n as i32, n as i32, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, n * 4).upcast())
}

fn box_pass(source: &[f32], target: &mut [f32], n: usize, horizontal: bool) {
    let window = (BLUR_RADIUS * 2 + 1) as f32;
    for line in 0..n {
        for c in 0..4 {
            let at = |i: isize| {
                let i = i.clamp(0, n as isize - 1) as usize;
                let (x, y) = if horizontal { (i, line) } else { (line, i) };
                source[(y * n + x) * 4 + c]
            };
            let mut sum: f32 = (-(BLUR_RADIUS as isize)..=BLUR_RADIUS as isize).map(at).sum();
            for i in 0..n {
                let (x, y) = if horizontal { (i, line) } else { (line, i) };
                target[(y * n + x) * 4 + c] = sum / window;
                sum += at(i as isize + BLUR_RADIUS as isize + 1) - at(i as isize - BLUR_RADIUS as isize);
            }
        }
    }
}
