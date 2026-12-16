//! Reads a post-game scoreboard screenshot with a vision model.
//!
//! The model only reads numbers and names off the picture. Everything else
//! (who was on which side, roles, the winner) comes from the bot, and
//! `stats::check_stats` still checks the result before anything is saved.

use crate::game::Team;
use crate::stats::{GameStats, StatsRow, TeamTotals};
use base64::Engine;
use serde::{Deserialize, Serialize};

pub const API_URL: &str = "https://api.anthropic.com/v1/messages";
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

pub const PROMPT: &str = r#"This is the post-game scoreboard of a League of Legends custom game.
Read it and reply with ONLY a JSON object, no other text, in exactly this shape:
{
  "duration": "mm:ss",
  "teams": [
    {
      "totals": {"kills": 0, "deaths": 0, "assists": 0, "gold": 0},
      "players": [
        {"name": "summoner name exactly as shown",
         "kills": 0, "deaths": 0, "assists": 0, "gold": 0}
      ]
    }
  ]
}
Rules:
- Two teams, in the order they are shown, five players each, in the order shown.
- "totals" are the team numbers printed in the header of that team. Use null for any you cannot read.
- Gold is a whole number with no commas or "k" suffix.
- Do not identify champions. The scoreboard shows only icons and they are entered by hand.
- Copy summoner names exactly, including special characters.
- Do not guess a number you cannot read: use null for that field."#;

// ---------- what the model returns ----------

#[derive(Debug, Deserialize, PartialEq)]
pub struct ScreenTotals {
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub gold: Option<i64>,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct ScreenPlayer {
    pub name: String,
    #[serde(default)]
    pub champion: String,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub gold: Option<i64>,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct ScreenTeam {
    pub totals: Option<ScreenTotals>,
    pub players: Vec<ScreenPlayer>,
}

#[derive(Debug, Deserialize, PartialEq)]
pub struct ScreenReading {
    pub duration: String,
    pub teams: Vec<ScreenTeam>,
}

#[derive(Debug)]
pub enum VisionError {
    Http(reqwest::Error),
    Status(u16, String),
    /// The reply was not what we expected (no text, no JSON, wrong shape).
    Parse(String),
}

impl From<reqwest::Error> for VisionError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

impl std::fmt::Display for VisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "could not reach the vision API: {}", e),
            Self::Status(code, body) => write!(f, "vision API returned HTTP {}: {}", code, body),
            Self::Parse(msg) => write!(f, "could not understand the vision reply: {}", msg),
        }
    }
}

/// "30:43" -> 1843, "1:02:03" -> 3723.
pub fn parse_duration(text: &str) -> Result<i64, String> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    let numbers: Result<Vec<i64>, _> = parts.iter().map(|p| p.trim().parse::<i64>()).collect();
    let numbers = numbers.map_err(|_| format!("Duration {:?} is not mm:ss", text))?;
    if numbers.iter().any(|n| *n < 0) {
        return Err(format!("Duration {:?} is negative", text));
    }
    let seconds = match numbers.as_slice() {
        [m, s] if *s < 60 => m * 60 + s,
        [h, m, s] if *m < 60 && *s < 60 => h * 3600 + m * 60 + s,
        _ => return Err(format!("Duration {:?} is not mm:ss", text)),
    };
    if seconds == 0 {
        return Err("Duration is zero".to_string());
    }
    Ok(seconds)
}

/// Pulls the JSON object out of the model's text. Models sometimes wrap it in
/// a code fence or add a sentence around it.
pub fn parse_reading(text: &str) -> Result<ScreenReading, String> {
    let start = text.find('{').ok_or("no JSON object in the reply")?;
    let end = text.rfind('}').ok_or("no JSON object in the reply")?;
    if end < start {
        return Err("no JSON object in the reply".to_string());
    }
    serde_json::from_str(&text[start..=end]).map_err(|e| e.to_string())
}

// ---------- the API call ----------

pub fn media_type_of(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[derive(Serialize)]
struct ImageSource<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    media_type: &'a str,
    data: String,
}

pub fn build_request(model: &str, media_type: &str, image: &[u8]) -> serde_json::Value {
    let data = base64::engine::general_purpose::STANDARD.encode(image);
    serde_json::json!({
        "model": model,
        "max_tokens": 2000,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image", "source": ImageSource { kind: "base64", media_type, data }},
                {"type": "text", "text": PROMPT}
            ]
        }]
    })
}

/// The text of the first text block in a Messages API response.
pub fn reply_text(body: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|e| e.to_string())?;
    value["content"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|b| b["type"] == "text")
                .and_then(|b| b["text"].as_str())
        })
        .map(str::to_string)
        .ok_or_else(|| "the reply has no text".to_string())
}

pub struct VisionClient {
    http: reqwest::Client,
    api_key: String,
    model: String,
    url: String,
}

impl VisionClient {
    pub fn new(api_key: String, model: Option<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            api_key,
            model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            url: API_URL.to_string(),
        }
    }

    pub async fn read_screenshot(&self, image: &[u8]) -> Result<ScreenReading, VisionError> {
        let media_type = media_type_of(image).ok_or_else(|| {
            VisionError::Parse("the file is not a PNG, JPEG or WebP image".into())
        })?;
        let body = build_request(&self.model, media_type, image);
        let response = self
            .http
            .post(&self.url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(VisionError::Status(status.as_u16(), text));
        }
        let reply = reply_text(&text).map_err(VisionError::Parse)?;
        parse_reading(&reply).map_err(VisionError::Parse)
    }
}

// ---------- matching the screenshot to the game ----------

/// One of the game's ten known players, from the database (sides come from the bot).
#[derive(Debug, Clone, PartialEq)]
pub struct RosterPlayer {
    pub player_id: i64,
    pub riot_id: String,
    pub team: Team,
}

/// Lowercase letters and digits only, so "Foo Bar", "foobar" and "FOO_BAR" match.
fn simple(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// "Name#TAG" -> "Name".
fn game_name(riot_id: &str) -> &str {
    riot_id.split('#').next().unwrap_or(riot_id)
}

#[derive(Debug, PartialEq)]
pub struct ReviewRow {
    pub screen_name: String,
    /// None when we could not tell who this is; the page asks the person.
    pub player_id: Option<i64>,
    pub champion: String,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub gold: Option<i64>,
}

#[derive(Debug, PartialEq)]
pub struct Review {
    pub duration_seconds: Option<i64>,
    pub rows: Vec<ReviewRow>,
    /// Header totals, only for screenshot teams we could place on a side.
    pub totals: Vec<(Team, ScreenTotals)>,
    /// Things the person should look at. Not the same as the checks in stats.rs.
    pub notes: Vec<String>,
}

/// Matches each screenshot row to one of the game's players.
///
/// 1. By name. 2. Each screenshot team goes to the side most of its players
/// belong to (the banner and the order of the teams are ignored). 3. If a team
/// has exactly one unmatched row and one unmatched player, they are the same.
pub fn review(reading: &ScreenReading, roster: &[RosterPlayer]) -> Review {
    let mut notes = Vec::new();

    let duration_seconds = match parse_duration(&reading.duration) {
        Ok(seconds) => Some(seconds),
        Err(message) => {
            notes.push(message);
            None
        }
    };

    // 1. by name
    let mut matched: Vec<Vec<Option<i64>>> = Vec::new();
    for team in &reading.teams {
        let ids = team
            .players
            .iter()
            .map(|p| {
                let wanted = simple(&p.name);
                let hits: Vec<&RosterPlayer> = roster
                    .iter()
                    .filter(|r| !wanted.is_empty() && simple(game_name(&r.riot_id)) == wanted)
                    .collect();
                if hits.len() == 1 {
                    Some(hits[0].player_id)
                } else {
                    None
                }
            })
            .collect();
        matched.push(ids);
    }

    // a player matched by two rows is a misread: leave both for the person
    let all: Vec<i64> = matched.iter().flatten().flatten().copied().collect();
    for ids in matched.iter_mut() {
        for id in ids.iter_mut() {
            if let Some(found) = *id {
                if all.iter().filter(|other| **other == found).count() > 1 {
                    *id = None;
                }
            }
        }
    }

    // 2. which side is each screenshot team?
    let side_of = |player_id: i64| {
        roster
            .iter()
            .find(|r| r.player_id == player_id)
            .map(|r| r.team)
    };
    let mut sides: Vec<Option<Team>> = Vec::new();
    for ids in &matched {
        let blue = ids
            .iter()
            .flatten()
            .filter(|id| side_of(**id) == Some(Team::Blue))
            .count();
        let red = ids
            .iter()
            .flatten()
            .filter(|id| side_of(**id) == Some(Team::Red))
            .count();
        sides.push(match blue.cmp(&red) {
            std::cmp::Ordering::Greater => Some(Team::Blue),
            std::cmp::Ordering::Less => Some(Team::Red),
            std::cmp::Ordering::Equal => None,
        });
    }
    // two screenshot teams cannot be the same side
    if sides.len() == 2 && sides[0].is_some() && sides[0] == sides[1] {
        notes.push(
            "Both scoreboard teams look like the same side. Check the player names.".to_string(),
        );
        sides = vec![None, None];
    }
    // if one is known, the other is the opposite
    if sides.len() == 2 {
        match (sides[0], sides[1]) {
            (Some(a), None) => sides[1] = Some(opposite(a)),
            (None, Some(b)) => sides[0] = Some(opposite(b)),
            _ => {}
        }
    }

    // 3. one left over on a side: they are each other
    for (i, side) in sides.iter().enumerate() {
        let Some(side) = side else { continue };
        let taken: Vec<i64> = matched.iter().flatten().flatten().copied().collect();
        let free: Vec<i64> = roster
            .iter()
            .filter(|r| r.team == *side && !taken.contains(&r.player_id))
            .map(|r| r.player_id)
            .collect();
        let unmatched: Vec<usize> = matched[i]
            .iter()
            .enumerate()
            .filter(|(_, id)| id.is_none())
            .map(|(k, _)| k)
            .collect();
        if free.len() == 1 && unmatched.len() == 1 {
            matched[i][unmatched[0]] = Some(free[0]);
            notes.push(format!(
                "{:?} was matched by elimination. Check the name.",
                reading.teams[i].players[unmatched[0]].name
            ));
        }
    }

    let mut rows = Vec::new();
    let mut totals = Vec::new();
    for (i, team) in reading.teams.iter().enumerate() {
        for (k, p) in team.players.iter().enumerate() {
            if matched[i][k].is_none() {
                notes.push(format!(
                    "Could not match {:?} to a player in this game.",
                    p.name
                ));
            }
            rows.push(ReviewRow {
                screen_name: p.name.clone(),
                player_id: matched[i][k],
                // champions are always entered by hand, whatever the model said
                champion: String::new(),
                kills: p.kills,
                deaths: p.deaths,
                assists: p.assists,
                gold: p.gold,
            });
        }
        if let (Some(side), Some(t)) = (sides.get(i).copied().flatten(), &team.totals) {
            totals.push((
                side,
                ScreenTotals {
                    kills: t.kills,
                    deaths: t.deaths,
                    assists: t.assists,
                    gold: t.gold,
                },
            ));
        }
    }
    if reading.teams.len() != 2 {
        notes.push(format!(
            "Expected 2 teams, the model found {}.",
            reading.teams.len()
        ));
    }

    Review {
        duration_seconds,
        rows,
        totals,
        notes,
    }
}

fn opposite(team: Team) -> Team {
    match team {
        Team::Blue => Team::Red,
        Team::Red => Team::Blue,
    }
}

// ---------- from the reviewed form to GameStats ----------

/// What the review page sends back when the person confirms.
#[derive(Debug, Deserialize)]
pub struct ConfirmedRow {
    pub player_id: i64,
    pub champion: String,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gold: i64,
}

#[derive(Debug, Deserialize)]
pub struct ConfirmedTotals {
    pub team: Team,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gold: i64,
}

#[derive(Debug, Deserialize)]
pub struct Confirmed {
    /// "mm:ss", as shown on the page.
    pub duration: String,
    pub rows: Vec<ConfirmedRow>,
    #[serde(default)]
    pub totals: Vec<ConfirmedTotals>,
}

pub fn to_game_stats(confirmed: Confirmed) -> Result<GameStats, String> {
    Ok(GameStats {
        duration_seconds: parse_duration(&confirmed.duration)?,
        rows: confirmed
            .rows
            .into_iter()
            .map(|r| StatsRow {
                player_id: r.player_id,
                champion: r.champion,
                kills: r.kills,
                deaths: r.deaths,
                assists: r.assists,
                gold: r.gold,
            })
            .collect(),
        totals: confirmed
            .totals
            .into_iter()
            .map(|t| TeamTotals {
                team: t.team,
                kills: t.kills,
                deaths: t.deaths,
                assists: t.assists,
                gold: t.gold,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(name: &str, champ: &str, k: i64, d: i64, a: i64, gold: i64) -> ScreenPlayer {
        ScreenPlayer {
            name: name.to_string(),
            champion: champ.to_string(),
            kills: Some(k),
            deaths: Some(d),
            assists: Some(a),
            gold: Some(gold),
        }
    }

    fn team(names: [&str; 5]) -> ScreenTeam {
        ScreenTeam {
            totals: Some(ScreenTotals {
                kills: Some(10),
                deaths: Some(12),
                assists: Some(20),
                gold: Some(60_000),
            }),
            players: names
                .iter()
                .map(|n| player(n, "Ahri", 2, 2, 4, 12_000))
                .collect(),
        }
    }

    fn roster() -> Vec<RosterPlayer> {
        let names = [
            "Ann", "Bob", "Cy", "Di", "Ed", "Flo", "Gus", "Hal", "Ivy", "Jo",
        ];
        names
            .iter()
            .enumerate()
            .map(|(i, n)| RosterPlayer {
                player_id: i as i64 + 1,
                riot_id: format!("{}#NA1", n),
                team: if i < 5 { Team::Blue } else { Team::Red },
            })
            .collect()
    }

    fn reading(first: [&str; 5], second: [&str; 5]) -> ScreenReading {
        ScreenReading {
            duration: "30:43".to_string(),
            teams: vec![team(first), team(second)],
        }
    }

    // --- duration ---

    #[test]
    fn duration_in_minutes_and_seconds() {
        assert_eq!(parse_duration("30:43"), Ok(1843));
        assert_eq!(parse_duration(" 05:07 "), Ok(307));
    }

    #[test]
    fn duration_with_hours() {
        assert_eq!(parse_duration("1:02:03"), Ok(3723));
    }

    #[test]
    fn bad_durations_are_rejected() {
        for bad in [
            "", "abc", "30", "12:75", "-1:30", "0:00", "1:2:3:4", "30:4x",
        ] {
            assert!(parse_duration(bad).is_err(), "{:?} should fail", bad);
        }
    }

    // --- reading the reply ---

    const REPLY: &str = r#"{"duration":"30:43","teams":[
      {"totals":{"kills":26,"deaths":46,"assists":47,"gold":62225},"players":[
        {"name":"Ann","champion":"Ahri","kills":5,"deaths":9,"assists":10,"gold":12000}]},
      {"totals":null,"players":[
        {"name":"Flo","champion":"Unknown","kills":null,"deaths":2,"assists":3,"gold":9000}]}]}"#;

    #[test]
    fn parses_a_clean_reply() {
        let r = parse_reading(REPLY).unwrap();
        assert_eq!(r.duration, "30:43");
        assert_eq!(r.teams.len(), 2);
        assert_eq!(r.teams[0].totals.as_ref().unwrap().gold, Some(62225));
        assert_eq!(r.teams[0].players[0].name, "Ann");
        assert!(r.teams[1].totals.is_none());
        assert_eq!(
            r.teams[1].players[0].kills, None,
            "unreadable numbers stay empty"
        );
    }

    #[test]
    fn parses_a_reply_in_a_code_fence_with_chatter() {
        let wrapped = format!("Here you go:\n```json\n{}\n```\nLet me know!", REPLY);
        assert!(parse_reading(&wrapped).is_ok());
    }

    #[test]
    fn rejects_replies_without_json_or_with_the_wrong_shape() {
        assert!(parse_reading("I cannot read this image.").is_err());
        assert!(parse_reading("{\"duration\": \"30:43\"}").is_err());
        assert!(parse_reading("} {").is_err());
    }

    #[test]
    fn names_with_special_characters_survive() {
        let json = r#"{"duration":"10:00","teams":[{"totals":null,"players":[
            {"name":"丶Kēvin","champion":"Zed","kills":1,"deaths":1,"assists":1,"gold":1}]}]}"#;
        let r = parse_reading(json).unwrap();
        assert_eq!(r.teams[0].players[0].name, "丶Kēvin");
    }

    #[test]
    fn finds_the_text_in_an_api_response() {
        let body =
            r#"{"id":"x","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn"}"#;
        assert_eq!(reply_text(body).unwrap(), "hello");
        assert!(reply_text(r#"{"content":[]}"#).is_err());
        assert!(reply_text("not json").is_err());
    }

    // --- the request ---

    #[test]
    fn detects_image_types_from_the_bytes() {
        assert_eq!(
            media_type_of(&[0x89, b'P', b'N', b'G', 0, 0]),
            Some("image/png")
        );
        assert_eq!(media_type_of(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(media_type_of(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(media_type_of(b"GIF89a......"), None);
        assert_eq!(media_type_of(&[]), None);
    }

    #[test]
    fn request_has_the_image_the_prompt_and_the_model() {
        let body = build_request("some-model", "image/png", &[1, 2, 3]);
        assert_eq!(body["model"], "some-model");
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "AQID");
        assert_eq!(content[1]["text"], PROMPT);
    }

    // --- matching ---

    #[test]
    fn matches_players_by_name_ignoring_case_and_spaces() {
        let r = reading(
            ["ann", "BOB", "c y", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster());
        let ids: Vec<Option<i64>> = rev.rows.iter().map(|r| r.player_id).collect();
        assert_eq!(ids, (1..=10).map(Some).collect::<Vec<_>>());
        assert!(rev.notes.is_empty(), "{:?}", rev.notes);
    }

    #[test]
    fn the_order_of_the_scoreboard_teams_does_not_matter() {
        // red team shown first
        let r = reading(
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
            ["Ann", "Bob", "Cy", "Di", "Ed"],
        );
        let rev = review(&r, &roster());
        assert_eq!(rev.rows[0].player_id, Some(6));
        assert_eq!(rev.totals.len(), 2);
        assert_eq!(
            rev.totals[0].0,
            Team::Red,
            "the first shown team is the red side"
        );
        assert_eq!(rev.totals[1].0, Team::Blue);
    }

    #[test]
    fn special_characters_in_names_are_matched() {
        let mut roster = roster();
        roster[0].riot_id = "丶Kēvin#NA1".to_string();
        let r = reading(
            ["丶Kēvin", "Bob", "Cy", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster);
        assert_eq!(rev.rows[0].player_id, Some(1));
    }

    #[test]
    fn one_misread_name_is_matched_by_elimination_with_a_note() {
        let r = reading(
            ["Ann", "Bob", "Cy", "Di", "Edd"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster());
        assert_eq!(rev.rows[4].player_id, Some(5));
        assert!(
            rev.notes
                .iter()
                .any(|n| n.contains("elimination") && n.contains("Edd"))
        );
    }

    #[test]
    fn two_misread_names_on_a_team_are_left_for_the_person() {
        let r = reading(
            ["Ann", "Bob", "Cy", "Dx", "Ex"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster());
        assert_eq!(rev.rows[3].player_id, None);
        assert_eq!(rev.rows[4].player_id, None);
        assert_eq!(
            rev.notes
                .iter()
                .filter(|n| n.contains("Could not match"))
                .count(),
            2
        );
    }

    #[test]
    fn a_name_that_matches_two_players_is_not_guessed() {
        let mut roster = roster();
        roster[1].riot_id = "Ann#EUW".to_string(); // two Anns
        let r = reading(
            ["Ann", "Bob", "Cy", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster);
        assert_eq!(rev.rows[0].player_id, None);
    }

    #[test]
    fn a_player_cannot_be_matched_twice() {
        // the model read two rows as "Ann"; the elimination step must not hand Ann out again
        let r = reading(
            ["Ann", "Ann", "Cy", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        let rev = review(&r, &roster());
        let ann_rows = rev.rows.iter().filter(|r| r.player_id == Some(1)).count();
        assert!(ann_rows <= 1, "player 1 was matched {} times", ann_rows);
        assert_eq!(rev.rows[0].player_id, None);
        assert_eq!(rev.rows[1].player_id, None);
    }

    #[test]
    fn both_teams_on_the_same_side_is_flagged() {
        // three blue players on one scoreboard team, the other two blue players on the other
        let r = reading(
            ["Ann", "Bob", "Cy", "X1", "X2"],
            ["Di", "Ed", "Y1", "Y2", "Y3"],
        );
        let rev = review(&r, &roster());
        assert!(rev.notes.iter().any(|n| n.contains("same side")));
        assert!(
            rev.totals.is_empty(),
            "totals are not used when the sides are unclear"
        );
    }

    #[test]
    fn a_bad_duration_becomes_a_note_not_a_failure() {
        let mut r = reading(
            ["Ann", "Bob", "Cy", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        r.duration = "??".to_string();
        let rev = review(&r, &roster());
        assert_eq!(rev.duration_seconds, None);
        assert!(!rev.notes.is_empty());
    }

    #[test]
    fn the_prompt_does_not_ask_for_champions() {
        assert!(!PROMPT.contains("\"champion\""));
    }

    #[test]
    fn rows_keep_the_numbers_including_unreadable_ones() {
        let mut r = reading(
            ["Ann", "Bob", "Cy", "Di", "Ed"],
            ["Flo", "Gus", "Hal", "Ivy", "Jo"],
        );
        r.teams[0].players[0].gold = None;
        let rev = review(&r, &roster());
        assert_eq!(rev.rows[0].gold, None);
        assert_eq!(rev.rows[0].kills, Some(2));
        assert_eq!(
            rev.rows[0].champion, "",
            "champions are never filled in from the reading"
        );
    }

    // --- confirmed form -> GameStats ---

    #[test]
    fn confirmed_form_becomes_game_stats() {
        let json = r#"{"duration":"30:43","rows":[
            {"player_id":1,"champion":"Ahri","kills":1,"deaths":2,"assists":3,"gold":4000}],
          "totals":[{"team":"Blue","kills":1,"deaths":2,"assists":3,"gold":4000}]}"#;
        let confirmed: Confirmed = serde_json::from_str(json).unwrap();
        let stats = to_game_stats(confirmed).unwrap();
        assert_eq!(stats.duration_seconds, 1843);
        assert_eq!(stats.rows[0].player_id, 1);
        assert_eq!(stats.totals[0].team, Team::Blue);
    }

    #[test]
    fn confirmed_form_totals_are_optional() {
        let json = r#"{"duration":"10:00","rows":[]}"#;
        let confirmed: Confirmed = serde_json::from_str(json).unwrap();
        assert!(to_game_stats(confirmed).unwrap().totals.is_empty());
    }

    #[test]
    fn confirmed_form_with_a_bad_duration_fails() {
        let json = r#"{"duration":"soon","rows":[]}"#;
        let confirmed: Confirmed = serde_json::from_str(json).unwrap();
        assert!(to_game_stats(confirmed).is_err());
    }
}
