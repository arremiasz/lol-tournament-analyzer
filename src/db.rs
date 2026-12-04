use crate::game::Game;
use sqlx::Row;
use sqlx::sqlite::SqlitePool;

pub struct Player {
    pub id: i64,
    pub riot_id: String,
    pub seed_lp: Option<u32>,
}

pub async fn add_player(
    pool: &SqlitePool,
    riot_id: &str,
    seed_lp: Option<u32>,
) -> Result<i64, sqlx::Error> {
    let result = sqlx::query("INSERT INTO players (riot_id, seed_lp) VALUES (?, ?)")
        .bind(riot_id)
        .bind(seed_lp)
        .execute(pool)
        .await?;
    Ok(result.last_insert_rowid())
}

pub async fn list_players(pool: &SqlitePool) -> Result<Vec<Player>, sqlx::Error> {
    let rows = sqlx::query("SELECT id, riot_id, seed_lp FROM players ORDER BY id")
        .fetch_all(pool)
        .await?;

    let mut players = Vec::new();
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let riot_id: String = row.try_get("riot_id")?;
        let seed_lp: Option<u32> = row.try_get("seed_lp")?;
        players.push(Player {
            id,
            riot_id,
            seed_lp,
        });
    }

    Ok(players)
}

pub async fn connect(path: &str) -> Result<SqlitePool, sqlx::Error> {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options).await?;

    sqlx::query(
        "
        CREATE TABLE IF NOT EXISTS players (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            riot_id TEXT NOT NULL UNIQUE COLLATE NOCASE,
            seed_lp INTEGER CHECK(seed_lp >= 0)
        );
        ",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "
        CREATE TABLE IF NOT EXISTS games (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            duration_seconds INTEGER NOT NULL CHECK(duration_seconds>0),
            winning_team TEXT NOT NULL CHECK (winning_team IN ('Blue', 'Red')),
            played_at INTEGER NOT NULL CHECK(played_at>0)
        );
        ",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "
        CREATE TABLE IF NOT EXISTS game_players (
            game_id INTEGER NOT NULL REFERENCES games(id),
            player_id INTEGER NOT NULL REFERENCES players(id),
            team TEXT NOT NULL CHECK (team IN ('Blue', 'Red')),
            role TEXT NOT NULL CHECK (role IN ('Top', 'Jungle', 'Mid', 'Bot', 'Support')),
            champion TEXT NOT NULL,
            kills INTEGER NOT NULL CHECK (kills>=0),
            deaths INTEGER NOT NULL CHECK (deaths>=0),
            assists INTEGER NOT NULL CHECK (assists>=0),
            gold INTEGER NOT NULL CHECK (gold>=0),
            UNIQUE (player_id, game_id),
            UNIQUE(role, team, game_id)
        );
        ",
    )
    .execute(&pool)
    .await?;

    Ok(pool)
}

#[derive(Debug)]
pub enum SaveError {
    Invalid(String),
    UnknownPlayer(String),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for SaveError {
    fn from(e: sqlx::Error) -> Self {
        SaveError::Database(e)
    }
}

pub async fn save_game(pool: &SqlitePool, game: &Game) -> Result<i64, SaveError> {
    if let Err(e) = game.validate() {
        return Err(SaveError::Invalid(e));
    }

    let mut tx = pool.begin().await?;

    let result = sqlx::query(
        "INSERT INTO games (duration_seconds, winning_team, played_at)
         VALUES (?, ?, ?)",
    )
    .bind(game.duration_seconds)
    .bind(format!("{:?}", game.winning_team))
    .bind(game.played_at)
    .execute(&mut *tx)
    .await?;

    let game_id = result.last_insert_rowid();

    for performance in &game.performances {
        let player_id: i64 = match sqlx::query("SELECT id FROM players WHERE riot_id = ?")
            .bind(&performance.name)
            .fetch_optional(&mut *tx)
            .await?
        {
            Some(row) => row.try_get("id")?,
            None => {
                return Err(SaveError::UnknownPlayer(performance.name.clone()));
            }
        };

        sqlx::query(
            "INSERT INTO game_players
             (game_id, player_id, team, role, champion, kills, deaths, assists, gold)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(game_id)
        .bind(player_id)
        .bind(format!("{:?}", performance.team))
        .bind(format!("{:?}", performance.role))
        .bind(&performance.champion)
        .bind(performance.kills as i64)
        .bind(performance.deaths as i64)
        .bind(performance.assists as i64)
        .bind(performance.gold as i64)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await.map_err(SaveError::Database)?;

    Ok(game_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn test_db() -> (TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let pool = connect(path.to_str().unwrap()).await.unwrap();
        (dir, pool)
    }

    #[tokio::test]
    async fn adds_and_lists_player() {
        let (_dir, pool) = test_db().await;

        // add a player, list the players, then check the results
        let riot_id = "player1#yes";
        let seed_lp = Some(100);
        let player_id = add_player(&pool, riot_id, seed_lp).await.unwrap();
        let players = list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        let player = &players[0];
        assert_eq!(player.id, player_id);
        assert_eq!(player.riot_id, riot_id);
        assert_eq!(player.seed_lp, seed_lp);
    }

    #[tokio::test]
    async fn unranked_player() {
        let (_dir, pool) = test_db().await;

        // add a player with no seed_lp, list the players, then check the results
        let riot_id = "player2#hello";
        let seed_lp = None;
        let player_id = add_player(&pool, riot_id, seed_lp).await.unwrap();
        let players = list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        let player = &players[0];
        assert_eq!(player.id, player_id);
        assert_eq!(player.riot_id, riot_id);
        assert_eq!(player.seed_lp, seed_lp);
    }

    #[tokio::test]
    async fn duplicate_player() {
        let (_dir, pool) = test_db().await;
        add_player(&pool, "player1#yes", Some(100)).await.unwrap();

        let result = add_player(&pool, "PLAYER1#YES", Some(100)).await;

        assert!(result.is_err());
        assert_eq!(list_players(&pool).await.unwrap().len(), 1);
    }

    async fn insert_game(pool: &SqlitePool) -> i64 {
        sqlx::query(
            "INSERT INTO games (duration_seconds, winning_team, played_at)
             VALUES (1800, 'Blue', 1795824000)",
        )
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid()
    }

    async fn insert_game_player(
        pool: &SqlitePool,
        game_id: i64,
        player_id: i64,
        team: &str,
        role: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO game_players
             (game_id, player_id, team, role, champion, kills, deaths, assists, gold)
             VALUES (?, ?, ?, ?, 'Ahri', 0, 0, 0, 0)",
        )
        .bind(game_id)
        .bind(player_id)
        .bind(team)
        .bind(role)
        .execute(pool)
        .await?;
        Ok(())
    }

    fn assert_db_error(result: Result<(), sqlx::Error>, expected: &str) {
        let error = result.unwrap_err().to_string();
        assert!(error.contains(expected), "unexpected error: {}", error);
    }

    #[tokio::test]
    async fn accepts_valid_game_player() {
        let (_dir, pool) = test_db().await;
        let player_id = add_player(&pool, "Alex#NA1", None).await.unwrap();
        let game_id = insert_game(&pool).await;

        insert_game_player(&pool, game_id, player_id, "Blue", "Mid")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn rejects_missing_player() {
        let (_dir, pool) = test_db().await;
        let game_id = insert_game(&pool).await;

        let result = insert_game_player(&pool, game_id, 999, "Blue", "Mid").await;

        assert_db_error(result, "FOREIGN KEY constraint failed");
    }

    #[tokio::test]
    async fn rejects_missing_game() {
        let (_dir, pool) = test_db().await;
        let player_id = add_player(&pool, "Alex#NA1", None).await.unwrap();

        let result = insert_game_player(&pool, 999, player_id, "Blue", "Mid").await;

        assert_db_error(result, "FOREIGN KEY constraint failed");
    }

    #[tokio::test]
    async fn player_can_play_multiple_games_but_only_once_in_each() {
        let (_dir, pool) = test_db().await;
        let player_id = add_player(&pool, "Alex#NA1", None).await.unwrap();
        let first = insert_game(&pool).await;
        let second = insert_game(&pool).await;

        insert_game_player(&pool, first, player_id, "Blue", "Mid")
            .await
            .unwrap();
        insert_game_player(&pool, second, player_id, "Blue", "Mid")
            .await
            .unwrap();

        let result = insert_game_player(&pool, first, player_id, "Red", "Top").await;
        assert_db_error(result, "UNIQUE constraint failed");
    }

    #[tokio::test]
    async fn allows_one_of_each_role_per_team() {
        let (_dir, pool) = test_db().await;
        let first = add_player(&pool, "One#NA1", None).await.unwrap();
        let second = add_player(&pool, "Two#NA1", None).await.unwrap();
        let third = add_player(&pool, "Three#NA1", None).await.unwrap();
        let game_id = insert_game(&pool).await;

        insert_game_player(&pool, game_id, first, "Blue", "Mid")
            .await
            .unwrap();
        insert_game_player(&pool, game_id, second, "Red", "Mid")
            .await
            .unwrap();

        let result = insert_game_player(&pool, game_id, third, "Blue", "Mid").await;
        assert_db_error(result, "UNIQUE constraint failed");
    }

    use crate::game::{Game, PlayerPerformance, Role, Team};

    const ROLES: [Role; 5] = [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support];

    // Blue players first (indexes 0-4), then Red (5-9)
    fn sample_game() -> Game {
        let mut performances = Vec::new();
        for team in [Team::Blue, Team::Red] {
            for role in ROLES {
                performances.push(PlayerPerformance {
                    name: format!("{:?} {:?}", team, role),
                    role,
                    champion: "Ahri".to_string(),
                    team,
                    kills: 0,
                    deaths: 0,
                    assists: 0,
                    gold: 10000,
                });
            }
        }
        Game {
            performances,
            winning_team: Team::Red,
            duration_seconds: 1800,
            played_at: 1795824000,
        }
    }

    // Registers a player for every performance except the last `skip_last`
    async fn register_players(pool: &SqlitePool, game: &Game, skip_last: usize) {
        let count = game.performances.len() - skip_last;
        for p in &game.performances[..count] {
            add_player(pool, &p.name, None).await.unwrap();
        }
    }

    async fn count_rows(pool: &SqlitePool, table: &str) -> i64 {
        let query = match table {
            "games" => "SELECT COUNT(*) AS n FROM games",
            "game_players" => "SELECT COUNT(*) AS n FROM game_players",
            _ => panic!("unknown table: {}", table),
        };
        sqlx::query(query)
            .fetch_one(pool)
            .await
            .unwrap()
            .try_get("n")
            .unwrap()
    }

    #[tokio::test]
    async fn saves_game_and_all_performances() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;

        let game_id = save_game(&pool, &game).await.unwrap();

        assert_eq!(count_rows(&pool, "games").await, 1);
        assert_eq!(count_rows(&pool, "game_players").await, 10);
        let saved: i64 = sqlx::query("SELECT id FROM games")
            .fetch_one(&pool)
            .await
            .unwrap()
            .try_get("id")
            .unwrap();
        assert_eq!(saved, game_id);
    }

    #[tokio::test]
    async fn stores_game_and_performance_values() {
        let (_dir, pool) = test_db().await;
        let mut game = sample_game();
        // Give Red's Mid some stats
        game.performances[7].kills = 5;
        game.performances[7].deaths = 2;
        game.performances[7].assists = 0;
        game.performances[7].gold = 14321;
        game.performances[7].champion = "Zed".to_string();
        register_players(&pool, &game, 0).await;

        let game_id = save_game(&pool, &game).await.unwrap();

        let row =
            sqlx::query("SELECT duration_seconds, winning_team, played_at FROM games WHERE id = ?")
                .bind(game_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.try_get::<i64, _>("duration_seconds").unwrap(), 1800);
        assert_eq!(row.try_get::<String, _>("winning_team").unwrap(), "Red");
        assert_eq!(row.try_get::<i64, _>("played_at").unwrap(), 1795824000);

        let row = sqlx::query(
            "SELECT gp.team, gp.role, gp.champion, gp.kills, gp.deaths, gp.assists, gp.gold
             FROM game_players gp JOIN players p ON p.id = gp.player_id
             WHERE gp.game_id = ? AND p.riot_id = 'Red Mid'",
        )
        .bind(game_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.try_get::<String, _>("team").unwrap(), "Red");
        assert_eq!(row.try_get::<String, _>("role").unwrap(), "Mid");
        assert_eq!(row.try_get::<String, _>("champion").unwrap(), "Zed");
        assert_eq!(row.try_get::<i64, _>("kills").unwrap(), 5);
        assert_eq!(row.try_get::<i64, _>("deaths").unwrap(), 2);
        assert_eq!(row.try_get::<i64, _>("assists").unwrap(), 0);
        assert_eq!(row.try_get::<i64, _>("gold").unwrap(), 14321);
    }

    #[tokio::test]
    async fn rejects_invalid_game_without_saving() {
        let (_dir, pool) = test_db().await;
        let mut game = sample_game();
        game.duration_seconds = 0;
        register_players(&pool, &game, 0).await;

        let result = save_game(&pool, &game).await;

        assert!(matches!(result, Err(SaveError::Invalid(_))));
        assert_eq!(count_rows(&pool, "games").await, 0);
        assert_eq!(count_rows(&pool, "game_players").await, 0);
    }

    #[tokio::test]
    async fn unknown_player_saves_nothing() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        // The last performance has no registered player, so the failure happens
        // after the game row and nine performances were already inserted
        register_players(&pool, &game, 1).await;

        let result = save_game(&pool, &game).await;

        match result {
            Err(SaveError::UnknownPlayer(name)) => assert_eq!(name, "Red Support"),
            other => panic!("expected UnknownPlayer, got {:?}", other),
        }
        assert_eq!(count_rows(&pool, "games").await, 0);
        assert_eq!(count_rows(&pool, "game_players").await, 0);
    }

    #[tokio::test]
    async fn player_lookup_ignores_capitalization() {
        let (_dir, pool) = test_db().await;
        let mut game = sample_game();
        register_players(&pool, &game, 0).await;
        game.performances[0].name = "BLUE TOP".to_string();

        save_game(&pool, &game).await.unwrap();

        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    #[tokio::test]
    async fn same_player_twice_with_different_capitalization_saves_nothing() {
        let (_dir, pool) = test_db().await;
        let mut game = sample_game();
        register_players(&pool, &game, 0).await;
        // Validation compares names exactly, so this passes it, but both names
        // point to the same player and the database rejects the second row
        game.performances[1].name = "blue top".to_string();

        let result = save_game(&pool, &game).await;

        assert!(matches!(result, Err(SaveError::Database(_))));
        assert_eq!(count_rows(&pool, "games").await, 0);
        assert_eq!(count_rows(&pool, "game_players").await, 0);
    }

    #[tokio::test]
    async fn saving_two_games_keeps_both() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;

        let first = save_game(&pool, &game).await.unwrap();
        let second = save_game(&pool, &game).await.unwrap();

        assert_ne!(first, second);
        assert_eq!(count_rows(&pool, "games").await, 2);
        assert_eq!(count_rows(&pool, "game_players").await, 20);
    }
}
