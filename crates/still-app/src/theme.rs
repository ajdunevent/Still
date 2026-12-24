//! A GNOME session's accent color can override `APPLICATION` priority, so the provider uses
//! `USER`. Reloading it empty can leave stale computed styles.

use std::cell::RefCell;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::backdrop;

pub const THEMED_WIDGET_NAME: &str = "still-themed-window";
pub const ACTION: &str = "theme-mode";

const CARD_VEIL: f64 = 0.10;
/// WCAG 1.4.11.
const MIN_COMPONENT_CONTRAST: f64 = 3.0;
/// WCAG 1.4.3.
const MIN_TEXT_CONTRAST: f64 = 4.5;

const MODES: [&str; 4] = ["system", "dark", "fancy", "light"];

fn config_file_path() -> Option<std::path::PathBuf> {
    let mut dir = glib::user_config_dir();
    dir.push("still");
    std::fs::create_dir_all(&dir).ok()?;
    dir.push("theme-mode");
    Some(dir)
}

pub fn load_mode() -> String {
    config_file_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        // The Scene theme was called Dynamic, then Fancy.
        .map(|s| s.trim().replace("dynamic", "fancy"))
        .filter(|m| MODES.contains(&m.as_str()))
        .unwrap_or_else(|| "system".into())
}

fn save_mode(mode: &str) {
    if let Some(path) = config_file_path() {
        if let Err(e) = std::fs::write(path, mode) {
            eprintln!("[theme] couldn't save the theme mode: {e}");
        }
    }
}

pub fn apply_color_scheme(mode: &str) {
    adw::StyleManager::default().set_color_scheme(match mode {
        "dark" => adw::ColorScheme::ForceDark,
        "light" => adw::ColorScheme::ForceLight,
        _ => adw::ColorScheme::Default,
    });
}

pub fn new_action(on_change: impl Fn(&str) + 'static) -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(ACTION, None, &load_mode().to_variant());
    action.connect_change_state(move |action, state| {
        let Some(mode) = state.and_then(|s| s.get::<String>()) else { return };
        action.set_state(&mode.to_variant());
        apply_color_scheme(&mode);
        save_mode(&mode);
        on_change(&mode);
    });
    action
}

pub fn action() -> Option<gio::SimpleAction> {
    gio::Application::default().and_then(|a| a.lookup_action(ACTION)).and_downcast()
}

pub fn mode() -> String {
    action().and_then(|a| a.state()).and_then(|s| s.get()).unwrap_or_default()
}

thread_local! {
    static PROVIDER: gtk::CssProvider = gtk::CssProvider::new();
    static APPLIED: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

pub fn clear() {
    if APPLIED.with(|a| a.borrow_mut().take()).is_none() {
        return;
    }
    backdrop::set_color(None);
    backdrop::set_art(None);
    PROVIDER.with(|provider| {
        provider.load_from_string("");
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_remove_provider_for_display(&display, provider);
        }
    });
}

/// `colors` is `(lighter, darker)`.
pub fn apply(colors: &(String, String), art_url: Option<String>) {
    let (Some(light), Some(base)) = (parse_hex_rgb(&colors.0), parse_hex_rgb(&colors.1)) else {
        clear();
        return;
    };
    if APPLIED.with(|a| a.borrow().as_ref() == Some(colors)) {
        return;
    }
    APPLIED.with(|a| *a.borrow_mut() = Some(colors.clone()));
    backdrop::set_color(Some(base));
    backdrop::set_art(art_url);

    let (r, g, b) = base;
    let darken = |c: u8| (c as f64 * (1.0 - backdrop::SCRIM_MEAN)).round() as u8;
    let shown = (darken(r), darken(g), darken(b));
    let shown_luminance = relative_luminance(shown);
    let mix = |c: u8, toward: f64| ((c as f64 * (1.0 - backdrop::ART_OPACITY) + toward * backdrop::ART_OPACITY) * (1.0 - backdrop::SCRIM_MEAN)).round() as u8;
    let extremes = [
        relative_luminance((mix(r, 255.0), mix(g, 255.0), mix(b, 255.0))),
        relative_luminance((mix(r, 0.0), mix(g, 0.0), mix(b, 0.0))),
    ];
    let is_light = 0.299 * shown.0 as f64 + 0.587 * shown.1 as f64 + 0.114 * shown.2 as f64 > 140.0;
    let (fg_r, fg_g, fg_b) = if is_light { (26u8, 26u8, 26u8) } else { (240u8, 240u8, 240u8) };
    let fg_hex = format!("#{fg_r:02x}{fg_g:02x}{fg_b:02x}");

    let (view_r, view_g, view_b) = blend(base, is_light, 0.06);
    let popover = blend(base, true, 0.10);

    let accent = if contrast_ratio(relative_luminance(light), shown_luminance) >= MIN_COMPONENT_CONTRAST {
        light
    } else {
        blend(base, !is_light, 0.35)
    };
    let accent_luminance = relative_luminance(accent);
    let accent_fg = if contrast_ratio(accent_luminance, 1.0) >= contrast_ratio(accent_luminance, relative_luminance((26, 26, 26))) {
        "#ffffff"
    } else {
        "#1a1a1a"
    };
    let accent_hex = hex(accent);
    let text_hex = hex(readable_on(accent, &extremes, !is_light));
    let dim = dim_opacity((fg_r, fg_g, fg_b), &[
        (mix(r, 255.0), mix(g, 255.0), mix(b, 255.0)),
        (mix(r, 0.0), mix(g, 0.0), mix(b, 0.0)),
    ]);

    let destructive = destructive_color_for(shown);
    let destructive_css = match destructive {
        Some((d, dfg)) => {
            let d = hex(d);
            format!("--destructive-bg-color: {d}; --destructive-color: {d}; --destructive-fg-color: {dfg}; ")
        }
        None => String::new(),
    };
    let destructive_rule = match destructive {
        Some((d, dfg)) => {
            let lighter = dfg == "#ffffff";
            format!(
                "#{THEMED_WIDGET_NAME} button.destructive-action {{ background-image: none; background-color: {}; \
                 color: {dfg}; box-shadow: none; border: none; }} \
                 #{THEMED_WIDGET_NAME} button.destructive-action:hover {{ background-color: {}; }} \
                 #{THEMED_WIDGET_NAME} button.destructive-action:active {{ background-color: {}; }}",
                hex(d),
                hex(blend(d, lighter, 0.10)),
                hex(blend(d, lighter, 0.20)),
            )
        }
        None => format!(
            "#{THEMED_WIDGET_NAME} button.destructive-action {{ background: none; color: {fg_hex}; \
             box-shadow: none; border: 1px solid {fg_hex}; }}"
        ),
    };
    let popover_hex = hex(popover);
    let clear = format!("rgba({r}, {g}, {b}, 0)");
    let css = format!(
        "#{THEMED_WIDGET_NAME} {{ \
            --window-bg-color: {clear}; --window-fg-color: {fg_hex}; \
            --view-bg-color: rgba({view_r}, {view_g}, {view_b}, 0); --view-fg-color: {fg_hex}; \
            --headerbar-bg-color: {clear}; --headerbar-fg-color: {fg_hex}; --headerbar-backdrop-color: {clear}; \
            --popover-bg-color: {popover_hex}; --popover-fg-color: {fg_hex}; \
            --card-bg-color: rgba({fg_r}, {fg_g}, {fg_b}, {CARD_VEIL}); --card-fg-color: {fg_hex}; \
            --sidebar-bg-color: {clear}; --sidebar-backdrop-color: {clear}; --sidebar-fg-color: {fg_hex}; \
            --dim-opacity: {:.0}%; \
            --accent-bg-color: {accent_hex}; --accent-fg-color: {accent_fg}; --accent-color: {accent_hex}; \
            {destructive_css}\
        }} \
        {destructive_rule} \
        #{THEMED_WIDGET_NAME} .sidebar-drawer.floating {{ background-color: {popover_hex}; }} \
        #{THEMED_WIDGET_NAME} .dim-label, #{THEMED_WIDGET_NAME} .dimmed {{ opacity: {dim}; }} \
        #{THEMED_WIDGET_NAME} button.byline label {{ color: {text_hex}; opacity: 1; }}",
        dim * 100.0,
    );
    PROVIDER.with(|provider| {
        provider.load_from_string(&css);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_remove_provider_for_display(&display, provider);
            gtk::style_context_add_provider_for_display(&display, provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
        }
    });
}

fn readable_on(color: (u8, u8, u8), backgrounds: &[f64], lighter: bool) -> (u8, u8, u8) {
    (0..=20)
        .map(|step| blend(color, lighter, step as f64 * 0.05))
        .find(|c| backgrounds.iter().all(|b| contrast_ratio(relative_luminance(*c), *b) >= MIN_TEXT_CONTRAST))
        .unwrap_or(if lighter { (255, 255, 255) } else { (0, 0, 0) })
}

fn dim_opacity(fg: (u8, u8, u8), backgrounds: &[(u8, u8, u8)]) -> f64 {
    let over = |alpha: f64, (br, bg, bb): (u8, u8, u8)| {
        let c = |f: u8, b: u8| (f as f64 * alpha + b as f64 * (1.0 - alpha)).round() as u8;
        (c(fg.0, br), c(fg.1, bg), c(fg.2, bb))
    };
    (11..=20)
        .map(|step| step as f64 * 0.05)
        .find(|&alpha| {
            backgrounds.iter().all(|&b| contrast_ratio(relative_luminance(over(alpha, b)), relative_luminance(b)) >= MIN_TEXT_CONTRAST)
        })
        .unwrap_or(1.0)
}

fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some((channel(0)?, channel(2)?, channel(4)?))
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let linear = |c: u8| {
        let c = c as f64 / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn contrast_ratio(a: f64, b: f64) -> f64 {
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

fn destructive_color_for(window: (u8, u8, u8)) -> Option<((u8, u8, u8), &'static str)> {
    const RED: (u8, u8, u8) = (0xe0, 0x1b, 0x24);
    let window_luminance = relative_luminance(window);
    let reaches = |c: (u8, u8, u8)| contrast_ratio(relative_luminance(c), window_luminance) >= MIN_COMPONENT_CONTRAST;
    let candidate = if reaches(RED) {
        Some(RED)
    } else {
        (1..=20).map(|step| step as f64 * 0.05).find_map(|amount| {
            [blend(RED, true, amount), blend(RED, false, amount)].into_iter().find(|c| reaches(*c))
        })
    }?;
    let luminance = relative_luminance(candidate);
    let fg = if contrast_ratio(luminance, 1.0) >= contrast_ratio(luminance, relative_luminance((26, 26, 26))) {
        "#ffffff"
    } else {
        "#1a1a1a"
    };
    Some((candidate, fg))
}

fn blend((r, g, b): (u8, u8, u8), toward_white: bool, amount: f64) -> (u8, u8, u8) {
    let target = if toward_white { 255.0 } else { 0.0 };
    let c = |c: u8| (c as f64 + (target - c as f64) * amount).round().clamp(0.0, 255.0) as u8;
    (c(r), c(g), c(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex() {
        assert_eq!(parse_hex_rgb("#d939a4"), Some((0xd9, 0x39, 0xa4)));
        assert_eq!(parse_hex_rgb("6f1551"), Some((0x6f, 0x15, 0x51)));
        assert_eq!(parse_hex_rgb("#fff"), None);
    }

    #[test]
    fn dimmed_text_reaches_contrast() {
        let backgrounds = [(0x7e, 0x3d, 0x68), (0x50, 0x0f, 0x3a)];
        let alpha = dim_opacity((240, 240, 240), &backgrounds);
        assert!(alpha > 0.55 && alpha < 1.0, "{alpha}");
        assert_eq!(dim_opacity((240, 240, 240), &[(0, 0, 0)]), 0.55);
    }

    #[test]
    fn text_reaches_contrast() {
        let background = relative_luminance((0x64, 0x13, 0x49));
        let text = readable_on((0xd9, 0x39, 0xa4), &[background], true);
        assert!(contrast_ratio(relative_luminance(text), background) >= MIN_TEXT_CONTRAST);
    }
}
