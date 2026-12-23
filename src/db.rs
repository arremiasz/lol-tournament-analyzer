use crate::game::Game;
use crate::game::Team as TeamSide;
use crate::import::ImportedGame;
use crate::stats::{GameStats, StatsError, check_stats};
use sqlx::Row;
use sqlx::sqlite::SqlitePool;

pub struct Player {
    pub id: i64,
    pub riot_id: String,
    pub discord_id: Option<String>,
    pub seed_lp: Option<u32>,
}

pub async fn add_player(
    pool: &SqlitePool,
    riot_id: &str,
    seed_lp: Option<u32>,
    discord_id: Option<&str>,
) -> Result<i64, sqlx::Error> {
    let result = sqlx::query("INSERT INTO players (riot_id, seed_lp, discord_id) VALUES (?, ?, ?)")
        .bind(riot_id)
        .bind(seed_lp)
        .bind(discord_id)
        .execute(pool)
        .await?;
    Ok(result.last_insert_rowid())
}

/// When our newest game was played, if we have any.
pub async fn latest_game_time(pool: &SqlitePool) -> Result<Option<i64>, sqlx::Error> {
    let row = sqlx::query("SELECT MAX(played_at) AS latest FROM games")
        .fetch_one(pool)
        .await?;
    row.try_get("latest")
}

/// A player as the owner's page shows them. Discord IDs only ever go to the owner.
#[derive(Debug, PartialEq)]
pub struct AdminPlayer {
    pub id: i64,
    pub riot_id: String,
    pub discord_id: Option<String>,
    pub games: i64,
    /// MVP votes the owner added (or took away) by hand, on top of what the bot counts.
    pub mvp_adjust: i64,
    /// The MMR the player had going into their first game, and coming out of it.
    pub first_before: Option<i64>,
    pub first_after: Option<i64>,
}

pub async fn list_admin_players(pool: &SqlitePool) -> Result<Vec<AdminPlayer>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.id, p.riot_id, p.discord_id,
                (SELECT COUNT(*) FROM game_players gp WHERE gp.player_id = p.id) AS games,
                p.mvp_adjust,
                (SELECT gp.mmr_before FROM game_players gp JOIN games g ON g.id = gp.game_id
                  WHERE gp.player_id = p.id ORDER BY g.played_at, g.id LIMIT 1) AS first_before,
                (SELECT gp.mmr_after FROM game_players gp JOIN games g ON g.id = gp.game_id
                  WHERE gp.player_id = p.id ORDER BY g.played_at, g.id LIMIT 1) AS first_after
         FROM players p ORDER BY p.riot_id COLLATE NOCASE",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push(AdminPlayer {
            id: row.try_get("id")?,
            riot_id: row.try_get("riot_id")?,
            discord_id: row.try_get("discord_id")?,
            games: row.try_get("games")?,
            mvp_adjust: row.try_get("mvp_adjust")?,
            first_before: row.try_get("first_before")?,
            first_after: row.try_get("first_after")?,
        });
    }
    Ok(out)
}

/// What `set_first_game_mmr` found.
#[derive(Debug, PartialEq)]
pub enum FirstGameFix {
    /// The player has no games, so there is nothing to fix.
    NoGames,
    /// Fixed. `next_before` is the MMR the player's second game starts at, if they have one.
    Fixed { next_before: Option<i64> },
}

/// Sets the MMR going into and coming out of a player's first game (the starting MMR that the
/// crest and the vs seed board use). The bot's live MMR is not touched.
pub async fn set_first_game_mmr(
    pool: &SqlitePool,
    player_id: i64,
    before: i64,
    after: i64,
) -> Result<FirstGameFix, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let games = sqlx::query(
        "SELECT gp.game_id, gp.mmr_before FROM game_players gp JOIN games g ON g.id = gp.game_id
         WHERE gp.player_id = ? ORDER BY g.played_at, g.id LIMIT 2",
    )
    .bind(player_id)
    .fetch_all(&mut *tx)
    .await?;
    let Some(first) = games.first() else {
        return Ok(FirstGameFix::NoGames);
    };
    let first_id: i64 = first.try_get("game_id")?;
    sqlx::query("UPDATE game_players SET mmr_before = ?, mmr_after = ? WHERE player_id = ? AND game_id = ?")
        .bind(before)
        .bind(after)
        .bind(player_id)
        .bind(first_id)
        .execute(&mut *tx)
        .await?;
    let next_before = match games.get(1) {
        Some(row) => row.try_get("mmr_before")?,
        None => None,
    };
    tx.commit().await?;
    Ok(FirstGameFix::Fixed { next_before })
}

/// Sets the hand-made MVP vote adjustment for a player. False if there is no such player.
pub async fn set_mvp_adjust(pool: &SqlitePool, id: i64, adjust: i64) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("UPDATE players SET mvp_adjust = ? WHERE id = ?")
        .bind(adjust)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Every player with a non-zero MVP adjustment, by name.
pub async fn mvp_adjustments(pool: &SqlitePool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    let rows = sqlx::query("SELECT riot_id, mvp_adjust FROM players WHERE mvp_adjust != 0")
        .fetch_all(pool)
        .await?;
    let mut out = Vec::new();
    for row in rows {
        out.push((row.try_get("riot_id")?, row.try_get("mvp_adjust")?));
    }
    Ok(out)
}

/// Changes the name shown for a player. False if there is no such player.
pub async fn rename_player(pool: &SqlitePool, id: i64, name: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("UPDATE players SET riot_id = ? WHERE id = ?")
        .bind(name)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// A player as the public pages show them. The Discord ID is never included.
#[derive(Debug, PartialEq)]
pub struct PlayerCard {
    pub id: i64,
    pub riot_id: String,
    pub avatar_url: Option<String>,
    /// MMR before their first game, or the rank they were registered at. Used for the rank crest.
    pub seed_mmr: Option<i64>,
}

pub async fn list_player_cards(pool: &SqlitePool) -> Result<Vec<PlayerCard>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.id, p.riot_id, p.avatar_url,
                COALESCE((SELECT gp.mmr_before FROM game_players gp JOIN games g ON g.id = gp.game_id
                          WHERE gp.player_id = p.id AND gp.mmr_before IS NOT NULL
                          ORDER BY g.played_at, g.id LIMIT 1), p.seed_lp) AS seed_mmr
         FROM players p ORDER BY p.id",
    )
        .fetch_all(pool)
        .await?;
    let mut cards = Vec::new();
    for row in rows {
        cards.push(PlayerCard {
            id: row.try_get("id")?,
            riot_id: row.try_get("riot_id")?,
            avatar_url: row.try_get("avatar_url")?,
            seed_mmr: row.try_get("seed_mmr")?,
        });
    }
    Ok(cards)
}

/// Stores a profile picture link. Only plain https links are kept, because the page
/// puts this address in an <img> tag. Returns whether it was stored.
pub async fn set_avatar(pool: &SqlitePool, player_id: i64, url: &str) -> Result<bool, sqlx::Error> {
    let url = url.trim();
    if !url.starts_with("https://")
        || url.len() > 500
        || url
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '<')
    {
        return Ok(false);
    }
    sqlx::query("UPDATE players SET avatar_url = ? WHERE id = ?")
        .bind(url)
        .bind(player_id)
        .execute(pool)
        .await?;
    Ok(true)
}

pub async fn list_players(pool: &SqlitePool) -> Result<Vec<Player>, sqlx::Error> {
    let rows = sqlx::query("SELECT id, riot_id, discord_id, seed_lp FROM players ORDER BY id")
        .fetch_all(pool)
        .await?;

    let mut players = Vec::new();
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let riot_id: String = row.try_get("riot_id")?;
        let discord_id: Option<String> = row.try_get("discord_id")?;
        let seed_lp: Option<u32> = row.try_get("seed_lp")?;
        players.push(Player {
            id,
            riot_id,
            discord_id,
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
            discord_id TEXT UNIQUE,
            seed_lp INTEGER CHECK(seed_lp >= 0),
            avatar_url TEXT
        );
        ",
    )
    .execute(&pool)
    .await?;

    // databases made before profile pictures existed get the column added
    let has_avatar: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM pragma_table_info('players') WHERE name = 'avatar_url'",
    )
    .fetch_one(&pool)
    .await?
    .try_get("n")?;
    if has_avatar == 0 {
        sqlx::query("ALTER TABLE players ADD COLUMN avatar_url TEXT")
            .execute(&pool)
            .await?;
    }
    let has_adjust: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM pragma_table_info('players') WHERE name = 'mvp_adjust'",
    )
    .fetch_one(&pool)
    .await?
    .try_get("n")?;
    if has_adjust == 0 {
        sqlx::query("ALTER TABLE players ADD COLUMN mvp_adjust INTEGER NOT NULL DEFAULT 0")
            .execute(&pool)
            .await?;
    }

    sqlx::query(
        "
        CREATE TABLE IF NOT EXISTS games (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            bot_game_id TEXT NOT NULL UNIQUE,
            duration_seconds INTEGER CHECK(duration_seconds>0),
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
            champion TEXT,
            kills INTEGER CHECK (kills>=0),
            deaths INTEGER CHECK (deaths>=0),
            assists INTEGER CHECK (assists>=0),
            gold INTEGER CHECK (gold>=0),
            mmr_before INTEGER,
            mmr_after INTEGER,
            UNIQUE (player_id, game_id),
            UNIQUE(role, team, game_id)
        );
        ",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "
        CREATE TABLE IF NOT EXISTS game_screenshots (
            game_id INTEGER PRIMARY KEY REFERENCES games(id),
            media_type TEXT NOT NULL CHECK (media_type IN ('image/png', 'image/jpeg', 'image/webp')),
            image BLOB NOT NULL,
            saved_at INTEGER NOT NULL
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
    DuplicateGame(String),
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

    if sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(&game.bot_game_id)
        .fetch_optional(&mut *tx)
        .await?
        .is_some()
    {
        return Err(SaveError::DuplicateGame(game.bot_game_id.clone()));
    }

    let result = sqlx::query(
        "INSERT INTO games (bot_game_id, duration_seconds, winning_team, played_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&game.bot_game_id)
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

pub async fn import_game(pool: &SqlitePool, game: &ImportedGame) -> Result<i64, SaveError> {
    let mut tx = pool.begin().await?;

    if sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(&game.bot_game_id)
        .fetch_optional(&mut *tx)
        .await?
        .is_some()
    {
        return Err(SaveError::DuplicateGame(game.bot_game_id.clone()));
    }

    let result = sqlx::query(
        "INSERT INTO games (bot_game_id, winning_team, played_at)
         VALUES (?, ?, ?)",
    )
    .bind(&game.bot_game_id)
    .bind(format!("{:?}", game.winning_team))
    .bind(game.played_at)
    .execute(&mut *tx)
    .await?;
    let game_id = result.last_insert_rowid();

    for row in &game.rows {
        sqlx::query(
            "INSERT INTO game_players
             (game_id, player_id, team, role, mmr_before, mmr_after)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(game_id)
        .bind(row.player_id)
        .bind(format!("{:?}", row.team))
        .bind(format!("{:?}", row.role))
        .bind(row.mmr_before)
        .bind(row.mmr_after)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await.map_err(SaveError::Database)?;

    Ok(game_id)
}

pub async fn apply_stats(
    pool: &SqlitePool,
    bot_game_id: &str,
    stats: &GameStats,
) -> Result<Vec<String>, StatsError> {
    let game_id: i64 = match sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(bot_game_id)
        .fetch_optional(pool)
        .await?
    {
        Some(row) => row.try_get("id")?,
        None => return Err(StatsError::UnknownGame(bot_game_id.to_string())),
    };

    let rows = sqlx::query("SELECT player_id, team FROM game_players WHERE game_id = ?")
        .bind(game_id)
        .fetch_all(pool)
        .await?;
    let mut roster = Vec::new();
    for row in rows {
        let player_id: i64 = row.try_get("player_id")?;
        let team: String = row.try_get("team")?;
        let side = match team.as_str() {
            "Blue" => TeamSide::Blue,
            "Red" => TeamSide::Red,
            other => {
                return Err(StatsError::Invalid(format!(
                    "Stored team {:?} is not Blue or Red.",
                    other
                )));
            }
        };
        roster.push((player_id, side));
    }

    let warnings = check_stats(stats, &roster).map_err(StatsError::Invalid)?;

    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE games SET duration_seconds = ? WHERE id = ?")
        .bind(stats.duration_seconds)
        .bind(game_id)
        .execute(&mut *tx)
        .await?;
    for row in &stats.rows {
        sqlx::query(
            "UPDATE game_players SET champion = ?, kills = ?, deaths = ?, assists = ?, gold = ?
             WHERE game_id = ? AND player_id = ?",
        )
        .bind(row.champion.trim())
        .bind(row.kills)
        .bind(row.deaths)
        .bind(row.assists)
        .bind(row.gold)
        .bind(game_id)
        .bind(row.player_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(warnings)
}

#[derive(Debug, PartialEq)]
pub struct GameSummary {
    pub bot_game_id: String,
    pub played_at: i64,
    pub winning_team: String,
    pub duration_seconds: Option<i64>,
    /// True once screenshot stats were applied.
    pub has_stats: bool,
    /// When the saved screenshot was stored (unix seconds), if there is one.
    pub screenshot_saved_at: Option<i64>,
}

/// Newest game first.
pub async fn list_games(pool: &SqlitePool) -> Result<Vec<GameSummary>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT g.bot_game_id, g.played_at, g.winning_team, g.duration_seconds,
                (SELECT COUNT(*) FROM game_players gp
                 WHERE gp.game_id = g.id AND gp.kills IS NOT NULL) AS with_stats,
                (SELECT s.saved_at FROM game_screenshots s WHERE s.game_id = g.id) AS shot_at
         FROM games g
         ORDER BY g.played_at DESC, g.id DESC",
    )
    .fetch_all(pool)
    .await?;

    let mut games = Vec::new();
    for row in rows {
        let with_stats: i64 = row.try_get("with_stats")?;
        games.push(GameSummary {
            bot_game_id: row.try_get("bot_game_id")?,
            played_at: row.try_get("played_at")?,
            winning_team: row.try_get("winning_team")?,
            duration_seconds: row.try_get("duration_seconds")?,
            has_stats: with_stats > 0,
            screenshot_saved_at: row.try_get("shot_at")?,
        });
    }
    Ok(games)
}

/// Keeps the post-game screenshot with the game. A new one replaces the old one.
pub async fn save_screenshot(
    pool: &SqlitePool,
    bot_game_id: &str,
    media_type: &str,
    image: &[u8],
) -> Result<(), StatsError> {
    let game = sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(bot_game_id)
        .fetch_optional(pool)
        .await?;
    let Some(game) = game else {
        return Err(StatsError::UnknownGame(bot_game_id.to_string()));
    };
    let game_id: i64 = game.try_get("id")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    sqlx::query(
        "INSERT INTO game_screenshots (game_id, media_type, image, saved_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(game_id) DO UPDATE SET
           media_type = excluded.media_type, image = excluded.image, saved_at = excluded.saved_at",
    )
    .bind(game_id)
    .bind(media_type)
    .bind(image)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// The saved screenshot as (media type, bytes), if the game has one.
pub async fn get_screenshot(
    pool: &SqlitePool,
    bot_game_id: &str,
) -> Result<Option<(String, Vec<u8>)>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT s.media_type, s.image FROM game_screenshots s
         JOIN games g ON g.id = s.game_id WHERE g.bot_game_id = ?",
    )
    .bind(bot_game_id)
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => Ok(Some((row.try_get("media_type")?, row.try_get("image")?))),
        None => Ok(None),
    }
}

#[derive(Debug, PartialEq)]
pub struct RosterEntry {
    pub player_id: i64,
    pub riot_id: String,
    pub team: TeamSide,
    pub role: String,
    /// Saved screenshot stats, empty until stats were applied.
    pub champion: Option<String>,
    pub kills: Option<i64>,
    pub deaths: Option<i64>,
    pub assists: Option<i64>,
    pub gold: Option<i64>,
}

/// The ten players of a game with their side and role (both from the bot).
/// None when the game does not exist.
pub async fn game_roster(
    pool: &SqlitePool,
    bot_game_id: &str,
) -> Result<Option<Vec<RosterEntry>>, sqlx::Error> {
    let game = sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(bot_game_id)
        .fetch_optional(pool)
        .await?;
    let Some(game) = game else { return Ok(None) };
    let game_id: i64 = game.try_get("id")?;

    let rows = sqlx::query(
        "SELECT gp.player_id, p.riot_id, gp.team, gp.role,
                gp.champion, gp.kills, gp.deaths, gp.assists, gp.gold
         FROM game_players gp JOIN players p ON p.id = gp.player_id
         WHERE gp.game_id = ?
         ORDER BY gp.team, CASE gp.role WHEN 'Top' THEN 1 WHEN 'Jungle' THEN 2
                  WHEN 'Mid' THEN 3 WHEN 'Bot' THEN 4 ELSE 5 END",
    )
    .bind(game_id)
    .fetch_all(pool)
    .await?;

    let mut roster = Vec::new();
    for row in rows {
        let team: String = row.try_get("team")?;
        roster.push(RosterEntry {
            player_id: row.try_get("player_id")?,
            riot_id: row.try_get("riot_id")?,
            team: if team == "Blue" {
                TeamSide::Blue
            } else {
                TeamSide::Red
            },
            role: row.try_get("role")?,
            champion: row.try_get("champion")?,
            kills: row.try_get("kills")?,
            deaths: row.try_get("deaths")?,
            assists: row.try_get("assists")?,
            gold: row.try_get("gold")?,
        });
    }
    Ok(Some(roster))
}

/// Why `set_game_roles` refused.
#[derive(Debug, PartialEq)]
pub enum RolesError {
    NoSuchGame,
    /// A message for the owner: unknown player, unknown role, or a team without each role once.
    Invalid(String),
}

const ROLES: [&str; 5] = ["Top", "Jungle", "Mid", "Bot", "Support"];

/// Changes who played which role in a game (the bot's roles are wrong when players swapped).
/// `roles` must name all ten players, and each team must end up with each role exactly once.
/// Everything else about the rows (champion, kills, MMR…) stays as it is.
pub async fn set_game_roles(
    pool: &SqlitePool,
    bot_game_id: &str,
    roles: &[(i64, String)],
) -> Result<Result<(), RolesError>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(game) = sqlx::query("SELECT id FROM games WHERE bot_game_id = ?")
        .bind(bot_game_id)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(Err(RolesError::NoSuchGame));
    };
    let game_id: i64 = game.try_get("id")?;
    let rows = sqlx::query(
        "SELECT player_id, team, champion, kills, deaths, assists, gold, mmr_before, mmr_after
         FROM game_players WHERE game_id = ?",
    )
    .bind(game_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut wanted = std::collections::HashMap::new();
    for (player, role) in roles {
        if !ROLES.contains(&role.as_str()) {
            return Ok(Err(RolesError::Invalid(format!("{:?} is not a role", role))));
        }
        if wanted.insert(*player, role.clone()).is_some() {
            return Ok(Err(RolesError::Invalid("a player is listed twice".to_string())));
        }
    }
    if wanted.len() != rows.len() || !rows.iter().all(|r| wanted.contains_key(&r.get::<i64, _>("player_id"))) {
        return Ok(Err(RolesError::Invalid(
            "give a role for each of the ten players in this game".to_string(),
        )));
    }
    for team in ["Blue", "Red"] {
        let mut seen: Vec<&String> = rows
            .iter()
            .filter(|r| r.get::<String, _>("team") == team)
            .map(|r| &wanted[&r.get::<i64, _>("player_id")])
            .collect();
        seen.sort();
        seen.dedup();
        if seen.len() != ROLES.len() {
            return Ok(Err(RolesError::Invalid(format!(
                "{} needs each of the five roles exactly once",
                team
            ))));
        }
    }

    // two teammates swapping roles would clash with the one-role-per-team rule for a moment,
    // so the rows are taken out and put back with the new roles inside one transaction
    sqlx::query("DELETE FROM game_players WHERE game_id = ?")
        .bind(game_id)
        .execute(&mut *tx)
        .await?;
    for row in &rows {
        let player: i64 = row.try_get("player_id")?;
        sqlx::query(
            "INSERT INTO game_players
                (game_id, player_id, team, role, champion, kills, deaths, assists, gold, mmr_before, mmr_after)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(game_id)
        .bind(player)
        .bind(row.try_get::<String, _>("team")?)
        .bind(&wanted[&player])
        .bind(row.try_get::<Option<String>, _>("champion")?)
        .bind(row.try_get::<Option<i64>, _>("kills")?)
        .bind(row.try_get::<Option<i64>, _>("deaths")?)
        .bind(row.try_get::<Option<i64>, _>("assists")?)
        .bind(row.try_get::<Option<i64>, _>("gold")?)
        .bind(row.try_get::<Option<i64>, _>("mmr_before")?)
        .bind(row.try_get::<Option<i64>, _>("mmr_after")?)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Ok(()))
}

#[derive(Debug, PartialEq)]
pub struct PlayerStats {
    pub riot_id: String,
    pub games: i64,
    pub wins: i64,
    pub kills: i64,
    pub deaths: i64,
    pub assists: i64,
}

impl PlayerStats {
    pub fn kda(&self) -> f64 {
        (self.kills + self.assists) as f64 / self.deaths.max(1) as f64
    }

    pub fn win_rate(&self) -> f64 {
        if self.games == 0 {
            0.0
        } else {
            self.wins as f64 / self.games as f64
        }
    }
}

pub async fn player_stats(pool: &SqlitePool) -> Result<Vec<PlayerStats>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT p.riot_id AS riot_id,
                COUNT(*) AS games,
                SUM(CASE WHEN gp.team = g.winning_team THEN 1 ELSE 0 END) AS wins,
                COALESCE(SUM(gp.kills), 0) AS kills,
                COALESCE(SUM(gp.deaths), 0) AS deaths,
                COALESCE(SUM(gp.assists), 0) AS assists
         FROM game_players gp
         JOIN players p ON p.id = gp.player_id
         JOIN games g ON g.id = gp.game_id
         GROUP BY p.id, p.riot_id
         ORDER BY p.riot_id",
    )
    .fetch_all(pool)
    .await?;

    let mut stats = Vec::new();
    for row in rows {
        stats.push(PlayerStats {
            riot_id: row.try_get("riot_id")?,
            games: row.try_get("games")?,
            wins: row.try_get("wins")?,
            kills: row.try_get("kills")?,
            deaths: row.try_get("deaths")?,
            assists: row.try_get("assists")?,
        });
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::ImportedRow;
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
        let discord_id = Some("discord-123".to_string());
        let player_id = add_player(&pool, riot_id, seed_lp, discord_id.as_deref())
            .await
            .unwrap();
        let players = list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        let player = &players[0];
        assert_eq!(player.id, player_id);
        assert_eq!(player.riot_id, riot_id);
        assert_eq!(player.discord_id, discord_id);
        assert_eq!(player.seed_lp, seed_lp);
    }

    #[tokio::test]
    async fn unranked_player() {
        let (_dir, pool) = test_db().await;

        // add a player with no seed_lp, list the players, then check the results
        let riot_id = "player2#hello";
        let seed_lp = None;
        let player_id = add_player(&pool, riot_id, seed_lp, None).await.unwrap();
        let players = list_players(&pool).await.unwrap();
        assert_eq!(players.len(), 1);
        let player = &players[0];
        assert_eq!(player.id, player_id);
        assert_eq!(player.riot_id, riot_id);
        assert_eq!(player.discord_id, None);
        assert_eq!(player.seed_lp, seed_lp);
    }

    #[tokio::test]
    async fn duplicate_player() {
        let (_dir, pool) = test_db().await;
        add_player(&pool, "player1#yes", Some(100), None)
            .await
            .unwrap();

        let result = add_player(&pool, "PLAYER1#YES", Some(100), None).await;

        assert!(result.is_err());
        assert_eq!(list_players(&pool).await.unwrap().len(), 1);
    }

    async fn try_insert_game(pool: &SqlitePool, bot_game_id: &str) -> Result<i64, sqlx::Error> {
        let result = sqlx::query(
            "INSERT INTO games (bot_game_id, duration_seconds, winning_team, played_at)
         VALUES (?, 1800, 'Blue', 1795824000)",
        )
        .bind(bot_game_id)
        .execute(pool)
        .await?;
        Ok(result.last_insert_rowid())
    }

    async fn insert_game(pool: &SqlitePool) -> i64 {
        try_insert_game(pool, "test-game").await.unwrap()
    }

    #[tokio::test]
    async fn games_reject_duplicate_bot_game_id() {
        let (_dir, pool) = test_db().await;
        try_insert_game(&pool, "abc123").await.unwrap();

        let result = try_insert_game(&pool, "abc123").await.map(|_| ());

        assert_db_error(result, "UNIQUE constraint failed");
    }

    #[tokio::test]
    async fn games_require_a_bot_game_id() {
        let (_dir, pool) = test_db().await;

        let result = sqlx::query(
            "INSERT INTO games (duration_seconds, winning_team, played_at)
         VALUES (1800, 'Blue', 1795824000)",
        )
        .execute(&pool)
        .await
        .map(|_| ());

        assert_db_error(result, "NOT NULL constraint failed");
    }

    #[tokio::test]
    async fn save_game_stores_the_bot_game_id() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;

        let id = save_game(&pool, &game).await.unwrap();

        let stored: String = sqlx::query("SELECT bot_game_id FROM games WHERE id = ?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .try_get("bot_game_id")
            .unwrap();
        assert_eq!(stored, game.bot_game_id);
    }

    #[tokio::test]
    async fn save_game_refuses_the_same_game_twice() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;
        save_game(&pool, &game).await.unwrap();

        let result = save_game(&pool, &game).await;

        match result {
            Err(SaveError::DuplicateGame(id)) => assert_eq!(id, game.bot_game_id),
            other => panic!("expected DuplicateGame, got {:?}", other),
        }
        assert_eq!(count_rows(&pool, "games").await, 1);
        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    #[tokio::test]
    async fn save_game_accepts_different_bot_game_ids() {
        let (_dir, pool) = test_db().await;
        let first = sample_game();
        let mut second = sample_game();
        second.bot_game_id = "game-2".to_string();
        register_players(&pool, &first, 0).await;

        save_game(&pool, &first).await.unwrap();
        save_game(&pool, &second).await.unwrap();

        assert_eq!(count_rows(&pool, "games").await, 2);
    }

    #[tokio::test]
    async fn save_game_rejects_a_blank_bot_game_id() {
        let (_dir, pool) = test_db().await;
        let mut game = sample_game();
        game.bot_game_id = "   ".to_string();
        register_players(&pool, &game, 0).await;

        let result = save_game(&pool, &game).await;

        assert!(
            matches!(result, Err(SaveError::Invalid(_))),
            "got {:?}",
            result
        );
        assert_eq!(count_rows(&pool, "games").await, 0);
    }

    #[tokio::test]
    async fn a_failed_save_does_not_use_up_the_bot_game_id() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 1).await; // last player is missing

        let first = save_game(&pool, &game).await;
        assert!(
            matches!(first, Err(SaveError::UnknownPlayer(_))),
            "got {:?}",
            first
        );

        add_player(&pool, &game.performances[9].name, None, None)
            .await
            .unwrap();
        save_game(&pool, &game).await.unwrap();

        assert_eq!(count_rows(&pool, "games").await, 1);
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
        let player_id = add_player(&pool, "Alex#NA1", None, None).await.unwrap();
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
        let player_id = add_player(&pool, "Alex#NA1", None, None).await.unwrap();

        let result = insert_game_player(&pool, 999, player_id, "Blue", "Mid").await;

        assert_db_error(result, "FOREIGN KEY constraint failed");
    }

    #[tokio::test]
    async fn player_can_play_multiple_games_but_only_once_in_each() {
        let (_dir, pool) = test_db().await;
        let player_id = add_player(&pool, "Alex#NA1", None, None).await.unwrap();
        let first = insert_game(&pool).await;
        let second = try_insert_game(&pool, "test-game-2").await.unwrap();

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
        let first = add_player(&pool, "One#NA1", None, None).await.unwrap();
        let second = add_player(&pool, "Two#NA1", None, None).await.unwrap();
        let third = add_player(&pool, "Three#NA1", None, None).await.unwrap();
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
            bot_game_id: "abc123".to_string(),
        }
    }

    // Registers a player for every performance except the last `skip_last`
    async fn register_players(pool: &SqlitePool, game: &Game, skip_last: usize) {
        let count = game.performances.len() - skip_last;
        for p in &game.performances[..count] {
            add_player(pool, &p.name, None, None).await.unwrap();
        }
    }

    async fn count_rows(pool: &SqlitePool, table: &str) -> i64 {
        let query = match table {
            "games" => "SELECT COUNT(*) AS n FROM games",
            "game_players" => "SELECT COUNT(*) AS n FROM game_players",
            "game_screenshots" => "SELECT COUNT(*) AS n FROM game_screenshots",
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
    async fn player_stats_aggregates_games_and_omits_players_without_games() {
        let (_dir, pool) = test_db().await;
        let mut first = sample_game();
        first.performances[0].kills = 3;
        first.performances[0].deaths = 2;
        first.performances[0].assists = 1;
        first.performances[1].kills = 4;
        register_players(&pool, &first, 0).await;
        add_player(&pool, "No Games#NA1", None, None).await.unwrap();

        save_game(&pool, &first).await.unwrap();

        let mut second = sample_game();
        second.bot_game_id = "game-2".to_string();
        second.winning_team = Team::Blue;
        second.performances[0].kills = 2;
        second.performances[0].deaths = 1;
        second.performances[0].assists = 1;
        second.performances[1].kills = 3;
        save_game(&pool, &second).await.unwrap();

        let stats = player_stats(&pool).await.unwrap();
        let blue_top = stats
            .iter()
            .find(|stats| stats.riot_id == "Blue Top")
            .unwrap();

        assert_eq!(
            blue_top,
            &PlayerStats {
                riot_id: "Blue Top".to_string(),
                games: 2,
                wins: 1,
                kills: 5,
                deaths: 3,
                assists: 2,
            }
        );
        assert!(stats.iter().all(|stats| stats.riot_id != "No Games#NA1"));
        assert!(
            stats
                .windows(2)
                .all(|pair| pair[0].riot_id <= pair[1].riot_id)
        );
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
    async fn rejects_duplicate_game() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;

        save_game(&pool, &game).await.unwrap();
        let result = save_game(&pool, &game).await;

        assert!(matches!(
            result,
            Err(SaveError::DuplicateGame(ref bot_game_id)) if bot_game_id == "abc123"
        ));
        assert_eq!(count_rows(&pool, "games").await, 1);
        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    fn stats_for<'a>(stats: &'a [PlayerStats], riot_id: &str) -> &'a PlayerStats {
        stats
            .iter()
            .find(|s| s.riot_id == riot_id)
            .unwrap_or_else(|| panic!("no stats for {}", riot_id))
    }

    #[tokio::test]
    async fn stats_are_empty_without_games() {
        let (_dir, pool) = test_db().await;
        add_player(&pool, "Alex#NA1", None, None).await.unwrap();

        assert!(player_stats(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn stats_count_wins_and_losses_by_team() {
        let (_dir, pool) = test_db().await;
        let game = sample_game(); // Red wins
        register_players(&pool, &game, 0).await;
        save_game(&pool, &game).await.unwrap();

        let stats = player_stats(&pool).await.unwrap();

        assert_eq!(stats.len(), 10);
        let loser = stats_for(&stats, "Blue Top");
        assert_eq!((loser.games, loser.wins), (1, 0));
        let winner = stats_for(&stats, "Red Top");
        assert_eq!((winner.games, winner.wins), (1, 1));
    }

    #[tokio::test]
    async fn stats_add_up_across_games() {
        let (_dir, pool) = test_db().await;

        // Game 1: Red wins, Blue Top has 2 kills, 1 death
        let mut first = sample_game();
        first.performances[0].kills = 2;
        first.performances[0].deaths = 1;
        register_players(&pool, &first, 0).await;
        save_game(&pool, &first).await.unwrap();

        // Game 2: Blue wins, Blue Top has 4 kills, 3 deaths, 1 assist
        let mut second = sample_game();
        second.bot_game_id = "game-2".to_string();
        second.winning_team = Team::Blue;
        second.performances[0].kills = 4;
        second.performances[0].deaths = 3;
        second.performances[0].assists = 1;
        second.performances[2].kills = 1; // a teammate's kill, so Blue Top's 4 kills + 1 assist fit the team total
        save_game(&pool, &second).await.unwrap();

        let stats = player_stats(&pool).await.unwrap();

        let top = stats_for(&stats, "Blue Top");
        assert_eq!(top.games, 2);
        assert_eq!(top.wins, 1);
        assert_eq!(top.kills, 6);
        assert_eq!(top.deaths, 4);
        assert_eq!(top.assists, 1);
        let red = stats_for(&stats, "Red Top");
        assert_eq!((red.games, red.wins), (2, 1));
    }

    #[tokio::test]
    async fn stats_only_include_players_with_games() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;
        add_player(&pool, "Spectator#NA1", None, None)
            .await
            .unwrap();
        save_game(&pool, &game).await.unwrap();

        let stats = player_stats(&pool).await.unwrap();

        assert_eq!(stats.len(), 10);
        assert!(stats.iter().all(|s| s.riot_id != "Spectator#NA1"));
    }

    #[tokio::test]
    async fn stats_are_sorted_by_riot_id() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;
        save_game(&pool, &game).await.unwrap();

        let stats = player_stats(&pool).await.unwrap();

        let names: Vec<&str> = stats.iter().map(|s| s.riot_id.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(names, sorted);
    }

    fn stats(games: i64, wins: i64, kills: i64, deaths: i64, assists: i64) -> PlayerStats {
        PlayerStats {
            riot_id: "Alex#NA1".to_string(),
            games,
            wins,
            kills,
            deaths,
            assists,
        }
    }

    #[test]
    fn stats_kda_uses_totals() {
        // (6 + 4) / 4 = 2.5, not an average of per-game ratios
        assert!((stats(2, 1, 6, 4, 4).kda() - 2.5).abs() < 1e-9);
    }

    #[test]
    fn stats_kda_handles_zero_deaths() {
        assert!((stats(1, 1, 3, 0, 7).kda() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn stats_win_rate() {
        assert!((stats(4, 3, 0, 0, 0).win_rate() - 0.75).abs() < 1e-9);
        assert_eq!(stats(0, 0, 0, 0, 0).win_rate(), 0.0);
    }

    #[tokio::test]
    async fn players_reject_a_duplicate_discord_id() {
        let (_dir, pool) = test_db().await;
        add_player(&pool, "Alex#NA1", None, Some("123456789012345678"))
            .await
            .unwrap();

        let result = add_player(&pool, "Sam#NA1", None, Some("123456789012345678"))
            .await
            .map(|_| ());

        assert_db_error(result, "UNIQUE constraint failed");
    }

    #[tokio::test]
    async fn players_without_a_discord_id_do_not_clash() {
        let (_dir, pool) = test_db().await;

        add_player(&pool, "Alex#NA1", None, None).await.unwrap();
        add_player(&pool, "Sam#NA1", None, None).await.unwrap();

        assert_eq!(list_players(&pool).await.unwrap().len(), 2);
    }

    async fn ten_player_ids(pool: &SqlitePool) -> Vec<i64> {
        register_players(pool, &sample_game(), 0).await;
        list_players(pool)
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect()
    }

    fn imported_game(bot_game_id: &str, ids: &[i64]) -> ImportedGame {
        let roles = [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support];
        let rows = ids
            .iter()
            .enumerate()
            .map(|(i, id)| ImportedRow {
                player_id: *id,
                team: if i < 5 { Team::Blue } else { Team::Red },
                role: roles[i % 5],
                mmr_before: 834,
                mmr_after: if i < 5 { 731 } else { 969 },
            })
            .collect();
        ImportedGame {
            bot_game_id: bot_game_id.to_string(),
            played_at: 1_797_133_446,
            winning_team: Team::Red,
            rows,
        }
    }

    #[tokio::test]
    async fn import_game_saves_the_game_and_ten_rows() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;

        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        assert_eq!(count_rows(&pool, "games").await, 1);
        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    #[tokio::test]
    async fn import_game_stores_the_game_details_without_a_duration() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;

        let id = import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let row = sqlx::query(
            "SELECT bot_game_id, winning_team, played_at, duration_seconds FROM games WHERE id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.try_get::<String, _>("bot_game_id").unwrap(), "bot-1");
        assert_eq!(row.try_get::<String, _>("winning_team").unwrap(), "Red");
        assert_eq!(row.try_get::<i64, _>("played_at").unwrap(), 1_797_133_446);
        assert_eq!(
            row.try_get::<Option<i64>, _>("duration_seconds").unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn import_game_stores_team_role_and_mmr_but_no_stats() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;

        let id = import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let row = sqlx::query(
            "SELECT team, role, mmr_before, mmr_after, champion, kills, deaths, assists, gold
         FROM game_players WHERE game_id = ? AND player_id = ?",
        )
        .bind(id)
        .bind(ids[3]) // fourth player: Blue Bot
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.try_get::<String, _>("team").unwrap(), "Blue");
        assert_eq!(row.try_get::<String, _>("role").unwrap(), "Bot");
        assert_eq!(
            row.try_get::<Option<i64>, _>("mmr_before").unwrap(),
            Some(834)
        );
        assert_eq!(
            row.try_get::<Option<i64>, _>("mmr_after").unwrap(),
            Some(731)
        );
        assert_eq!(row.try_get::<Option<String>, _>("champion").unwrap(), None);
        assert_eq!(row.try_get::<Option<i64>, _>("kills").unwrap(), None);
        assert_eq!(row.try_get::<Option<i64>, _>("gold").unwrap(), None);
    }

    #[tokio::test]
    async fn import_game_refuses_the_same_game_twice() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let result = import_game(&pool, &imported_game("bot-1", &ids)).await;

        match result {
            Err(SaveError::DuplicateGame(id)) => assert_eq!(id, "bot-1"),
            other => panic!("expected DuplicateGame, got {:?}", other),
        }
        assert_eq!(count_rows(&pool, "games").await, 1);
        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    #[tokio::test]
    async fn import_game_refuses_a_game_already_saved_by_hand() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;
        save_game(&pool, &game).await.unwrap();
        let ids: Vec<i64> = list_players(&pool)
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect();

        let result = import_game(&pool, &imported_game(&game.bot_game_id, &ids)).await;

        assert!(
            matches!(result, Err(SaveError::DuplicateGame(_))),
            "got {:?}",
            result
        );
        assert_eq!(count_rows(&pool, "games").await, 1);
    }

    #[tokio::test]
    async fn a_failed_import_saves_nothing() {
        let (_dir, pool) = test_db().await;
        let mut ids = ten_player_ids(&pool).await;
        let real_id = ids[9];
        ids[9] = 9_999; // no such player

        let result = import_game(&pool, &imported_game("bot-1", &ids)).await;

        assert!(
            matches!(result, Err(SaveError::Database(_))),
            "got {:?}",
            result
        );
        assert_eq!(count_rows(&pool, "games").await, 0);
        assert_eq!(count_rows(&pool, "game_players").await, 0);

        // the game ID was not used up, so a corrected retry works
        ids[9] = real_id;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        assert_eq!(count_rows(&pool, "games").await, 1);
    }

    async fn riot_id_of(pool: &SqlitePool, player_id: i64) -> String {
        list_players(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.id == player_id)
            .unwrap()
            .riot_id
    }

    #[tokio::test]
    async fn stats_count_imported_games_even_without_kda() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let stats = player_stats(&pool).await.unwrap();

        let loser = stats_for(&stats, &riot_id_of(&pool, ids[0]).await); // Blue, lost
        assert_eq!((loser.games, loser.wins), (1, 0));
        let winner = stats_for(&stats, &riot_id_of(&pool, ids[5]).await); // Red, won
        assert_eq!((winner.games, winner.wins), (1, 1));
        assert_eq!((winner.kills, winner.deaths, winner.assists), (0, 0, 0));
    }

    #[tokio::test]
    async fn stats_mix_imported_games_with_games_that_have_kda() {
        let (_dir, pool) = test_db().await;
        let game = sample_game();
        register_players(&pool, &game, 0).await;
        save_game(&pool, &game).await.unwrap();
        let ids: Vec<i64> = list_players(&pool)
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect();
        import_game(&pool, &imported_game("bot-2", &ids))
            .await
            .unwrap();

        let stats = player_stats(&pool).await.unwrap();

        let first = &game.performances[0];
        let row = stats_for(&stats, &first.name);
        assert_eq!(row.games, 2);
        assert_eq!(row.kills, first.kills as i64); // only the hand-saved game has kills
    }

    // --- applying stats to an imported game ---

    use crate::stats::{StatsRow, TeamTotals};

    // Blue kills 15, deaths 15, assists 35; Red kills 15, deaths 15, assists 35.
    fn valid_stats(ids: &[i64]) -> GameStats {
        let rows = ids
            .iter()
            .enumerate()
            .map(|(i, id)| StatsRow {
                player_id: *id,
                champion: format!("Champ{}", i),
                kills: [3, 2, 4, 1, 5][i % 5],
                deaths: 3,
                assists: [5, 6, 7, 8, 9][i % 5],
                gold: 10_000 + i as i64 * 100,
            })
            .collect();
        GameStats {
            duration_seconds: 1843,
            rows,
            totals: vec![],
        }
    }

    async fn imported(pool: &SqlitePool) -> Vec<i64> {
        let ids = ten_player_ids(pool).await;
        import_game(pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        ids
    }

    #[tokio::test]
    async fn apply_stats_fills_in_the_game() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;

        let warnings = apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();

        assert!(warnings.is_empty(), "unexpected warnings: {:?}", warnings);
        let duration: i64 =
            sqlx::query("SELECT duration_seconds FROM games WHERE bot_game_id = 'bot-1'")
                .fetch_one(&pool)
                .await
                .unwrap()
                .try_get("duration_seconds")
                .unwrap();
        assert_eq!(duration, 1843);
        let row = sqlx::query(
            "SELECT champion, kills, deaths, assists, gold FROM game_players WHERE player_id = ?",
        )
        .bind(ids[0])
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.try_get::<String, _>("champion").unwrap(), "Champ0");
        assert_eq!(row.try_get::<i64, _>("kills").unwrap(), 3);
        assert_eq!(row.try_get::<i64, _>("deaths").unwrap(), 3);
        assert_eq!(row.try_get::<i64, _>("assists").unwrap(), 5);
        assert_eq!(row.try_get::<i64, _>("gold").unwrap(), 10_000);
    }

    #[tokio::test]
    async fn applied_stats_show_up_in_player_stats() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();

        let stats = player_stats(&pool).await.unwrap();

        let first = stats_for(&stats, &riot_id_of(&pool, ids[0]).await);
        assert_eq!((first.kills, first.deaths, first.assists), (3, 3, 5));
    }

    #[tokio::test]
    async fn apply_stats_keeps_the_teams_and_roles_from_the_import() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();

        let row =
            sqlx::query("SELECT team, role, mmr_before FROM game_players WHERE player_id = ?")
                .bind(ids[8]) // the fourth Red player: Red Bot
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.try_get::<String, _>("team").unwrap(), "Red");
        assert_eq!(row.try_get::<String, _>("role").unwrap(), "Bot");
        assert_eq!(
            row.try_get::<Option<i64>, _>("mmr_before").unwrap(),
            Some(834)
        );
    }

    #[tokio::test]
    async fn apply_stats_to_an_unknown_game_fails() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;

        let result = apply_stats(&pool, "nope", &valid_stats(&ids)).await;

        assert!(
            matches!(result, Err(StatsError::UnknownGame(_))),
            "got {:?}",
            result
        );
    }

    #[tokio::test]
    async fn invalid_stats_change_nothing() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        let mut stats = valid_stats(&ids);
        stats.rows[9].champion = "  ".to_string();

        let result = apply_stats(&pool, "bot-1", &stats).await;

        assert!(
            matches!(result, Err(StatsError::Invalid(_))),
            "got {:?}",
            result
        );
        let row = sqlx::query("SELECT duration_seconds FROM games WHERE bot_game_id = 'bot-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            row.try_get::<Option<i64>, _>("duration_seconds").unwrap(),
            None
        );
        let kills = sqlx::query("SELECT kills FROM game_players WHERE player_id = ?")
            .bind(ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kills.try_get::<Option<i64>, _>("kills").unwrap(), None);
    }

    #[tokio::test]
    async fn applying_stats_again_replaces_the_old_values() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();
        let mut fixed = valid_stats(&ids);
        fixed.duration_seconds = 2000;
        fixed.rows[0].champion = "Fixed".to_string();

        apply_stats(&pool, "bot-1", &fixed).await.unwrap();

        let row = sqlx::query("SELECT champion FROM game_players WHERE player_id = ?")
            .bind(ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.try_get::<String, _>("champion").unwrap(), "Fixed");
        let duration =
            sqlx::query("SELECT duration_seconds FROM games WHERE bot_game_id = 'bot-1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            duration.try_get::<i64, _>("duration_seconds").unwrap(),
            2000
        );
        assert_eq!(count_rows(&pool, "game_players").await, 10);
    }

    #[tokio::test]
    async fn warnings_are_returned_but_the_stats_are_still_saved() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        let mut stats = valid_stats(&ids);
        stats.rows[5].deaths += 10; // Red dies far more often than Blue's kills explain

        let warnings = apply_stats(&pool, "bot-1", &stats).await.unwrap();

        assert!(!warnings.is_empty());
        let kills = sqlx::query("SELECT kills FROM game_players WHERE player_id = ?")
            .bind(ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kills.try_get::<Option<i64>, _>("kills").unwrap(), Some(3));
    }

    #[tokio::test]
    async fn scoreboard_totals_are_checked_before_saving() {
        let (_dir, pool) = test_db().await;
        let ids = imported(&pool).await;
        let mut stats = valid_stats(&ids);
        stats.totals = vec![TeamTotals {
            team: TeamSide::Blue,
            kills: 99,
            deaths: 15,
            assists: 35,
            gold: 51_000,
        }];

        let result = apply_stats(&pool, "bot-1", &stats).await;

        assert!(
            matches!(result, Err(StatsError::Invalid(_))),
            "got {:?}",
            result
        );
    }

    // --- listing games and rosters ---

    #[tokio::test]
    async fn lists_games_newest_first_with_a_stats_flag() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("old", &ids))
            .await
            .unwrap();
        let mut newer = imported_game("new", &ids);
        newer.played_at += 100;
        import_game(&pool, &newer).await.unwrap();
        apply_stats(&pool, "old", &valid_stats(&ids)).await.unwrap();

        let games = list_games(&pool).await.unwrap();

        let order: Vec<&str> = games.iter().map(|g| g.bot_game_id.as_str()).collect();
        assert_eq!(order, ["new", "old"]);
        assert!(!games[0].has_stats);
        assert!(games[1].has_stats);
        assert_eq!(games[1].duration_seconds, Some(1843));
        assert_eq!(games[0].winning_team, "Red");
    }

    #[tokio::test]
    async fn no_games_lists_nothing() {
        let (_dir, pool) = test_db().await;
        assert!(list_games(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn roster_has_ten_players_with_sides_and_roles() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let roster = game_roster(&pool, "bot-1").await.unwrap().unwrap();

        assert_eq!(roster.len(), 10);
        let blue: Vec<&RosterEntry> = roster.iter().filter(|r| r.team == TeamSide::Blue).collect();
        assert_eq!(blue.len(), 5);
        let roles: Vec<&str> = blue.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["Top", "Jungle", "Mid", "Bot", "Support"]);
        assert_eq!(
            roster.iter().find(|r| r.player_id == ids[8]).unwrap().team,
            TeamSide::Red
        );
    }

    #[tokio::test]
    async fn roster_of_an_unknown_game_is_none() {
        let (_dir, pool) = test_db().await;
        assert!(game_roster(&pool, "nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn roster_has_no_stats_before_they_are_applied_and_the_saved_ones_after() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();

        let before = game_roster(&pool, "bot-1").await.unwrap().unwrap();
        assert!(
            before
                .iter()
                .all(|r| r.champion.is_none() && r.kills.is_none() && r.gold.is_none())
        );

        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();

        let after = game_roster(&pool, "bot-1").await.unwrap().unwrap();
        let first = after.iter().find(|r| r.player_id == ids[0]).unwrap();
        assert_eq!(first.champion.as_deref(), Some("Champ0"));
        assert_eq!(
            (first.kills, first.deaths, first.assists, first.gold),
            (Some(3), Some(3), Some(5), Some(10_000))
        );
    }

    // --- saved screenshots ---

    #[tokio::test]
    async fn a_game_has_no_screenshot_until_one_is_saved() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        assert!(get_screenshot(&pool, "bot-1").await.unwrap().is_none());
        assert_eq!(
            list_games(&pool).await.unwrap()[0].screenshot_saved_at,
            None
        );
    }

    #[tokio::test]
    async fn a_saved_screenshot_comes_back_unchanged() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        let bytes: Vec<u8> = (0..=255u8).cycle().take(100_000).collect(); // every byte value, incl. zeros

        save_screenshot(&pool, "bot-1", "image/png", &bytes)
            .await
            .unwrap();

        let (media_type, saved) = get_screenshot(&pool, "bot-1").await.unwrap().unwrap();
        assert_eq!(media_type, "image/png");
        assert_eq!(saved, bytes);
        assert!(
            list_games(&pool).await.unwrap()[0]
                .screenshot_saved_at
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_new_screenshot_replaces_the_old_one() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        save_screenshot(&pool, "bot-1", "image/png", &[1, 2, 3])
            .await
            .unwrap();
        save_screenshot(&pool, "bot-1", "image/jpeg", &[9, 9])
            .await
            .unwrap();

        let (media_type, saved) = get_screenshot(&pool, "bot-1").await.unwrap().unwrap();
        assert_eq!((media_type.as_str(), saved), ("image/jpeg", vec![9, 9]));
        assert_eq!(count_rows(&pool, "game_screenshots").await, 1);
    }

    #[tokio::test]
    async fn screenshots_are_kept_per_game() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("one", &ids))
            .await
            .unwrap();
        import_game(&pool, &imported_game("two", &ids))
            .await
            .unwrap();
        save_screenshot(&pool, "one", "image/png", &[1])
            .await
            .unwrap();
        save_screenshot(&pool, "two", "image/png", &[2])
            .await
            .unwrap();
        assert_eq!(
            get_screenshot(&pool, "one").await.unwrap().unwrap().1,
            vec![1]
        );
        assert_eq!(
            get_screenshot(&pool, "two").await.unwrap().unwrap().1,
            vec![2]
        );
    }

    #[tokio::test]
    async fn saving_a_screenshot_for_an_unknown_game_fails() {
        let (_dir, pool) = test_db().await;
        let result = save_screenshot(&pool, "nope", "image/png", &[1]).await;
        assert!(matches!(result, Err(StatsError::UnknownGame(_))));
    }

    #[tokio::test]
    async fn only_image_types_can_be_stored() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        let result = save_screenshot(&pool, "bot-1", "text/html", b"<script>").await;
        assert!(matches!(result, Err(StatsError::Database(_))));
        assert!(get_screenshot(&pool, "bot-1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn applying_stats_keeps_the_screenshot() {
        let (_dir, pool) = test_db().await;
        let ids = ten_player_ids(&pool).await;
        import_game(&pool, &imported_game("bot-1", &ids))
            .await
            .unwrap();
        save_screenshot(&pool, "bot-1", "image/png", &[1, 2, 3])
            .await
            .unwrap();
        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();
        apply_stats(&pool, "bot-1", &valid_stats(&ids))
            .await
            .unwrap();
        assert_eq!(
            get_screenshot(&pool, "bot-1").await.unwrap().unwrap().1,
            vec![1, 2, 3]
        );
    }

    // --- profile pictures ---

    #[tokio::test]
    async fn avatars_are_stored_and_listed_without_discord_ids() {
        let (_dir, pool) = test_db().await;
        let id = add_player(&pool, "Ann#NA1", None, Some("100000000000000001"))
            .await
            .unwrap();
        assert!(
            set_avatar(&pool, id, "https://cdn.discordapp.com/avatars/1/a.png")
                .await
                .unwrap()
        );
        let cards = list_player_cards(&pool).await.unwrap();
        assert_eq!(
            cards[0].avatar_url.as_deref(),
            Some("https://cdn.discordapp.com/avatars/1/a.png")
        );
        assert_eq!(cards[0].riot_id, "Ann#NA1");
    }

    #[tokio::test]
    async fn a_new_avatar_replaces_the_old_one() {
        let (_dir, pool) = test_db().await;
        let id = add_player(&pool, "Ann#NA1", None, None).await.unwrap();
        set_avatar(&pool, id, "https://cdn.example.com/one.png")
            .await
            .unwrap();
        set_avatar(&pool, id, "https://cdn.example.com/two.png")
            .await
            .unwrap();
        assert_eq!(
            list_player_cards(&pool).await.unwrap()[0]
                .avatar_url
                .as_deref(),
            Some("https://cdn.example.com/two.png")
        );
    }

    #[tokio::test]
    async fn unsafe_avatar_links_are_not_stored() {
        let (_dir, pool) = test_db().await;
        let id = add_player(&pool, "Ann#NA1", None, None).await.unwrap();
        for bad in [
            "http://cdn.example.com/a.png",
            "javascript:alert(1)",
            "data:image/svg+xml;base64,AAAA",
            "https://x.com/a\".onerror=alert(1)",
            "https://x.com/a b.png",
            "",
        ] {
            assert!(
                !set_avatar(&pool, id, bad).await.unwrap(),
                "{:?} must be refused",
                bad
            );
        }
        assert_eq!(list_player_cards(&pool).await.unwrap()[0].avatar_url, None);
    }

    #[tokio::test]
    async fn an_older_database_gets_the_avatar_column() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("old.db");
        // the players table as it was before avatars
        {
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true);
            let old = SqlitePool::connect_with(options).await.unwrap();
            sqlx::query("CREATE TABLE players (id INTEGER PRIMARY KEY AUTOINCREMENT, riot_id TEXT NOT NULL UNIQUE COLLATE NOCASE, discord_id TEXT UNIQUE, seed_lp INTEGER)")
                .execute(&old).await.unwrap();
            sqlx::query("INSERT INTO players (riot_id) VALUES ('Old#NA1')")
                .execute(&old)
                .await
                .unwrap();
            old.close().await;
        }
        let pool = connect(path.to_str().unwrap()).await.unwrap();
        let cards = list_player_cards(&pool).await.unwrap();
        assert_eq!(cards.len(), 1, "the existing player is kept");
        assert_eq!(cards[0].avatar_url, None);
        // opening it a second time does not try to add the column again
        connect(path.to_str().unwrap()).await.unwrap();
    }
}
