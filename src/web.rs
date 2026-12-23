//! The JSON API. The front end (a web page) talks to these routes.
//!
//! Reading is open. Anything that writes needs `Authorization: Bearer <TRACKER_PASSWORD>`.

use crate::boards;
use crate::bot::BotClient;
use crate::champions;
use crate::db::{self, RosterEntry};
use crate::game::Team;
use crate::history;
use crate::ranks::{competition_ranks, same};
use crate::score;
use crate::stats::{GameStats, StatsError, StatsRow, TeamTotals, check_stats};
use crate::sync;
use crate::vision::{self, Review, RosterPlayer, VisionClient};
use axum::extract::{DefaultBodyLimit, Multipart, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const BOARD_CACHE: Duration = Duration::from_secs(60);
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

pub struct AppState {
    pub pool: SqlitePool,
    pub password: String,
    pub vision: Option<VisionClient>,
    pub bot: Option<BotClient>,
    /// The queue channel of our own MMR pool in the bot.
    pub queue_channel: Option<String>,
    pub season: Option<i64>,
    /// Ignore bot games before this time (unix seconds); 0 means no limit.
    pub since: i64,
    pub boards_cache: Mutex<Option<(Instant, Value)>>,
    /// Asks Twitch if the stream is live; None when no developer app is configured.
    pub twitch: Option<crate::twitch::TwitchClient>,
    /// Grandmaster and Challenger cutoffs, for the rank crests.
    pub apex: crate::rank::ApexCutoffs,
}

pub type Shared = Arc<AppState>;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/logo.png", get(logo))
        .route("/api/health", get(health))
        .route("/api/standings", get(standings))
        .route("/api/boards", get(boards_route))
        .route("/api/games", get(games))
        .route("/api/players", get(players))
        .route("/api/history", get(history_route))
        .route("/api/live", get(live_route))
        .route("/api/auth", post(auth_check))
        .route(
            "/api/admin/players",
            get(admin_players).post(admin_add_player),
        )
        .route("/api/admin/players/{id}/rename", post(admin_rename_player))
        .route("/api/admin/players/{id}/mvp-adjust", post(admin_mvp_adjust))
        .route("/api/admin/games/{bot_game_id}/roles", post(admin_game_roles))
        .route("/api/admin/players/{id}/first-game-mmr", post(admin_first_game_mmr))
        .route("/api/games/{bot_game_id}/roster", get(roster))
        .route("/api/import", post(import))
        .route(
            "/api/games/{bot_game_id}/screenshot",
            post(screenshot).get(screenshot_image),
        )
        .route("/api/games/{bot_game_id}/check", post(check))
        .route("/api/games/{bot_game_id}/stats", post(confirm_stats))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .with_state(state)
}

// ---------- errors and auth ----------

pub struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("database error: {}", error),
        )
    }
}

/// Compares without stopping at the first difference.
fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !state.password.is_empty() && same_secret(given, &state.password) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "wrong or missing password",
        ))
    }
}

// ---------- reading ----------

/// The whole front end is one page, built into the program so Docker needs nothing extra.
async fn index() -> Html<&'static str> {
    Html(include_str!("index.html"))
}

/// Lets the page ask "is this key the real one?" so it only shows the editing tools to the owner.
async fn auth_check(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(serde::Deserialize)]
struct NewPlayer {
    riot_id: String,
    discord_id: String,
    #[serde(default)]
    rank: Option<String>,
}

#[derive(serde::Deserialize)]
struct MvpAdjust {
    adjust: i64,
}

/// Most votes the owner can add or remove by hand. A season has ~48 games, so this is generous.
const MAX_MVP_ADJUST: i64 = 20;

/// Adds (or removes) MVP votes by hand, for when the bot missed one. Added to the bot's count.
async fn admin_mvp_adjust(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<MvpAdjust>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    if !(-MAX_MVP_ADJUST..=MAX_MVP_ADJUST).contains(&body.adjust) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("The adjustment must be between -{} and {}.", MAX_MVP_ADJUST, MAX_MVP_ADJUST),
        ));
    }
    if !db::set_mvp_adjust(&state.pool, id, body.adjust).await? {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such player"));
    }
    *state.boards_cache.lock().await = None;
    Ok(Json(json!({ "ok": true })))
}

#[derive(serde::Deserialize)]
struct FirstGameMmr {
    before: i64,
    after: i64,
}

/// Fixes the MMR going into and out of a player's first game, which is their starting MMR.
async fn admin_first_game_mmr(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<FirstGameMmr>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    if !(0..=10_000).contains(&body.before) || !(0..=10_000).contains(&body.after) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "MMR must be a number between 0 and 10000.",
        ));
    }
    match db::set_first_game_mmr(&state.pool, id, body.before, body.after).await? {
        db::FirstGameFix::NoGames => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "that player has no games, so there is no starting MMR to fix",
        )),
        db::FirstGameFix::Fixed { next_before } => {
            *state.boards_cache.lock().await = None;
            // the second game should start where the first one ended; say so if it does not
            let mismatch = matches!(next_before, Some(n) if n != body.after);
            Ok(Json(json!({ "ok": true, "next_game_before": next_before, "mismatch": mismatch })))
        }
    }
}

#[derive(serde::Deserialize)]
struct RoleChoice {
    player_id: i64,
    role: String,
}

#[derive(serde::Deserialize)]
struct GameRoles {
    roles: Vec<RoleChoice>,
}

/// Changes who played which role in a game, for when players swapped and the bot has it wrong.
async fn admin_game_roles(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(bot_game_id): Path<String>,
    Json(body): Json<GameRoles>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let roles: Vec<(i64, String)> = body.roles.into_iter().map(|c| (c.player_id, c.role)).collect();
    match db::set_game_roles(&state.pool, &bot_game_id, &roles).await? {
        Ok(()) => {
            *state.boards_cache.lock().await = None;
            Ok(Json(json!({ "ok": true })))
        }
        Err(db::RolesError::NoSuchGame) => Err(ApiError::new(StatusCode::NOT_FOUND, "no such game")),
        Err(db::RolesError::Invalid(why)) => Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, why)),
    }
}

#[derive(serde::Deserialize)]
struct Rename {
    riot_id: String,
}

/// The owner's list of players, with the Discord IDs the public list hides.
async fn admin_players(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let players = db::list_admin_players(&state.pool).await?;
    Ok(Json(json!(
        players
            .iter()
            .map(|p| json!({ "id": p.id, "riot_id": p.riot_id, "discord_id": p.discord_id, "games": p.games, "mvp_adjust": p.mvp_adjust, "first_before": p.first_before, "first_after": p.first_after }))
            .collect::<Vec<_>>()
    )))
}

fn already_taken(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.is_unique_violation())
}

async fn admin_add_player(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(new): Json<NewPlayer>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    use crate::register::{RegisterError, register_player};
    let rank = new.rank.as_deref().map(str::trim).filter(|r| !r.is_empty());
    match register_player(&state.pool, new.riot_id.trim(), &new.discord_id, rank).await {
        Ok(id) => {
            *state.boards_cache.lock().await = None;
            Ok(Json(json!({ "id": id })))
        }
        Err(RegisterError::Database(e)) if already_taken(&e) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "A player with that Riot ID or Discord ID already exists.",
        )),
        Err(RegisterError::Database(e)) => Err(e.into()),
        Err(
            RegisterError::InvalidRank(m)
            | RegisterError::InvalidRiotId(m)
            | RegisterError::InvalidDiscordId(m),
        ) => Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m)),
    }
}

async fn admin_rename_player(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(rename): Json<Rename>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let name = crate::register::clean_name(&rename.riot_id)
        .map_err(|m| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, m))?;
    match db::rename_player(&state.pool, id, &name).await {
        Ok(true) => {
            *state.boards_cache.lock().await = None;
            Ok(Json(json!({ "ok": true })))
        }
        Ok(false) => Err(ApiError::new(StatusCode::NOT_FOUND, "no such player")),
        Err(e) if already_taken(&e) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "Another player already has that name.",
        )),
        Err(e) => Err(e.into()),
    }
}

/// Everyone's picture and name. Discord IDs never leave the server.
async fn players(State(state): State<Shared>) -> Result<Json<Value>, ApiError> {
    let cards = db::list_player_cards(&state.pool).await?;
    Ok(Json(json!(
        cards
            .iter()
            .map(|c| {
                let crest = c.seed_mmr.map(|m| state.apex.crest_for(m));
                json!({
                    "id": c.id, "riot_id": c.riot_id, "avatar_url": c.avatar_url, "seed_mmr": c.seed_mmr,
                    "crest": crest.as_ref().map(|(key, _)| key), "crest_label": crest.as_ref().map(|(_, label)| label),
                })
            })
            .collect::<Vec<_>>()
    )))
}

fn series_json(list: &[history::Series]) -> Value {
    json!(
        list.iter()
            .map(|s| json!({ "player_id": s.player_id, "values": s.values }))
            .collect::<Vec<_>>()
    )
}

/// How every player's numbers moved game by game, for the big graph.
async fn history_route(State(state): State<Shared>) -> Result<Json<Value>, ApiError> {
    let games = history::load_games(&state.pool).await?;
    let h = history::build(&games);
    Ok(Json(json!({
        "games": h.games.iter().map(|g| json!({
            "bot_game_id": g.bot_game_id, "played_at": g.played_at,
            "winning_team": g.winning_team, "player_ids": g.player_ids,
        })).collect::<Vec<_>>(),
        "players": h.players.iter().map(|(id, name)| json!({ "id": id, "riot_id": name })).collect::<Vec<_>>(),
        "metrics": {
            "score": series_json(&h.score),
            "mmr": series_json(&h.mmr),
            "vs_seed": series_json(&h.vs_seed),
            "performance": series_json(&h.performance),
        },
    })))
}

/// The server's emblem, built into the program like the page itself.
async fn logo() -> Response {
    (
        [
            ("content-type", "image/png"),
            ("cache-control", "public, max-age=86400"),
        ],
        include_bytes!("logo.png").as_slice(),
    )
        .into_response()
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn standing_json(s: &score::Standing, rank: Option<(usize, bool)>) -> Value {
    json!({
        "riot_id": s.riot_id, "games": s.games, "wins": s.wins,
        "losses": s.games - s.wins, "score": s.score,
        "rank": rank.map(|r| r.0), "tied": rank.map(|r| r.1).unwrap_or(false),
    })
}

async fn standings(State(state): State<Shared>) -> Result<Json<Value>, ApiError> {
    let stats = db::player_stats(&state.pool).await?;
    let standings = score::standings(&stats);
    // players with the same score and the same number of games are level and share a rank
    let ranks = competition_ranks(&standings.ranked, |a, b| {
        same(a.score, b.score) && a.games == b.games
    });
    Ok(Json(json!({
        "ranked": standings.ranked.iter().zip(ranks).map(|(s, r)| standing_json(s, Some(r))).collect::<Vec<_>>(),
        "provisional": standings.provisional.iter().map(|s| standing_json(s, None)).collect::<Vec<_>>(),
    })))
}

async fn games(State(state): State<Shared>) -> Result<Json<Value>, ApiError> {
    let games = db::list_games(&state.pool).await?;
    Ok(Json(json!(
        games
            .iter()
            .map(|g| json!({
                "bot_game_id": g.bot_game_id,
                "played_at": g.played_at,
                "winning_team": g.winning_team,
                "duration_seconds": g.duration_seconds,
                "has_stats": g.has_stats,
            "screenshot_version": g.screenshot_saved_at,
            }))
            .collect::<Vec<_>>()
    )))
}

fn roster_json(roster: &[RosterEntry]) -> Value {
    json!(
        roster
            .iter()
            .map(|r| json!({
                "player_id": r.player_id, "riot_id": r.riot_id,
                "team": format!("{:?}", r.team), "role": r.role,
                "champion": r.champion, "kills": r.kills, "deaths": r.deaths,
                "assists": r.assists, "gold": r.gold,
            }))
            .collect::<Vec<_>>()
    )
}

async fn roster(
    State(state): State<Shared>,
    Path(bot_game_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    match db::game_roster(&state.pool, &bot_game_id).await? {
        Some(roster) => Ok(Json(roster_json(&roster))),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "no such game")),
    }
}

fn performance_json(e: &boards::PerformanceEntry, rank: (usize, bool)) -> Value {
    json!({
        "riot_id": e.riot_id, "games": e.games, "kda": e.kda,
        "kill_participation": e.kill_participation,
        "gold_per_minute": e.gold_per_minute, "score": e.score,
        "kda_vs_role": e.kda_vs_role, "kp_vs_role": e.kp_vs_role, "gold_vs_role": e.gold_vs_role,
        "roles": e.roles, "rank": rank.0, "tied": rank.1,
    })
}

fn vs_seed_json(e: &boards::VsSeedEntry, rank: (usize, bool)) -> Value {
    json!({
        "riot_id": e.riot_id, "games": e.games, "seed": e.seed, "current": e.current,
        "gain": e.gain, "expected_gain": e.expected_gain, "vs_seed": e.vs_seed,
        "rank": rank.0, "tied": rank.1,
    })
}

/// Whether the stream is live. `configured: false` tells the page to use the player's own events.
async fn live_route(State(state): State<Shared>) -> Json<Value> {
    match &state.twitch {
        None => Json(json!({"configured": false, "live": false})),
        Some(client) => match client.is_live().await {
            Ok(live) => Json(json!({"configured": true, "live": live, "channel": client.channel})),
            Err(error) => {
                println!("Twitch check failed: {}", error);
                Json(json!({"configured": true, "live": false, "channel": client.channel}))
            }
        },
    }
}

/// How many bot requests run at once when the boards are rebuilt.
const BOT_PARALLEL: usize = 8;
/// A board older than this is rebuilt before answering. Younger than this but past BOARD_CACHE it
/// is served at once while a fresh one is built behind it, so a visitor never waits for the bot.
const BOARD_STALE_OK: Duration = Duration::from_secs(15 * 60);
static REFRESHING: AtomicBool = AtomicBool::new(false);

async fn boards_route(State(state): State<Shared>) -> Result<Json<Value>, ApiError> {
    let mut cache = state.boards_cache.lock().await;
    if let Some((at, value)) = cache.as_ref() {
        let age = at.elapsed();
        if age < BOARD_CACHE {
            return Ok(Json(value.clone()));
        }
        if age < BOARD_STALE_OK {
            let answer = value.clone();
            if !REFRESHING.swap(true, Ordering::SeqCst) {
                let background = state.clone();
                tokio::spawn(async move {
                    if let Ok(fresh) = compute_boards(background.clone()).await {
                        *background.boards_cache.lock().await = Some((Instant::now(), fresh));
                    }
                    REFRESHING.store(false, Ordering::SeqCst);
                });
            }
            return Ok(Json(answer));
        }
    }
    // nothing usable: build it now, holding the lock so visitors who arrive meanwhile share the result
    let value = compute_boards(state.clone()).await?;
    *cache = Some((Instant::now(), value.clone()));
    Ok(Json(value))
}

async fn compute_boards(state: Shared) -> Result<Value, ApiError> {
    let performance = boards::performance(&boards::performance_rows(&state.pool).await?);
    let mut histories = boards::mmr_histories(&state.pool).await?;
    let mut notes: Vec<String> = Vec::new();
    let mut votes: Vec<(String, i64)> = Vec::new();
    // votes the owner added by hand (the bot missed them); they sit on top of the bot's count
    let adjustments = db::mvp_adjustments(&state.pool).await?;
    let adjust_for = |name: &str| adjustments.iter().find(|(n, _)| n == name).map_or(0, |(_, a)| *a);

    // live MMR and MVP votes from the bot's player endpoint
    if let (Some(_), Some(channel)) = (&state.bot, &state.queue_channel) {
        // one request per player, several at a time (one after another this took seconds)
        let limit = Arc::new(tokio::sync::Semaphore::new(BOT_PARALLEL));
        let mut asking = tokio::task::JoinSet::new();
        for player in db::list_players(&state.pool).await? {
            let Some(discord_id) = player.discord_id.clone() else {
                continue;
            };
            let (state, limit) = (state.clone(), limit.clone());
            asking.spawn(async move {
                let _turn = limit.acquire_owned().await;
                let answer = match &state.bot {
                    Some(bot) => bot.get_profile(&discord_id).await,
                    None => Err(crate::bot::BotError::Parse("no bot".to_string())),
                };
                (player, answer)
            });
        }
        let mut answers = Vec::new();
        while let Some(done) = asking.join_next().await {
            if let Ok(pair) = done {
                answers.push(pair);
            }
        }
        // the order the players answered in does not matter; show them the way the list has them
        answers.sort_by_key(|(player, _)| player.id);
        for (player, answer) in answers {
            match answer {
                Ok(profile) => match profile.pool_for(channel) {
                    Some(pool) => {
                        votes.push((player.riot_id.clone(), pool.mvp_votes + adjust_for(&player.riot_id)));
                        if let Some(h) = histories.iter_mut().find(|h| h.riot_id == player.riot_id)
                        {
                            h.current = Some(pool.mmr.round() as i64);
                        }
                    }
                    None => notes.push(format!(
                        "{} has no stats in the queue pool yet.",
                        player.riot_id
                    )),
                },
                Err(error) => notes.push(format!(
                    "Could not read {} from the bot: {:?}",
                    player.riot_id, error
                )),
            }
        }
    } else {
        notes.push("The bot is not configured, so the MVP board is empty and vs seed uses match records only.".to_string());
    }

    // anyone with a hand-made adjustment the bot did not report (no bot, or no stats yet)
    for (name, adjust) in &adjustments {
        if !votes.iter().any(|(n, _)| n == name) {
            votes.push((name.clone(), *adjust));
        }
    }
    let mvp = boards::mvp_board(&votes);
    let seed_board = boards::vs_seed(&histories);
    let perf_ranks = competition_ranks(&performance, |a, b| {
        same(a.score, b.score) && a.games == b.games
    });
    let mvp_ranks = competition_ranks(&mvp, |a, b| a.votes == b.votes);
    let seed_ranks = competition_ranks(&seed_board, |a, b| {
        same(a.vs_seed, b.vs_seed) && a.games == b.games
    });
    let value = json!({
        "performance": performance.iter().zip(perf_ranks).map(|(e, r)| performance_json(e, r)).collect::<Vec<_>>(),
        "mvp": mvp.iter().zip(mvp_ranks)
            .map(|(e, r)| json!({"riot_id": e.riot_id, "votes": e.votes, "rank": r.0, "tied": r.1})).collect::<Vec<_>>(),
        "vs_seed": seed_board.iter().zip(seed_ranks).map(|(e, r)| vs_seed_json(e, r)).collect::<Vec<_>>(),
        "notes": notes,
    });
    Ok(value)
}

// ---------- writing ----------

async fn import(State(state): State<Shared>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let bot = state.bot.as_ref().ok_or_else(|| {
        ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "the bot is not configured")
    })?;
    let matches = bot
        .fetch_matches_since(state.since)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("bot error: {:?}", e)))?;
    let summary = sync::import_matches(&state.pool, matches, state.season).await?;
    *state.boards_cache.lock().await = None;
    Ok(Json(json!({
        "imported": summary.imported, "already_there": summary.already_there,
        "skipped": summary.skipped, "registered": summary.registered, "other_season": summary.other_season, "lines": summary.lines,
    })))
}

fn roster_players(roster: &[RosterEntry]) -> Vec<RosterPlayer> {
    roster
        .iter()
        .map(|r| RosterPlayer {
            player_id: r.player_id,
            riot_id: r.riot_id.clone(),
            team: r.team,
        })
        .collect()
}

/// Runs the same checks as saving would, when the reading is complete enough to check.
/// Returns the problems and warnings to show next to the table. Saving re-checks everything.
pub fn preview_checks(review: &Review, roster: &[RosterEntry]) -> Vec<String> {
    let Some(duration_seconds) = review.duration_seconds else {
        return vec![];
    };
    let mut rows = Vec::new();
    for r in &review.rows {
        let (Some(player_id), Some(kills), Some(deaths), Some(assists), Some(gold)) =
            (r.player_id, r.kills, r.deaths, r.assists, r.gold)
        else {
            return vec![];
        };
        rows.push(StatsRow {
            player_id,
            champion: r.champion.clone(),
            kills,
            deaths,
            assists,
            gold,
        });
    }
    let totals = review
        .totals
        .iter()
        .filter_map(|(team, t)| {
            Some(TeamTotals {
                team: *team,
                kills: t.kills?,
                deaths: t.deaths?,
                assists: t.assists?,
                gold: t.gold?,
            })
        })
        .collect();
    let stats = GameStats {
        duration_seconds,
        rows,
        totals,
    };
    let sides: Vec<(i64, Team)> = roster.iter().map(|r| (r.player_id, r.team)).collect();
    match check_stats(&stats, &sides) {
        Ok(warnings) => warnings,
        Err(error) => vec![format!("Problem: {}", error)],
    }
}

pub fn review_json(review: &Review, roster: &[RosterEntry]) -> Value {
    json!({
        "duration_seconds": review.duration_seconds,
        "rows": review.rows.iter().map(|r| json!({
            "screen_name": r.screen_name, "player_id": r.player_id, "champion": r.champion,
            "kills": r.kills, "deaths": r.deaths, "assists": r.assists, "gold": r.gold,
        })).collect::<Vec<_>>(),
        "totals": review.totals.iter().map(|(team, t)| json!({
            "team": format!("{:?}", team), "kills": t.kills, "deaths": t.deaths,
            "assists": t.assists, "gold": t.gold,
        })).collect::<Vec<_>>(),
        "notes": review.notes,
        "checks": preview_checks(review, roster),
        "roster": roster_json(roster),
    })
}

async fn screenshot(
    State(state): State<Shared>,
    Path(bot_game_id): Path<String>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let roster = db::game_roster(&state.pool, &bot_game_id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such game"))?;
    let mut image = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?
    {
        if field.name() == Some("image") {
            let bytes = field
                .bytes()
                .await
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
            image = Some(bytes);
        }
    }
    let image = image.ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "send the picture in a form field named image",
        )
    })?;
    let media_type = vision::media_type_of(&image).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "the file is not a PNG, JPEG or WebP image",
        )
    })?;

    // keep the picture with the game first, so it stays even if reading it fails
    match db::save_screenshot(&state.pool, &bot_game_id, media_type, &image).await {
        Ok(()) => {}
        Err(StatsError::UnknownGame(_)) => {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such game"));
        }
        Err(StatsError::Database(error)) => return Err(error.into()),
        Err(StatsError::Invalid(message)) => {
            return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message));
        }
    }

    let vision = state.vision.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no ANTHROPIC_API_KEY is configured",
        )
    })?;
    let reading = vision
        .read_screenshot(&image)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e.to_string()))?;
    let review = vision::review(&reading, &roster_players(&roster));
    Ok(Json(review_json(&review, &roster)))
}

/// The saved screenshot. Anyone with the link to the site can view these, like the rest of the reads.
async fn screenshot_image(
    State(state): State<Shared>,
    Path(bot_game_id): Path<String>,
) -> Result<Response, ApiError> {
    match db::get_screenshot(&state.pool, &bot_game_id).await? {
        Some((media_type, bytes)) => Ok((
            [
                ("content-type", media_type),
                ("x-content-type-options", "nosniff".to_string()),
                (
                    "cache-control",
                    "private, max-age=0, must-revalidate".to_string(),
                ),
            ],
            bytes,
        )
            .into_response()),
        None => Err(ApiError::new(StatusCode::NOT_FOUND, "no screenshot saved")),
    }
}

/// Runs the saving checks without saving, so the page can show problems while the person types.
/// Saves every champion with its official spelling, or says which one is wrong.
fn clean_champions(confirmed: &mut vision::Confirmed) -> Result<(), String> {
    for row in confirmed.rows.iter_mut() {
        row.champion = champions::normalize(&row.champion)?;
    }
    Ok(())
}

async fn check(
    State(state): State<Shared>,
    Path(bot_game_id): Path<String>,
    headers: HeaderMap,
    Json(mut confirmed): Json<vision::Confirmed>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    let roster = db::game_roster(&state.pool, &bot_game_id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such game"))?;
    if let Err(message) = clean_champions(&mut confirmed) {
        return Ok(Json(
            json!({ "ok": false, "error": message, "warnings": [] }),
        ));
    }
    let stats = match vision::to_game_stats(confirmed) {
        Ok(stats) => stats,
        Err(message) => {
            return Ok(Json(
                json!({ "ok": false, "error": message, "warnings": [] }),
            ));
        }
    };
    let sides: Vec<(i64, Team)> = roster.iter().map(|r| (r.player_id, r.team)).collect();
    Ok(Json(match check_stats(&stats, &sides) {
        Ok(warnings) => json!({ "ok": true, "error": null, "warnings": warnings }),
        Err(error) => json!({ "ok": false, "error": error, "warnings": [] }),
    }))
}

async fn confirm_stats(
    State(state): State<Shared>,
    Path(bot_game_id): Path<String>,
    headers: HeaderMap,
    Json(mut confirmed): Json<vision::Confirmed>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, &headers)?;
    clean_champions(&mut confirmed)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let stats = vision::to_game_stats(confirmed)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    match db::apply_stats(&state.pool, &bot_game_id, &stats).await {
        Ok(warnings) => {
            *state.boards_cache.lock().await = None;
            Ok(Json(json!({ "saved": true, "warnings": warnings })))
        }
        Err(StatsError::UnknownGame(_)) => {
            Err(ApiError::new(StatusCode::NOT_FOUND, "no such game"))
        }
        Err(StatsError::Invalid(message)) => {
            Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message))
        }
        Err(StatsError::Database(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{Role, Team};
    use crate::import::{ImportedGame, ImportedRow};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    const PASSWORD: &str = "hunter2";

    async fn setup() -> (TempDir, Shared, Vec<i64>) {
        let dir = TempDir::new().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap())
            .await
            .unwrap();
        let mut ids = Vec::new();
        for i in 0..10 {
            ids.push(
                db::add_player(&pool, &format!("Player{}#NA1", i), None, None)
                    .await
                    .unwrap(),
            );
        }
        let roles = [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support];
        let rows = ids
            .iter()
            .enumerate()
            .map(|(i, id)| ImportedRow {
                player_id: *id,
                team: if i < 5 { Team::Blue } else { Team::Red },
                role: roles[i % 5],
                mmr_before: 834,
                mmr_after: 900,
            })
            .collect();
        db::import_game(
            &pool,
            &ImportedGame {
                bot_game_id: "g1".to_string(),
                played_at: 1_797_133_446,
                winning_team: Team::Red,
                rows,
            },
        )
        .await
        .unwrap();
        let state = Arc::new(AppState {
            pool,
            password: PASSWORD.to_string(),
            vision: None,
            bot: None,
            queue_channel: None,
            season: Some(1),
            since: 0,
            boards_cache: Mutex::new(None),
            twitch: None,
            apex: crate::rank::ApexCutoffs::default(),
        });
        (dir, state, ids)
    }

    async fn call(state: &Shared, request: Request<Body>) -> (StatusCode, Value) {
        let response = router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn get_req(path: &str) -> Request<Body> {
        Request::get(path).body(Body::empty()).unwrap()
    }

    fn authed_get(path: &str) -> Request<Body> {
        Request::get(path)
            .header("authorization", format!("Bearer {}", PASSWORD))
            .body(Body::empty())
            .unwrap()
    }

    fn post_json(path: &str, password: Option<&str>, body: Value) -> Request<Body> {
        let mut builder = Request::post(path).header("content-type", "application/json");
        if let Some(pw) = password {
            builder = builder.header("authorization", format!("Bearer {}", pw));
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    fn confirmed_body(ids: &[i64]) -> Value {
        // blue: 15 kills / 15 deaths / 35 assists, red the same
        let rows: Vec<Value> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let kills = [3, 2, 4, 1, 5][i % 5];
                let assists = [5, 6, 7, 8, 9][i % 5];
                let champion = [
                    "Ahri", "Zed", "Lux", "Jax", "Vi", "Nami", "Sett", "Ashe", "Zac", "Thresh",
                ][i % 10];
                json!({
                    "player_id": id, "champion": champion,
                    "kills": kills, "deaths": 3,
                    "assists": assists, "gold": 10_000 + i * 100,
                })
            })
            .collect();
        json!({ "duration": "30:43", "rows": rows })
    }

    #[tokio::test]
    async fn health_is_open() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, get_req("/api/health")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
    }

    #[tokio::test]
    async fn lists_games_and_roster_without_a_password() {
        let (_d, state, _) = setup().await;
        let (status, games) = call(&state, get_req("/api/games")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(games[0]["bot_game_id"], "g1");
        assert_eq!(games[0]["has_stats"], false);

        let (status, roster) = call(&state, get_req("/api/games/g1/roster")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(roster.as_array().unwrap().len(), 10);
        assert_eq!(roster[0]["team"], "Blue");
    }

    #[tokio::test]
    async fn roster_of_an_unknown_game_is_404() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, get_req("/api/games/nope/roster")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].is_string());
    }

    #[tokio::test]
    async fn writing_needs_the_password() {
        let (_d, state, ids) = setup().await;
        let body = confirmed_body(&ids);

        let (status, _) = call(&state, post_json("/api/games/g1/stats", None, body.clone())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            &state,
            post_json("/api/games/g1/stats", Some("wrong"), body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(&state, post_json("/api/import", None, json!({}))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let games = db::list_games(&state.pool).await.unwrap();
        assert!(
            !games[0].has_stats,
            "nothing was saved without the password"
        );
    }

    #[tokio::test]
    async fn an_empty_server_password_never_lets_anyone_in() {
        let (_d, state, ids) = setup().await;
        let open = Arc::new(AppState {
            pool: state.pool.clone(),
            password: String::new(),
            vision: None,
            bot: None,
            queue_channel: None,
            season: None,
            since: 0,
            boards_cache: Mutex::new(None),
            twitch: None,
            apex: crate::rank::ApexCutoffs::default(),
        });
        let (status, _) = call(
            &open,
            post_json("/api/games/g1/stats", Some(""), confirmed_body(&ids)),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            &open,
            post_json("/api/games/g1/stats", None, confirmed_body(&ids)),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn confirming_saves_the_stats_and_the_boards_use_them() {
        let (_d, state, ids) = setup().await;

        let (status, body) = call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), confirmed_body(&ids)),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{}", body);
        assert_eq!(body["saved"], true);
        let games = db::list_games(&state.pool).await.unwrap();
        assert!(games[0].has_stats);

        let (status, boards) = call(&state, get_req("/api/boards")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(boards["performance"].as_array().unwrap().len(), 10);
        assert_eq!(boards["vs_seed"].as_array().unwrap().len(), 10);
        assert!(boards["mvp"].as_array().unwrap().is_empty());
        assert!(
            boards["notes"][0]
                .as_str()
                .unwrap()
                .contains("bot is not configured")
        );
    }

    #[tokio::test]
    async fn bad_stats_are_refused_with_the_reason_and_save_nothing() {
        let (_d, state, ids) = setup().await;
        let mut body = confirmed_body(&ids);
        body["rows"][0]["assists"] = json!(100); // more than the whole team got

        let (status, reply) = call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), body),
        )
        .await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply["error"].as_str().unwrap().contains("kills"));
        assert!(!db::list_games(&state.pool).await.unwrap()[0].has_stats);
    }

    #[tokio::test]
    async fn stats_for_an_unknown_game_are_404() {
        let (_d, state, ids) = setup().await;
        let (status, _) = call(
            &state,
            post_json(
                "/api/games/nope/stats",
                Some(PASSWORD),
                confirmed_body(&ids),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_bad_duration_is_422() {
        let (_d, state, ids) = setup().await;
        let mut body = confirmed_body(&ids);
        body["duration"] = json!("soon");
        let (status, _) = call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), body),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn importing_without_a_bot_is_503() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(&state, post_json("/api/import", Some(PASSWORD), json!({}))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn standings_are_listed() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, get_req("/api/standings")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["provisional"].as_array().unwrap().len(), 10);
        assert!(body["ranked"].as_array().unwrap().is_empty());
        let first = &body["provisional"][0];
        assert_eq!(first["games"], 1);
        assert_eq!(
            first["wins"].as_i64().unwrap() + first["losses"].as_i64().unwrap(),
            1
        );
    }

    /// A fake bot whose player endpoint takes `delay` to answer, with the profile's mvp_votes taken
    /// from `votes` (so a test can tell an old answer from a new one).
    async fn slow_bot(delay: Duration, votes: Arc<std::sync::atomic::AtomicI64>) -> String {
        use axum::{extract::State as St, routing::get};
        async fn profile(St((delay, votes)): St<(Duration, Arc<std::sync::atomic::AtomicI64>)>) -> axum::Json<Value> {
            tokio::time::sleep(delay).await;
            axum::Json(json!({
                "discord_id": "1", "name": "x",
                "pools": [{"game": "lol", "queue_channel_id": "chan", "is_unique": true, "wins": 1, "losses": 1,
                           "total_games": 2, "mvp_votes": votes.load(Ordering::SeqCst), "mmr": 1500.0, "rank": 1}],
                "games": []
            }))
        }
        let app = axum::Router::new()
            .route("/guilds/{guild}/players/{id}", get(profile))
            .with_state((delay, votes));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{}", addr)
    }

    async fn state_with_bot(base: String, players: usize) -> (TempDir, Shared) {
        let dir = TempDir::new().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap()).await.unwrap();
        for i in 0..players {
            db::add_player(&pool, &format!("P{}#NA1", i), None, Some(&format!("{}", 1000 + i)))
                .await
                .unwrap();
        }
        let state = Arc::new(AppState {
            pool,
            password: PASSWORD.to_string(),
            vision: None,
            bot: Some(crate::bot::BotClient::with_base_url("t".into(), "guild".into(), base)),
            queue_channel: Some("chan".to_string()),
            season: None,
            since: 0,
            boards_cache: Mutex::new(None),
            twitch: None,
            apex: crate::rank::ApexCutoffs::default(),
        });
        (dir, state)
    }

    #[tokio::test]
    async fn the_boards_do_not_ask_the_bot_one_player_at_a_time() {
        let votes = Arc::new(std::sync::atomic::AtomicI64::new(1));
        let base = slow_bot(Duration::from_millis(200), votes).await;
        let (_d, state) = state_with_bot(base, 24).await;
        let started = Instant::now();
        let (status, body) = call(&state, get_req("/api/boards")).await;
        let took = started.elapsed();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["mvp"].as_array().unwrap().len(), 24);
        // one after another this is 24 x 200 ms = 4.8 s; eight at a time it is about 0.6 s
        assert!(took < Duration::from_millis(2000), "took {:?}", took);
    }

    #[tokio::test]
    async fn an_old_board_is_served_at_once_and_refreshed_behind_the_visitor() {
        let votes = Arc::new(std::sync::atomic::AtomicI64::new(1));
        let base = slow_bot(Duration::from_millis(300), votes.clone()).await;
        let (_d, state) = state_with_bot(base, 4).await;
        call(&state, get_req("/api/boards")).await;
        // pretend the cached board is two minutes old, and the bot now has more votes
        {
            let mut cache = state.boards_cache.lock().await;
            let (_, value) = cache.take().unwrap();
            *cache = Some((Instant::now() - Duration::from_secs(120), value));
        }
        votes.store(5, Ordering::SeqCst);
        let started = Instant::now();
        let (_, old) = call(&state, get_req("/api/boards")).await;
        assert!(started.elapsed() < Duration::from_millis(250), "waited for the bot");
        assert_eq!(old["mvp"][0]["votes"], 1);
        // a moment later the new numbers are there
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let (_, fresh) = call(&state, get_req("/api/boards")).await;
        assert_eq!(fresh["mvp"][0]["votes"], 5);
    }

    #[tokio::test]
    async fn the_owner_can_fix_a_players_starting_mmr() {
        let (_d, state, ids) = setup().await;
        let url = format!("/api/admin/players/{}/first-game-mmr", ids[0]);
        let body = json!({"before": 2150, "after": 2183});
        assert_eq!(call(&state, post_json(&url, None, body.clone())).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            call(&state, post_json(&url, Some(PASSWORD), json!({"before": -1, "after": 5}))).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            call(&state, post_json("/api/admin/players/99999/first-game-mmr", Some(PASSWORD), body.clone())).await.0,
            StatusCode::NOT_FOUND
        );
        let (status, answer) = call(&state, post_json(&url, Some(PASSWORD), body)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["mismatch"], false); // only one game, so nothing to disagree with
        // the owner's list and the player's crest source both show the new start
        let (_, list) = call(&state, authed_get("/api/admin/players")).await;
        let me = list.as_array().unwrap().iter().find(|p| p["id"] == ids[0]).unwrap();
        assert_eq!((me["first_before"].as_i64(), me["first_after"].as_i64()), (Some(2150), Some(2183)));
        let (_, players) = call(&state, get_req("/api/players")).await;
        let card = players.as_array().unwrap().iter().find(|p| p["id"] == ids[0]).unwrap();
        assert_eq!(card["seed_mmr"], 2150);
        assert_eq!(card["crest"], "emerald");
    }

    #[tokio::test]
    async fn fixing_the_first_game_warns_when_the_second_game_does_not_line_up() {
        let (_d, state, ids) = setup().await;
        // a second game that starts where the first game used to end (900)
        let roles = [Role::Top, Role::Jungle, Role::Mid, Role::Bot, Role::Support];
        let rows = ids
            .iter()
            .enumerate()
            .map(|(i, id)| ImportedRow {
                player_id: *id,
                team: if i < 5 { Team::Blue } else { Team::Red },
                role: roles[i % 5],
                mmr_before: 900,
                mmr_after: 950,
            })
            .collect();
        db::import_game(
            &state.pool,
            &ImportedGame { bot_game_id: "g2".to_string(), played_at: 1_797_200_000, winning_team: Team::Blue, rows },
        )
        .await
        .unwrap();
        let url = format!("/api/admin/players/{}/first-game-mmr", ids[0]);
        let (_, off) = call(&state, post_json(&url, Some(PASSWORD), json!({"before": 800, "after": 860}))).await;
        assert_eq!(off["mismatch"], true);
        assert_eq!(off["next_game_before"], 900);
        let (_, ok) = call(&state, post_json(&url, Some(PASSWORD), json!({"before": 800, "after": 900}))).await;
        assert_eq!(ok["mismatch"], false);
    }

    #[tokio::test]
    async fn the_owner_can_swap_roles_in_a_game() {
        let (_d, state, ids) = setup().await;
        let (_, roster) = call(&state, get_req("/api/games/g1/roster")).await;
        let roster = roster.as_array().unwrap().clone();
        let role_of = |id: i64| roster.iter().find(|r| r["player_id"] == id).unwrap()["role"].as_str().unwrap().to_string();
        let (a, b) = (ids[0], ids[1]); // both on blue (the first five)
        let all = |swap: bool| -> Value {
            let list: Vec<Value> = ids
                .iter()
                .map(|id| {
                    let role = if swap && *id == a { role_of(b) } else if swap && *id == b { role_of(a) } else { role_of(*id) };
                    json!({"player_id": id, "role": role})
                })
                .collect();
            json!({ "roles": list })
        };
        let url = "/api/admin/games/g1/roles";
        assert_eq!(call(&state, post_json(url, None, all(true))).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&state, post_json("/api/admin/games/nope/roles", Some(PASSWORD), all(true))).await.0, StatusCode::NOT_FOUND);
        // a swap goes through, and the numbers on each row stay with the player
        let (before_a, before_b) = (role_of(a), role_of(b));
        let (status, _) = call(&state, post_json(url, Some(PASSWORD), all(true))).await;
        assert_eq!(status, StatusCode::OK);
        let (_, after) = call(&state, get_req("/api/games/g1/roster")).await;
        let after = after.as_array().unwrap();
        let now = |id: i64| after.iter().find(|r| r["player_id"] == id).unwrap()["role"].as_str().unwrap().to_string();
        assert_eq!((now(a), now(b)), (before_b, before_a));
        assert_eq!(after.len(), 10);
        // two players given the same role on one team is refused, and nothing changes
        let mut bad = all(false);
        bad["roles"][0]["role"] = bad["roles"][1]["role"].clone();
        assert_eq!(call(&state, post_json(url, Some(PASSWORD), bad)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, same) = call(&state, get_req("/api/games/g1/roster")).await;
        assert_eq!(same.as_array().unwrap().iter().find(|r| r["player_id"] == a).unwrap()["role"], now(a));
        // an unknown role, and a missing player, are refused
        let mut odd = all(false);
        odd["roles"][0]["role"] = json!("Carry");
        assert_eq!(call(&state, post_json(url, Some(PASSWORD), odd)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        let mut short = all(false);
        short["roles"].as_array_mut().unwrap().pop();
        assert_eq!(call(&state, post_json(url, Some(PASSWORD), short)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn the_owner_can_add_an_mvp_vote_by_hand() {
        let (_d, state, ids) = setup().await;
        let url = format!("/api/admin/players/{}/mvp-adjust", ids[0]);
        // needs the password
        assert_eq!(
            call(&state, post_json(&url, None, json!({"adjust": 1}))).await.0,
            StatusCode::UNAUTHORIZED
        );
        // out of range and unknown players are refused
        assert_eq!(
            call(&state, post_json(&url, Some(PASSWORD), json!({"adjust": 21}))).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            call(&state, post_json("/api/admin/players/99999/mvp-adjust", Some(PASSWORD), json!({"adjust": 1}))).await.0,
            StatusCode::NOT_FOUND
        );
        // it shows on the MVP board and on the owner's list
        assert_eq!(
            call(&state, post_json(&url, Some(PASSWORD), json!({"adjust": 2}))).await.0,
            StatusCode::OK
        );
        let (_, board) = call(&state, get_req("/api/boards")).await;
        let mvp = board["mvp"].as_array().unwrap();
        assert_eq!(mvp.len(), 1);
        assert_eq!(mvp[0]["riot_id"], "Player0#NA1");
        assert_eq!(mvp[0]["votes"], 2);
        let (_, list) = call(&state, authed_get("/api/admin/players")).await;
        assert_eq!(list.as_array().unwrap().iter().find(|p| p["id"] == ids[0]).unwrap()["mvp_adjust"], 2);
        // setting it back to 0 removes it
        call(&state, post_json(&url, Some(PASSWORD), json!({"adjust": 0}))).await;
        let (_, board) = call(&state, get_req("/api/boards")).await;
        assert!(board["mvp"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn boards_carry_ranks_and_the_role_breakdown() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, get_req("/api/boards")).await;
        assert_eq!(status, StatusCode::OK);
        for row in body["vs_seed"].as_array().unwrap() {
            assert!(row["rank"].as_u64().unwrap() >= 1);
            assert!(row["tied"].is_boolean());
        }
        for row in body["performance"].as_array().unwrap() {
            assert!(row["rank"].is_u64());
            assert!(
                row["kda_vs_role"].is_f64()
                    && row["kp_vs_role"].is_f64()
                    && row["gold_vs_role"].is_f64()
            );
            assert!(row["roles"].is_string());
        }
    }

    const PNG_HEAD: &[u8] = &[0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 1, 2, 3];

    fn multipart_request(path: &str, password: Option<&str>, file: &[u8]) -> Request<Body> {
        let mut body = Vec::new();
        body.extend_from_slice(
            b"--X\r\nContent-Disposition: form-data; name=\"image\"; filename=\"s.png\"\r\nContent-Type: image/png\r\n\r\n",
        );
        body.extend_from_slice(file);
        body.extend_from_slice(b"\r\n--X--\r\n");
        let mut builder =
            Request::post(path).header("content-type", "multipart/form-data; boundary=X");
        if let Some(pw) = password {
            builder = builder.header("authorization", format!("Bearer {}", pw));
        }
        builder.body(Body::from(body)).unwrap()
    }

    #[tokio::test]
    async fn without_a_vision_key_the_picture_is_kept_but_reading_it_is_503() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(
            &state,
            multipart_request("/api/games/g1/screenshot", Some(PASSWORD), PNG_HEAD),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            db::get_screenshot(&state.pool, "g1")
                .await
                .unwrap()
                .is_some(),
            "kept for hand entry"
        );
    }

    #[tokio::test]
    async fn a_screenshot_for_an_unknown_game_is_404() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(
            &state,
            multipart_request("/api/games/nope/screenshot", Some(PASSWORD), PNG_HEAD),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn uploading_needs_the_password_and_saves_nothing_without_it() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(
            &state,
            multipart_request("/api/games/g1/screenshot", None, PNG_HEAD),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            db::get_screenshot(&state.pool, "g1")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn something_that_is_not_an_image_is_refused_and_not_stored() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(
            &state,
            multipart_request(
                "/api/games/g1/screenshot",
                Some(PASSWORD),
                b"<html><script>alert(1)</script>",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(
            db::get_screenshot(&state.pool, "g1")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_saved_picture_is_served_back_with_its_type() {
        let (_d, state, _) = setup().await;
        let (status, _) = call(&state, authed_get("/api/games/g1/screenshot")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        call(
            &state,
            multipart_request("/api/games/g1/screenshot", Some(PASSWORD), PNG_HEAD),
        )
        .await;

        let response = router(state.clone())
            .oneshot(authed_get("/api/games/g1/screenshot"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], PNG_HEAD);

        let (_, games) = call(&state, get_req("/api/games")).await;
        assert!(games[0]["screenshot_version"].is_number());
    }

    // --- the review shown to the person ---

    fn review_for(ids: &[i64]) -> (Review, Vec<RosterEntry>) {
        let roster: Vec<RosterEntry> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| RosterEntry {
                player_id: *id,
                riot_id: format!("Player{}#NA1", i),
                team: if i < 5 { Team::Blue } else { Team::Red },
                role: "Top".to_string(),
                champion: None,
                kills: None,
                deaths: None,
                assists: None,
                gold: None,
            })
            .collect();
        let rows = ids
            .iter()
            .enumerate()
            .map(|(i, id)| vision::ReviewRow {
                screen_name: format!("Player{}", i),
                player_id: Some(*id),
                champion: "Ahri".to_string(),
                kills: Some([3, 2, 4, 1, 5][i % 5]),
                deaths: Some(3),
                assists: Some([5, 6, 7, 8, 9][i % 5]),
                gold: Some(10_000),
            })
            .collect();
        (
            Review {
                duration_seconds: Some(1843),
                rows,
                totals: vec![],
                notes: vec![],
            },
            roster,
        )
    }

    #[test]
    fn a_consistent_reading_has_no_checks_to_show() {
        let (review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!(preview_checks(&review, &roster).is_empty());
    }

    #[test]
    fn an_impossible_reading_shows_the_problem() {
        let (mut review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        review.rows[0].assists = Some(100);
        let checks = preview_checks(&review, &roster);
        assert_eq!(checks.len(), 1);
        assert!(
            checks[0].starts_with("Problem:") && checks[0].contains("kills"),
            "{:?}",
            checks
        );
    }

    #[test]
    fn a_misread_kill_count_without_totals_is_a_warning_not_an_error() {
        // 40 kills for one player cannot be told from a real number without the header totals,
        // but the other team's deaths no longer add up, so it is flagged.
        let (mut review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        review.rows[0].kills = Some(40);
        let checks = preview_checks(&review, &roster);
        assert_eq!(checks.len(), 1);
        assert!(!checks[0].starts_with("Problem:"), "{:?}", checks);
    }

    #[test]
    fn wrong_header_totals_show_the_problem() {
        let (mut review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        review.totals = vec![(
            Team::Blue,
            vision::ScreenTotals {
                kills: Some(99),
                deaths: Some(15),
                assists: Some(35),
                gold: Some(50_000),
            },
        )];
        let checks = preview_checks(&review, &roster);
        assert!(checks.iter().any(|c| c.contains("Problem")), "{:?}", checks);
    }

    #[test]
    fn an_incomplete_reading_is_not_checked_yet() {
        let (mut review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        review.rows[3].gold = None;
        assert!(preview_checks(&review, &roster).is_empty());
        review.rows[3].gold = Some(1);
        review.rows[2].player_id = None;
        assert!(preview_checks(&review, &roster).is_empty());
    }

    #[test]
    fn the_review_json_carries_rows_roster_and_notes() {
        let (mut review, roster) = review_for(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        review.notes.push("check Player4".to_string());
        let json = review_json(&review, &roster);
        assert_eq!(json["rows"].as_array().unwrap().len(), 10);
        assert_eq!(json["roster"].as_array().unwrap().len(), 10);
        assert_eq!(json["notes"][0], "check Player4");
        assert_eq!(json["duration_seconds"], 1843);
        assert_eq!(json["rows"][0]["player_id"], 1);
    }

    #[test]
    fn the_password_check_is_exact() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("abc", "abcd"));
        assert!(!same_secret("", "x"));
    }

    // --- the page and the live check ---

    #[tokio::test]
    async fn the_front_page_is_served_without_a_password() {
        let (_d, state, _) = setup().await;
        let response = router(state).oneshot(get_req("/")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(html.contains("<title>"));
    }

    #[tokio::test]
    async fn check_reports_ok_without_saving() {
        let (_d, state, ids) = setup().await;
        let (status, body) = call(
            &state,
            post_json("/api/games/g1/check", Some(PASSWORD), confirmed_body(&ids)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert!(
            !db::list_games(&state.pool).await.unwrap()[0].has_stats,
            "checking must not save"
        );
    }

    #[tokio::test]
    async fn check_reports_the_problem_as_data() {
        let (_d, state, ids) = setup().await;
        let mut body = confirmed_body(&ids);
        body["rows"][0]["assists"] = json!(100);
        let (status, reply) = call(
            &state,
            post_json("/api/games/g1/check", Some(PASSWORD), body),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("kills"));
    }

    #[tokio::test]
    async fn check_needs_the_password_and_a_real_game() {
        let (_d, state, ids) = setup().await;
        let (status, _) = call(
            &state,
            post_json("/api/games/g1/check", None, confirmed_body(&ids)),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            &state,
            post_json(
                "/api/games/nope/check",
                Some(PASSWORD),
                confirmed_body(&ids),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_roster_route_returns_saved_stats_for_editing() {
        let (_d, state, ids) = setup().await;
        let (_, before) = call(&state, get_req("/api/games/g1/roster")).await;
        assert!(before[0]["kills"].is_null() && before[0]["champion"].is_null());

        call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), confirmed_body(&ids)),
        )
        .await;

        let (_, after) = call(&state, get_req("/api/games/g1/roster")).await;
        let saved: Vec<&Value> = after
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["player_id"] == ids[0])
            .collect();
        assert_eq!(saved[0]["champion"], "Ahri");
        assert_eq!(saved[0]["kills"], 3);
        assert_eq!(saved[0]["gold"], 10_000);
    }

    // --- the new public pages and the key check ---

    #[tokio::test]
    async fn viewers_can_open_screenshots_but_not_upload_them() {
        let (_d, state, _) = setup().await;
        call(
            &state,
            multipart_request("/api/games/g1/screenshot", Some(PASSWORD), PNG_HEAD),
        )
        .await;
        let response = router(state.clone())
            .oneshot(get_req("/api/games/g1/screenshot"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            call(
                &state,
                multipart_request("/api/games/g1/screenshot", None, PNG_HEAD)
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn the_emblem_is_served_as_a_png() {
        let (_d, state, _) = setup().await;
        let response = router(state.clone())
            .oneshot(get_req("/logo.png"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "image/png");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
    }

    #[tokio::test]
    async fn players_carry_the_mmr_they_started_at() {
        let (_d, state, _) = setup().await;
        let (_, body) = call(&state, get_req("/api/players")).await;
        // the test games give some players an MMR before their first game
        assert!(
            body.as_array()
                .unwrap()
                .iter()
                .all(|p| p.get("seed_mmr").is_some())
        );
    }

    #[tokio::test]
    async fn the_key_check_accepts_only_the_real_key() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, post_json("/api/auth", Some(PASSWORD), json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(
            call(
                &state,
                post_json("/api/auth", Some("wrong-password"), json!({}))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&state, post_json("/api/auth", None, json!({})))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn players_are_listed_with_pictures_and_without_discord_ids() {
        let (_d, state, ids) = setup().await;
        db::set_avatar(&state.pool, ids[0], "https://cdn.example/a.png")
            .await
            .unwrap();
        let (status, body) = call(&state, get_req("/api/players")).await;
        assert_eq!(status, StatusCode::OK);
        let list = body.as_array().unwrap();
        assert_eq!(list.len(), ids.len());
        let first = list.iter().find(|p| p["id"] == ids[0]).unwrap();
        assert_eq!(first["avatar_url"], "https://cdn.example/a.png");
        assert!(list.iter().all(|p| p.get("discord_id").is_none()));
        assert!(!body.to_string().to_lowercase().contains("discord"));
    }

    #[tokio::test]
    async fn history_has_one_more_point_than_games_for_every_series() {
        let (_d, state, _) = setup().await;
        let (status, body) = call(&state, get_req("/api/history")).await;
        assert_eq!(status, StatusCode::OK);
        let games = body["games"].as_array().unwrap().len();
        assert!(games >= 1);
        assert_eq!(body["players"].as_array().unwrap().len(), 10);
        for metric in ["score", "performance"] {
            let list = body["metrics"][metric].as_array().unwrap();
            assert_eq!(list.len(), 10, "{}", metric);
            assert!(
                list.iter()
                    .all(|s| s["values"].as_array().unwrap().len() == games + 1)
            );
        }
        assert!(body["metrics"]["mmr"].is_array() && body["metrics"]["vs_seed"].is_array());
    }

    #[tokio::test]
    async fn history_is_empty_but_valid_with_no_games() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(dir.path().join("t.db").to_str().unwrap())
            .await
            .unwrap();
        let state = Arc::new(AppState {
            pool,
            password: PASSWORD.into(),
            vision: None,
            bot: None,
            queue_channel: None,
            season: None,
            since: 0,
            boards_cache: Mutex::new(None),
            twitch: None,
            apex: crate::rank::ApexCutoffs::default(),
        });
        let (status, body) = call(&state, get_req("/api/history")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["games"].as_array().unwrap().is_empty());
        assert!(body["metrics"]["score"].as_array().unwrap().is_empty());
    }

    // --- champion spelling ---

    #[tokio::test]
    async fn champions_are_saved_with_the_official_spelling() {
        let (_d, state, ids) = setup().await;
        let mut body = confirmed_body(&ids);
        body["rows"][0]["champion"] = json!("  kai sa ");
        let (status, _) = call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), body),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, roster) = call(&state, get_req("/api/games/g1/roster")).await;
        let saved = roster
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["player_id"] == ids[0])
            .unwrap();
        assert_eq!(saved["champion"], "Kai'Sa");
    }

    #[tokio::test]
    async fn a_misspelled_champion_is_refused_and_nothing_is_saved() {
        let (_d, state, ids) = setup().await;
        let mut body = confirmed_body(&ids);
        body["rows"][3]["champion"] = json!("Ahrii");
        let (status, reply) = call(
            &state,
            post_json("/api/games/g1/stats", Some(PASSWORD), body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            reply["error"]
                .as_str()
                .unwrap()
                .contains("Did you mean Ahri")
        );
        assert!(!db::list_games(&state.pool).await.unwrap()[0].has_stats);

        // the live check shows the same problem as data
        let (status, reply) = call(
            &state,
            post_json("/api/games/g1/check", Some(PASSWORD), body),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("Ahri"));
    }

    // --- the owner's players page ---

    #[tokio::test]
    async fn the_player_list_is_for_the_owner_only() {
        let (_d, state, ids) = setup().await;
        assert_eq!(
            call(&state, get_req("/api/admin/players")).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, body) = call(&state, authed_get("/api/admin/players")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_array().unwrap().len(), ids.len());
        assert!(body[0].get("discord_id").is_some() && body[0]["games"].is_number());
    }

    #[tokio::test]
    async fn the_owner_can_add_a_player_and_duplicates_are_refused() {
        let (_d, state, _) = setup().await;
        let new = json!({ "riot_id": "Newbie#EUW", "discord_id": "123456789012345678", "rank": "gold 2" });
        assert_eq!(
            call(&state, post_json("/api/admin/players", None, new.clone()))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = call(
            &state,
            post_json("/api/admin/players", Some(PASSWORD), new.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, reply) =
            call(&state, post_json("/api/admin/players", Some(PASSWORD), new)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{}", reply);
        let bad = json!({ "riot_id": "NoTag", "discord_id": "123456789012345679" });
        assert_eq!(
            call(&state, post_json("/api/admin/players", Some(PASSWORD), bad))
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let bad_id = json!({ "riot_id": "A#B", "discord_id": "12" });
        assert_eq!(
            call(
                &state,
                post_json("/api/admin/players", Some(PASSWORD), bad_id)
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let bad_rank =
            json!({ "riot_id": "A#B", "discord_id": "123456789012345670", "rank": "banana 9" });
        assert_eq!(
            call(
                &state,
                post_json("/api/admin/players", Some(PASSWORD), bad_rank)
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[tokio::test]
    async fn renaming_changes_the_name_everywhere_and_refuses_clashes() {
        let (_d, state, ids) = setup().await;
        let url = format!("/api/admin/players/{}/rename", ids[0]);
        assert_eq!(
            call(
                &state,
                post_json(&url, None, json!({ "riot_id": "Renamed" }))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, _) = call(
            &state,
            post_json(&url, Some(PASSWORD), json!({ "riot_id": "  Renamed  " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, players) = call(&state, get_req("/api/players")).await;
        assert!(
            players
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["riot_id"] == "Renamed")
        );
        // a clash with another player (names ignore case) and an empty name are refused
        let clash = json!({ "riot_id": "renamed" });
        let other = format!("/api/admin/players/{}/rename", ids[1]);
        assert_eq!(
            call(&state, post_json(&other, Some(PASSWORD), clash))
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            call(
                &state,
                post_json(&other, Some(PASSWORD), json!({ "riot_id": " " }))
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            call(
                &state,
                post_json(
                    "/api/admin/players/99999/rename",
                    Some(PASSWORD),
                    json!({ "riot_id": "X" })
                )
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
}
