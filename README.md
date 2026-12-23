# A.S.S. In-House Tracker

A private tracker and leaderboard for the in-house League of Legends custom games on the
**Albanian Super Server**. It follows one month-long season: standings, a performance board,
MVP votes, a "vs seed" board, a season history graph, and a page for every game with its
screenshot and stats.

It is a single Rust program (axum + SQLite) with the web page built in. One container, one
database file.

- [What it does](#what-it-does)
- [Where the numbers come from](#where-the-numbers-come-from)
- [The math](#the-math)
- [Running it](#running-it)
- [Using it](#using-it)
- [Configuration](#configuration)
- [Security](#security)
- [Backups](#backups)
- [Project layout](#project-layout)
- [Development](#development)

## What it does

| Page | What it shows |
| --- | --- |
| **Home** | Summary tiles, the Twitch stream while the channel is live, the season graph, the top five of every board, recent games. |
| **Standings** | The season ranking: win rate, nudged by games played (score shown ×10). |
| **Performance** | How each player played (KDA, kill participation, gold per minute) compared with others in the same role. |
| **MVP** | MVP votes cast through the bot. |
| **Vs seed** | MMR change compared with what the whole group gained after the same number of games. |
| **Games** | Every game, its roster, its screenshot (open to everyone), and its stats. |
| **Players** *(owner only)* | Add players and rename them. |

Every board sorts by any column. Players who are level share a rank shown as `T-2`.
Players show their profile picture and a ranked crest based on their **starting** MMR.

## Where the numbers come from

There are two sources, kept apart on purpose.

1. **The InHouseQueue Discord bot (read-only).** Its HTTP API gives us each game's id, time,
   winner, the ten players with their side and role, each player's MMR before and after, and
   MVP votes. The tracker only ever reads from the bot. **It never writes MMR.**
2. **Post-game screenshots.** The bot does not know kills, deaths, assists, gold or game
   duration, so someone uploads the end-of-game scoreboard. A vision model (Claude) reads the
   numbers off the picture. A person then reviews and corrects them on a page before anything
   is saved. Champions are typed in by hand and normalised to official spellings.

A game counts for standings and MMR boards as soon as it is imported. It only counts for the
performance board once its stats are saved.

New games are imported automatically every few minutes (see `AUTO_IMPORT_MINUTES`). Players
the tracker has never seen are registered on the spot under their bot display name, with their
Discord id and profile picture. The owner can rename them later.

## The math

### Standings score

```
score = 100 × (wins + 5) / (games + 10) × credibility
credibility = 0.60 + 0.40 × min(games / 15, 1)
```

Two ideas are combined:

- **A prior of 5 wins in 10 games.** `(wins + 5) / (games + 10)` is a win rate that starts at
  50% and moves toward the real win rate as games pile up. One lucky game cannot put you first.
- **A credibility multiplier.** It starts at 60% with no games and rises in a straight line to
  100% at 15 games, so a short winning run cannot beat a long steady season.

A player needs **5 games to be ranked**. Fewer than that, they appear in a "provisional" group
with an asterisk and no rank.

**The site shows the score multiplied by 10** (a 48.9 appears as 489.0) on the Standings page,
the home page and the Season score graph. This is only how it is displayed; the formula,
the ranking and the API values are unchanged. The table lists both.

| Record | Games | Score | Shown as |
| --- | --- | --- | --- |
| 0–0 | 0 | 30.0 | 300.0 |
| 2–0 | 2 | 38.1 | 381.0 |
| 5–0 | 5 | 48.9 | 489.0 |
| 8–2 | 10 | 56.3 | 563.0 |
| 12–3 | 15 | 68.0 | 680.0 |
| 15–0 | 15 | 80.0 | 800.0 |
| 20–10 | 30 | 62.5 | 625.0 |
| 30–18 | 48 | 60.3 | 603.0 |

The score can never reach 100 (1000 as shown), even for a perfect record, because the prior
always holds a little weight back. It is meant for ranking, not for reading as a percentage.

**Ties.** Two players are tied when they have the same score **and** the same number of
games. Tied players share a rank (competition ranking: 1, 2, 2, 4) and show it as `T-2`.
Name order is used only to decide which row is drawn first inside a tie; it does not imply one
is ahead.

### Performance score

Raw KDA is not comparable between roles (a Support's gold per minute and a Mid's are very
different), so every number is compared with the **average of everyone who played the same
role**.

For one player in one game:

```
kda  = min( (kills + assists) / max(deaths, 1), 50 )
kp   = (kills + assists) / (kills of the player's whole team)
gpm  = gold / (duration in minutes)
```

Deaths count as at least 1, so a game without deaths does not divide by zero. The KDA cap of
50 only stops an absurd outlier; real games of 12, 15 or 30 all count as they are.

Each is divided by the average of that metric over **every game played in the same role**
(across the whole season, both teams):

```
kda_vs_role = kda / role average kda
kp_vs_role  = kp  / role average kp
gold_vs_role = gpm / role average gpm

game score = 100 × (kda_vs_role + kp_vs_role + gold_vs_role) / 3
```

100 means exactly the role average. The three parts have equal weight. A player's
**performance score is the average of their game scores**, and the "KDA vs role", "KP vs role"
and "Gold vs role" columns are the averages of the three parts, so the score is always their
mean (they add up on the page).

Things worth knowing:

- **Players who swap roles** are scored against each game's own role average, then averaged.
  The Role column lists every role they played, most games first.
- **The raw columns** (KDA, Kill part., Gold/min) are plain averages across all their games.
  Use the "vs role" columns to compare players who played different roles.
- **Small samples swing.** With one game, a role's average is just the two players in that
  role, so the score is really a lane-versus-lane comparison. A very weak opponent pulls the
  average down and inflates your ratio. This settles as the season fills up and each role has
  many games.
- Only games with saved stats count.

### MVP

Votes cast through the bot, read from each player's pool in the bot's API. Players with no
votes are left off. Ties share a rank.

If the bot misses a vote, the owner can add it on the **Players** page under *Extra MVP votes*
(−20 to 20 per player). The number is added to the bot's count, and it is stored in the tracker,
not sent to the bot. Set it back to 0 once the bot has the vote itself, or it counts twice.

If a player's starting MMR was wrong, the owner can fix it on the **Players** page under *Start → after
game 1*: the MMR going into their first game and the MMR coming out of it. It changes what the
tracker stored for that game (the crest, the vs seed start and the MMR graph), never the bot. The page
warns if the player's second game does not start where the first now ends.

### Vs seed

Players start with different MMR, so raw MMR gain is not fair. Vs seed compares each player
with what the group did at the same point.

```
seed          = the player's MMR before their first game
gain          = current MMR − seed
expected gain = the average of (MMR after their nth game − seed)
                over everyone who has played at least n games,  n = this player's games
vs seed       = gain − expected gain
```

Positive means they are gaining faster than the group did after the same number of games.
Current MMR is the bot's live value when available, otherwise the MMR after their last
imported game. A tie means equal vs seed and equal games.

**Set everyone's starting MMR in the bot before game 1 and do not change it mid-season**, or the
seeds (and the ranked crests, which come from them) will be wrong.

### Ranked crests

The small crest by a name comes from the **starting MMR**, using 400 MMR per tier and 100 per
division: Iron 0, Bronze 400, Silver 800, Gold 1200, Platinum 1600, Emerald 2000, Diamond 2400,
and 2800+ is Master. Images are loaded from Community Dragon.

Grandmaster and Challenger are set with two variables, because Riot moves them every day (they
are the LP of the 700th and 300th best player). Both are **LP above the bottom of Master**:

```
GRANDMASTER_LP=1416    ->  Grandmaster from 2800 + 1416 = 4216 MMR
CHALLENGER_LP=2049     ->  Challenger  from 2800 + 2049 = 4849 MMR
```

So a player who started at 5000 MMR (2200 LP) gets the Challenger crest, one at 4300 gets
Grandmaster, and one at 3000 stays Master. Leave them empty and everyone at 2800+ gets the Master
crest. CHALLENGER_LP must be higher than GRANDMASTER_LP, or the server will not start. Change the
values in `.env` and restart the container. The rank you register a player at works the same way:
`challenger 2100` means 2800 + 2100.

### The history graph

Every line has one more point than there are games: point 0 is the start and point *n* is right
after game *n*. A player who sat a game out keeps their value, which draws as a flat line.
Four metrics can be shown, as values or as ranks:

- **Season score**: the standings formula after each game.
- **MMR**: the bot's MMR after each game.
- **Vs seed**: the vs seed calculation as it stood after each game.
- **Performance**: a running average of per-game performance scores, starting at 100.

A dotted line shows the group average. Hover shows every line within a few pixels of the
cursor; click a name below the graph to pin it.

## Running it

You need Docker. The included `docker-compose.yml` builds the image and keeps the database on a
volume, so it survives rebuilds.

```bash
git clone https://github.com/arremiasz/lol-tournament-analyzer
cd lol-tournament-analyzer
cp .env.example .env        # then fill it in (see Configuration)
docker compose up -d --build
```

The container listens on port 3000. Put HTTPS in front of it (a reverse proxy such as Traefik
or Caddy). The page is meant to be used over HTTPS, and the owner password is sent with every
change.

To update: `git pull && docker compose up -d --build`.

Without Docker: `cargo run -- serve` with the variables from `.env` exported (a `.env` file is
also read automatically).

### Command line

Inside the container (`docker compose exec tracker tracker …`) or with `cargo run -- …`:

| Command | What it does |
| --- | --- |
| `register <riot_id> [discord_id] [rank]` | Register a player by hand. |
| `list` | List players. |
| `bot-matches` | Print the bot's matches (shows each game's `season=`). |
| `bot-player <discord_id>` | Show one player's MMR and MVP votes from the bot. |
| `bot-import <YYYY-MM-DD>` | Import bot games since a UTC date. |
| `save-game <path>` | Save a game from a JSON file. |
| `stats` | Print the standings. |
| `serve` | Start the web server. |

## Using it

### As the owner

Open the site once with your password in the address: `https://your-site/?key=YOUR_PASSWORD`.
The page checks it, remembers it in that browser, and removes it from the address bar. After
that the **Players** tab and the **Add stats / Edit stats** links appear. Everyone else sees a
read-only site with no password box.

### Adding a game's stats

1. Wait for the game to be imported (a few minutes), or press **Import** on the Games page.
2. Open the game and choose **Add stats**.
3. Upload the post-game scoreboard screenshot. It is saved with the game and shown to
   everyone on the game's page.
4. The vision model reads the numbers. You see them next to the roster the bot gave us and fix
   anything it got wrong, and type in each champion.
5. Confirm. The numbers are checked first (see below), and only then saved.

The checks refuse things that cannot be true: wrong number of players, a player not in the game
or listed twice, a missing champion, negative numbers, a player with more kills + assists than
their team's kills, and team totals that do not match the scoreboard header. They warn about
things that are unusual but possible, such as a team that got more kills than the other team
had deaths, or far more deaths than kills explain (more than 3 beyond executions).

Reading is matched to players first by name, then by the team each screenshot side belongs to,
then by elimination. Who was on which side, roles and the winner always come from the bot and
never from the picture.

Champion names are normalised: case, spaces and punctuation are ignored (`kai sa` →
`Kai'Sa`), common nicknames work (`mundo`, `wukong`, `asol`, `jarvan`), and an unknown name is
rejected with a "Did you mean …?" suggestion. For a champion newer than this version, set
`EXTRA_CHAMPIONS`.

### Fixing roles after a swap

The bot lists the role each player queued as. If players swapped in the game, open the game's review
page and expand **Roles** at the top. Pick each player's real role (each team needs all five exactly
once, and the page stops you otherwise) and press **Save roles**. Their kills, champion and MMR stay
with them. Roles matter for the performance board, which compares each player with others in the same role.

### Correcting numbers

Edit them on the game's review page. The database can also be edited directly (it is a SQLite
file in the `/data` volume), but make a backup first.

## Configuration

Everything is set with environment variables, usually in `.env`. Never commit `.env`.

| Variable | Needed | What it does |
| --- | --- | --- |
| `TRACKER_PASSWORD` | yes | Owner password, at least 8 characters. Use a long random one. The server will not start without it. |
| `INHOUSE_TOKEN` | for bot data | The bot's API token. |
| `INHOUSE_GUILD_ID` | for bot data | The Discord server id. |
| `INHOUSE_QUEUE_CHANNEL` | for MVP and live MMR | The queue channel of our MMR pool. |
| `INHOUSE_SEASON` | optional | Only import games the bot tags with this season. Our bot currently tags games with no season, so leave it empty and use `INHOUSE_SINCE`. |
| `INHOUSE_SINCE` | optional | Ignore bot games before this UTC date, `YYYY-MM-DD`. Set it to the real season start so test games stay out. |
| `ANTHROPIC_API_KEY` | for screenshots | Used to read scoreboard screenshots. Without it you can still upload and enter stats by hand. |
| `VISION_MODEL` | optional | Model used to read screenshots. |
| `AUTO_IMPORT_MINUTES` | optional | How often to check the bot for new games. Default 5; `0` turns it off. |
| `EXTRA_CHAMPIONS` | optional | Comma-separated champions newer than the built-in list. |
| `TWITCH_CLIENT_ID`, `TWITCH_CLIENT_SECRET` | optional | Lets the server ask Twitch if the stream is live (see below). |
| `TWITCH_CHANNEL` | optional | Channel to embed. Default `space__spaghetti`. |
| `GRANDMASTER_LP`, `CHALLENGER_LP` | optional | LP above the bottom of Master where Grandmaster and Challenger begin, for the rank crests (see Ranked crests). |
| `DATABASE_PATH` | optional | SQLite file. In Docker it is `/data/tracker.db`. |
| `BIND_ADDR` | optional | Address to listen on. In Docker it is `0.0.0.0:3000`. |

### Automatic import

The server asks the bot for games since a few hours before the newest game it already has (never
earlier than `INHOUSE_SINCE`). On errors it backs off, doubling the wait up to 30 minutes. It logs
what it imports, new players it registered, games it skipped, and games that belong to another
season (once, so the log does not fill up).

### The Twitch stream

The home page shows the stream above the graph only while the channel is live. The server asks
Twitch (once a minute at most) using a free developer app. Create one at
<https://dev.twitch.tv/console/apps>: any name, any OAuth redirect URL (for example
`http://localhost`; it is required by the form but never used), category Website Integration,
client type Confidential. Put the Client ID and a New Secret in `.env`.

Without them, the page loads the player hidden and relies on its own online/offline events,
which can miss a stream that was already live when the page opened.

## Security

- The bot token and the Anthropic key live only in the environment (`.env`, ignored by git),
  never in the code or the image.
- The tracker is **read-only toward the bot**. It never writes MMR.
- Reading is open to anyone with the link. **Every change** (import, upload, save, player
  management) needs `Authorization: Bearer <TRACKER_PASSWORD>`, and so do the admin endpoints.
- Screenshots are public to view, on purpose.
- Serve it over HTTPS. Use a long random `TRACKER_PASSWORD`.
- Uploads are limited to 10 MB and must be PNG, JPEG or WebP.

## Backups

`tracker.db` holds everything, including the screenshots. Back it up while the app runs:

```bash
# find the volume on the host (the name starts with your compose project's name)
docker volume inspect lol-tournament-analyzer_tracker-data --format '{{ .Mountpoint }}'

# copy a consistent snapshot out (needs sqlite3 installed on the host)
sudo sqlite3 <mountpoint>/tracker.db ".backup ./tracker-backup.db"
```

The runtime image does not include `sqlite3`, which is why the backup runs on the host. Copying
the file while the app is writing can catch it half-written, so use `.backup`, or stop the
container first.
Never run `docker compose down -v`: it deletes the volume, and the database with it.

## Project layout

| File | What it holds |
| --- | --- |
| `src/main.rs` | Command line, starting the server and the background import. |
| `src/web.rs` | HTTP routes, login check, board caching. |
| `src/index.html` | The whole front end (one page, no build step), embedded in the program. |
| `src/score.rs` | The standings formula and ranking. |
| `src/boards.rs` | Performance, MVP and vs seed calculations. |
| `src/ranks.rs` | Shared (tied) ranks. |
| `src/history.rs` | The season graph series. |
| `src/rank.rs` | Rank names to MMR. |
| `src/bot.rs` | The InHouseQueue API client. |
| `src/sync.rs`, `src/autosync.rs` | Importing games, now and on a timer. |
| `src/vision.rs` | Reading screenshots and matching rows to players. |
| `src/stats.rs` | Checks on entered stats. |
| `src/champions.rs` | Official champion names and aliases. |
| `src/register.rs` | Name cleaning for new players. |
| `src/twitch.rs` | The "is the stream live" check. |
| `src/db.rs` | The SQLite schema and queries. |
| `src/config.rs` | Reading the environment. |

The database has four tables: `players`, `games`, `game_players` (one row per player per game:
side, role, champion, kills, deaths, assists, gold, MMR before and after) and `game_screenshots`.
Champions are stored per player per game, so champion statistics can be added later without
changing anything.

## Development

```bash
cargo test     # everything, including the calculations and the web routes
cargo run -- serve
```

The calculations are plain functions over plain data with tests next to them. The HTTP tests run
the real routes against a temporary database, with the bot, the vision model and Twitch replaced
by local fakes.
