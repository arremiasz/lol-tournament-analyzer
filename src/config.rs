//! Settings from environment variables (a `.env` file is loaded in main).

#[derive(Debug, PartialEq)]
pub struct Config {
    pub database_path: String,
    pub bind_addr: String,
    pub password: String,
    pub anthropic_key: Option<String>,
    pub vision_model: Option<String>,
    pub bot_token: Option<String>,
    pub guild_id: Option<String>,
    pub queue_channel: Option<String>,
    pub season: Option<i64>,
    /// Minutes between automatic checks of the bot for new games; 0 turns it off.
    pub auto_import_minutes: u64,
    /// Bot games before this moment (unix seconds, from INHOUSE_SINCE=YYYY-MM-DD, UTC) are ignored; 0 = no limit.
    pub since: i64,
    /// Twitch developer app, to tell whether the stream is live. Both needed, or neither.
    pub twitch_client_id: Option<String>,
    pub twitch_client_secret: Option<String>,
    pub twitch_channel: String,
    /// Where Grandmaster and Challenger start (see `rank::ApexCutoffs`).
    pub apex: crate::rank::ApexCutoffs,
}

fn present(lookup: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    lookup(name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

impl Config {
    /// `lookup` is `std::env::var(..).ok()` in the program and a fake in tests.
    pub fn load(lookup: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let season = match present(&lookup, "INHOUSE_SEASON") {
            Some(text) => Some(
                text.parse::<i64>()
                    .map_err(|_| format!("INHOUSE_SEASON must be a number, got {:?}", text))?,
            ),
            None => None,
        };
        let auto_import_minutes = match present(&lookup, "AUTO_IMPORT_MINUTES") {
            Some(text) => text.parse::<u64>().map_err(|_| {
                format!(
                    "AUTO_IMPORT_MINUTES must be a whole number (0 turns it off), got {:?}",
                    text
                )
            })?,
            None => 5,
        };
        let since = match present(&lookup, "INHOUSE_SINCE") {
            Some(text) => {
                crate::bot::parse_since(&text).map_err(|e| format!("INHOUSE_SINCE: {}", e))?
            }
            None => 0,
        };
        let lp = |name: &str| -> Result<Option<i64>, String> {
            match present(&lookup, name) {
                Some(text) => text
                    .parse::<i64>()
                    .map(Some)
                    .map_err(|_| format!("{} must be a whole number of LP, got {:?}", name, text)),
                None => Ok(None),
            }
        };
        let apex = crate::rank::ApexCutoffs::new(lp("GRANDMASTER_LP")?, lp("CHALLENGER_LP")?)?;
        Ok(Config {
            database_path: present(&lookup, "DATABASE_PATH")
                .unwrap_or_else(|| "tracker.db".to_string()),
            bind_addr: present(&lookup, "BIND_ADDR")
                .unwrap_or_else(|| "127.0.0.1:3000".to_string()),
            password: present(&lookup, "TRACKER_PASSWORD").unwrap_or_default(),
            anthropic_key: present(&lookup, "ANTHROPIC_API_KEY"),
            vision_model: present(&lookup, "VISION_MODEL"),
            bot_token: present(&lookup, "INHOUSE_TOKEN"),
            guild_id: present(&lookup, "INHOUSE_GUILD_ID"),
            queue_channel: present(&lookup, "INHOUSE_QUEUE_CHANNEL"),
            season,
            auto_import_minutes,
            since,
            twitch_client_id: present(&lookup, "TWITCH_CLIENT_ID"),
            twitch_client_secret: present(&lookup, "TWITCH_CLIENT_SECRET"),
            twitch_channel: present(&lookup, "TWITCH_CHANNEL")
                .unwrap_or_else(|| "space__spaghetti".to_string()),
            apex,
        })
    }

    /// The server refuses to start without a password, because it can write.
    pub fn check_for_serving(&self) -> Result<(), String> {
        if self.password.len() < 8 {
            return Err(
                "Set TRACKER_PASSWORD to at least 8 characters before serving.".to_string(),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn load(pairs: &[(&str, &str)]) -> Result<Config, String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::load(|name| map.get(name).cloned())
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        let config = load(&[]).unwrap();
        assert_eq!(config.database_path, "tracker.db");
        assert_eq!(config.bind_addr, "127.0.0.1:3000");
        assert_eq!(config.season, None);
        assert_eq!(config.anthropic_key, None);
        assert_eq!(config.password, "");
    }

    #[test]
    fn reads_every_setting_and_trims_spaces() {
        let config = load(&[
            ("DATABASE_PATH", "/data/t.db"),
            ("BIND_ADDR", "0.0.0.0:8080"),
            ("TRACKER_PASSWORD", " correct horse "),
            ("ANTHROPIC_API_KEY", "key"),
            ("VISION_MODEL", "claude-haiku-5-5"),
            ("INHOUSE_TOKEN", "tok"),
            ("INHOUSE_GUILD_ID", "42"),
            ("INHOUSE_QUEUE_CHANNEL", "99"),
            ("INHOUSE_SEASON", " 1 "),
        ])
        .unwrap();
        assert_eq!(config.database_path, "/data/t.db");
        assert_eq!(config.bind_addr, "0.0.0.0:8080");
        assert_eq!(config.password, "correct horse");
        assert_eq!(config.vision_model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(config.queue_channel.as_deref(), Some("99"));
        assert_eq!(config.season, Some(1));
    }

    #[test]
    fn blank_values_count_as_missing() {
        let config = load(&[("ANTHROPIC_API_KEY", "   "), ("INHOUSE_SEASON", "")]).unwrap();
        assert_eq!(config.anthropic_key, None);
        assert_eq!(config.season, None);
    }

    #[test]
    fn automatic_import_defaults_to_every_five_minutes_and_can_be_changed_or_turned_off() {
        assert_eq!(load(&[]).unwrap().auto_import_minutes, 5);
        assert_eq!(
            load(&[("AUTO_IMPORT_MINUTES", " 10 ")])
                .unwrap()
                .auto_import_minutes,
            10
        );
        assert_eq!(
            load(&[("AUTO_IMPORT_MINUTES", "0")])
                .unwrap()
                .auto_import_minutes,
            0
        );
        assert!(load(&[("AUTO_IMPORT_MINUTES", "often")]).is_err());
        assert!(load(&[("AUTO_IMPORT_MINUTES", "-1")]).is_err());
    }

    #[test]
    fn a_start_date_can_limit_which_bot_games_count() {
        assert_eq!(load(&[]).unwrap().since, 0);
        assert_eq!(
            load(&[("INHOUSE_SINCE", "2026-12-16")]).unwrap().since,
            1_797_379_200
        );
        assert!(load(&[("INHOUSE_SINCE", "16/12/2026")]).is_err());
    }

    #[test]
    fn a_non_numeric_season_is_an_error() {
        assert!(load(&[("INHOUSE_SEASON", "one")]).is_err());
    }

    #[test]
    fn serving_needs_a_real_password() {
        assert!(load(&[]).unwrap().check_for_serving().is_err());
        assert!(
            load(&[("TRACKER_PASSWORD", "short")])
                .unwrap()
                .check_for_serving()
                .is_err()
        );
        assert!(
            load(&[("TRACKER_PASSWORD", "long enough pw")])
                .unwrap()
                .check_for_serving()
                .is_ok()
        );
    }

    #[test]
    fn apex_cutoffs_come_from_the_environment() {
        let none = load(&[]).unwrap();
        assert_eq!(none.apex, crate::rank::ApexCutoffs::default());
        let set = load(&[("GRANDMASTER_LP", "1416"), ("CHALLENGER_LP", " 2049 ")]).unwrap();
        assert_eq!(set.apex.grandmaster, Some(1416));
        assert_eq!(set.apex.challenger, Some(2049));
        assert!(load(&[("GRANDMASTER_LP", "lots")]).is_err());
        assert!(load(&[("GRANDMASTER_LP", "2000"), ("CHALLENGER_LP", "1000")]).is_err());
    }
}
