use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::ApiError;

const ASSET_HOST: &str = "https://assets.calm.com";

#[derive(Clone, Debug)]
pub enum Favorite {
    Program { id: String, faved_at: String },
    /// A track. `Client::guide` returns its program with no other guides.
    Guide { id: String, faved_at: String },
}

impl Favorite {
    pub fn id(&self) -> &str {
        match self {
            Favorite::Program { id, .. } | Favorite::Guide { id, .. } => id,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Favorites {
    pub items: Vec<Favorite>,
    /// Entries with neither id, summarized by their field names and any `type` value.
    pub unsupported: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FavesResponse {
    faves: Vec<serde_json::Value>,
}

impl FavesResponse {
    pub(crate) fn into_favorites(self) -> Favorites {
        let mut out = Favorites::default();
        for entry in self.faves {
            let field = |k: &str| entry.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let faved_at = field("faved_at").unwrap_or_default();
            if let Some(id) = field("program_id") {
                out.items.push(Favorite::Program { id, faved_at });
            } else if let Some(id) = field("guide_id") {
                out.items.push(Favorite::Guide { id, faved_at });
            } else {
                out.unsupported.push(describe(&entry));
            }
        }
        out
    }
}

fn describe(entry: &serde_json::Value) -> String {
    let Some(obj) = entry.as_object() else { return entry.to_string() };
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let kind = ["type", "content_type", "item_type"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(|v| v.as_str()));
    match kind {
        Some(kind) => format!("{kind} {{{}}}", keys.join(", ")),
        None => format!("{{{}}}", keys.join(", ")),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Art {
    pub id: String,
    pub extension: String,
    /// Calm's `dominant_colors`, lighter then darker, as `#rrggbb`.
    pub colors: Option<(String, String)>,
}

#[derive(Clone, Copy, Debug)]
pub enum ArtSize {
    Thumb,
    List,
    Banner,
    Player,
}

impl ArtSize {
    fn path(self) -> &'static str {
        match self {
            ArtSize::Thumb => "128",
            ArtSize::List => "256",
            ArtSize::Banner => "384",
            ArtSize::Player => "512x512",
        }
    }
}

impl Art {
    pub fn url(&self, size: ArtSize) -> String {
        format!("{ASSET_HOST}/{}/{}.{}", size.path(), self.id, self.extension)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub id: String,
    pub variant_id: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub content_type: Option<String>,
    pub narrator: Option<String>,
    pub narrator_id: Option<String>,
    pub art: Option<Art>,
    pub backdrop: Option<Art>,
    pub guides: Vec<Guide>,
    pub mixes_with_scene: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Guide {
    pub id: String,
    pub variant_id: Option<String>,
    pub title: String,
    pub position: i64,
    pub duration: Option<Duration>,
    /// (id, name), when it differs from the program's.
    pub narrator: Option<(String, String)>,
    pub media_url: Url,
    pub fallback_url: Option<Url>,
    pub is_video: bool,
    pub shareable: bool,
}

impl Program {
    pub fn plays_through(&self) -> bool {
        matches!(self.content_type.as_deref(), Some("Playlist") | Some("Album"))
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ProgramResponse {
    program: RawProgram,
}

#[derive(Debug, Deserialize)]
struct RawProgram {
    id: String,
    variant_id: Option<String>,
    title: String,
    subtitle: Option<String>,
    description: Option<String>,
    content_type: Option<String>,
    narrator: Option<RawNarrator>,
    cell_image: Option<RawImage>,
    background_image: Option<RawImage>,
    meditation_type: Option<String>,
    metadata: Option<serde_json::Value>,
    #[serde(default)]
    guides: Vec<RawGuide>,
}

#[derive(Debug, Deserialize)]
struct RawNarrator {
    id: Option<String>,
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawImage {
    id: String,
    url: String,
    #[serde(default)]
    dominant_colors: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawGuide {
    id: String,
    variant_id: Option<String>,
    title: String,
    #[serde(default)]
    position: i64,
    #[serde(default)]
    is_trailer: bool,
    asset: Option<RawAsset>,
    #[serde(default)]
    assets: Vec<RawAsset>,
    capabilities: Option<RawCapabilities>,
    narrator_id: Option<String>,
    narrator_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawCapabilities {
    #[serde(default)]
    non_shareable: bool,
}

#[derive(Debug, Deserialize)]
struct RawAsset {
    content_type: String,
    url: String,
    duration: Option<f64>,
    #[serde(rename = "type")]
    kind: Option<String>,
    download_url: Option<String>,
}

impl RawAsset {
    fn is_video(&self) -> bool {
        self.kind.as_deref() == Some("video") || self.content_type.starts_with("video/")
    }
}

const AUDIO_PREFERENCE: [&str; 2] = ["audio/ogg", "audio/mp4"];

impl RawGuide {
    fn pick_asset(&self) -> Option<&RawAsset> {
        AUDIO_PREFERENCE
            .iter()
            .find_map(|ct| self.assets.iter().find(|a| a.content_type == *ct))
            .or(self.asset.as_ref())
            .or_else(|| self.assets.first())
    }
}

pub(crate) fn color_pair(colors: &[String]) -> Option<(String, String)> {
    match colors {
        [light, dark, ..] => Some((light.clone(), dark.clone())),
        _ => None,
    }
}

impl RawImage {
    fn to_art(&self) -> Art {
        let extension = self
            .url
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_string())
            .unwrap_or_else(|| "jpeg".into());
        Art { id: self.id.clone(), extension, colors: color_pair(&self.dominant_colors) }
    }
}

/// The web app's list. Sleep stories and music aren't on it.
const MIXES_WITH_SCENE: [&str; 8] =
    ["sequential", "freeform", "series", "hidden", "timer", "manual", "open_ended", "meditation"];

impl RawProgram {
    fn mixes_with_scene(&self) -> bool {
        match self.metadata.as_ref().and_then(|m| m.get("scene_sounds_override")).and_then(|v| v.as_str()) {
            Some("on") => true,
            Some("off") => false,
            _ => self.meditation_type.as_deref().is_some_and(|t| MIXES_WITH_SCENE.contains(&t)),
        }
    }
}

impl ProgramResponse {
    pub(crate) fn into_program(self) -> Result<Program, ApiError> {
        let raw = self.program;
        let mut guides = Vec::with_capacity(raw.guides.len());
        for g in raw.guides.iter().filter(|g| !g.is_trailer) {
            let Some(asset) = g.pick_asset() else { continue };
            let media_url = Url::parse(&asset.url)
                .map_err(|e| ApiError::Shape(format!("guide {} media url: {e}", g.id)))?;
            guides.push(Guide {
                id: g.id.clone(),
                variant_id: g.variant_id.clone(),
                title: g.title.clone(),
                position: g.position,
                narrator: g.narrator_id.clone().zip(g.narrator_name.clone()),
                duration: asset.duration.filter(|d| *d > 0.0).map(Duration::from_secs_f64),
                media_url,
                fallback_url: asset
                    .download_url
                    .as_deref()
                    .filter(|_| asset.is_video())
                    .and_then(|u| Url::parse(u).ok())
                    .filter(|u| u.as_str() != asset.url),
                is_video: asset.is_video(),
                shareable: !g.capabilities.as_ref().is_some_and(|c| c.non_shareable),
            });
        }
        // The API lists guides out of order.
        guides.sort_by_key(|g| g.position);
        let mixes_with_scene = raw.mixes_with_scene();
        Ok(Program {
            id: raw.id,
            variant_id: raw.variant_id,
            title: raw.title,
            subtitle: raw.subtitle,
            description: raw.description,
            content_type: raw.content_type,
            narrator_id: raw.narrator.as_ref().and_then(|n| n.id.clone()),
            narrator: raw.narrator.map(|n| n.name),
            backdrop: raw.background_image.as_ref().or(raw.cell_image.as_ref()).map(RawImage::to_art),
            art: raw.cell_image.or(raw.background_image).map(|i| i.to_art()),
            guides,
            mixes_with_scene,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{FavesResponse, Favorite, ProgramResponse};

    #[test]
    fn scene_sounds_follow_the_kind_of_program() {
        let mixes = |extra: &str| {
            let json = format!(r#"{{"program":{{"id":"p","title":"T","guides":[]{extra}}}}}"#);
            serde_json::from_str::<ProgramResponse>(&json).unwrap().into_program().unwrap().mixes_with_scene
        };
        assert!(mixes(r#","meditation_type":"series""#));
        assert!(!mixes(r#","meditation_type":"music""#));
        assert!(mixes(r#","meditation_type":"music","metadata":{"scene_sounds_override":"on"}"#));
        assert!(!mixes(r#","meditation_type":"series","metadata":{"scene_sounds_override":"off"}"#));
        assert!(!mixes(""));
    }

    #[test]
    fn sorts_faves_by_kind() {
        let json = r#"{"faves":[
            {"program_id":"BRfICgcQwS","faved_at":"2023-11-05T04:57:49.194Z"},
            {"guide_id":"abc","faved_at":"2024-01-01T00:00:00Z"},
            {"scene_id":"x","type":"scene","faved_at":"2024-01-01T00:00:00Z"}
        ],"cursor":"1"}"#;
        let resp: FavesResponse = serde_json::from_str(json).unwrap();
        let faves = resp.into_favorites();
        assert!(matches!(faves.items[0], Favorite::Program { .. }));
        assert!(matches!(&faves.items[1], Favorite::Guide { id, .. } if id == "abc"));
        assert_eq!(faves.unsupported, vec!["scene {faved_at, scene_id, type}".to_string()]);
    }
}
