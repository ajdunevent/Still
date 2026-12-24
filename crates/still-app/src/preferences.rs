use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use crate::{art, browse, scene, settings, theme, App};

const THEMES: [(&str, &str); 4] = [("system", "System"), ("light", "Light"), ("dark", "Dark"), ("fancy", "Scene")];
const CHOICE_WIDTH: i32 = 240;
const CHOICE_HEIGHT: i32 = 135;

fn switch(title: &str, subtitle: &str, active: bool, changed: impl Fn(bool) + 'static) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().title(title).subtitle(subtitle).active(active).build();
    row.connect_active_notify(move |row| changed(row.is_active()));
    row
}

fn on_theme_change(widget: &impl IsA<gtk::Widget>, f: impl Fn() + 'static) {
    let Some(action) = theme::action() else { return };
    let handler = action.connect_notify_local(Some("state"), move |_, _| f());
    let handler = RefCell::new(Some(handler));
    widget.connect_destroy(move |_| {
        if let Some(handler) = handler.take() {
            action.disconnect(handler);
        }
    });
}

fn appearance(app: &Rc<App>) -> adw::PreferencesGroup {
    let names: Vec<&str> = THEMES.iter().map(|(_, name)| *name).collect();
    let row = adw::ComboRow::builder().title("Theme").model(&gtk::StringList::new(&names)).build();
    let show = {
        let row = row.downgrade();
        move || {
            let index = THEMES.iter().position(|(mode, _)| *mode == theme::mode()).unwrap_or(0);
            if let Some(row) = row.upgrade() {
                row.set_selected(index as u32);
            }
        }
    };
    show();
    row.connect_selected_notify(|row| {
        let Some((mode, _)) = THEMES.get(row.selected() as usize) else { return };
        if theme::mode() != *mode {
            if let Some(action) = theme::action() {
                action.change_state(&mode.to_variant());
            }
        }
    });
    on_theme_change(&row, show);
    let group = adw::PreferencesGroup::builder().title("Appearance").build();
    group.add(&row);
    let weak = Rc::downgrade(app);
    group.add(&switch(
        "Dynamic",
        "Allow content to override the theme.",
        settings::get().dynamic_theme,
        move |on| {
            settings::update(|s| s.dynamic_theme = on);
            if let Some(app) = weak.upgrade() {
                app.refresh_theme();
            }
        },
    ));
    group
}

fn show_when_sized(scroller: &gtk::ScrolledWindow, child: &gtk::ToggleButton) {
    let handler: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
    let (weak, slot) = (child.downgrade(), handler.clone());
    let id = scroller.hadjustment().connect_changed(move |adj| {
        // It changes a few times before the page is laid out.
        if adj.page_size() < CHOICE_WIDTH as f64 || adj.upper() <= adj.page_size() {
            return;
        }
        if let Some(id) = slot.take() {
            adj.disconnect(id);
        }
        let (weak, adj) = (weak.clone(), adj.clone());
        glib::timeout_add_local_once(Duration::ZERO, move || {
            let Some(child) = weak.upgrade() else { return };
            let Some(bounds) = child.parent().and_then(|strip| child.compute_bounds(&strip)) else { return };
            adj.set_value((bounds.x() + bounds.width() / 2.0) as f64 - adj.page_size() / 2.0);
        });
    });
    handler.replace(Some(id));
}

fn choices(app: &Rc<App>, header: &gtk::Box) -> gtk::ScrolledWindow {
    let status = gtk::Label::builder().label("Loading…").xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
    let strip = gtk::Box::builder().spacing(6).build();
    strip.append(&status);
    let scroller = gtk::ScrolledWindow::builder()
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hscrollbar_policy(gtk::PolicyType::External)
        .child(&strip)
        .build();
    browse::carousel_controls(header, &scroller);

    let choices = scroller.clone();
    let weak = Rc::downgrade(app);
    app.scenery.list(move |result| {
        let Some(app) = weak.upgrade() else { return };
        let scenes = match result {
            Ok(scenes) => scenes,
            Err(e) => {
                status.set_label(&format!("Couldn't load the scenes: {e}"));
                return;
            }
        };
        strip.remove(&status);
        let chosen = app.scenery.chosen();
        let preview = app.scenery.preview();
        let mut group: Option<gtk::ToggleButton> = None;
        for scene in scenes {
            let picture = art::picture(CHOICE_WIDTH, CHOICE_HEIGHT);
            art::load(&picture, scene.still_url.clone());
            let title = gtk::Label::builder()
                .label(&scene.title)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(1)
                .hexpand(true)
                .css_classes(["caption"])
                .build();
            let tile = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).width_request(CHOICE_WIDTH).build();
            let screen = gtk::Overlay::builder().child(&art::framed(&picture, CHOICE_WIDTH, CHOICE_HEIGHT)).build();
            tile.append(&screen);
            tile.append(&title);
            let button = gtk::ToggleButton::builder()
                .child(&tile)
                .css_classes(["flat", "scene-choice"])
                .build();
            button.set_group(group.as_ref());
            group.get_or_insert_with(|| button.clone());
            if scene.id == chosen {
                button.set_active(true);
                screen.add_overlay(&preview);
                show_when_sized(&scroller, &button);
            }
            let (weak, preview) = (Rc::downgrade(&app), preview.clone());
            button.connect_toggled(move |button| {
                if !button.is_active() {
                    return;
                }
                if let Some(old) = preview.parent().and_downcast::<gtk::Overlay>() {
                    old.remove_overlay(&preview);
                }
                screen.add_overlay(&preview);
                settings::update(|s| s.scene_id = Some(scene.id.clone()));
                if let Some(app) = weak.upgrade() {
                    app.refresh_theme();
                }
            });
            strip.append(&button);
        }
    });
    choices
}

fn scenes(app: &Rc<App>) -> [adw::PreferencesGroup; 2] {
    let arrows = gtk::Box::builder().build();
    let picker = adw::PreferencesGroup::builder().title("Scenes").header_suffix(&arrows).build();
    let strip = adw::Bin::new();
    picker.add(&strip);

    let update = {
        let weak = Rc::downgrade(app);
        move || {
            if let Some(app) = weak.upgrade() {
                app.scenery.update();
            }
        }
    };
    let options = adw::PreferencesGroup::new();
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.05);
    volume.set_draw_value(false);
    volume.set_hexpand(true);
    volume.set_width_request(120);
    volume.set_value(settings::get().scene_volume);
    let volume_row = adw::ActionRow::builder().title("Scene Volume").css_classes(["volume-row"]).build();
    volume_row.add_suffix(&volume);
    volume_row.set_visible(settings::get().scene_sound);
    volume.connect_value_changed({
        let update = update.clone();
        move |scale| {
            settings::update(|s| s.scene_volume = scale.value());
            update();
        }
    });
    options.add(&switch("Sound", "Play the scene's sound (if provided), including under select meditations.", settings::get().scene_sound, {
        let (update, volume_row) = (update.clone(), volume_row.clone());
        move |on| {
            settings::update(|s| s.scene_sound = on);
            volume_row.set_visible(on);
            update();
        }
    }));
    options.add(&volume_row);
    options.add(&switch("Animate", "Show the scene as a video instead of a still picture.", settings::get().scene_animate, {
        let update = update.clone();
        move |on| {
            settings::update(|s| s.scene_animate = on);
            update();
        }
    }));
    options.add(&switch("Show Scene When Idle", "Fade out everything else after 15 seconds.", settings::get().scene_when_idle, {
        let update = update.clone();
        move |on| {
            settings::update(|s| s.scene_when_idle = on);
            update();
        }
    }));

    let show = {
        let (weak, picker_weak, options, strip) =
            (Rc::downgrade(app), picker.downgrade(), options.clone(), strip.clone());
        move || {
            let (Some(app), Some(picker)) = (weak.upgrade(), picker_weak.upgrade()) else { return };
            let on = scene::is_on();
            if on && strip.child().is_none() {
                strip.set_child(Some(&choices(&app, &arrows)));
            }
            picker.set_visible(on);
            options.set_visible(on);
        }
    };
    show();
    on_theme_change(&picker, show);
    [picker, options]
}

pub fn page(app: &Rc<App>) -> adw::PreferencesPage {
    let playback = adw::PreferencesGroup::builder().title("Playback").build();
    playback.add(&switch(
        "Enable Background Play",
        "Keep playing audio content when the window is closed.",
        settings::get().enable_background_play,
        |on| settings::update(|s| s.enable_background_play = on),
    ));
    let page = adw::PreferencesPage::new();
    page.add(&appearance(app));
    for group in scenes(app) {
        page.add(&group);
    }
    page.add(&playback);
    page
}
