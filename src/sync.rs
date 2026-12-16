//! Imports bot matches into the database. Used by the command line and the web server.

use crate::bot::BotMatch;
use crate::db::{self, SaveError};
use crate::import::plan_import;
use sqlx::sqlite::SqlitePool;

#[derive(Debug, Default, PartialEq)]
pub struct ImportSummary {
    pub imported: usize,
    pub already_there: usize,
    pub skipped: usize,
    /// Players the bot reported that we had not seen before; they are added automatically.
    pub registered: usize,
    /// Games the bot has that belong to another season (or none), so they were left out on purpose.
    pub other_season: usize,
    /// One line per game: "IMPORTED x", "already imported x", "SKIPPED x: reason".
    pub lines: Vec<String>,
}

/// The bot's name for a player, made unique if somebody already has it (names are not case sensitive).
fn free_name(bot_name: &str, user_id: &str, players: &[db::Player]) -> String {
    let base = crate::register::clean_name(bot_name).unwrap_or_else(|_| "Player".to_string());
    let taken = |name: &str| players.iter().any(|p| p.riot_id.eq_ignore_ascii_case(name));
    if !taken(&base) {
        return base;
    }
    let tail: String = user_id
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let with_tail = format!("{} ({})", base.chars().take(34).collect::<String>(), tail);
    if !taken(&with_tail) {
        with_tail
    } else {
        format!(
            "{} ({})",
            base.chars().take(18).collect::<String>(),
            user_id
        )
    }
}

/// Imports the matches, oldest first, keeping only the given season (if any).
/// A game that cannot be imported is skipped and the rest carry on.
pub async fn import_matches(
    pool: &SqlitePool,
    mut matches: Vec<BotMatch>,
    season: Option<i64>,
) -> Result<ImportSummary, sqlx::Error> {
    let before = matches.len();
    matches.retain(|m| m.in_season(season));
    let other_season = before - matches.len();
    matches.sort_by(|a, b| a.time.cmp(&b.time));

    let mut players = db::list_players(pool).await?;
    let mut summary = ImportSummary {
        other_season,
        ..ImportSummary::default()
    };

    // anyone the bot knows that we do not gets registered under the name the bot shows
    for game in &matches {
        for team in &game.teams {
            for bot_player in &team.players {
                if players
                    .iter()
                    .any(|p| p.discord_id.as_deref() == Some(bot_player.user_id.as_str()))
                {
                    continue;
                }
                let name = free_name(&bot_player.name, &bot_player.user_id, &players);
                db::add_player(pool, &name, None, Some(&bot_player.user_id)).await?;
                summary.lines.push(format!(
                    "REGISTERED {} (rename it on the Players page if you like)",
                    name
                ));
                summary.registered += 1;
                players = db::list_players(pool).await?;
            }
        }
    }

    // profile pictures, oldest game first so the newest picture wins
    for game in &matches {
        for team in &game.teams {
            for bot_player in &team.players {
                let Some(url) = &bot_player.avatar_url else {
                    continue;
                };
                let known = players
                    .iter()
                    .find(|p| p.discord_id.as_deref() == Some(bot_player.user_id.as_str()));
                if let Some(player) = known {
                    db::set_avatar(pool, player.id, url).await?;
                }
            }
        }
    }

    for game in matches {
        let plan = match plan_import(&game, &players) {
            Ok(plan) => plan,
            Err(error) => {
                summary
                    .lines
                    .push(format!("SKIPPED {}: {}", game.game_id, error));
                summary.skipped += 1;
                continue;
            }
        };
        match db::import_game(pool, &plan).await {
            Ok(_) => {
                summary.lines.push(format!("IMPORTED {}", game.game_id));
                summary.imported += 1;
            }
            Err(SaveError::DuplicateGame(_)) => {
                summary
                    .lines
                    .push(format!("already imported {}", game.game_id));
                summary.already_there += 1;
            }
            Err(error) => {
                summary
                    .lines
                    .push(format!("SKIPPED {}: {:?}", game.game_id, error));
                summary.skipped += 1;
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::parse_matches;
    use tempfile::TempDir;

    async fn test_db() -> (TempDir, SqlitePool) {
        let dir = TempDir::new().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap())
            .await
            .unwrap();
        (dir, pool)
    }

    fn player_json(user: i64, role: &str) -> String {
        format!(
            r#"{{"user_id":"{}","name":"P{}","avatar_url":"https://cdn.example.com/{}.png","role":"{}","game_character":null,"old_mmr":834,"now_mmr":900,"mmr_change":66}}"#,
            user, user, user, role
        )
    }

    fn team_json(team: &str, result: &str, first_user: i64) -> String {
        let roles = ["top", "jungle", "mid", "adc", "support"];
        let players: Vec<String> = roles
            .iter()
            .enumerate()
            .map(|(i, r)| player_json(first_user + i as i64, r))
            .collect();
        format!(
            r#"{{"team":"{}","result":"{}","players":[{}]}}"#,
            team,
            result,
            players.join(",")
        )
    }

    fn match_json(game_id: &str, time: &str, season: &str) -> String {
        format!(
            r#"{{"game_id":"{}","game":"lol","queue_channel_id":"1","time":"{}","season_number":{},"teams":[{},{}]}}"#,
            game_id,
            time,
            season,
            team_json("blue", "lost", 100000000000000001),
            team_json("red", "won", 100000000000000006)
        )
    }

    fn matches(items: &[String]) -> Vec<BotMatch> {
        let body = format!(
            r#"{{"items":[{}],"total":{},"limit":25,"offset":0}}"#,
            items.join(","),
            items.len()
        );
        parse_matches(&body).unwrap().items
    }

    async fn register_ten(pool: &SqlitePool) {
        for i in 0..10i64 {
            let discord = (100000000000000001i64 + i).to_string();
            db::add_player(
                pool,
                &format!("P{}#NA1", 100000000000000001i64 + i),
                None,
                Some(&discord),
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn imports_new_games_and_counts_them() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let list = matches(&[match_json("aaaa1111", "2026-12-13T03:44:06", "1")]);

        let summary = import_matches(&pool, list, Some(1)).await.unwrap();

        assert_eq!(
            (summary.imported, summary.already_there, summary.skipped),
            (1, 0, 0)
        );
        assert_eq!(db::list_games(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn importing_twice_does_not_duplicate() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let item = match_json("aaaa1111", "2026-12-13T03:44:06", "1");

        import_matches(&pool, matches(&[item.clone()]), Some(1))
            .await
            .unwrap();
        let second = import_matches(&pool, matches(&[item]), Some(1))
            .await
            .unwrap();

        assert_eq!((second.imported, second.already_there), (0, 1));
        assert_eq!(db::list_games(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn other_seasons_are_ignored() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let list = matches(&[
            match_json("aaaa1111", "2026-12-13T03:44:06", "1"),
            match_json("bbbb2222", "2026-12-13T04:44:06", "2"),
            match_json("cccc3333", "2026-12-13T05:44:06", "null"),
        ]);

        let summary = import_matches(&pool, list, Some(1)).await.unwrap();

        assert_eq!(summary.imported, 1);
        let games = db::list_games(&pool).await.unwrap();
        assert_eq!(games[0].bot_game_id, "aaaa1111");
        assert_eq!(games.len(), 1);
    }

    #[tokio::test]
    async fn games_from_other_seasons_are_counted_not_hidden() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let list = matches(&[
            match_json("aaaa1111", "2026-12-13T03:44:06", "1"),
            match_json("bbbb2222", "2026-12-13T04:44:06", "2"),
            match_json("cccc3333", "2026-12-13T05:44:06", "null"),
        ]);
        let summary = import_matches(&pool, list, Some(1)).await.unwrap();
        assert_eq!((summary.imported, summary.other_season), (1, 2));
    }

    #[tokio::test]
    async fn no_season_filter_imports_everything() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let list = matches(&[
            match_json("aaaa1111", "2026-12-13T03:44:06", "1"),
            match_json("cccc3333", "2026-12-13T05:44:06", "null"),
        ]);
        let summary = import_matches(&pool, list, None).await.unwrap();
        assert_eq!(summary.imported, 2);
    }

    #[tokio::test]
    async fn players_the_bot_knows_are_registered_automatically() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        // the second game is played by ten players we have never seen
        let unknown = match_json("bbbb2222", "2026-12-13T04:44:06", "1")
            .replace("1000000000000000", "2000000000000000");
        let list = matches(&[match_json("aaaa1111", "2026-12-13T03:44:06", "1"), unknown]);

        let summary = import_matches(&pool, list, Some(1)).await.unwrap();

        assert_eq!(
            (summary.imported, summary.skipped, summary.registered),
            (2, 0, 10)
        );
        assert_eq!(
            summary
                .lines
                .iter()
                .filter(|l| l.starts_with("REGISTERED"))
                .count(),
            10
        );
        assert_eq!(db::list_players(&pool).await.unwrap().len(), 20);
        // asking again registers nobody twice
        let again = import_matches(
            &pool,
            matches(&[match_json("bbbb2222", "2026-12-13T04:44:06", "1")
                .replace("1000000000000000", "2000000000000000")]),
            Some(1),
        )
        .await
        .unwrap();
        assert_eq!((again.registered, again.already_there), (0, 1));
    }

    #[tokio::test]
    async fn a_new_player_gets_the_bots_name_and_picture() {
        let (_dir, pool) = test_db().await;
        import_matches(
            &pool,
            matches(&[match_json("aaaa1111", "2026-12-13T03:44:06", "1")]),
            Some(1),
        )
        .await
        .unwrap();
        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 10);
        assert!(
            players
                .iter()
                .all(|p| p.discord_id.is_some() && p.seed_lp.is_none())
        );
        let cards = db::list_player_cards(&pool).await.unwrap();
        assert!(
            cards.iter().all(|c| c.avatar_url.is_some()),
            "pictures come with the first import"
        );
        assert!(
            cards.iter().all(|c| c.seed_mmr == Some(834)),
            "start MMR comes from the first game"
        );
    }

    #[tokio::test]
    async fn a_clashing_bot_name_gets_the_end_of_the_discord_id() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let existing = db::list_players(&pool).await.unwrap().remove(0).riot_id;
        // a new person (new Discord id) whose bot name is the same as someone already registered
        let json = match_json("bbbb2222", "2026-12-13T04:44:06", "1")
            .replace(
                "\"user_id\":\"100000000000000001\"",
                "\"user_id\":\"900000000000007777\"",
            )
            .replace(
                "\"name\":\"P100000000000000001\"",
                &format!("\"name\":\"{}\"", existing),
            );
        let summary = import_matches(&pool, matches(&[json]), Some(1))
            .await
            .unwrap();
        assert_eq!(summary.registered, 1);
        assert!(
            summary
                .lines
                .iter()
                .any(|l| l.contains(&format!("{} (7777)", existing))),
            "{:?}",
            summary.lines
        );
    }

    #[test]
    fn free_name_falls_back_when_the_bot_name_is_unusable() {
        assert_eq!(free_name("   ", "123456789012345678", &[]), "Player");
        assert_eq!(free_name("Ann", "123456789012345678", &[]), "Ann");
        let taken = vec![db::Player {
            id: 1,
            riot_id: "ann".into(),
            discord_id: None,
            seed_lp: None,
        }];
        assert_eq!(free_name("Ann", "123456789012345678", &taken), "Ann (5678)");
    }

    #[tokio::test]
    async fn games_are_imported_oldest_first() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        // newest first, as the bot returns them
        let list = matches(&[
            match_json("late0002", "2026-12-13T05:00:00", "1"),
            match_json("early001", "2026-12-13T03:00:00", "1"),
        ]);

        let summary = import_matches(&pool, list, Some(1)).await.unwrap();

        assert_eq!(summary.lines, ["IMPORTED early001", "IMPORTED late0002"]);
    }

    #[tokio::test]
    async fn profile_pictures_are_saved_for_registered_players_and_the_newest_wins() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        let newer = match_json("bbbb2222", "2026-12-14T03:00:00", "1").replace(
            "cdn.example.com/100000000000000001.png",
            "cdn.example.com/new-ann.png",
        );
        let list = matches(&[newer, match_json("aaaa1111", "2026-12-13T03:00:00", "1")]);

        import_matches(&pool, list, Some(1)).await.unwrap();

        let cards = db::list_player_cards(&pool).await.unwrap();
        assert_eq!(
            cards[0].avatar_url.as_deref(),
            Some("https://cdn.example.com/new-ann.png")
        );
        assert_eq!(
            cards[1].avatar_url.as_deref(),
            Some("https://cdn.example.com/100000000000000002.png")
        );
    }

    #[tokio::test]
    async fn a_match_without_pictures_leaves_them_alone() {
        let (_dir, pool) = test_db().await;
        register_ten(&pool).await;
        import_matches(
            &pool,
            matches(&[match_json("aaaa1111", "2026-12-13T03:00:00", "1")]),
            None,
        )
        .await
        .unwrap();
        let without = match_json("bbbb2222", "2026-12-14T03:00:00", "1")
            .replace("\"avatar_url\":", "\"other\":");
        import_matches(&pool, matches(&[without]), None)
            .await
            .unwrap();
        let cards = db::list_player_cards(&pool).await.unwrap();
        assert!(cards.iter().all(|c| c.avatar_url.is_some()));
    }
}
