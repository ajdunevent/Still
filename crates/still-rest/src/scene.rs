use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct Scene {
    pub id: String,
    pub title: String,
    pub video_url: String,
    pub sound_url: Option<String>,
    pub still_url: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ScenesResponse {
    scenes: Vec<RawScene>,
}

#[derive(Deserialize)]
struct RawScene {
    id: String,
    #[serde(default)]
    title: String,
    video: Option<RawFile>,
    audio: Option<RawFile>,
    image: Option<RawFile>,
}

#[derive(Deserialize)]
struct RawFile {
    url: String,
}

impl ScenesResponse {
    pub(crate) fn into_scenes(self) -> Vec<Scene> {
        self.scenes
            .into_iter()
            .filter_map(|s| {
                Some(Scene {
                    id: s.id,
                    title: s.title,
                    video_url: s.video?.url,
                    sound_url: s.audio.map(|a| a.url),
                    still_url: s.image.map(|i| i.url),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::ScenesResponse;

    #[test]
    fn skips_scenes_without_a_video() {
        let json = r#"{"scenes":[
            {"id":"a","title":"A","video":{"url":"https://assets.calm.com/a.mp4"},"audio":{"url":"https://assets.calm.com/a.m4a"}},
            {"id":"b","title":"B"}
        ],"static_scenes":[]}"#;
        let scenes = serde_json::from_str::<ScenesResponse>(json).unwrap().into_scenes();
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].sound_url.as_deref(), Some("https://assets.calm.com/a.m4a"));
        assert!(scenes[0].still_url.is_none());
    }
}
