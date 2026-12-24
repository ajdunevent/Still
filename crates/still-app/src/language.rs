use gtk::glib;
use still_rest::{Account, ApiError, Client, Language};

/// Reported by Calm for accounts with no language chosen.
pub const DEFAULT: &str = "en";

fn preferred<'a>(system: &[String], offered: &'a [Language]) -> Option<&'a Language> {
    system.iter().find_map(|name| {
        let name = name.split(['.', '@']).next().unwrap_or_default();
        let (language, region) = name.split_once('_').unwrap_or((name, ""));
        // Calm's Chinese is Traditional.
        if language == "zh" && !["TW", "HK", "MO"].contains(&region) {
            return None;
        }
        offered.iter().find(|l| l.code == language)
    })
}

pub async fn match_system(client: &Client, account: &mut Account) -> Result<Option<Language>, ApiError> {
    if account.language.as_deref() != Some(DEFAULT) {
        return Ok(None);
    }
    let system: Vec<String> = glib::language_names().iter().map(|n| n.to_string()).collect();
    if system.first().is_none_or(|n| n.starts_with(DEFAULT)) {
        return Ok(None);
    }
    let offered = client.languages().await?;
    let Some(language) = preferred(&system, &offered).filter(|l| l.code != DEFAULT) else { return Ok(None) };
    client.set_language(&language.code).await?;
    account.language = Some(language.code.clone());
    Ok(Some(language.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(system: &[&str]) -> Option<String> {
        let offered: Vec<Language> = ["en", "fr", "de", "it", "ja", "ko", "pl", "pt", "es", "zh"]
            .iter()
            .map(|c| Language { code: c.to_string(), title: String::new(), is_active: *c == "en" })
            .collect();
        let system: Vec<String> = system.iter().map(|s| s.to_string()).collect();
        preferred(&system, &offered).map(|l| l.code.clone())
    }

    #[test]
    fn picks_the_first_offered_system_language() {
        assert_eq!(pick(&["de_AT.UTF-8", "de_AT", "de", "C"]).as_deref(), Some("de"));
        assert_eq!(pick(&["pt_BR.UTF-8", "C"]).as_deref(), Some("pt"));
        assert_eq!(pick(&["nl_BE", "nl", "fr", "C"]).as_deref(), Some("fr"));
        assert_eq!(pick(&["en_GB.UTF-8", "en", "de", "C"]).as_deref(), Some("en"));
        assert_eq!(pick(&["nl_NL.UTF-8", "nl", "C"]), None);
    }

    #[test]
    fn matches_only_traditional_chinese() {
        assert_eq!(pick(&["zh_TW.UTF-8", "zh_TW", "zh", "C"]).as_deref(), Some("zh"));
        assert_eq!(pick(&["zh_CN.UTF-8", "zh_CN", "zh", "C"]), None);
    }
}
