//! Checks the bot for new games in the background, so nobody has to press the import button.
//!
//! Each round asks the bot only for games newer than the last one we have (with some slack), which is
//! normally a single small request. If the bot fails, the waiting time doubles (up to 30 minutes) and goes
//! back to normal after the next success, so a bot outage or a rate limit is never hammered.

use crate::db;
use crate::sync;
use crate::web::Shared;
use sqlx::sqlite::SqlitePool;
use std::time::Duration;

/// How far before our newest game to look, in seconds, in case the bot reported a game late.
pub const SLACK_SECONDS: i64 = 6 * 3600;
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);

/// The `since` to ask the bot for: just before our newest game, or everything if we have none.
pub async fn since_for_next_poll(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    Ok(db::latest_game_time(pool)
        .await?
        .map(|t| (t - SLACK_SECONDS).max(0))
        .unwrap_or(0))
}

/// How long to wait before the next round, given how many rounds in a row have failed.
pub fn wait_after(every: Duration, failures: u32) -> Duration {
    (every * 2u32.saturating_pow(failures.min(8))).min(LONGEST_WAIT.max(every))
}

pub async fn run(state: Shared, every: Duration) {
    let mut failures = 0u32;
    let mut last_skips: Vec<String> = Vec::new();
    let mut last_other = 0usize;
    loop {
        match poll_once(&state, &mut last_skips, &mut last_other).await {
            Ok(()) => failures = 0,
            Err(message) => {
                failures += 1;
                println!(
                    "Automatic import failed ({}); will try again later.",
                    message
                );
            }
        }
        tokio::time::sleep(wait_after(every, failures)).await;
    }
}

async fn poll_once(
    state: &Shared,
    last_skips: &mut Vec<String>,
    last_other: &mut usize,
) -> Result<(), String> {
    let Some(bot) = state.bot.as_ref() else {
        return Ok(());
    };
    let since = since_for_next_poll(&state.pool)
        .await
        .map_err(|e| e.to_string())?
        .max(state.since);
    let matches = bot
        .fetch_matches_since(since)
        .await
        .map_err(|e| format!("{:?}", e))?;
    let summary = sync::import_matches(&state.pool, matches, state.season)
        .await
        .map_err(|e| e.to_string())?;
    if summary.imported > 0 || summary.registered > 0 {
        *state.boards_cache.lock().await = None;
        println!(
            "Automatic import: {} new game(s), {} new player(s).",
            summary.imported, summary.registered
        );
    }
    if summary.other_season > 0 && summary.other_season != *last_other {
        println!(
            "Automatic import: {} game(s) from the bot are not in season {} and were left out.",
            summary.other_season,
            state.season.map(|s| s.to_string()).unwrap_or_default()
        );
    }
    *last_other = summary.other_season;
    // report skipped games once, not on every round
    let skips: Vec<String> = summary
        .lines
        .iter()
        .filter(|l| l.starts_with("SKIPPED"))
        .cloned()
        .collect();
    if skips != *last_skips {
        for line in &skips {
            println!("Automatic import: {}", line);
        }
        *last_skips = skips;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{Role, Team};
    use crate::import::{ImportedGame, ImportedRow};

    #[test]
    fn waiting_doubles_after_failures_and_is_capped() {
        let five = Duration::from_secs(300);
        assert_eq!(wait_after(five, 0), five);
        assert_eq!(wait_after(five, 1), Duration::from_secs(600));
        assert_eq!(wait_after(five, 2), Duration::from_secs(1200));
        assert_eq!(wait_after(five, 3), LONGEST_WAIT);
        assert_eq!(wait_after(five, 50), LONGEST_WAIT);
    }

    #[test]
    fn a_long_interval_is_never_shortened_by_the_cap() {
        let hour = Duration::from_secs(3600);
        assert_eq!(wait_after(hour, 0), hour);
        assert_eq!(wait_after(hour, 3), hour);
    }

    #[tokio::test]
    async fn an_empty_database_asks_for_everything() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(since_for_next_poll(&pool).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn later_polls_start_a_little_before_the_newest_game() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap())
            .await
            .unwrap();
        let mut rows = Vec::new();
        for (i, team) in [Team::Blue, Team::Red].into_iter().enumerate() {
            for (j, role) in [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support]
                .into_iter()
                .enumerate()
            {
                let id = db::add_player(&pool, &format!("P{}{}", i, j), None, None)
                    .await
                    .unwrap();
                rows.push(ImportedRow {
                    player_id: id,
                    team,
                    role,
                    mmr_before: 1000,
                    mmr_after: 1010,
                });
            }
        }
        let game = ImportedGame {
            bot_game_id: "g1".into(),
            played_at: 1_000_000,
            winning_team: Team::Blue,
            rows,
        };
        db::import_game(&pool, &game).await.unwrap();
        assert_eq!(
            since_for_next_poll(&pool).await.unwrap(),
            1_000_000 - SLACK_SECONDS
        );
    }
}
