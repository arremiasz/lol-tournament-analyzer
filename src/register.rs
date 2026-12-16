use sqlx::sqlite::SqlitePool;

use crate::db;
use crate::rank::{parse_rank, rank_to_lp};

#[derive(Debug)]
pub enum RegisterError {
    InvalidRank(String),
    Database(sqlx::Error),
    InvalidRiotId(String),
    InvalidDiscordId(String),
}

/// A name to show on the site: 1 to 40 characters, no control characters.
pub fn clean_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("The name is empty.".to_string());
    }
    if name.chars().count() > 40 {
        return Err("The name is longer than 40 characters.".to_string());
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("The name has characters that cannot be shown.".to_string());
    }
    Ok(name.to_string())
}

pub async fn register_player(
    pool: &SqlitePool,
    riot_id: &str,
    discord_id: &str,
    rank_input: Option<&str>,
) -> Result<i64, RegisterError> {
    if riot_id.split_once('#').map_or(true, |(name, tag)| {
        name.trim().is_empty() || tag.trim().is_empty()
    }) {
        return Err(RegisterError::InvalidRiotId(format!(
            "Invalid Riot ID format: {}. Expected format: name#tag",
            riot_id
        )));
    }
    if !(17..=20).contains(&discord_id.trim().len())
        || !discord_id.trim().chars().all(|c| c.is_ascii_digit())
    {
        return Err(RegisterError::InvalidDiscordId(format!(
            "Invalid Discord ID: {}. Expected a numeric string of length 17-20.",
            discord_id
        )));
    }
    let seed_lp: Option<u32> = match rank_input {
        Some(rank_str) => match parse_rank(rank_str) {
            Ok(rank) => Some(rank_to_lp(rank)),
            Err(e) => return Err(RegisterError::InvalidRank(e)),
        },
        None => None,
    };

    db::add_player(pool, riot_id, seed_lp, Some(discord_id.trim()))
        .await
        .map_err(RegisterError::Database)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_limited() {
        assert_eq!(clean_name("  Alex#NA1 ").unwrap(), "Alex#NA1");
        assert!(clean_name("   ").is_err());
        assert!(clean_name(&"x".repeat(41)).is_err());
        assert!(clean_name(&"x".repeat(40)).is_ok());
        assert!(clean_name("bad\nname").is_err());
    }

    use tempfile::TempDir;

    const DISCORD_A: &str = "123456789012345678";
    const DISCORD_B: &str = "876543210987654321";

    async fn test_db() -> (TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let pool = db::connect(path.to_str().unwrap()).await.unwrap();
        (dir, pool)
    }

    #[tokio::test]
    async fn registers_ranked_player() {
        let (_dir, pool) = test_db().await;

        let id = register_player(&pool, "Alex#NA1", "12345678901234567", Some("gold 2"))
            .await
            .unwrap();

        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].id, id);
        assert_eq!(players[0].riot_id, "Alex#NA1");
        assert_eq!(players[0].seed_lp, Some(1400));
    }

    #[tokio::test]
    async fn registers_unranked_player() {
        let (_dir, pool) = test_db().await;

        register_player(&pool, "Alex#NA1", "12345678901234567", None)
            .await
            .unwrap();

        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].seed_lp, None);
    }

    #[tokio::test]
    async fn rejects_invalid_rank() {
        let (_dir, pool) = test_db().await;

        let result = register_player(&pool, "Alex#NA1", "12345678901234567", Some("gld 2")).await;

        assert!(matches!(result, Err(RegisterError::InvalidRank(_))));
        assert!(db::list_players(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejects_invalid_riot_ids() {
        let (_dir, pool) = test_db().await;

        for riot_id in ["", "Alex", "#NA1", "Alex#", "#", "   #NA1", "Alex#   "] {
            let result = register_player(&pool, riot_id, "12345678901234567", None).await;
            assert!(
                matches!(result, Err(RegisterError::InvalidRiotId(_))),
                "should reject: {:?}",
                riot_id
            );
        }

        assert!(db::list_players(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn reports_duplicate_as_database_error() {
        let (_dir, pool) = test_db().await;
        register_player(&pool, "Alex#NA1", "12345678901234567", None)
            .await
            .unwrap();

        let result = register_player(&pool, "alex#na1", "12345678901234567", None).await;

        assert!(matches!(result, Err(RegisterError::Database(_))));
        assert_eq!(db::list_players(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stores_the_discord_id() {
        let (_dir, pool) = test_db().await;

        register_player(&pool, "Alex#NA1", DISCORD_A, None)
            .await
            .unwrap();

        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players[0].discord_id.as_deref(), Some(DISCORD_A));
    }

    #[tokio::test]
    async fn keeps_every_digit_of_a_long_discord_id() {
        let (_dir, pool) = test_db().await;
        let long_id = "98765432109876543210"; // 20 digits, bigger than i64

        register_player(&pool, "Alex#NA1", long_id, None)
            .await
            .unwrap();

        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players[0].discord_id.as_deref(), Some(long_id));
    }

    #[tokio::test]
    async fn trims_spaces_around_the_discord_id() {
        let (_dir, pool) = test_db().await;

        register_player(&pool, "Alex#NA1", "  123456789012345678 \n", None)
            .await
            .unwrap();

        let players = db::list_players(&pool).await.unwrap();
        assert_eq!(players[0].discord_id.as_deref(), Some(DISCORD_A));
    }

    #[tokio::test]
    async fn rejects_invalid_discord_ids() {
        let (_dir, pool) = test_db().await;

        for id in [
            "",
            "   ",
            "abc",
            "12345",                  // too short
            "1234567890123456",       // 16 digits
            "123456789012345678901",  // 21 digits
            "12345678901234567x",     // not all digits
            "1234 5678 9012 3456 78", // spaces inside
            "Alex#1234",              // a username, not an ID
            "-12345678901234567",
        ] {
            let result = register_player(&pool, "Alex#NA1", id, None).await;
            assert!(
                matches!(result, Err(RegisterError::InvalidDiscordId(_))),
                "should reject: {:?}",
                id
            );
        }

        assert!(db::list_players(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn accepts_seventeen_to_twenty_digit_ids() {
        let (_dir, pool) = test_db().await;

        register_player(&pool, "A#NA1", "12345678901234567", None)
            .await
            .unwrap(); // 17
        register_player(&pool, "B#NA1", "12345678901234567890", None)
            .await
            .unwrap(); // 20

        assert_eq!(db::list_players(&pool).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn two_players_cannot_share_a_discord_id() {
        let (_dir, pool) = test_db().await;
        register_player(&pool, "Alex#NA1", DISCORD_A, None)
            .await
            .unwrap();

        let result = register_player(&pool, "Sam#NA1", DISCORD_A, None).await;

        assert!(
            matches!(result, Err(RegisterError::Database(_))),
            "got {:?}",
            result
        );
        assert_eq!(db::list_players(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_bad_discord_id_does_not_stop_a_later_valid_registration() {
        let (_dir, pool) = test_db().await;

        let bad = register_player(&pool, "Alex#NA1", "oops", None).await;
        assert!(bad.is_err());
        register_player(&pool, "Alex#NA1", DISCORD_A, None)
            .await
            .unwrap();

        assert_eq!(db::list_players(&pool).await.unwrap().len(), 1);
    }
}
