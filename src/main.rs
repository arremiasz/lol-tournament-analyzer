mod boards;
mod bot;
mod db;
mod game;
mod import;
mod rank;
mod register;
mod score;
mod stats;
mod vision;

use db::SaveError;
use db::add_player;
use game::{Game, PlayerPerformance, Role, Team};

use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};

#[tokio::main]
async fn main() -> Result<(), sqlx::Error> {
    dotenvy::dotenv().ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    if args.as_slice() == ["bot-matches"] {
        handle_bot_matches().await;
        return Ok(());
    }

    let pool = db::connect("tracker.db").await?;

    match args.as_slice() {
        ["register", riot_id, discord_id, rank] => {
            handle_register(&pool, riot_id, Some(discord_id), Some(rank)).await;
        }
        ["register", riot_id, discord_id] => {
            handle_register(&pool, riot_id, Some(discord_id), None).await;
        }
        ["register", riot_id] => {
            handle_register(&pool, riot_id, None, None).await;
        }
        ["list"] => {
            let players = db::list_players(&pool).await?;
            for player in players {
                println!(
                    "ID: {}, Riot ID: {}, Seed LP: {}",
                    player.id,
                    player.riot_id,
                    player
                        .seed_lp
                        .map(|lp| lp.to_string())
                        .unwrap_or_else(|| "Unranked".to_string())
                );
            }
        }
        ["save-game", path] => handle_save_game(&pool, path).await,
        ["bot-import", since] => handle_bot_import(&pool, since).await,
        ["stats"] => {
            let stats = db::player_stats(&pool).await?;
            let standings = score::standings(&stats);
            println!("Ranked Players:");
            for (i, s) in standings.ranked.iter().enumerate() {
                println!(
                    "{}. {} - {} wins out of {} games",
                    i + 1,
                    s.riot_id,
                    s.wins,
                    s.games
                );
            }
            println!("\nProvisional Players:");
            for (i, s) in standings.provisional.iter().enumerate() {
                println!("{} - {} wins out of {} games", s.riot_id, s.wins, s.games);
            }
        }
        _ => {
            println!("Usage:");
            println!(
                "  register <riot_id> [discord_id] [rank] - Register a player with optional discord ID and rank"
            );
            println!("  list - List all registered players");
            println!("  save-game <path> - Save a game from a JSON file");
            println!("  bot-import <YYYY-MM-DD> - Import bot matches since a UTC date");
            println!("  stats - Show player statistics");
            println!("  bot-matches - Fetch matches from the inhouse queue bot");
        }
    }

    Ok(())
}

async fn handle_bot_matches() {
    let token = match std::env::var("INHOUSE_TOKEN") {
        Ok(token) if !token.trim().is_empty() => token,
        _ => {
            println!("Missing required environment variable: INHOUSE_TOKEN");
            return;
        }
    };
    let guild_id = match std::env::var("INHOUSE_GUILD_ID") {
        Ok(guild_id) if !guild_id.trim().is_empty() => guild_id,
        _ => {
            println!("Missing required environment variable: INHOUSE_GUILD_ID");
            return;
        }
    };

    let client = bot::BotClient::new(token, guild_id);
    match client.fetch_matches_since(0).await {
        Ok(matches) => {
            for game in matches {
                match game.winning_team() {
                    Ok(team) => println!("{} {} {:?}", game.game_id, game.time, team),
                    Err(error) => println!(
                        "{} {} - Error determining winning team: {}",
                        game.game_id, game.time, error
                    ),
                }
            }
        }
        Err(bot::BotError::Http(error)) => {
            println!("Error requesting bot matches: {}", error);
        }
        Err(bot::BotError::Status(status, body)) => {
            println!("Bot API returned HTTP {}: {}", status, body);
        }
        Err(bot::BotError::Parse(error)) => {
            println!("Error parsing bot matches: {}", error);
        }
    }
}

async fn handle_bot_import(pool: &SqlitePool, since: &str) {
    let since = match bot::parse_since(since) {
        Ok(since) => since,
        Err(error) => {
            println!("{}", error);
            return;
        }
    };

    let token = match std::env::var("INHOUSE_TOKEN") {
        Ok(token) if !token.trim().is_empty() => token,
        _ => {
            println!("Missing required environment variable: INHOUSE_TOKEN");
            return;
        }
    };
    let guild_id = match std::env::var("INHOUSE_GUILD_ID") {
        Ok(guild_id) if !guild_id.trim().is_empty() => guild_id,
        _ => {
            println!("Missing required environment variable: INHOUSE_GUILD_ID");
            return;
        }
    };

    let client = bot::BotClient::new(token, guild_id);
    let mut matches = match client.fetch_matches_since(since).await {
        Ok(matches) => matches,
        Err(error) => {
            println!("Error fetching bot matches: {:?}", error);
            return;
        }
    };
    matches.reverse();
    let season = match season_from_env() {
        Ok(season) => season,
        Err(error) => {
            println!("{}", error);
            return;
        }
    };
    matches.retain(|game| game.in_season(season));

    let players = match db::list_players(pool).await {
        Ok(players) => players,
        Err(error) => {
            println!("Error loading registered players: {}", error);
            return;
        }
    };

    let mut imported = 0;
    let mut already_there = 0;
    let mut skipped = 0;

    for game in matches {
        let plan = match import::plan_import(&game, &players) {
            Ok(plan) => plan,
            Err(error) => {
                println!("SKIPPED {}: {}", game.game_id, error);
                skipped += 1;
                continue;
            }
        };

        match db::import_game(pool, &plan).await {
            Ok(_) => {
                println!("IMPORTED {}", game.game_id);
                imported += 1;
            }
            Err(SaveError::DuplicateGame(_)) => {
                println!("already imported {}", game.game_id);
                already_there += 1;
            }
            Err(error) => {
                println!("SKIPPED {}: {:?}", game.game_id, error);
                skipped += 1;
            }
        }
    }

    println!(
        "Finished: {} imported, {} already there, {} skipped.",
        imported, already_there, skipped
    );
}

async fn handle_register(
    pool: &SqlitePool,
    riot_id: &str,
    discord_id: Option<&str>,
    rank: Option<&str>,
) {
    match register::register_player(pool, riot_id.trim(), discord_id.unwrap_or_default(), rank)
        .await
    {
        Ok(id) => println!("Registered player with ID: {}", id),
        Err(register::RegisterError::InvalidRank(msg)) => {
            println!("Error: Invalid rank - {}", msg);
        }
        Err(register::RegisterError::Database(e)) => {
            println!("Database error: {}", e);
        }
        Err(register::RegisterError::InvalidRiotId(msg)) => {
            println!("Error: Invalid Riot ID - {}", msg);
        }
        Err(register::RegisterError::InvalidDiscordId(msg)) => {
            println!("Error: Invalid Discord ID - {}", msg);
        }
    }
}

async fn handle_save_game(pool: &SqlitePool, path: &str) {
    let path = std::path::Path::new(path);
    let game = match game::load_game(path) {
        Ok(game) => game,
        Err(e) => {
            println!("Error loading game from file: {}", e);
            return;
        }
    };

    match db::save_game(pool, &game).await {
        Ok(id) => println!("Game saved with ID: {}", id),
        Err(SaveError::DuplicateGame(bot_game_id)) => {
            println!("Game {} was already saved.", bot_game_id);
        }
        Err(SaveError::UnknownPlayer(player_name)) => {
            println!("Error: Unknown player - {}", player_name);
        }
        Err(SaveError::Invalid(msg)) => {
            println!("Error: Invalid game data - {}", msg);
        }
        Err(SaveError::Database(e)) => {
            println!("Error: Database error - {}", e);
        }
    }
}

/// INHOUSE_SEASON is optional. When set, only that bot season is imported.
fn season_from_env() -> Result<Option<i64>, String> {
    match std::env::var("INHOUSE_SEASON") {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("INHOUSE_SEASON must be a number, got {:?}", value)),
        _ => Ok(None),
    }
}
