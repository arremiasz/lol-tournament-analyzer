use crate::game::{Role, Team};
use chrono::{NaiveDate, NaiveDateTime};
use serde::Deserialize;

pub const BASE_URL: &str = "https://api.inhousequeue.xyz/v1";
pub const PAGE_SIZE: i64 = 25;
const MAX_OFFSET: i64 = 10_000;

#[derive(Debug, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Deserialize)]
pub struct BotMatch {
    pub game_id: String,
    pub game: String,
    pub queue_channel_id: String,
    pub time: String,
    #[serde(default)]
    pub season_number: Option<i64>,
    pub teams: Vec<BotTeam>,
}

#[derive(Debug, Deserialize)]
pub struct BotTeam {
    pub team: String,
    pub result: String,
    pub players: Vec<BotPlayer>,
}

#[derive(Debug, Deserialize)]
pub struct BotPlayer {
    pub user_id: String,
    pub name: String,
    pub role: String,
    pub game_character: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    pub old_mmr: i64,
    pub now_mmr: i64,
    pub mmr_change: i64,
}

pub fn parse_matches(json: &str) -> Result<Page<BotMatch>, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

pub fn parse_since(text: &str) -> Result<i64, String> {
    let date = NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        .map_err(|error| format!("Invalid date: {}. Expected YYYY-MM-DD ({})", text, error))?;
    Ok(date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
}

pub fn parse_team(text: &str) -> Result<Team, String> {
    match text.trim().to_lowercase().as_str() {
        "blue" => Ok(Team::Blue),
        "red" => Ok(Team::Red),
        _ => Err(format!("Unknown team: {}", text)),
    }
}

pub fn parse_role(text: &str) -> Result<Role, String> {
    match text.trim().to_lowercase().as_str() {
        "top" => Ok(Role::Top),
        "jungle" => Ok(Role::Jungle),
        "mid" => Ok(Role::Mid),
        "adc" => Ok(Role::Bot),
        "support" => Ok(Role::Support),
        _ => Err(format!("Unknown role: {}", text)),
    }
}

impl BotMatch {
    /// True when no season is wanted, or the match belongs to that season.
    pub fn in_season(&self, season: Option<i64>) -> bool {
        match season {
            None => true,
            Some(wanted) => self.season_number == Some(wanted),
        }
    }

    pub fn played_at(&self) -> Result<i64, String> {
        NaiveDateTime::parse_from_str(&self.time, "%Y-%m-%dT%H:%M:%S")
            .map(|time| time.and_utc().timestamp())
            .map_err(|error| error.to_string())
    }

    pub fn winning_team(&self) -> Result<Team, String> {
        let mut winners = self.teams.iter().filter(|team| team.result == "won");
        let winner = winners
            .next()
            .ok_or_else(|| "Match has no winning team".to_string())?;

        if winners.next().is_some() {
            return Err("Match has multiple winning teams".to_string());
        }

        parse_team(&winner.team)
    }
}

pub fn matches_url(base_url: &str, guild_id: &str, limit: i64, offset: i64) -> String {
    format!(
        "{}/guilds/{}/matches?limit={}&offset={}",
        base_url.trim_end_matches('/'),
        guild_id,
        limit,
        offset
    )
}

pub fn next_offset(offset: i64, limit: i64, total: i64) -> Option<i64> {
    let next = offset.checked_add(limit)?;
    if limit <= 0 || offset < 0 || next >= total || next > MAX_OFFSET {
        None
    } else {
        Some(next)
    }
}

pub fn take_new(items: Vec<BotMatch>, since: i64) -> Result<(Vec<BotMatch>, bool), String> {
    let mut new_items = Vec::new();
    for item in items {
        if item.played_at()? < since {
            return Ok((new_items, true));
        }
        new_items.push(item);
    }
    Ok((new_items, false))
}

#[derive(Debug)]
pub enum BotError {
    Http(reqwest::Error),
    Status(u16, String),
    Parse(String),
}

impl From<reqwest::Error> for BotError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

pub struct BotClient {
    http: reqwest::Client,
    base_url: String,
    token: String,
    guild_id: String,
}

impl BotClient {
    /// Same client against another address (the tests use a local fake bot).
    #[cfg(test)]
    pub fn with_base_url(token: String, guild_id: String, base_url: String) -> Self {
        let mut client = Self::new(token, guild_id);
        client.base_url = base_url;
        client
    }

    pub fn new(token: String, guild_id: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: BASE_URL.to_string(),
            token,
            guild_id,
        }
    }

    async fn get_matches_page(&self, limit: i64, offset: i64) -> Result<Page<BotMatch>, BotError> {
        let url = matches_url(&self.base_url, &self.guild_id, limit, offset);
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        let status = response.status();
        let body = response.text().await?;

        if !status.is_success() {
            return Err(BotError::Status(status.as_u16(), body));
        }

        parse_matches(&body).map_err(BotError::Parse)
    }

    pub async fn fetch_matches_since(&self, since: i64) -> Result<Vec<BotMatch>, BotError> {
        let mut matches = Vec::new();
        let mut offset = 0;

        loop {
            let page = self.get_matches_page(PAGE_SIZE, offset).await?;
            let total = page.total;
            let (new_matches, reached_older) =
                take_new(page.items, since).map_err(BotError::Parse)?;
            matches.extend(new_matches);

            if reached_older {
                break;
            }

            match next_offset(offset, PAGE_SIZE, total) {
                Some(next) => offset = next,
                None => break,
            }
        }

        Ok(matches)
    }
}

// ---------- one player's live stats (MMR, MVP votes) ----------

#[derive(Debug, Deserialize, PartialEq)]
pub struct BotPool {
    #[serde(default)]
    pub queue_channel_id: Option<String>,
    #[serde(default)]
    pub mmr: f64,
    #[serde(default)]
    pub mvp_votes: i64,
    #[serde(default)]
    pub wins: i64,
    #[serde(default)]
    pub losses: i64,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct BotProfile {
    #[serde(default)]
    pub pools: Vec<BotPool>,
}

impl BotProfile {
    /// The pool for our queue channel (the server's own MMR pool).
    pub fn pool_for(&self, queue_channel_id: &str) -> Option<&BotPool> {
        self.pools
            .iter()
            .find(|pool| pool.queue_channel_id.as_deref() == Some(queue_channel_id))
    }
}

pub fn parse_profile(body: &str) -> Result<BotProfile, String> {
    serde_json::from_str(body).map_err(|error| error.to_string())
}

pub fn player_url(base_url: &str, guild_id: &str, discord_id: &str) -> String {
    format!(
        "{}/guilds/{}/players/{}",
        base_url.trim_end_matches('/'),
        guild_id,
        discord_id
    )
}

impl BotClient {
    pub async fn get_profile(&self, discord_id: &str) -> Result<BotProfile, BotError> {
        let url = player_url(&self.base_url, &self.guild_id, discord_id);
        let response = self.http.get(url).bearer_auth(&self.token).send().await?;
        let status = response.status();
        let body = response.text().await?;

        if !status.is_success() {
            return Err(BotError::Status(status.as_u16(), body));
        }

        parse_profile(&body).map_err(BotError::Parse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "items": [{
        "game_id": "aaaa1111", "game": "lol",
        "queue_channel_id": "1000000000000000001", "queue_name": "queue",
        "time": "2026-12-13T03:44:06", "season_number": null, "tournament_name": null,
        "teams": [
          {"team": "blue", "result": "lost", "players": [
            {"user_id": "100000000000000001", "name": "Ann", "avatar_url": "https://example.com/a.png",
             "role": "top", "game_character": null, "old_mmr": 731, "now_mmr": 628, "mmr_change": -103},
            {"user_id": "100000000000000002", "name": "Bob", "avatar_url": "https://example.com/b.png",
             "role": "adc", "game_character": null, "old_mmr": 969, "now_mmr": 866, "mmr_change": -103}
          ]},
          {"team": "red", "result": "won", "players": [
            {"user_id": "100000000000000003", "name": "Cy", "avatar_url": "https://example.com/c.png",
             "role": "support", "game_character": "Lulu", "old_mmr": 834, "now_mmr": 974, "mmr_change": 140}
          ]}
        ]
      }],
      "total": 12, "limit": 1, "offset": 0
    }"#;

    fn sample_match() -> BotMatch {
        parse_matches(SAMPLE).unwrap().items.remove(0)
    }

    #[test]
    fn parses_the_page_fields() {
        let page = parse_matches(SAMPLE).unwrap();

        assert_eq!((page.total, page.limit, page.offset), (12, 1, 0));
        assert_eq!(page.items.len(), 1);
    }

    #[test]
    fn parses_a_match() {
        let m = sample_match();

        assert_eq!(m.game_id, "aaaa1111");
        assert_eq!(m.game, "lol");
        assert_eq!(m.queue_channel_id, "1000000000000000001");
        assert_eq!(m.teams.len(), 2);
        assert_eq!(m.teams[0].team, "blue");
        assert_eq!(m.teams[0].result, "lost");
        assert_eq!(m.teams[0].players.len(), 2);
    }

    #[test]
    fn parses_a_player() {
        let m = sample_match();

        let ann = &m.teams[0].players[0];
        assert_eq!(ann.user_id, "100000000000000001");
        assert_eq!(ann.name, "Ann");
        assert_eq!(ann.role, "top");
        assert_eq!((ann.old_mmr, ann.now_mmr, ann.mmr_change), (731, 628, -103));
    }

    #[test]
    fn game_character_may_be_missing_or_present() {
        let m = sample_match();

        assert_eq!(m.teams[0].players[0].game_character, None);
        assert_eq!(
            m.teams[1].players[0].game_character.as_deref(),
            Some("Lulu")
        );
    }

    #[test]
    fn extra_fields_from_the_bot_are_ignored() {
        // avatar_url, queue_name, season_number and tournament_name are not in our structs
        assert!(parse_matches(SAMPLE).is_ok());
    }

    #[test]
    fn parses_an_empty_page() {
        let page = parse_matches(r#"{"items": [], "total": 0, "limit": 25, "offset": 0}"#).unwrap();

        assert!(page.items.is_empty());
        assert_eq!(page.total, 0);
    }

    #[test]
    fn rejects_json_without_items() {
        let error = parse_matches(r#"{"total": 0, "limit": 25, "offset": 0}"#).unwrap_err();

        assert!(error.contains("items"), "unexpected error: {}", error);
    }

    #[test]
    fn rejects_text_that_is_not_json() {
        assert!(parse_matches("<html>502 Bad Gateway</html>").is_err());
    }

    #[test]
    fn user_ids_stay_text() {
        // a 19-digit ID must not be turned into a number
        let json = SAMPLE.replace("100000000000000001", "1578915077065810022");

        let m = parse_matches(&json).unwrap().items.remove(0);

        assert_eq!(m.teams[0].players[0].user_id, "1578915077065810022");
    }

    #[test]
    fn played_at_reads_the_time_as_utc() {
        // 2026-12-13 03:44:06 UTC
        assert_eq!(sample_match().played_at().unwrap(), 1_797_133_446);
    }

    #[test]
    fn played_at_rejects_a_bad_time() {
        let mut m = sample_match();
        m.time = "last tuesday".to_string();

        assert!(m.played_at().is_err());
    }

    #[test]
    fn finds_the_winning_team() {
        assert_eq!(sample_match().winning_team().unwrap(), Team::Red);
    }

    #[test]
    fn finds_blue_when_blue_won() {
        let mut m = sample_match();
        m.teams[0].result = "won".to_string();
        m.teams[1].result = "lost".to_string();

        assert_eq!(m.winning_team().unwrap(), Team::Blue);
    }

    #[test]
    fn rejects_a_match_with_two_winners() {
        let mut m = sample_match();
        m.teams[0].result = "won".to_string();

        assert!(m.winning_team().is_err());
    }

    #[test]
    fn rejects_a_match_with_no_winner() {
        let mut m = sample_match();
        m.teams[1].result = "lost".to_string();

        assert!(m.winning_team().is_err());
    }

    #[test]
    fn maps_bot_roles_to_our_roles() {
        assert_eq!(parse_role("top").unwrap(), Role::Top);
        assert_eq!(parse_role("jungle").unwrap(), Role::Jungle);
        assert_eq!(parse_role("mid").unwrap(), Role::Mid);
        assert_eq!(parse_role("adc").unwrap(), Role::Bot);
        assert_eq!(parse_role("support").unwrap(), Role::Support);
    }

    #[test]
    fn role_mapping_ignores_case_and_spaces() {
        assert_eq!(parse_role(" ADC ").unwrap(), Role::Bot);
    }

    #[test]
    fn rejects_an_unknown_role() {
        assert!(parse_role("fill").is_err());
        assert!(parse_role("").is_err());
    }

    #[test]
    fn maps_bot_teams_to_our_teams() {
        assert_eq!(parse_team("blue").unwrap(), Team::Blue);
        assert_eq!(parse_team("Red").unwrap(), Team::Red);
        assert!(parse_team("green").is_err());
    }

    #[test]
    fn builds_the_matches_url() {
        assert_eq!(
            matches_url("https://api.example.com/v1", "123", 25, 50),
            "https://api.example.com/v1/guilds/123/matches?limit=25&offset=50"
        );
    }

    #[test]
    fn matches_url_has_no_double_slash() {
        assert_eq!(
            matches_url("https://api.example.com/v1/", "123", 25, 0),
            "https://api.example.com/v1/guilds/123/matches?limit=25&offset=0"
        );
    }

    #[test]
    fn next_offset_moves_one_page_forward() {
        assert_eq!(next_offset(0, 25, 60), Some(25));
        assert_eq!(next_offset(25, 25, 60), Some(50));
    }

    #[test]
    fn next_offset_stops_after_the_last_page() {
        assert_eq!(next_offset(50, 25, 60), None);
        assert_eq!(next_offset(25, 25, 50), None); // exactly full last page
        assert_eq!(next_offset(0, 25, 25), None); // a single full page
        assert_eq!(next_offset(0, 25, 0), None); // nothing at all
    }

    #[test]
    fn next_offset_stops_at_the_api_limit() {
        assert_eq!(next_offset(9_990, 25, 50_000), None);
        assert_eq!(next_offset(9_975, 25, 50_000), Some(10_000));
    }

    fn match_at(game_id: &str, time: &str) -> BotMatch {
        BotMatch {
            game_id: game_id.to_string(),
            game: "lol".to_string(),
            queue_channel_id: "1".to_string(),
            time: time.to_string(),
            season_number: None,
            teams: vec![],
        }
    }

    fn ids(matches: &[BotMatch]) -> Vec<&str> {
        matches.iter().map(|m| m.game_id.as_str()).collect()
    }

    // 2026-12-13 00:00:00 UTC
    const SINCE: i64 = 1_797_120_000;

    #[test]
    fn take_new_keeps_everything_when_all_are_recent() {
        let items = vec![
            match_at("c", "2026-12-14T01:00:00"),
            match_at("b", "2026-12-13T12:00:00"),
        ];

        let (kept, reached_older) = take_new(items, SINCE).unwrap();

        assert_eq!(ids(&kept), vec!["c", "b"]);
        assert!(!reached_older);
    }

    #[test]
    fn take_new_stops_at_the_first_older_match() {
        let items = vec![
            match_at("c", "2026-12-14T01:00:00"),
            match_at("b", "2026-12-12T23:59:59"),
            match_at("a", "2026-12-12T01:00:00"),
        ];

        let (kept, reached_older) = take_new(items, SINCE).unwrap();

        assert_eq!(ids(&kept), vec!["c"]);
        assert!(reached_older);
    }

    #[test]
    fn take_new_keeps_a_match_exactly_at_the_cutoff() {
        let items = vec![match_at("edge", "2026-12-13T00:00:00")];

        let (kept, reached_older) = take_new(items, SINCE).unwrap();

        assert_eq!(ids(&kept), vec!["edge"]);
        assert!(!reached_older);
    }

    #[test]
    fn take_new_returns_nothing_when_all_are_older() {
        let items = vec![match_at("a", "2026-12-01T00:00:00")];

        let (kept, reached_older) = take_new(items, SINCE).unwrap();

        assert!(kept.is_empty());
        assert!(reached_older);
    }

    #[test]
    fn take_new_of_an_empty_page_is_empty() {
        let (kept, reached_older) = take_new(vec![], SINCE).unwrap();

        assert!(kept.is_empty());
        assert!(!reached_older);
    }

    #[test]
    fn take_new_reports_a_bad_time() {
        let items = vec![match_at("x", "not a time")];

        assert!(take_new(items, SINCE).is_err());
    }

    #[test]
    fn parse_since_is_midnight_utc() {
        assert_eq!(parse_since("2026-12-13").unwrap(), 1_797_120_000);
        assert_eq!(parse_since("1970-01-01").unwrap(), 0);
    }

    #[test]
    fn parse_since_ignores_surrounding_spaces() {
        assert_eq!(parse_since(" 2026-12-13 ").unwrap(), 1_797_120_000);
    }

    #[test]
    fn parse_since_rejects_bad_dates() {
        for text in [
            "",
            "tomorrow",
            "12/13/2026",
            "2026-13-01",
            "2026-02-30",
            "2026-12",
        ] {
            assert!(parse_since(text).is_err(), "should reject: {:?}", text);
        }
    }

    #[test]
    fn season_number_is_read_when_present_and_missing_is_none() {
        assert_eq!(sample_match().season_number, None);
        let with_season = SAMPLE.replace(r#""season_number": null"#, r#""season_number": 1"#);
        let m = parse_matches(&with_season).unwrap().items.remove(0);
        assert_eq!(m.season_number, Some(1));
    }

    #[test]
    fn in_season_filters_by_season_number() {
        let mut m = match_at("aaaa1111", "2026-12-13T03:44:06");
        m.season_number = Some(1);
        assert!(m.in_season(None));
        assert!(m.in_season(Some(1)));
        assert!(!m.in_season(Some(2)));
        m.season_number = None;
        assert!(m.in_season(None));
        assert!(
            !m.in_season(Some(1)),
            "a game outside any season is not in season 1"
        );
    }

    const PROFILE: &str = r#"{
      "discord_id": "100000000000000001", "name": "Ann",
      "pools": [
        {"game": "lol", "queue_channel_id": null, "is_unique": false, "wins": 0, "losses": 0,
         "total_games": 0, "mvp_votes": 0, "mmr": 834, "rank": 0},
        {"game": "lol", "queue_channel_id": "1000000000000000001", "is_unique": true, "wins": 7,
         "losses": 3, "total_games": 10, "mvp_votes": 4, "mmr": 1651.5, "rank": 2}
      ],
      "games": [{"ign": "Ann#NA1", "most_played_role": "mid"}]
    }"#;

    #[test]
    fn parses_a_player_profile_and_finds_our_pool() {
        let profile = parse_profile(PROFILE).unwrap();
        assert_eq!(profile.pools.len(), 2);
        let pool = profile.pool_for("1000000000000000001").unwrap();
        assert_eq!((pool.wins, pool.losses, pool.mvp_votes), (7, 3, 4));
        assert_eq!(pool.mmr, 1651.5);
        assert!(profile.pool_for("999").is_none());
    }

    #[test]
    fn a_profile_without_pools_is_empty_not_an_error() {
        let profile = parse_profile("{}").unwrap();
        assert!(profile.pools.is_empty());
        assert!(parse_profile("not json").is_err());
    }

    #[test]
    fn builds_the_player_url() {
        assert_eq!(
            player_url("https://api.example.com/v1/", "42", "7"),
            "https://api.example.com/v1/guilds/42/players/7"
        );
    }
}
