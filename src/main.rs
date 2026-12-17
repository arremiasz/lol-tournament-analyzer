mod autosync;
mod boards;
mod bot;
mod champions;
mod config;
mod db;
mod game;
mod history;
mod import;
mod rank;
mod ranks;
mod register;
mod score;
mod stats;
mod sync;
mod twitch;
mod vision;
mod web;

use db::SaveError;
use db::add_player;
use game::{Game, PlayerPerformance, Role, Team};

use sqlx::sqlite::{SqliteConnectOptions, SqlitePool};

#[tokio::main]
async fn main() -> Result<(), sqlx::Error> {
    dotenvy::dotenv().ok();
    let config = match config::Config::load(|name| std::env::var(name).ok()) {
        Ok(config) => config,
        Err(message) => {
            println!("{}", message);
            return Ok(());
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    if args.as_slice() == ["bot-matches"] {
        handle_bot_matches().await;
        return Ok(());
    }

    if let ["bot-player", discord_id] = args.as_slice() {
        handle_bot_player(&config, discord_id).await;
        return Ok(());
    }

    let pool = db::connect(&config.database_path).await?;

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
        ["bot-import", since] => handle_bot_import(&pool, since, &config).await,
        ["serve"] => handle_serve(pool, config).await,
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
            println!(
                "  bot-player <discord_id> - Show one player's MMR and MVP votes from the bot"
            );
            println!("  serve - Start the web server (needs TRACKER_PASSWORD)");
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
                    Ok(team) => println!(
                        "{} {} {:?} season={:?}",
                        game.game_id, game.time, team, game.season_number
                    ),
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

async fn handle_bot_import(pool: &SqlitePool, since: &str, config: &config::Config) {
    let since = match bot::parse_since(since) {
        Ok(since) => since,
        Err(error) => {
            println!("{}", error);
            return;
        }
    };
    let Some(client) = bot_client(config) else {
        println!("Set INHOUSE_TOKEN and INHOUSE_GUILD_ID first.");
        return;
    };
    let matches = match client.fetch_matches_since(since).await {
        Ok(matches) => matches,
        Err(error) => {
            println!("Error fetching bot matches: {:?}", error);
            return;
        }
    };
    match sync::import_matches(pool, matches, config.season).await {
        Ok(summary) => {
            for line in &summary.lines {
                println!("{}", line);
            }
            println!(
                "Finished: {} imported, {} already there, {} skipped.",
                summary.imported, summary.already_there, summary.skipped
            );
        }
        Err(error) => println!("Database error: {}", error),
    }
}

fn bot_client(config: &config::Config) -> Option<bot::BotClient> {
    Some(bot::BotClient::new(
        config.bot_token.clone()?,
        config.guild_id.clone()?,
    ))
}

async fn handle_serve(pool: SqlitePool, config: config::Config) {
    if let Err(message) = config.check_for_serving() {
        println!("{}", message);
        return;
    }
    if config.anthropic_key.is_none() {
        println!("Note: ANTHROPIC_API_KEY is not set, so screenshots cannot be read.");
    }
    if bot_client(&config).is_none() {
        println!("Note: INHOUSE_TOKEN / INHOUSE_GUILD_ID are not set, so the bot is not used.");
    }
    if config.queue_channel.is_none() {
        println!("Note: INHOUSE_QUEUE_CHANNEL is not set, so MVP votes and live MMR are skipped.");
    }

    let state = std::sync::Arc::new(web::AppState {
        pool,
        password: config.password.clone(),
        vision: config
            .anthropic_key
            .clone()
            .map(|key| vision::VisionClient::new(key, config.vision_model.clone())),
        bot: bot_client(&config),
        queue_channel: config.queue_channel.clone(),
        season: config.season,
        since: config.since,
        boards_cache: tokio::sync::Mutex::new(None),
        apex: config.apex,
        twitch: match (&config.twitch_client_id, &config.twitch_client_secret) {
            (Some(id), Some(secret)) => Some(twitch::TwitchClient::new(
                id.clone(),
                secret.clone(),
                config.twitch_channel.clone(),
            )),
            _ => None,
        },
    });

    let listener = match tokio::net::TcpListener::bind(&config.bind_addr).await {
        Ok(listener) => listener,
        Err(error) => {
            println!("Cannot listen on {}: {}", config.bind_addr, error);
            return;
        }
    };
    println!("Listening on http://{}", config.bind_addr);
    if config.auto_import_minutes > 0 && state.bot.is_some() {
        println!(
            "Checking the bot for new games every {} minute(s).",
            config.auto_import_minutes
        );
        tokio::spawn(autosync::run(
            state.clone(),
            std::time::Duration::from_secs(config.auto_import_minutes * 60),
        ));
    } else {
        println!("Automatic import is off; use the import button on the Games page.");
    }
    if let Err(error) = axum::serve(listener, web::router(state)).await {
        println!("Server error: {}", error);
    }
}

async fn handle_bot_player(config: &config::Config, discord_id: &str) {
    let Some(client) = bot_client(config) else {
        println!("Set INHOUSE_TOKEN and INHOUSE_GUILD_ID first.");
        return;
    };
    match client.get_profile(discord_id).await {
        Ok(profile) => {
            for pool in &profile.pools {
                println!(
                    "queue channel {:?}: MMR {}, MVP votes {}, {}-{}",
                    pool.queue_channel_id, pool.mmr, pool.mvp_votes, pool.wins, pool.losses
                );
            }
            if let Some(channel) = &config.queue_channel {
                println!(
                    "Our queue channel ({}) {}.",
                    channel,
                    if profile.pool_for(channel).is_some() {
                        "was found"
                    } else {
                        "was NOT found"
                    }
                );
            }
        }
        Err(error) => println!("Error: {:?}", error),
    }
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
