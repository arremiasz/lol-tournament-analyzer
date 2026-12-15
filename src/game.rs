use std::path;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub enum Role {
    Top,
    Jungle,
    Mid,
    Bot,
    Support,
}

impl Role {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "top" => Some(Role::Top),
            "jungle" => Some(Role::Jungle),
            "mid" => Some(Role::Mid),
            "bot" => Some(Role::Bot),
            "support" => Some(Role::Support),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub enum Team {
    Blue,
    Red,
}

impl Team {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "blue" => Some(Team::Blue),
            "red" => Some(Team::Red),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerPerformance {
    pub name: String,
    pub role: Role,
    pub champion: String,
    pub team: Team,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub gold: u32,
}

impl PlayerPerformance {
    pub fn kda(&self) -> f64 {
        f64::from(self.kills + self.assists) / f64::from(self.deaths.max(1))
    }
    pub fn kp(&self, team_kills: u32) -> f64 {
        if team_kills == 0 {
            return 0.0;
        }
        f64::from(self.kills + self.assists) / f64::from(team_kills)
    }
    pub fn gold_per_minute(&self, duration_seconds: u32) -> f64 {
        if duration_seconds == 0 {
            return 0.0;
        }
        f64::from(self.gold) / (f64::from(duration_seconds) / 60.0)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub performances: Vec<PlayerPerformance>,
    pub winning_team: Team,
    pub duration_seconds: u32,
    pub played_at: i64,
    pub bot_game_id: String,
}

impl Game {
    pub fn team_kills(&self, team: Team) -> u32 {
        let mut total_kills = 0;
        for performance in &self.performances {
            if performance.team == team {
                total_kills += performance.kills;
            }
        }
        total_kills
    }
    pub fn validate(&self) -> Result<(), String> {
        // Validate that game ID cannot be empty
        if self.bot_game_id.trim().is_empty() {
            return Err("Game ID cannot be empty.".to_string());
        }

        // Validate that each team has exactly 5 players and one player for each role
        for team in [Team::Blue, Team::Red] {
            let p_count = self.performances.iter().filter(|p| p.team == team).count();
            if p_count != 5 {
                return Err(format!(
                    "Team {:?} has {} players, expected 5.",
                    team, p_count
                ));
            }
            for role in [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support] {
                let r_count = self
                    .performances
                    .iter()
                    .filter(|p| p.team == team && p.role == role)
                    .count();
                if r_count != 1 {
                    return Err(format!(
                        "Team {:?} has {} players in role {:?}, expected 1.",
                        team, r_count, role
                    ));
                }
            }
        }
        // Validate that each player is unique by name
        let mut names = std::collections::HashSet::new();
        for performance in &self.performances {
            if !names.insert(&performance.name) {
                return Err(format!("Duplicate player name found: {}", performance.name));
            }
        }
        // Validate that kills + assists do not exceed total team kills
        for performance in &self.performances {
            let team_kills = self.team_kills(performance.team);
            if performance.kills + performance.assists > team_kills {
                return Err(format!(
                    "Player {} has kills + assists ({}) exceeding team kills ({}).",
                    performance.name,
                    performance.kills + performance.assists,
                    team_kills
                ));
            }
        }
        // Validate that a game's duration is not zero
        if self.duration_seconds == 0 {
            return Err("Game duration cannot be zero.".to_string());
        }
        Ok(())
    }
}

pub fn parse_game(json: &str) -> Result<Game, String> {
    serde_json::from_str(json).map_err(|e| format!("Invalid game data: {}", e))
}

pub fn load_game(path: &std::path::Path) -> Result<Game, String> {
    let json = std::fs::read_to_string(path)
        .map_err(|e| format!("Could not read game file {}: {}", path.display(), e))?;
    parse_game(&json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(name: &str, team: Team, role: Role) -> PlayerPerformance {
        PlayerPerformance {
            name: name.to_string(),
            role,
            champion: "Test Champion".to_string(),
            team,
            kills: 0,
            deaths: 0,
            assists: 0,
            gold: 15000,
        }
    }

    // Indexes 0-4 are Blue and 5-9 are Red.
    fn valid_game() -> Game {
        let mut performances = Vec::new();
        for team in [Team::Blue, Team::Red] {
            for role in [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support] {
                let name = format!("{:?} {:?}", team, role);
                performances.push(player(&name, team, role));
            }
        }
        Game {
            performances,
            winning_team: Team::Blue,
            duration_seconds: 1800,
            played_at: 1795824000,
            bot_game_id: "abc123".to_string(),
        }
    }

    // Checks that validation fails for the expected reason
    fn assert_error(game: &Game, expected: &str) {
        let error = game.validate().unwrap_err();
        assert!(error.contains(expected), "unexpected error: {}", error);
    }

    #[test]
    fn accepts_valid_game() {
        assert_eq!(valid_game().validate(), Ok(()));
    }

    #[test]
    fn rejects_wrong_team_size() {
        let mut game = valid_game();
        game.performances.pop();
        assert_error(&game, "has 4 players");
    }

    #[test]
    fn rejects_duplicate_role() {
        let mut game = valid_game();
        game.performances[1].role = Role::Top;
        assert_error(&game, "players in role");
    }

    #[test]
    fn rejects_duplicate_name() {
        let mut game = valid_game();
        game.performances[1].name = game.performances[0].name.clone();
        assert_error(&game, "Duplicate player name");
    }

    #[test]
    fn accepts_one_kill_with_four_assists() {
        let mut game = valid_game();
        game.performances[0].kills = 1;
        for p in &mut game.performances[1..5] {
            p.assists = 1;
        }
        assert_eq!(game.validate(), Ok(()));
    }

    #[test]
    fn rejects_too_many_assists() {
        let mut game = valid_game();
        game.performances[0].kills = 1;
        game.performances[1].assists = 2;
        assert_error(&game, "exceeding team kills");
    }

    #[test]
    fn rejects_zero_duration() {
        let mut game = valid_game();
        game.duration_seconds = 0;
        assert_error(&game, "duration cannot be zero");
    }

    #[test]
    fn rejects_empty_game_id() {
        let mut game = valid_game();
        game.bot_game_id = "".to_string();
        assert_error(&game, "Game ID cannot be empty");
    }

    #[test]
    fn team_kills_only_counts_requested_team() {
        let mut game = valid_game();
        game.performances[0].kills = 10;
        game.performances[1].kills = 8;
        game.performances[5].kills = 4;
        assert_eq!(game.team_kills(Team::Blue), 18);
        assert_eq!(game.team_kills(Team::Red), 4);
    }

    #[test]
    fn calculates_stats() {
        let mut p = player("Alex", Team::Blue, Role::Mid);
        p.kills = 3;
        p.assists = 7;
        assert!((p.kda() - 10.0).abs() < 1e-9);
        assert!((p.kp(20) - 0.5).abs() < 1e-9);
        assert_eq!(p.kp(0), 0.0);
        assert!((p.gold_per_minute(1800) - 500.0).abs() < 1e-9);
    }

    // Blue kills: 3 + 2 + 4 + 3 + 0 = 12, Red kills: 1 + 1 + 2 + 1 + 0 = 5
    const SAMPLE_JSON: &str = r#"
    {
      "winning_team": "Blue",
      "duration_seconds": 1800,
      "played_at": 1795824000,
      "bot_game_id": "abc123",
      "performances": [
        {"name": "BlueTop#NA1", "role": "Top", "champion": "Darius", "team": "Blue", "kills": 3, "deaths": 1, "assists": 5, "gold": 12000},
        {"name": "BlueJungle#NA1", "role": "Jungle", "champion": "Lee Sin", "team": "Blue", "kills": 2, "deaths": 2, "assists": 8, "gold": 11000},
        {"name": "BlueMid#NA1", "role": "Mid", "champion": "Ahri", "team": "Blue", "kills": 4, "deaths": 0, "assists": 6, "gold": 13000},
        {"name": "BlueBot#NA1", "role": "Bot", "champion": "Jinx", "team": "Blue", "kills": 3, "deaths": 1, "assists": 7, "gold": 12500},
        {"name": "BlueSupport#NA1", "role": "Support", "champion": "Lulu", "team": "Blue", "kills": 0, "deaths": 3, "assists": 10, "gold": 8000},
        {"name": "RedTop#NA1", "role": "Top", "champion": "Garen", "team": "Red", "kills": 1, "deaths": 4, "assists": 0, "gold": 9000},
        {"name": "RedJungle#NA1", "role": "Jungle", "champion": "Vi", "team": "Red", "kills": 1, "deaths": 5, "assists": 2, "gold": 8500},
        {"name": "RedMid#NA1", "role": "Mid", "champion": "Zed", "team": "Red", "kills": 2, "deaths": 6, "assists": 1, "gold": 9500},
        {"name": "RedBot#NA1", "role": "Bot", "champion": "Ashe", "team": "Red", "kills": 1, "deaths": 5, "assists": 1, "gold": 9000},
        {"name": "RedSupport#NA1", "role": "Support", "champion": "Nami", "team": "Red", "kills": 0, "deaths": 7, "assists": 3, "gold": 6500}
      ]
    }"#;

    #[test]
    fn parses_sample_game() {
        let game = parse_game(SAMPLE_JSON).unwrap();

        assert_eq!(game.performances.len(), 10);
        assert_eq!(game.winning_team, Team::Blue);
        assert_eq!(game.duration_seconds, 1800);
        assert_eq!(game.played_at, 1795824000);
        let mid = &game.performances[2];
        assert_eq!(mid.name, "BlueMid#NA1");
        assert_eq!(mid.role, Role::Mid);
        assert_eq!(mid.team, Team::Blue);
        assert_eq!(mid.champion, "Ahri");
        assert_eq!(
            (mid.kills, mid.deaths, mid.assists, mid.gold),
            (4, 0, 6, 13000)
        );
    }

    #[test]
    fn sample_game_passes_validation() {
        let game = parse_game(SAMPLE_JSON).unwrap();
        assert_eq!(game.validate(), Ok(()));
    }

    #[test]
    fn rejects_malformed_json() {
        let error = parse_game("{ not json").unwrap_err();
        assert!(
            error.contains("Invalid game data"),
            "unexpected error: {}",
            error
        );
    }

    #[test]
    fn rejects_unknown_team() {
        let json = SAMPLE_JSON.replace("\"winning_team\": \"Blue\"", "\"winning_team\": \"Green\"");
        let error = parse_game(&json).unwrap_err();
        assert!(error.contains("Green"), "unexpected error: {}", error);
    }

    #[test]
    fn rejects_unknown_role() {
        let json = SAMPLE_JSON.replacen("\"role\": \"Top\"", "\"role\": \"Carry\"", 1);
        let error = parse_game(&json).unwrap_err();
        assert!(error.contains("Carry"), "unexpected error: {}", error);
    }

    #[test]
    fn rejects_missing_field() {
        let json = SAMPLE_JSON.replace("\"duration_seconds\": 1800,", "");
        let error = parse_game(&json).unwrap_err();
        assert!(
            error.contains("duration_seconds"),
            "unexpected error: {}",
            error
        );
    }

    #[test]
    fn rejects_misspelled_field() {
        let json = SAMPLE_JSON.replacen("\"kills\": 3", "\"killz\": 3", 1);
        let error = parse_game(&json).unwrap_err();
        assert!(error.contains("killz"), "unexpected error: {}", error);
    }

    #[test]
    fn rejects_negative_numbers() {
        let json = SAMPLE_JSON.replacen("\"kills\": 3", "\"kills\": -3", 1);
        assert!(parse_game(&json).is_err());
    }

    #[test]
    fn loads_game_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.json");
        std::fs::write(&path, SAMPLE_JSON).unwrap();

        let game = load_game(&path).unwrap();

        assert_eq!(game.performances.len(), 10);
    }

    #[test]
    fn reports_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.json");

        let error = load_game(&path).unwrap_err();

        assert!(
            error.contains("Could not read"),
            "unexpected error: {}",
            error
        );
    }

    #[test]
    fn parses_the_bot_game_id() {
        let game = parse_game(SAMPLE_JSON).unwrap();
        assert_eq!(game.bot_game_id, "abc123");
    }

    #[test]
    fn rejects_a_game_without_a_bot_game_id() {
        let json = SAMPLE_JSON.replace("\"bot_game_id\": \"abc123\",", "");
        let error = parse_game(&json).unwrap_err();
        assert!(error.contains("bot_game_id"), "unexpected error: {}", error);
    }

    #[test]
    fn validate_rejects_a_blank_bot_game_id() {
        let mut game = parse_game(SAMPLE_JSON).unwrap();
        game.bot_game_id = "   ".to_string();
        let error = game.validate().unwrap_err();
        assert!(error.contains("Game ID"), "unexpected error: {}", error);
    }
}
