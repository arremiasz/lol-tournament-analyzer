//! Keeps champion names consistent, so "kaisa", "Kai'Sa" and "KAI SA" all end up as one champion.
//!
//! Typed names are matched ignoring case, spaces and punctuation, then saved with the official
//! spelling. A name that matches nothing is refused with a "did you mean" hint. New champions
//! that are not in the list yet can be allowed with the `EXTRA_CHAMPIONS` environment variable
//! (comma separated, official spelling), until the list below is updated.

use std::sync::OnceLock;

pub const CHAMPIONS: &[&str] = &[
    "Aatrox",
    "Ahri",
    "Akali",
    "Akshan",
    "Alistar",
    "Ambessa",
    "Amumu",
    "Anivia",
    "Annie",
    "Aphelios",
    "Ashe",
    "Aurelion Sol",
    "Aurora",
    "Azir",
    "Bard",
    "Bel'Veth",
    "Blitzcrank",
    "Brand",
    "Braum",
    "Briar",
    "Caitlyn",
    "Camille",
    "Cassiopeia",
    "Cho'Gath",
    "Corki",
    "Darius",
    "Diana",
    "Dr. Mundo",
    "Draven",
    "Ekko",
    "Elise",
    "Evelynn",
    "Ezreal",
    "Fiddlesticks",
    "Fiora",
    "Fizz",
    "Galio",
    "Gangplank",
    "Garen",
    "Gnar",
    "Gragas",
    "Graves",
    "Gwen",
    "Hecarim",
    "Heimerdinger",
    "Hwei",
    "Illaoi",
    "Irelia",
    "Ivern",
    "Janna",
    "Jarvan IV",
    "Jax",
    "Jayce",
    "Jhin",
    "Jinx",
    "K'Sante",
    "Kai'Sa",
    "Kalista",
    "Karma",
    "Karthus",
    "Kassadin",
    "Katarina",
    "Kayle",
    "Kayn",
    "Kennen",
    "Kha'Zix",
    "Kindred",
    "Kled",
    "Kog'Maw",
    "LeBlanc",
    "Lee Sin",
    "Leona",
    "Lillia",
    "Lissandra",
    "Locke",
    "Lucian",
    "Lulu",
    "Lux",
    "Malphite",
    "Malzahar",
    "Maokai",
    "Master Yi",
    "Mel",
    "Milio",
    "Miss Fortune",
    "Mordekaiser",
    "Morgana",
    "Naafiri",
    "Nami",
    "Nasus",
    "Nautilus",
    "Neeko",
    "Nidalee",
    "Nilah",
    "Nocturne",
    "Nunu & Willump",
    "Olaf",
    "Orianna",
    "Ornn",
    "Pantheon",
    "Poppy",
    "Pyke",
    "Qiyana",
    "Quinn",
    "Rakan",
    "Rammus",
    "Rek'Sai",
    "Rell",
    "Renata Glasc",
    "Renekton",
    "Rengar",
    "Riven",
    "Rumble",
    "Ryze",
    "Samira",
    "Sejuani",
    "Senna",
    "Seraphine",
    "Sett",
    "Shaco",
    "Shen",
    "Shyvana",
    "Singed",
    "Sion",
    "Sivir",
    "Skarner",
    "Smolder",
    "Sona",
    "Soraka",
    "Swain",
    "Sylas",
    "Syndra",
    "Tahm Kench",
    "Taliyah",
    "Talon",
    "Taric",
    "Teemo",
    "Thresh",
    "Tristana",
    "Trundle",
    "Tryndamere",
    "Twisted Fate",
    "Twitch",
    "Udyr",
    "Urgot",
    "Varus",
    "Vayne",
    "Veigar",
    "Vel'Koz",
    "Vex",
    "Vi",
    "Viego",
    "Viktor",
    "Vladimir",
    "Volibear",
    "Warwick",
    "Wukong",
    "Xayah",
    "Xerath",
    "Xin Zhao",
    "Yasuo",
    "Yone",
    "Yorick",
    "Yunara",
    "Yuumi",
    "Zaahen",
    "Zac",
    "Zed",
    "Zeri",
    "Ziggs",
    "Zilean",
    "Zoe",
    "Zyra",
];

/// Other names people use for the same champion.
const ALIASES: &[(&str, &str)] = &[
    ("monkeyking", "Wukong"),
    ("nunu", "Nunu & Willump"),
    ("nunuandwillump", "Nunu & Willump"),
    ("renata", "Renata Glasc"),
    ("mundo", "Dr. Mundo"),
    ("jarvan", "Jarvan IV"),
    ("fiddle", "Fiddlesticks"),
    ("asol", "Aurelion Sol"),
    ("tahm", "Tahm Kench"),
    ("kench", "Tahm Kench"),
];

/// Lowercase letters and digits only: "Kai'Sa" -> "kaisa", "Dr. Mundo" -> "drmundo".
fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn extras() -> &'static Vec<String> {
    static EXTRAS: OnceLock<Vec<String>> = OnceLock::new();
    EXTRAS.get_or_init(|| {
        std::env::var("EXTRA_CHAMPIONS")
            .unwrap_or_default()
            .split(',')
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect()
    })
}

fn all_names() -> impl Iterator<Item = &'static str> + Clone {
    CHAMPIONS
        .iter()
        .copied()
        .chain(extras().iter().map(String::as_str))
}

fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut diagonal = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let above = row[j];
            row[j] = (row[j] + 1)
                .min(row[j - 1] + 1)
                .min(diagonal + usize::from(a[i - 1] != b[j - 1]));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// The official spelling of a typed champion, or a message saying what to fix.
pub fn normalize(input: &str) -> Result<String, String> {
    normalize_with(input, all_names())
}

fn normalize_with<'a>(
    input: &str,
    names: impl Iterator<Item = &'a str> + Clone,
) -> Result<String, String> {
    let typed = key(input);
    if typed.is_empty() {
        return Err("a champion name is empty".to_string());
    }
    if let Some(name) = names.clone().find(|n| key(n) == typed) {
        return Ok(name.to_string());
    }
    if let Some((_, name)) = ALIASES.iter().find(|(alias, _)| *alias == typed) {
        return Ok((*name).to_string());
    }
    // nothing matched: suggest the closest names
    let typed_chars: Vec<char> = typed.chars().collect();
    let mut scored: Vec<(usize, &str)> = names
        .map(|n| {
            (
                distance(&typed_chars, &key(n).chars().collect::<Vec<_>>()),
                n,
            )
        })
        .collect();
    scored.sort();
    let close: Vec<&str> = scored
        .iter()
        .filter(|(d, _)| *d <= 2.max(typed.len() / 3))
        .take(3)
        .map(|(_, n)| *n)
        .collect();
    Err(if close.is_empty() {
        format!(
            "\"{}\" is not a champion I know. Check the spelling (a brand new champion can be allowed with EXTRA_CHAMPIONS).",
            input.trim()
        )
    } else {
        format!(
            "\"{}\" is not a champion I know. Did you mean {}?",
            input.trim(),
            close.join(" or ")
        )
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn newest_champions_are_in_the_list() {
        assert_eq!(normalize("locke").unwrap(), "Locke");
        assert_eq!(CHAMPIONS.len(), 173);
    }

    use super::*;

    #[test]
    fn spelling_case_spaces_and_punctuation_do_not_matter() {
        for typed in ["kaisa", "Kai'Sa", "KAI SA", "  kai-sa ", "Kai’Sa"] {
            assert_eq!(normalize(typed).unwrap(), "Kai'Sa", "{}", typed);
        }
        assert_eq!(normalize("dr mundo").unwrap(), "Dr. Mundo");
        assert_eq!(normalize("leblanc").unwrap(), "LeBlanc");
        assert_eq!(normalize("jarvan iv").unwrap(), "Jarvan IV");
        assert_eq!(normalize("NUNU & WILLUMP").unwrap(), "Nunu & Willump");
        assert_eq!(normalize("ahri").unwrap(), "Ahri");
    }

    #[test]
    fn well_known_nicknames_map_to_the_official_name() {
        assert_eq!(normalize("monkey king").unwrap(), "Wukong");
        assert_eq!(normalize("nunu").unwrap(), "Nunu & Willump");
        assert_eq!(normalize("Renata").unwrap(), "Renata Glasc");
        assert_eq!(normalize("mundo").unwrap(), "Dr. Mundo");
    }

    #[test]
    fn a_typo_is_refused_with_a_suggestion() {
        let message = normalize("Ahrii").unwrap_err();
        assert!(
            message.contains("Did you mean") && message.contains("Ahri"),
            "{}",
            message
        );
        let message = normalize("Kaisaa").unwrap_err();
        assert!(message.contains("Kai'Sa"), "{}", message);
    }

    #[test]
    fn nonsense_and_blank_names_are_refused() {
        assert!(
            normalize("Unknown")
                .unwrap_err()
                .contains("not a champion I know")
        );
        assert!(normalize("").unwrap_err().contains("empty"));
        assert!(normalize(" '. ").unwrap_err().contains("empty"));
    }

    #[test]
    fn extra_names_can_be_allowed() {
        let names = CHAMPIONS.iter().copied().chain(["Newchamp"]);
        assert_eq!(normalize_with("new champ", names).unwrap(), "Newchamp");
    }

    #[test]
    fn every_official_name_matches_itself_and_nothing_collides() {
        let mut seen = std::collections::HashSet::new();
        for name in CHAMPIONS {
            assert_eq!(normalize(name).unwrap(), *name);
            assert!(
                seen.insert(key(name)),
                "two champions look the same once cleaned up: {}",
                name
            );
        }
    }

    #[test]
    fn no_alias_hides_a_real_champion() {
        for (alias, _) in ALIASES {
            assert!(
                !CHAMPIONS.iter().any(|c| key(c) == *alias),
                "{} is already a champion",
                alias
            );
        }
    }
}
