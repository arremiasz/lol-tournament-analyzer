use crate::game::Team;

pub const MAX_EXECUTION_GAP: i64 = 3;

#[derive(Debug, PartialEq)]
pub struct StatsRow {
    pub player_id: i64,
    pub champion: String,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gold: i64,
}

/// The team totals printed in the scoreboard header. Optional extra check.
#[derive(Debug, PartialEq)]
pub struct TeamTotals {
    pub team: Team,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gold: i64,
}

#[derive(Debug, PartialEq)]
pub struct GameStats {
    pub duration_seconds: i64,
    pub rows: Vec<StatsRow>,
    pub totals: Vec<TeamTotals>,
}

#[derive(Debug)]
pub enum StatsError {
    UnknownGame(String),
    Invalid(String),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for StatsError {
    fn from(e: sqlx::Error) -> Self {
        StatsError::Database(e)
    }
}

fn team_name(team: Team) -> &'static str {
    match team {
        Team::Blue => "Blue",
        Team::Red => "Red",
    }
}

fn other(team: Team) -> Team {
    match team {
        Team::Blue => Team::Red,
        Team::Red => Team::Blue,
    }
}

/// Checks the stats against the game's roster (player id and side, from the bot).
/// Errors are things that cannot be true. Warnings are unusual but possible.
pub fn check_stats(stats: &GameStats, roster: &[(i64, Team)]) -> Result<Vec<String>, String> {
    if stats.duration_seconds <= 0 {
        return Err("The game duration must be more than zero.".to_string());
    }
    if stats.rows.len() != roster.len() {
        return Err(format!(
            "Expected {} players, got {}.",
            roster.len(),
            stats.rows.len()
        ));
    }

    let mut seen: Vec<i64> = Vec::new();
    for row in &stats.rows {
        if !roster.iter().any(|(id, _)| *id == row.player_id) {
            return Err(format!("Player {} was not in this game.", row.player_id));
        }
        if seen.contains(&row.player_id) {
            return Err(format!("Player {} appears twice.", row.player_id));
        }
        seen.push(row.player_id);
        if row.champion.trim().is_empty() {
            return Err(format!("Player {} has no champion.", row.player_id));
        }
        if row.kills < 0 || row.deaths < 0 || row.assists < 0 || row.gold < 0 {
            return Err(format!("Player {} has a negative number.", row.player_id));
        }
    }

    let team_of = |player_id: i64| roster.iter().find(|(id, _)| *id == player_id).unwrap().1;
    let sum = |team: Team, field: fn(&StatsRow) -> i64| -> i64 {
        stats
            .rows
            .iter()
            .filter(|r| team_of(r.player_id) == team)
            .map(field)
            .sum()
    };

    for row in &stats.rows {
        let team = team_of(row.player_id);
        let team_kills = sum(team, |r| r.kills);
        if row.kills + row.assists > team_kills {
            return Err(format!(
                "Player {} has {} kills + assists, but {} only got {} kills.",
                row.player_id,
                row.kills + row.assists,
                team_name(team),
                team_kills
            ));
        }
    }

    for totals in &stats.totals {
        let checks: [(&str, i64, i64); 4] = [
            ("kills", totals.kills, sum(totals.team, |r| r.kills)),
            ("deaths", totals.deaths, sum(totals.team, |r| r.deaths)),
            ("assists", totals.assists, sum(totals.team, |r| r.assists)),
            ("gold", totals.gold, sum(totals.team, |r| r.gold)),
        ];
        for (name, expected, actual) in checks {
            if expected != actual {
                return Err(format!(
                    "{} {} add up to {}, but the scoreboard total is {}.",
                    team_name(totals.team),
                    name,
                    actual,
                    expected
                ));
            }
        }
    }

    let mut warnings = Vec::new();
    for team in [Team::Blue, Team::Red] {
        let kills = sum(team, |r| r.kills);
        let enemy_deaths = sum(other(team), |r| r.deaths);
        if enemy_deaths < kills {
            warnings.push(format!(
                "{} got {} kills but {} only died {} times. Check the numbers.",
                team_name(team),
                kills,
                team_name(other(team)),
                enemy_deaths
            ));
        } else if enemy_deaths - kills > MAX_EXECUTION_GAP {
            warnings.push(format!(
                "{} died {} times to {} kills. That is {} more than usual executions explain.",
                team_name(other(team)),
                enemy_deaths,
                kills,
                enemy_deaths - kills
            ));
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Players 1-5 are Blue, 6-10 are Red.
    fn roster() -> Vec<(i64, Team)> {
        (1..=10)
            .map(|id| (id, if id <= 5 { Team::Blue } else { Team::Red }))
            .collect()
    }

    fn row(player_id: i64, kills: i64, deaths: i64, assists: i64, gold: i64) -> StatsRow {
        StatsRow {
            player_id,
            champion: format!("Champ{}", player_id),
            kills,
            deaths,
            assists,
            gold,
        }
    }

    // Blue: 15 kills, 15 deaths, 35 assists. Red: the same.
    fn valid() -> GameStats {
        let kills = [3, 2, 4, 1, 5];
        let assists = [5, 6, 7, 8, 9];
        let mut rows = Vec::new();
        for i in 0..10 {
            rows.push(row(i as i64 + 1, kills[i % 5], 3, assists[i % 5], 10_000));
        }
        GameStats {
            duration_seconds: 1800,
            rows,
            totals: vec![],
        }
    }

    fn error_of(stats: &GameStats) -> String {
        check_stats(stats, &roster()).unwrap_err()
    }

    #[test]
    fn accepts_valid_stats_without_warnings() {
        assert_eq!(check_stats(&valid(), &roster()), Ok(vec![]));
    }

    #[test]
    fn rejects_a_zero_or_negative_duration() {
        for seconds in [0, -5] {
            let mut stats = valid();
            stats.duration_seconds = seconds;
            assert!(error_of(&stats).contains("duration"));
        }
    }

    #[test]
    fn rejects_too_few_players() {
        let mut stats = valid();
        stats.rows.pop();
        assert!(error_of(&stats).contains("Expected 10"));
    }

    #[test]
    fn rejects_too_many_players() {
        let mut stats = valid();
        stats.rows.push(row(11, 0, 0, 0, 0));
        assert!(error_of(&stats).contains("Expected 10"));
    }

    #[test]
    fn rejects_a_player_who_was_not_in_the_game() {
        let mut stats = valid();
        stats.rows[9].player_id = 99;
        assert!(error_of(&stats).contains("99"));
    }

    #[test]
    fn rejects_the_same_player_twice() {
        let mut stats = valid();
        stats.rows[9].player_id = 1;
        assert!(error_of(&stats).contains("twice"));
    }

    #[test]
    fn rejects_a_blank_champion() {
        let mut stats = valid();
        stats.rows[3].champion = "   ".to_string();
        assert!(error_of(&stats).contains("champion"));
    }

    #[test]
    fn rejects_negative_numbers() {
        for field in 0..4 {
            let mut stats = valid();
            match field {
                0 => stats.rows[0].kills = -1,
                1 => stats.rows[0].deaths = -1,
                2 => stats.rows[0].assists = -1,
                _ => stats.rows[0].gold = -1,
            }
            assert!(error_of(&stats).contains("negative"), "field {}", field);
        }
    }

    #[test]
    fn rejects_kills_plus_assists_above_the_teams_kills() {
        let mut stats = valid();
        stats.rows[0].assists = 14; // 3 kills + 14 assists = 17, but Blue only got 15 kills
        assert!(error_of(&stats).contains("only got 15 kills"));
    }

    #[test]
    fn allows_kills_plus_assists_equal_to_the_teams_kills() {
        let mut stats = valid();
        stats.rows[0].assists = 12; // 3 + 12 = 15
        assert!(check_stats(&stats, &roster()).is_ok());
    }

    #[test]
    fn matching_scoreboard_totals_pass() {
        let mut stats = valid();
        stats.totals = vec![
            TeamTotals {
                team: Team::Blue,
                kills: 15,
                deaths: 15,
                assists: 35,
                gold: 50_000,
            },
            TeamTotals {
                team: Team::Red,
                kills: 15,
                deaths: 15,
                assists: 35,
                gold: 50_000,
            },
        ];
        assert_eq!(check_stats(&stats, &roster()), Ok(vec![]));
    }

    #[test]
    fn a_wrong_scoreboard_total_is_an_error_naming_the_field() {
        for (field, expected_word) in [(0, "kills"), (1, "deaths"), (2, "assists"), (3, "gold")] {
            let mut totals = TeamTotals {
                team: Team::Red,
                kills: 15,
                deaths: 15,
                assists: 35,
                gold: 50_000,
            };
            match field {
                0 => totals.kills += 1,
                1 => totals.deaths += 1,
                2 => totals.assists += 1,
                _ => totals.gold += 1,
            }
            let mut stats = valid();
            stats.totals = vec![totals];

            let error = error_of(&stats);

            assert!(
                error.contains("Red") && error.contains(expected_word),
                "field {}: {}",
                field,
                error
            );
        }
    }

    #[test]
    fn totals_for_only_one_team_are_fine() {
        let mut stats = valid();
        stats.totals = vec![TeamTotals {
            team: Team::Blue,
            kills: 15,
            deaths: 15,
            assists: 35,
            gold: 50_000,
        }];
        assert!(check_stats(&stats, &roster()).is_ok());
    }

    #[test]
    fn warns_when_a_team_has_more_kills_than_the_enemy_has_deaths() {
        let mut stats = valid();
        stats.rows[5].deaths = 0; // Red now has 12 deaths, Blue got 15 kills
        stats.rows[6].deaths = 3;

        let warnings = check_stats(&stats, &roster()).unwrap();

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Blue got 15 kills"), "{:?}", warnings);
    }

    #[test]
    fn a_few_executions_are_not_a_warning() {
        // Red dies 15 + 3 times to Blue's 15 kills: exactly the allowed gap
        let mut stats = valid();
        stats.rows[5].deaths += 3;
        assert_eq!(check_stats(&stats, &roster()), Ok(vec![]));
    }

    #[test]
    fn one_execution_is_normal() {
        let mut stats = valid();
        stats.rows[5].deaths += 1;
        assert_eq!(check_stats(&stats, &roster()), Ok(vec![]));
    }

    #[test]
    fn warns_above_the_execution_limit() {
        let mut stats = valid();
        stats.rows[5].deaths += MAX_EXECUTION_GAP + 1;

        let warnings = check_stats(&stats, &roster()).unwrap();

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Red died"), "{:?}", warnings);
    }

    #[test]
    fn accepts_a_real_scoreboard() {
        // Numbers from a real post-game screen: Team 1 lost 26-46 on kills.
        let team1 = [
            (1, 8, 17, 9_363),
            (6, 7, 5, 12_994),
            (4, 11, 12, 11_726),
            (7, 10, 6, 14_923),
            (8, 10, 7, 13_219),
        ];
        let team2 = [
            (4, 7, 10, 10_758),
            (8, 1, 13, 16_604),
            (18, 8, 6, 18_658),
            (6, 9, 14, 14_749),
            (10, 2, 16, 12_138),
        ];
        let mut rows = Vec::new();
        for (i, (k, d, a, g)) in team1.iter().enumerate() {
            rows.push(row(i as i64 + 1, *k, *d, *a, *g));
        }
        for (i, (k, d, a, g)) in team2.iter().enumerate() {
            rows.push(row(i as i64 + 6, *k, *d, *a, *g));
        }
        let stats = GameStats {
            duration_seconds: 30 * 60 + 43,
            rows,
            totals: vec![
                TeamTotals {
                    team: Team::Blue,
                    kills: 26,
                    deaths: 46,
                    assists: 47,
                    gold: 62_225,
                },
                TeamTotals {
                    team: Team::Red,
                    kills: 46,
                    deaths: 27,
                    assists: 59,
                    gold: 72_907,
                },
            ],
        };

        // Red has 27 deaths to Blue's 26 kills: one execution, no warning
        assert_eq!(check_stats(&stats, &roster()), Ok(vec![]));
    }

    #[test]
    fn a_misread_digit_in_a_real_scoreboard_is_caught() {
        let mut stats = valid();
        stats.totals = vec![TeamTotals {
            team: Team::Blue,
            kills: 15,
            deaths: 15,
            assists: 35,
            gold: 50_000,
        }];
        stats.rows[0].gold = 19_363; // 9,363 misread as 19,363
        assert!(error_of(&stats).contains("gold"));
    }
}
