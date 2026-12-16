//! How every player's numbers moved over the season, game by game, for the big graph.
//!
//! Every series has one more value than there are games: index 0 is the start (before any
//! game) and index n is right after the nth game. A player who did not play a game keeps
//! their value, which draws as a flat line.

use crate::boards::{self, MmrHistory, PerfRow};
use crate::score::headline_score;
use sqlx::Row;
use sqlx::sqlite::SqlitePool;
use std::collections::HashMap;

/// What the performance series starts at: the role average.
pub const PERFORMANCE_START: f64 = 100.0;

#[derive(Debug, Clone, PartialEq)]
pub struct HistRow {
    pub player_id: i64,
    pub riot_id: String,
    pub team: String,
    pub role: String,
    pub mmr_before: Option<i64>,
    pub mmr_after: Option<i64>,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub gold: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistGame {
    pub game_id: i64,
    pub bot_game_id: String,
    pub played_at: i64,
    pub winning_team: String,
    pub duration_seconds: Option<i64>,
    pub rows: Vec<HistRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub player_id: i64,
    pub values: Vec<f64>,
}

#[derive(Debug, PartialEq)]
pub struct GameMark {
    pub bot_game_id: String,
    pub played_at: i64,
    pub winning_team: String,
    pub player_ids: Vec<i64>,
}

#[derive(Debug, PartialEq)]
pub struct History {
    pub games: Vec<GameMark>,
    /// (player id, Riot ID) for everyone who played at least one game.
    pub players: Vec<(i64, String)>,
    pub score: Vec<Series>,
    pub mmr: Vec<Series>,
    pub vs_seed: Vec<Series>,
    pub performance: Vec<Series>,
}

/// `games` must be oldest first.
pub fn build(games: &[HistGame]) -> History {
    let total = games.len();

    // everyone who played, in a stable order
    let mut players: Vec<(i64, String)> = Vec::new();
    for game in games {
        for row in &game.rows {
            if !players.iter().any(|(id, _)| *id == row.player_id) {
                players.push((row.player_id, row.riot_id.clone()));
            }
        }
    }
    players.sort_by_key(|(id, _)| *id);

    let marks = games
        .iter()
        .map(|g| GameMark {
            bot_game_id: g.bot_game_id.clone(),
            played_at: g.played_at,
            winning_team: g.winning_team.clone(),
            player_ids: g.rows.iter().map(|r| r.player_id).collect(),
        })
        .collect();

    // ---- season score: the headline formula after each game ----
    let mut score = Vec::new();
    for (player_id, _) in &players {
        let (mut wins, mut played) = (0, 0);
        let mut values = vec![headline_score(0, 0)];
        for game in games {
            if let Some(row) = game.rows.iter().find(|r| r.player_id == *player_id) {
                played += 1;
                if row.team == game.winning_team {
                    wins += 1;
                }
            }
            values.push(headline_score(wins, played));
        }
        score.push(Series {
            player_id: *player_id,
            values,
        });
    }

    // ---- MMR from the bot's match records ----
    let mut mmr = Vec::new();
    // per player: the seed and the MMR after each game they played, plus the games they played
    let mut mmr_games: HashMap<i64, (i64, Vec<(usize, i64)>)> = HashMap::new();
    for (player_id, _) in &players {
        let mut seed = None;
        let mut after = Vec::new();
        for (t, game) in games.iter().enumerate() {
            if let Some(row) = game.rows.iter().find(|r| r.player_id == *player_id) {
                if let (Some(before), Some(now)) = (row.mmr_before, row.mmr_after) {
                    seed.get_or_insert(before);
                    after.push((t, now));
                }
            }
        }
        if let Some(seed) = seed {
            let mut values = vec![seed as f64];
            let mut current = seed;
            for t in 0..total {
                if let Some((_, now)) = after.iter().find(|(g, _)| *g == t) {
                    current = *now;
                }
                values.push(current as f64);
            }
            mmr.push(Series {
                player_id: *player_id,
                values,
            });
            mmr_games.insert(*player_id, (seed, after));
        }
    }

    // ---- vs seed: the board's calculation, as it stood after each game ----
    let name_of: HashMap<i64, &str> = players
        .iter()
        .map(|(id, name)| (*id, name.as_str()))
        .collect();
    let mut vs_seed_values: HashMap<i64, Vec<f64>> =
        mmr_games.keys().map(|id| (*id, vec![0.0])).collect();
    for t in 0..total {
        let histories: Vec<MmrHistory> = mmr_games
            .iter()
            .map(|(player_id, (seed, after))| MmrHistory {
                riot_id: name_of[player_id].to_string(),
                seed: *seed,
                after: after
                    .iter()
                    .filter(|(g, _)| *g <= t)
                    .map(|(_, v)| *v)
                    .collect(),
                current: None,
            })
            .collect();
        let board = boards::vs_seed(&histories);
        for (player_id, values) in vs_seed_values.iter_mut() {
            let value = board
                .iter()
                .find(|entry| entry.riot_id == name_of[player_id])
                .map(|entry| entry.vs_seed)
                .unwrap_or(0.0);
            values.push(value);
        }
    }
    let mut vs_seed: Vec<Series> = vs_seed_values
        .into_iter()
        .map(|(player_id, values)| Series { player_id, values })
        .collect();
    vs_seed.sort_by_key(|s| s.player_id);

    // ---- performance: running average of the per-game scores ----
    let mut perf_rows: Vec<PerfRow> = Vec::new();
    let mut perf_at: Vec<(usize, i64)> = Vec::new(); // (game index, player id) per perf row
    for (t, game) in games.iter().enumerate() {
        let Some(duration) = game.duration_seconds else {
            continue;
        };
        for row in &game.rows {
            if let (Some(kills), Some(deaths), Some(assists), Some(gold)) =
                (row.kills, row.deaths, row.assists, row.gold)
            {
                perf_rows.push(PerfRow {
                    riot_id: row.riot_id.clone(),
                    game_id: game.game_id,
                    team: row.team.clone(),
                    role: row.role.clone(),
                    kills,
                    deaths,
                    assists,
                    gold,
                    duration_seconds: duration,
                });
                perf_at.push((t, row.player_id));
            }
        }
    }
    let per_game = boards::game_scores(&perf_rows);
    let mut performance = Vec::new();
    for (player_id, _) in &players {
        let mut values = vec![PERFORMANCE_START];
        let (mut sum, mut count) = (0.0, 0.0);
        for t in 0..total {
            for (k, (game, who)) in perf_at.iter().enumerate() {
                if *game == t && who == player_id {
                    sum += per_game[k];
                    count += 1.0;
                }
            }
            values.push(if count > 0.0 {
                sum / count
            } else {
                PERFORMANCE_START
            });
        }
        performance.push(Series {
            player_id: *player_id,
            values,
        });
    }

    History {
        games: marks,
        players,
        score,
        mmr,
        vs_seed,
        performance,
    }
}

/// Every game with its ten rows, oldest first.
pub async fn load_games(pool: &SqlitePool) -> Result<Vec<HistGame>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT g.id AS game_id, g.bot_game_id, g.played_at, g.winning_team, g.duration_seconds,
                gp.player_id, p.riot_id, gp.team, gp.role, gp.mmr_before, gp.mmr_after,
                gp.kills, gp.deaths, gp.assists, gp.gold
         FROM games g
         JOIN game_players gp ON gp.game_id = g.id
         JOIN players p ON p.id = gp.player_id
         ORDER BY g.played_at, g.id, gp.team, gp.role",
    )
    .fetch_all(pool)
    .await?;

    let mut games: Vec<HistGame> = Vec::new();
    for row in rows {
        let game_id: i64 = row.try_get("game_id")?;
        if games.last().map(|g| g.game_id) != Some(game_id) {
            games.push(HistGame {
                game_id,
                bot_game_id: row.try_get("bot_game_id")?,
                played_at: row.try_get("played_at")?,
                winning_team: row.try_get("winning_team")?,
                duration_seconds: row.try_get("duration_seconds")?,
                rows: Vec::new(),
            });
        }
        games.last_mut().unwrap().rows.push(HistRow {
            player_id: row.try_get("player_id")?,
            riot_id: row.try_get("riot_id")?,
            team: row.try_get("team")?,
            role: row.try_get("role")?,
            mmr_before: row.try_get("mmr_before")?,
            mmr_after: row.try_get("mmr_after")?,
            kills: row.try_get("kills")?,
            deaths: row.try_get("deaths")?,
            assists: row.try_get("assists")?,
            gold: row.try_get("gold")?,
        });
    }
    Ok(games)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        player_id: i64,
        team: &str,
        mmr: Option<(i64, i64)>,
        stats: Option<(i64, i64, i64, i64)>,
    ) -> HistRow {
        HistRow {
            player_id,
            riot_id: format!("P{}#NA1", player_id),
            team: team.to_string(),
            role: "Mid".to_string(),
            mmr_before: mmr.map(|m| m.0),
            mmr_after: mmr.map(|m| m.1),
            kills: stats.map(|s| s.0),
            deaths: stats.map(|s| s.1),
            assists: stats.map(|s| s.2),
            gold: stats.map(|s| s.3),
        }
    }

    fn game(id: i64, winner: &str, rows: Vec<HistRow>) -> HistGame {
        HistGame {
            game_id: id,
            bot_game_id: format!("g{}", id),
            played_at: 1_000 + id * 100,
            winning_team: winner.to_string(),
            duration_seconds: Some(1800),
            rows,
        }
    }

    fn series(list: &[Series], player_id: i64) -> &Vec<f64> {
        &list
            .iter()
            .find(|s| s.player_id == player_id)
            .unwrap()
            .values
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// 1 and 2 play game 1 (1 wins); 1 and 3 play game 2 (3 wins); 2 sits out game 2.
    fn sample() -> Vec<HistGame> {
        vec![
            game(
                1,
                "Blue",
                vec![
                    row(1, "Blue", Some((1000, 1100)), None),
                    row(2, "Red", Some((1000, 900)), None),
                ],
            ),
            game(
                2,
                "Red",
                vec![
                    row(1, "Blue", Some((1100, 1050)), None),
                    row(3, "Red", Some((1200, 1260)), None),
                ],
            ),
        ]
    }

    #[test]
    fn nothing_played_gives_an_empty_history() {
        let h = build(&[]);
        assert!(h.games.is_empty() && h.players.is_empty() && h.score.is_empty());
    }

    #[test]
    fn every_series_has_a_start_value_plus_one_per_game() {
        let h = build(&sample());
        assert_eq!(h.games.len(), 2);
        for list in [&h.score, &h.mmr, &h.vs_seed, &h.performance] {
            assert!(list.iter().all(|s| s.values.len() == 3), "{:?}", list);
        }
        assert_eq!(
            h.players.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn game_marks_say_who_played_and_who_won() {
        let h = build(&sample());
        assert_eq!(h.games[0].bot_game_id, "g1");
        assert_eq!(h.games[0].winning_team, "Blue");
        assert_eq!(h.games[1].player_ids, [1, 3]);
    }

    #[test]
    fn score_follows_the_headline_formula_after_each_game() {
        let h = build(&sample());
        let p1 = series(&h.score, 1);
        assert!(close(p1[0], headline_score(0, 0)));
        assert!(close(p1[1], headline_score(1, 1)));
        assert!(
            close(p1[2], headline_score(1, 2)),
            "won game 1, lost game 2"
        );
    }

    #[test]
    fn a_player_who_sits_a_game_out_stays_flat() {
        let h = build(&sample());
        let p2 = series(&h.score, 2); // played game 1 only
        assert!(close(p2[1], headline_score(0, 1)));
        assert!(close(p2[2], p2[1]), "no game 2, so the line does not move");
        assert!(close(series(&h.mmr, 2)[2], series(&h.mmr, 2)[1]));
    }

    #[test]
    fn a_player_who_has_not_played_yet_sits_at_the_start_value() {
        let h = build(&sample());
        let p3 = series(&h.score, 3); // first plays in game 2
        assert!(close(p3[1], p3[0]) && close(p3[0], headline_score(0, 0)));
        assert!(close(p3[2], headline_score(1, 1)));
        let m3 = series(&h.mmr, 3);
        assert_eq!(
            (m3[0], m3[1], m3[2]),
            (1200.0, 1200.0, 1260.0),
            "flat at the seed until they play"
        );
    }

    #[test]
    fn mmr_starts_at_the_seed_and_follows_the_matches() {
        let h = build(&sample());
        assert_eq!(series(&h.mmr, 1), &vec![1000.0, 1100.0, 1050.0]);
        assert_eq!(series(&h.mmr, 2), &vec![1000.0, 900.0, 900.0]);
    }

    #[test]
    fn players_without_mmr_records_have_no_mmr_or_vs_seed_series() {
        let games = vec![game(
            1,
            "Blue",
            vec![
                row(1, "Blue", None, None),
                row(2, "Red", Some((1000, 950)), None),
            ],
        )];
        let h = build(&games);
        assert!(h.mmr.iter().all(|s| s.player_id != 1));
        assert!(h.vs_seed.iter().all(|s| s.player_id != 1));
        assert_eq!(h.score.len(), 2, "they still have a score");
    }

    #[test]
    fn vs_seed_is_zero_before_a_players_first_game_and_matches_the_board_at_the_end() {
        let h = build(&sample());
        assert_eq!(series(&h.vs_seed, 3)[0], 0.0);
        assert_eq!(series(&h.vs_seed, 3)[1], 0.0, "has not played yet");
        // the final point equals the board computed from the full histories
        let board = boards::vs_seed(&[
            MmrHistory {
                riot_id: "P1#NA1".into(),
                seed: 1000,
                after: vec![1100, 1050],
                current: None,
            },
            MmrHistory {
                riot_id: "P2#NA1".into(),
                seed: 1000,
                after: vec![900],
                current: None,
            },
            MmrHistory {
                riot_id: "P3#NA1".into(),
                seed: 1200,
                after: vec![1260],
                current: None,
            },
        ]);
        for (id, name) in [(1, "P1#NA1"), (2, "P2#NA1"), (3, "P3#NA1")] {
            let expected = board.iter().find(|e| e.riot_id == name).unwrap().vs_seed;
            assert!(
                close(*series(&h.vs_seed, id).last().unwrap(), expected),
                "player {}",
                id
            );
        }
    }

    #[test]
    fn performance_starts_at_the_role_average_and_is_flat_without_stats() {
        let h = build(&sample());
        assert!(
            series(&h.performance, 1)
                .iter()
                .all(|v| close(*v, PERFORMANCE_START))
        );
    }

    #[test]
    fn performance_is_a_running_average_of_the_games_with_stats() {
        // game 1: player 1 clearly outplays player 2. game 2 has no stats.
        let games = vec![
            game(
                1,
                "Blue",
                vec![
                    row(1, "Blue", None, Some((8, 1, 6, 15_000))),
                    row(2, "Red", None, Some((1, 7, 2, 8_000))),
                ],
            ),
            game(
                2,
                "Red",
                vec![row(1, "Blue", None, None), row(2, "Red", None, None)],
            ),
        ];
        let h = build(&games);
        let p1 = series(&h.performance, 1);
        let p2 = series(&h.performance, 2);
        assert!(close(p1[0], PERFORMANCE_START));
        assert!(p1[1] > PERFORMANCE_START && p2[1] < PERFORMANCE_START);
        assert!(
            close(p1[2], p1[1]),
            "a game without stats does not move the line"
        );
    }

    #[test]
    fn performance_ignores_games_without_a_duration() {
        let mut g = game(
            1,
            "Blue",
            vec![
                row(1, "Blue", None, Some((8, 1, 6, 15_000))),
                row(2, "Red", None, Some((1, 7, 2, 8_000))),
            ],
        );
        g.duration_seconds = None;
        let h = build(&[g]);
        assert!(close(series(&h.performance, 1)[1], PERFORMANCE_START));
    }
}
