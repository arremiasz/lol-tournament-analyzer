use crate::bot::{BotMatch, parse_role, parse_team};
use crate::db::Player;
use crate::game::{Role, Team};
use std::collections::HashSet;
use std::fmt;

#[derive(Debug, PartialEq)]
pub struct ImportedRow {
    pub player_id: i64,
    pub team: Team,
    pub role: Role,
    pub mmr_before: i64,
    pub mmr_after: i64,
}

#[derive(Debug, PartialEq)]
pub struct ImportedGame {
    pub bot_game_id: String,
    pub played_at: i64,
    pub winning_team: Team,
    pub rows: Vec<ImportedRow>,
}

#[derive(Debug, PartialEq)]
pub enum ImportError {
    // Discord names of players the bot knows but we have not registered.
    UnknownPlayers(Vec<String>),
    Invalid(String),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownPlayers(names) => write!(
                f,
                "not registered, or registered without a Discord ID: {}",
                names.join(", ")
            ),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

pub fn plan_import(m: &BotMatch, players: &[Player]) -> Result<ImportedGame, ImportError> {
    if m.game_id.trim().is_empty() {
        return Err(ImportError::Invalid("Game ID cannot be blank".to_string()));
    }
    if m.game != "lol" {
        return Err(ImportError::Invalid(format!(
            "Unsupported game: {}",
            m.game
        )));
    }

    let played_at = m.played_at().map_err(ImportError::Invalid)?;
    let winning_team = m.winning_team().map_err(ImportError::Invalid)?;

    if m.teams.len() != 2 {
        return Err(ImportError::Invalid(format!(
            "Expected 2 teams, found {}",
            m.teams.len()
        )));
    }

    let mut sides = Vec::new();
    let mut discord_ids = HashSet::new();
    let mut validated_players = Vec::new();

    for team in &m.teams {
        let side = parse_team(&team.team).map_err(ImportError::Invalid)?;
        if sides.contains(&side) {
            return Err(ImportError::Invalid(format!(
                "Team side {:?} is listed more than once",
                side
            )));
        }
        sides.push(side);

        if team.players.len() != 5 {
            return Err(ImportError::Invalid(format!(
                "Team {:?} has {} players, expected 5",
                side,
                team.players.len()
            )));
        }

        let mut roles = Vec::new();
        for player in &team.players {
            let role = parse_role(&player.role).map_err(ImportError::Invalid)?;
            if roles.contains(&role) {
                return Err(ImportError::Invalid(format!(
                    "Team {:?} has multiple players in role {:?}",
                    side, role
                )));
            }
            roles.push(role);

            if !discord_ids.insert(player.user_id.clone()) {
                return Err(ImportError::Invalid(format!(
                    "Discord ID {} appears more than once in the match",
                    player.user_id
                )));
            }

            validated_players.push((player, side, role));
        }
    }

    let mut rows = Vec::with_capacity(validated_players.len());
    let mut unregistered = Vec::new();

    for (bot_player, team, role) in validated_players {
        if let Some(player) = players
            .iter()
            .find(|x| x.discord_id.as_deref() == Some(bot_player.user_id.as_str()))
        {
            rows.push(ImportedRow {
                player_id: player.id,
                team,
                role,
                mmr_before: bot_player.old_mmr,
                mmr_after: bot_player.now_mmr,
            });
        } else {
            unregistered.push(bot_player.name.clone());
        }
    }

    if !unregistered.is_empty() {
        return Err(ImportError::UnknownPlayers(unregistered));
    }

    Ok(ImportedGame {
        bot_game_id: m.game_id.clone(),
        played_at,
        winning_team,
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::{BotPlayer, BotTeam};

    const ROLES: [&str; 5] = ["top", "jungle", "mid", "adc", "support"];

    fn bot_player(user_id: &str, name: &str, role: &str, old: i64, now: i64) -> BotPlayer {
        BotPlayer {
            user_id: user_id.to_string(),
            name: name.to_string(),
            role: role.to_string(),
            game_character: None,
            old_mmr: old,
            now_mmr: now,
            mmr_change: now - old,
        }
    }

    // Blue players have user IDs 101..105, red players 201..205.
    fn bot_team(side: &str, result: &str, first_id: i64) -> BotTeam {
        BotTeam {
            team: side.to_string(),
            result: result.to_string(),
            players: ROLES
                .iter()
                .enumerate()
                .map(|(i, role)| {
                    let id = first_id + i as i64;
                    let (old, now) = if result == "won" {
                        (834, 969)
                    } else {
                        (834, 731)
                    };
                    bot_player(&id.to_string(), &format!("{}{}", side, i), role, old, now)
                })
                .collect(),
        }
    }

    fn bot_match() -> BotMatch {
        BotMatch {
            game_id: "aaaa1111".to_string(),
            game: "lol".to_string(),
            queue_channel_id: "1".to_string(),
            time: "2026-12-13T03:44:06".to_string(),
            season_number: None,
            teams: vec![bot_team("blue", "lost", 101), bot_team("red", "won", 201)],
        }
    }

    fn registered(first_id: i64, count: i64) -> Vec<Player> {
        (0..count)
            .map(|i| Player {
                id: first_id + i,
                riot_id: format!("P{}#NA1", first_id + i),
                seed_lp: None,
                discord_id: Some((first_id + i).to_string()),
            })
            .collect()
    }

    fn everyone() -> Vec<Player> {
        let mut players = registered(101, 5);
        players.extend(registered(201, 5));
        players
    }

    #[test]
    fn plans_a_full_game() {
        let game = plan_import(&bot_match(), &everyone()).unwrap();

        assert_eq!(game.bot_game_id, "aaaa1111");
        assert_eq!(game.played_at, 1_797_133_446);
        assert_eq!(game.winning_team, Team::Red);
        assert_eq!(game.rows.len(), 10);
    }

    #[test]
    fn rows_carry_team_role_and_mmr() {
        let game = plan_import(&bot_match(), &everyone()).unwrap();

        let blue_top = game.rows.iter().find(|r| r.player_id == 101).unwrap();
        assert_eq!(blue_top.team, Team::Blue);
        assert_eq!(blue_top.role, Role::Top);
        assert_eq!((blue_top.mmr_before, blue_top.mmr_after), (834, 731));

        let red_adc = game.rows.iter().find(|r| r.player_id == 204).unwrap();
        assert_eq!(red_adc.team, Team::Red);
        assert_eq!(red_adc.role, Role::Bot);
        assert_eq!((red_adc.mmr_before, red_adc.mmr_after), (834, 969));
    }

    #[test]
    fn matches_players_by_discord_id_not_by_order() {
        let mut players = everyone();
        players.reverse();

        let game = plan_import(&bot_match(), &players).unwrap();

        let blue_top = game.rows.iter().find(|r| r.player_id == 101).unwrap();
        assert_eq!(blue_top.role, Role::Top);
    }

    #[test]
    fn lists_every_unregistered_player() {
        let mut players = everyone();
        players.retain(|p| p.id != 102 && p.id != 205);

        let error = plan_import(&bot_match(), &players).unwrap_err();

        assert_eq!(
            error,
            ImportError::UnknownPlayers(vec!["blue1".to_string(), "red4".to_string()])
        );
    }

    #[test]
    fn a_player_without_a_discord_id_counts_as_unregistered() {
        let mut players = everyone();
        players.iter_mut().find(|p| p.id == 103).unwrap().discord_id = None;

        let error = plan_import(&bot_match(), &players).unwrap_err();

        assert_eq!(
            error,
            ImportError::UnknownPlayers(vec!["blue2".to_string()])
        );
    }

    fn assert_invalid(m: &BotMatch) {
        let result = plan_import(m, &everyone());
        assert!(
            matches!(result, Err(ImportError::Invalid(_))),
            "got {:?}",
            result
        );
    }

    #[test]
    fn rejects_a_team_that_is_not_five_players() {
        let mut m = bot_match();
        m.teams[0].players.pop();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_two_players_in_the_same_role() {
        let mut m = bot_match();
        m.teams[0].players[1].role = "top".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_the_same_player_twice() {
        let mut m = bot_match();
        m.teams[1].players[0].user_id = "101".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_a_game_that_is_not_lol() {
        let mut m = bot_match();
        m.game = "valorant".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_the_wrong_number_of_teams() {
        let mut m = bot_match();
        m.teams.pop();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_two_teams_on_the_same_side() {
        let mut m = bot_match();
        m.teams[1].team = "blue".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_a_game_with_no_winner() {
        let mut m = bot_match();
        m.teams[1].result = "lost".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_a_bad_time() {
        let mut m = bot_match();
        m.time = "yesterday".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_a_blank_game_id() {
        let mut m = bot_match();
        m.game_id = "  ".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn rejects_an_unknown_role() {
        let mut m = bot_match();
        m.teams[0].players[0].role = "fill".to_string();

        assert_invalid(&m);
    }

    #[test]
    fn unknown_players_are_listed_in_the_message() {
        let error = ImportError::UnknownPlayers(vec!["Ann".to_string(), "Bob".to_string()]);

        let text = error.to_string();

        assert!(text.contains("Ann, Bob"), "unexpected message: {}", text);
        assert!(text.contains("Discord ID"), "unexpected message: {}", text);
    }

    #[test]
    fn invalid_matches_show_their_own_message() {
        let error = ImportError::Invalid("Game x has 1 teams, expected 2.".to_string());

        assert_eq!(
            error.to_string(),
            "Game x has 1 teams, expected 2."
        );
    }
}
