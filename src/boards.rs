//! The performance, MVP and vs-seed boards. The season standings are in score.rs.
//!
//! The calculations are plain functions over plain data so they are easy to
//! test. The functions that read the database are at the bottom.

use sqlx::Row;
use sqlx::sqlite::SqlitePool;
use std::collections::HashMap;

/// One player's KDA in one game is capped here. High on purpose: real games reach 12, 15 and 30,
/// and a low cap made different big games look identical. It only stops an absurd outlier.
pub const KDA_CAP: f64 = 50.0;

// ---------- performance ----------

#[derive(Debug, Clone, PartialEq)]
pub struct PerfRow {
    pub riot_id: String,
    pub game_id: i64,
    pub team: String,
    pub role: String,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
    pub gold: i64,
    pub duration_seconds: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PerformanceEntry {
    pub riot_id: String,
    pub games: i64,
    /// Averages over the player's games.
    pub kda: f64,
    pub kill_participation: f64,
    pub gold_per_minute: f64,
    /// 100 means the role average. Equal weight for KDA, kill participation and gold per minute.
    pub score: f64,
    /// Each part against the role average, as a percentage (100 = average); the score is their mean.
    pub kda_vs_role: f64,
    pub kp_vs_role: f64,
    pub gold_vs_role: f64,
    /// The roles played, most games first, e.g. "Support, Mid".
    pub roles: String,
}

struct Metrics {
    kda: f64,
    kp: f64,
    gpm: f64,
}

fn metrics(row: &PerfRow, team_kills: i64) -> Metrics {
    let involved = (row.kills + row.assists) as f64;
    let kda = (involved / row.deaths.max(1) as f64).min(KDA_CAP);
    let kp = if team_kills > 0 {
        involved / team_kills as f64
    } else {
        0.0
    };
    let gpm = row.gold as f64 / (row.duration_seconds as f64 / 60.0);
    Metrics { kda, kp, gpm }
}

fn ratio(value: f64, average: f64) -> f64 {
    if average > 0.0 { value / average } else { 1.0 }
}

/// One row's metrics, each part against the role average (1.0 = average), and the game score.
struct Scored {
    m: Metrics,
    rel: [f64; 3],
    score: f64,
}

/// Each row's metrics and its score for that one game (100 = the role average), in the input order.
fn scored(rows: &[PerfRow]) -> Vec<Scored> {
    // team kills per (game, team)
    let mut team_kills: HashMap<(i64, &str), i64> = HashMap::new();
    for row in rows {
        *team_kills
            .entry((row.game_id, row.team.as_str()))
            .or_default() += row.kills;
    }

    let all: Vec<Metrics> = rows
        .iter()
        .map(|row| metrics(row, team_kills[&(row.game_id, row.team.as_str())]))
        .collect();

    // role averages of each metric
    let mut sums: HashMap<&str, (f64, f64, f64, f64)> = HashMap::new();
    for (row, m) in rows.iter().zip(&all) {
        let entry = sums.entry(row.role.as_str()).or_default();
        entry.0 += m.kda;
        entry.1 += m.kp;
        entry.2 += m.gpm;
        entry.3 += 1.0;
    }

    rows.iter()
        .zip(all)
        .map(|(row, m)| {
            let (k, p, g, n) = sums[row.role.as_str()];
            let rel = [ratio(m.kda, k / n), ratio(m.kp, p / n), ratio(m.gpm, g / n)];
            let score = 100.0 * (rel[0] + rel[1] + rel[2]) / 3.0;
            Scored { m, rel, score }
        })
        .collect()
}

/// The score of each row for its one game, in the input order. Used for the history graph.
pub fn game_scores(rows: &[PerfRow]) -> Vec<f64> {
    scored(rows).into_iter().map(|s| s.score).collect()
}

pub fn performance(rows: &[PerfRow]) -> Vec<PerformanceEntry> {
    struct Acc {
        games: i64,
        kda: f64,
        kp: f64,
        gpm: f64,
        score: f64,
        rel: [f64; 3],
        roles: HashMap<String, i64>,
    }
    let mut per_player: HashMap<&str, Acc> = HashMap::new();
    for (row, sc) in rows.iter().zip(scored(rows)) {
        let (m, game_score) = (sc.m, sc.score);
        let acc = per_player.entry(row.riot_id.as_str()).or_insert(Acc {
            games: 0,
            kda: 0.0,
            kp: 0.0,
            gpm: 0.0,
            score: 0.0,
            rel: [0.0; 3],
            roles: HashMap::new(),
        });
        for k in 0..3 {
            acc.rel[k] += sc.rel[k];
        }
        *acc.roles.entry(row.role.clone()).or_default() += 1;
        acc.games += 1;
        acc.kda += m.kda;
        acc.kp += m.kp;
        acc.gpm += m.gpm;
        acc.score += game_score;
    }

    let mut entries: Vec<PerformanceEntry> = per_player
        .into_iter()
        .map(|(riot_id, a)| {
            let n = a.games as f64;
            PerformanceEntry {
                riot_id: riot_id.to_string(),
                games: a.games,
                kda: a.kda / n,
                kill_participation: a.kp / n,
                gold_per_minute: a.gpm / n,
                score: a.score / n,
                kda_vs_role: 100.0 * a.rel[0] / n,
                kp_vs_role: 100.0 * a.rel[1] / n,
                gold_vs_role: 100.0 * a.rel[2] / n,
                roles: {
                    let mut roles: Vec<(String, i64)> = a.roles.into_iter().collect();
                    roles.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(&y.0)));
                    roles
                        .into_iter()
                        .map(|(r, _)| r)
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(b.games.cmp(&a.games))
            .then(a.riot_id.to_lowercase().cmp(&b.riot_id.to_lowercase()))
    });
    entries
}

// ---------- MVP ----------

#[derive(Debug, Clone, PartialEq)]
pub struct MvpEntry {
    pub riot_id: String,
    pub votes: i64,
}

/// Players with no votes are left off. Ties are sorted by name.
pub fn mvp_board(votes: &[(String, i64)]) -> Vec<MvpEntry> {
    let mut entries: Vec<MvpEntry> = votes
        .iter()
        .filter(|(_, v)| *v > 0)
        .map(|(riot_id, v)| MvpEntry {
            riot_id: riot_id.clone(),
            votes: *v,
        })
        .collect();
    entries.sort_by(|a, b| {
        b.votes
            .cmp(&a.votes)
            .then(a.riot_id.to_lowercase().cmp(&b.riot_id.to_lowercase()))
    });
    entries
}

// ---------- vs seed ----------

#[derive(Debug, Clone, PartialEq)]
pub struct MmrHistory {
    pub riot_id: String,
    /// The MMR before their first game: their seed.
    pub seed: i64,
    /// MMR after each game, oldest first.
    pub after: Vec<i64>,
    /// The bot's live MMR if we have it. Otherwise the MMR after the last game is used.
    pub current: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VsSeedEntry {
    pub riot_id: String,
    pub games: i64,
    pub seed: i64,
    pub current: i64,
    /// current - seed
    pub gain: i64,
    /// What the group gained on average after the same number of games.
    pub expected_gain: f64,
    /// gain - expected_gain. Positive means beating the seed.
    pub vs_seed: f64,
}

pub fn vs_seed(histories: &[MmrHistory]) -> Vec<VsSeedEntry> {
    let mut entries: Vec<VsSeedEntry> = histories
        .iter()
        .filter(|h| !h.after.is_empty())
        .map(|h| {
            let games = h.after.len();
            // everyone who has played at least this many games
            let gains: Vec<f64> = histories
                .iter()
                .filter(|other| other.after.len() >= games)
                .map(|other| (other.after[games - 1] - other.seed) as f64)
                .collect();
            let expected_gain = gains.iter().sum::<f64>() / gains.len() as f64;
            let current = h.current.unwrap_or(*h.after.last().unwrap());
            let gain = current - h.seed;
            VsSeedEntry {
                riot_id: h.riot_id.clone(),
                games: games as i64,
                seed: h.seed,
                current,
                gain,
                expected_gain,
                vs_seed: gain as f64 - expected_gain,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.vs_seed
            .total_cmp(&a.vs_seed)
            .then(b.games.cmp(&a.games))
            .then(a.riot_id.to_lowercase().cmp(&b.riot_id.to_lowercase()))
    });
    entries
}

// ---------- reading from the database ----------

/// Rows of games that have screenshot stats applied.
pub async fn performance_rows(pool: &SqlitePool) -> Result<Vec<PerfRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.riot_id, gp.game_id, gp.team, gp.role,
                gp.kills, gp.deaths, gp.assists, gp.gold, g.duration_seconds
         FROM game_players gp
         JOIN players p ON p.id = gp.player_id
         JOIN games g ON g.id = gp.game_id
         WHERE gp.kills IS NOT NULL AND gp.deaths IS NOT NULL AND gp.assists IS NOT NULL
           AND gp.gold IS NOT NULL AND g.duration_seconds IS NOT NULL
         ORDER BY g.played_at, gp.game_id, p.riot_id",
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::new();
    for row in rows {
        out.push(PerfRow {
            riot_id: row.try_get("riot_id")?,
            game_id: row.try_get("game_id")?,
            team: row.try_get("team")?,
            role: row.try_get("role")?,
            kills: row.try_get("kills")?,
            deaths: row.try_get("deaths")?,
            assists: row.try_get("assists")?,
            gold: row.try_get("gold")?,
            duration_seconds: row.try_get("duration_seconds")?,
        });
    }
    Ok(out)
}

/// MMR before and after each imported game, per player, oldest game first.
/// Games saved by hand (no MMR) are skipped.
pub async fn mmr_histories(pool: &SqlitePool) -> Result<Vec<MmrHistory>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.riot_id, gp.mmr_before, gp.mmr_after
         FROM game_players gp
         JOIN players p ON p.id = gp.player_id
         JOIN games g ON g.id = gp.game_id
         WHERE gp.mmr_before IS NOT NULL AND gp.mmr_after IS NOT NULL
         ORDER BY p.riot_id, g.played_at, g.id",
    )
    .fetch_all(pool)
    .await?;

    let mut histories: Vec<MmrHistory> = Vec::new();
    for row in rows {
        let riot_id: String = row.try_get("riot_id")?;
        let before: i64 = row.try_get("mmr_before")?;
        let after: i64 = row.try_get("mmr_after")?;
        match histories.last_mut() {
            Some(last) if last.riot_id == riot_id => last.after.push(after),
            _ => histories.push(MmrHistory {
                riot_id,
                seed: before,
                after: vec![after],
                current: None,
            }),
        }
    }
    Ok(histories)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn row(
        riot_id: &str,
        game: i64,
        team: &str,
        role: &str,
        k: i64,
        d: i64,
        a: i64,
        gold: i64,
    ) -> PerfRow {
        PerfRow {
            riot_id: riot_id.to_string(),
            game_id: game,
            team: team.to_string(),
            role: role.to_string(),
            kills: k,
            deaths: d,
            assists: a,
            gold,
            duration_seconds: 1800, // 30 minutes
        }
    }

    fn entry<'a>(entries: &'a [PerformanceEntry], name: &str) -> &'a PerformanceEntry {
        entries.iter().find(|e| e.riot_id == name).unwrap()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    // --- performance ---

    #[test]
    fn no_rows_means_no_entries() {
        assert!(performance(&[]).is_empty());
    }

    #[test]
    fn the_role_average_scores_one_hundred() {
        // one player per role: each is the average of their own role
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 5, 2, 5, 12_000),
            row("Bob", 1, "Red", "Top", 1, 4, 2, 9_000),
        ];
        let entries = performance(&rows);
        assert!(close(entry(&entries, "Ann").score, 100.0));
        assert!(close(entry(&entries, "Bob").score, 100.0));
    }

    #[test]
    fn better_than_the_role_average_scores_above_one_hundred() {
        let rows = vec![
            row("Good", 1, "Blue", "Mid", 8, 1, 6, 15_000),
            row("Bad", 1, "Red", "Mid", 1, 7, 2, 8_000),
        ];
        let entries = performance(&rows);
        assert!(entry(&entries, "Good").score > 100.0);
        assert!(entry(&entries, "Bad").score < 100.0);
        assert_eq!(entries[0].riot_id, "Good", "sorted best first");
    }

    #[test]
    fn computes_kda_kill_participation_and_gold_per_minute() {
        // Blue team kills: Ann 4 + Cy 6 = 10. Ann: (4+6)/2 deaths = 5.0 KDA, KP = 10/10, 12000 gold / 30 min = 400
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 4, 2, 6, 12_000),
            row("Cy", 1, "Blue", "Top", 6, 1, 0, 9_000),
            row("Bob", 1, "Red", "Mid", 0, 5, 0, 6_000),
        ];
        let entries = performance(&rows);
        let ann = entry(&entries, "Ann");
        assert!(close(ann.kda, 5.0));
        assert!(close(ann.kill_participation, 1.0));
        assert!(close(ann.gold_per_minute, 400.0));
        assert_eq!(ann.games, 1);
    }

    #[test]
    fn zero_deaths_does_not_divide_by_zero() {
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 3, 0, 4, 10_000),
            row("Bob", 1, "Red", "Mid", 0, 3, 0, 8_000),
        ];
        let ann = performance(&rows)
            .into_iter()
            .find(|e| e.riot_id == "Ann")
            .unwrap();
        assert!(close(ann.kda, 7.0), "7 kills+assists over max(0,1) deaths");
    }

    #[test]
    fn kda_is_capped() {
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 60, 0, 40, 10_000),
            row("Bob", 1, "Red", "Mid", 0, 20, 0, 8_000),
        ];
        let ann = performance(&rows)
            .into_iter()
            .find(|e| e.riot_id == "Ann")
            .unwrap();
        assert!(
            close(ann.kda, KDA_CAP),
            "100 would be uncapped, got {}",
            ann.kda
        );
    }

    #[test]
    fn a_team_with_no_kills_gives_zero_kill_participation_not_nan() {
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 0, 3, 0, 8_000),
            row("Bob", 1, "Red", "Mid", 3, 0, 0, 9_000),
        ];
        let ann = performance(&rows)
            .into_iter()
            .find(|e| e.riot_id == "Ann")
            .unwrap();
        assert!(close(ann.kill_participation, 0.0));
        assert!(ann.score.is_finite());
    }

    #[test]
    fn roles_are_compared_with_their_own_average() {
        // a support with low gold is not punished for it when every support has low gold
        let rows = vec![
            row("Sup", 1, "Blue", "Support", 0, 2, 10, 6_000),
            row("Carry", 1, "Blue", "Bot", 10, 2, 5, 16_000),
            row("OtherSup", 1, "Red", "Support", 0, 2, 10, 6_000),
            row("OtherCarry", 1, "Red", "Bot", 10, 2, 5, 16_000),
        ];
        let entries = performance(&rows);
        assert!(close(entry(&entries, "Sup").score, 100.0));
        assert!(close(entry(&entries, "Carry").score, 100.0));
    }

    #[test]
    fn averages_over_a_players_games() {
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 2, 2, 2, 10_000),
            row("Bob", 1, "Red", "Mid", 2, 2, 2, 10_000),
            row("Ann", 2, "Blue", "Mid", 6, 2, 6, 10_000),
            row("Bob", 2, "Red", "Mid", 2, 2, 2, 10_000),
        ];
        let ann = performance(&rows)
            .into_iter()
            .find(|e| e.riot_id == "Ann")
            .unwrap();
        assert_eq!(ann.games, 2);
        assert!(close(ann.kda, (2.0 + 6.0) / 2.0));
    }

    #[test]
    fn the_score_is_the_mean_of_the_three_parts_against_the_role_average() {
        // two supports in one game: the one with the better numbers beats the role average on every part
        let rows = vec![
            PerfRow {
                riot_id: "Hi".into(),
                game_id: 1,
                team: "Blue".into(),
                role: "Support".into(),
                kills: 1,
                deaths: 1,
                assists: 15,
                gold: 9_000,
                duration_seconds: 1800,
            },
            PerfRow {
                riot_id: "Lo".into(),
                game_id: 1,
                team: "Red".into(),
                role: "Support".into(),
                kills: 0,
                deaths: 8,
                assists: 4,
                gold: 6_000,
                duration_seconds: 1800,
            },
        ];
        let entries = performance(&rows);
        for e in &entries {
            let mean = (e.kda_vs_role + e.kp_vs_role + e.gold_vs_role) / 3.0;
            assert!((mean - e.score).abs() < 1e-9, "{} should add up", e.riot_id);
            assert_eq!(e.roles, "Support");
        }
        let hi = entries.iter().find(|e| e.riot_id == "Hi").unwrap();
        assert!(hi.kda_vs_role > 100.0 && hi.kp_vs_role > 100.0 && hi.gold_vs_role > 100.0);
    }

    #[test]
    fn a_player_who_swaps_roles_lists_the_most_played_first() {
        let mk = |game: i64, role: &str| PerfRow {
            riot_id: "Ann".into(),
            game_id: game,
            team: "Blue".into(),
            role: role.into(),
            kills: 3,
            deaths: 2,
            assists: 4,
            gold: 8_000,
            duration_seconds: 1800,
        };
        let rows = vec![mk(1, "Mid"), mk(2, "Support"), mk(3, "Support")];
        assert_eq!(performance(&rows)[0].roles, "Support, Mid");
    }

    #[test]
    fn equal_scores_are_sorted_by_games_then_name() {
        let rows = vec![
            row("Zed", 1, "Blue", "Mid", 3, 3, 3, 10_000),
            row("Amy", 1, "Red", "Mid", 3, 3, 3, 10_000),
            row("Zed", 2, "Blue", "Mid", 3, 3, 3, 10_000),
            row("Bob", 2, "Red", "Mid", 3, 3, 3, 10_000),
        ];
        let names: Vec<String> = performance(&rows).into_iter().map(|e| e.riot_id).collect();
        assert_eq!(
            names,
            ["Zed", "Amy", "Bob"],
            "Zed has more games; Amy before Bob"
        );
    }

    // --- MVP ---

    #[test]
    fn mvp_board_sorts_by_votes_and_drops_zero() {
        let votes = vec![
            ("Cy".to_string(), 0),
            ("Bob".to_string(), 2),
            ("Ann".to_string(), 5),
            ("Al".to_string(), 2),
        ];
        let board = mvp_board(&votes);
        let names: Vec<&str> = board.iter().map(|e| e.riot_id.as_str()).collect();
        assert_eq!(names, ["Ann", "Al", "Bob"]);
        assert_eq!(board[0].votes, 5);
    }

    // --- vs seed ---

    fn history(name: &str, seed: i64, after: &[i64]) -> MmrHistory {
        MmrHistory {
            riot_id: name.to_string(),
            seed,
            after: after.to_vec(),
            current: None,
        }
    }

    #[test]
    fn nobody_with_games_means_an_empty_board() {
        assert!(vs_seed(&[]).is_empty());
        assert!(vs_seed(&[history("Ann", 1000, &[])]).is_empty());
    }

    #[test]
    fn a_lone_player_is_exactly_average() {
        let board = vs_seed(&[history("Ann", 1000, &[1100, 1150])]);
        assert_eq!(board[0].gain, 150);
        assert!(close(board[0].expected_gain, 150.0));
        assert!(close(board[0].vs_seed, 0.0));
    }

    #[test]
    fn beating_the_group_average_gain_is_positive() {
        // after 2 games: Ann +200, Bob +100 -> expected +150
        let board = vs_seed(&[
            history("Ann", 1000, &[1100, 1200]),
            history("Bob", 2000, &[2050, 2100]),
        ]);
        assert_eq!(board[0].riot_id, "Ann");
        assert!(close(board[0].vs_seed, 50.0));
        assert!(close(board[1].vs_seed, -50.0));
    }

    #[test]
    fn the_expected_gain_is_taken_at_the_same_number_of_games() {
        // Heavy played 3 games, Light played 1. Light is compared with everyone's gain after game 1,
        // not with Heavy's bigger gain after 3 games.
        let heavy = history("Heavy", 1000, &[1100, 1180, 1250]); // +100, +180, +250
        let light = history("Light", 1000, &[1100]); // +100 after 1
        let board = vs_seed(&[heavy, light]);
        let light_entry = board.iter().find(|e| e.riot_id == "Light").unwrap();
        assert!(close(light_entry.expected_gain, 100.0));
        assert!(close(light_entry.vs_seed, 0.0));
        let heavy_entry = board.iter().find(|e| e.riot_id == "Heavy").unwrap();
        assert!(
            close(heavy_entry.expected_gain, 250.0),
            "only Heavy has played 3 games"
        );
    }

    #[test]
    fn live_mmr_replaces_the_last_game_when_given() {
        let mut ann = history("Ann", 1000, &[1100]);
        ann.current = Some(1110); // an MVP bonus arrived after the match record
        let bob = history("Bob", 1000, &[1100]);
        let board = vs_seed(&[ann, bob]);
        let ann_entry = board.iter().find(|e| e.riot_id == "Ann").unwrap();
        assert_eq!((ann_entry.current, ann_entry.gain), (1110, 110));
        assert!(
            close(ann_entry.expected_gain, 100.0),
            "expected gain comes from match records only"
        );
        assert!(close(ann_entry.vs_seed, 10.0));
    }

    #[test]
    fn a_negative_gain_can_still_beat_the_seed() {
        // the group lost MMR on average, one player lost less
        let board = vs_seed(&[history("Ann", 1000, &[980]), history("Bob", 1000, &[900])]);
        assert_eq!(board[0].riot_id, "Ann");
        assert!(board[0].vs_seed > 0.0);
    }

    #[test]
    fn game_scores_follow_the_input_order_and_average_to_the_players_score() {
        let rows = vec![
            row("Ann", 1, "Blue", "Mid", 8, 1, 6, 15_000),
            row("Bob", 1, "Red", "Mid", 1, 7, 2, 8_000),
            row("Ann", 2, "Blue", "Mid", 2, 3, 2, 10_000),
            row("Bob", 2, "Red", "Mid", 4, 3, 4, 11_000),
        ];
        let scores = super::game_scores(&rows);
        assert_eq!(scores.len(), 4);
        assert!(scores[0] > scores[1], "Ann beat Bob in game 1");
        let ann = performance(&rows)
            .into_iter()
            .find(|e| e.riot_id == "Ann")
            .unwrap();
        assert!(close(ann.score, (scores[0] + scores[2]) / 2.0));
    }
}
