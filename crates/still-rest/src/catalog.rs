use serde_json::Value;

use crate::model::Art;

#[derive(Clone, Debug)]
pub struct Feed {
    pub id: String,
    pub title: Option<String>,
    pub image: Option<Art>,
    pub packs: Vec<Pack>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Display {
    Carousel,
    BannerCarousel,
    RoundedCarousel,
    Banner,
    Row,
    /// Has no items. Links to the list.
    Link,
    Paragraph,
    Grid,
    Other(String),
}

impl Display {
    fn parse(s: &str) -> Self {
        match s {
            "carousel" => Display::Carousel,
            "banner-carousel" => Display::BannerCarousel,
            "rounded-carousel" => Display::RoundedCarousel,
            "banner" => Display::Banner,
            "row" => Display::Row,
            "link" => Display::Link,
            "paragraph" => Display::Paragraph,
            "grid" => Display::Grid,
            other => Display::Other(other.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pack {
    pub id: Option<String>,
    pub title: Option<String>,
    pub pack_class: Option<String>,
    pub display: Display,
    pub items: Vec<Item>,
    pub total: Option<u64>,
    pub has_more: bool,
}

impl Pack {
    pub fn has_full_list(&self) -> bool {
        self.pack_class.is_some()
            && (self.display == Display::Link || self.total.is_some_and(|t| t > self.items.len() as u64))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Guide { guide_id: String, program_id: Option<String> },
    Program { program_id: String },
    Feed { feed_id: String },
    Pack { pack_class: String },
    Narrator { narrator_id: String },
    Url { url: String },
    Text { text: String },
    Other(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: ItemKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub narrator: Option<String>,
    pub content_type: Option<String>,
    pub is_video: bool,
    pub duration: Option<f64>,
    pub image: Option<Art>,
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

pub(crate) fn art_from(v: Option<&Value>) -> Option<Art> {
    let v = v?;
    let id = s(v, "id")?;
    let extension = s(v, "url")
        .and_then(|u| u.rsplit_once('.').map(|(_, e)| e.to_string()))
        .unwrap_or_else(|| "jpeg".into());
    let colors: Vec<String> = v
        .get("dominant_colors")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Some(Art { id, extension, colors: crate::model::color_pair(&colors) })
}

impl Item {
    pub(crate) fn parse(v: &Value) -> Self {
        let kind_name = s(v, "type").unwrap_or_default();
        let kind = match kind_name.as_str() {
            "guide" => match s(v, "guide_id") {
                Some(guide_id) => ItemKind::Guide { guide_id, program_id: s(v, "program_id") },
                None => ItemKind::Other(kind_name.clone()),
            },
            "program" => s(v, "program_id").map(|program_id| ItemKind::Program { program_id }).unwrap_or(ItemKind::Other(kind_name.clone())),
            "feed" => s(v, "feed_id").map(|feed_id| ItemKind::Feed { feed_id }).unwrap_or(ItemKind::Other(kind_name.clone())),
            "pack" => s(v, "pack_class").map(|pack_class| ItemKind::Pack { pack_class }).unwrap_or(ItemKind::Other(kind_name.clone())),
            "narrator" => s(v, "narrator_id").map(|narrator_id| ItemKind::Narrator { narrator_id }).unwrap_or(ItemKind::Other(kind_name.clone())),
            "url" => s(v, "url").map(|url| ItemKind::Url { url }).unwrap_or(ItemKind::Other(kind_name.clone())),
            "text" => s(v, "text").map(|text| ItemKind::Text { text }).unwrap_or(ItemKind::Other(kind_name.clone())),
            _ => ItemKind::Other(kind_name.clone()),
        };
        let subtitle = s(v, "subtitle").or_else(|| s(v, "promotional_text"));
        Item {
            kind,
            title: s(v, "title").unwrap_or_default(),
            subtitle,
            narrator: s(v, "narrator_name"),
            content_type: s(v, "content_type"),
            is_video: s(v, "asset_type").as_deref() == Some("video"),
            duration: v.get("duration").and_then(Value::as_f64),
            image: art_from(v.get("image")),
        }
    }
}

impl Pack {
    pub(crate) fn parse(v: &Value) -> Self {
        let all = v.get("items").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        // Calm's server sends check-ins, which its web app leaves out.
        let items: Vec<Item> =
            all.iter().filter(|i| s(i, "type").as_deref() != Some("check_in")).map(Item::parse).collect();
        let dropped = (all.len() - items.len()) as u64;
        let display = Display::parse(&s(v, "display_type").unwrap_or_default());
        // Paragraph packs are named in content_description ("Biography").
        let title = s(v, "title").or_else(|| (display == Display::Paragraph).then(|| s(v, "content_description")).flatten());
        Pack {
            id: s(v, "id"),
            title,
            pack_class: s(v, "pack_class"),
            display,
            items,
            total: v.get("total_item_number").and_then(Value::as_u64).map(|t| t.saturating_sub(dropped)),
            has_more: v.get("has_more").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

impl Feed {
    pub(crate) fn parse(v: &Value) -> Option<Self> {
        let feed = v.get("feed").unwrap_or(v);
        Some(Feed {
            id: s(feed, "id")?,
            title: s(feed, "title"),
            image: art_from(feed.get("image")),
            packs: feed
                .get("packs")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(Pack::parse).collect())
                .unwrap_or_default(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct SearchFilter {
    pub id: String,
    pub title: String,
    pub options: Vec<(String, String)>,
}

pub(crate) fn parse_filters(v: &Value) -> Vec<SearchFilter> {
    v.get("filters")
        .and_then(Value::as_array)
        .map(|filters| {
            filters
                .iter()
                .filter_map(|f| {
                    Some(SearchFilter {
                        id: s(f, "id")?,
                        title: s(f, "title").unwrap_or_default(),
                        options: f
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|o| {
                                o.iter()
                                    .filter_map(|o| Some((s(o, "id").or_else(|| s(o, "value"))?, s(o, "title").or_else(|| s(o, "label"))?)))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn parse_terms(v: &Value) -> Vec<String> {
    v.get("terms")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|t| s(t, "term").map(|t| t.trim().to_string())).collect())
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub name: Option<String>,
    pub email: Option<String>,
    /// Calm doesn't say whether this was chosen or is the default.
    pub language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct Language {
    pub code: String,
    pub title: String,
    pub is_active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Stats {
    pub current_streak: u64,
    pub maximum_streak: u64,
    pub total_distinct_days: u64,
    pub total_sessions: u64,
    /// Seconds.
    pub total_duration: f64,
}

pub(crate) fn parse_account(v: &Value) -> Account {
    let u = v.get("user").unwrap_or(v);
    Account { name: s(u, "name"), email: s(u, "email"), language: s(u, "language") }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct PlayReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Local time with offset, as the web app sends it.
    pub logged_at: String,
    pub guide_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guide_variant_id: Option<String>,
    pub program_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_variant_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_id: Option<String>,
    pub was_completed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_feed_items() {
        let json = r#"{"feed":{"id":"home-web","packs":[
            {"id":"p1","title":"Mix","pack_class":"c","display_type":"carousel","total_item_number":9,"has_more":true,"items":[
                {"type":"guide","guide_id":"g","program_id":"p","title":"T","asset_type":"video","image":{"id":"i","url":"https://assets.calm.com/i.png"}},
                {"type":"feed","feed_id":"collection-x","title":"F"},
                {"type":"pack","pack_class":"k","title":"P"},
                {"type":"narrator","narrator_id":"n","title":"N"},
                {"type":"url","url":"https://example.com","title":"U"},
                {"type":"check_in","title":"C"},
                {"type":"mystery","title":"M"}
            ]},
            {"title":"All","pack_class":"all","display_type":"link","total_item_number":5,"items":[]}
        ]}}"#;
        let feed = Feed::parse(&serde_json::from_str(json).unwrap()).unwrap();
        let items = &feed.packs[0].items;
        assert!(matches!(&items[0].kind, ItemKind::Guide { guide_id, program_id: Some(p) } if guide_id == "g" && p == "p"));
        assert!(items[0].is_video);
        assert_eq!(items[0].image.as_ref().unwrap().extension, "png");
        assert!(matches!(&items[1].kind, ItemKind::Feed { feed_id } if feed_id == "collection-x"));
        assert!(matches!(&items[2].kind, ItemKind::Pack { .. }));
        assert!(matches!(&items[3].kind, ItemKind::Narrator { .. }));
        assert!(matches!(&items[4].kind, ItemKind::Url { .. }));
        assert_eq!(items.len(), 6, "the check-in is left out");
        assert_eq!(feed.packs[0].total, Some(8));
        assert_eq!(items[5].kind, ItemKind::Other("mystery".into()));
        assert!(feed.packs[0].has_full_list());
        assert_eq!(feed.packs[1].display, Display::Link);
        assert!(feed.packs[1].has_full_list());
    }

    #[test]
    fn parses_stats() {
        let json = r#"{"total_sessions":12,"total_duration":15134,"maximum_streak":4,"total_distinct_days":5,
            "streaks":[{"start_day":"2024-04-09","end_day":"2024-04-12","is_current":false,"length":4}],
            "current_streak":1,"is_todays_only_session":false}"#;
        let stats: Stats = serde_json::from_str(json).unwrap();
        assert_eq!(
            stats,
            Stats { current_streak: 1, maximum_streak: 4, total_distinct_days: 5, total_sessions: 12, total_duration: 15134.0 }
        );
    }

    #[test]
    fn play_report_matches_web_shape() {
        let report = PlayReport {
            duration: Some(3600.5),
            logged_at: "2026-12-21T11:04:43-06:00".into(),
            guide_id: "g".into(),
            guide_variant_id: Some("gv".into()),
            program_id: "p".into(),
            program_variant_id: None,
            pack_id: None,
            scene_id: None,
            was_completed: true,
        };
        let json = serde_json::to_value([&report]).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{
                "duration": 3600.5,
                "logged_at": "2026-12-21T11:04:43-06:00",
                "guide_id": "g",
                "guide_variant_id": "gv",
                "program_id": "p",
                "was_completed": true
            }])
        );
    }
}
