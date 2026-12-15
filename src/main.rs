mod db;
mod game;
mod rank;
mod register;
mod score;

use db::SaveError;
use db::add_player;
use game::{Game, PlayerPerformance, Role, Team};

use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};

#[tokio::main]
async fn main() -> Result<(), sqlx::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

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
            println!("  stats - Show player statistics");
        }
    }

    Ok(())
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
