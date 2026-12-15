pub fn credibility(games: i64) -> f64 {
    0.60 + 0.40 * (games as f64 / 15.0).min(1.0)
}

pub fn is_eligible(games: i64) -> bool {
    games >= 5
}

pub fn headline_score(wins: i64, games: i64) -> f64 {
    100.0 * ((wins as f64 + 5.0) / (games as f64 + 10.0)) * credibility(games)
}

use crate::db::PlayerStats;
use std::cmp::Ordering;

#[derive(Debug, PartialEq)]
pub struct Standing {
    pub riot_id: String,
    pub games: i64,
    pub wins: i64,
    pub score: f64,
}

#[derive(Debug, PartialEq)]
pub struct Standings {
    pub ranked: Vec<Standing>,
    pub provisional: Vec<Standing>,
}

pub fn standings(stats: &[PlayerStats]) -> Standings {
    let mut ranked = Vec::new();
    let mut provisional = Vec::new();

    for s in stats {
        let standing = Standing {
            riot_id: s.riot_id.clone(),
            games: s.games,
            wins: s.wins,
            score: headline_score(s.wins, s.games),
        };

        if is_eligible(s.games) {
            ranked.push(standing);
        } else {
            provisional.push(standing);
        }
    }

    ranked.sort_by(compare_standings);
    provisional.sort_by(compare_standings);

    Standings {
        ranked,
        provisional,
    }
}

fn compare_standings(a: &Standing, b: &Standing) -> Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| b.games.cmp(&a.games))
        .then_with(|| a.riot_id.to_lowercase().cmp(&b.riot_id.to_lowercase()))
        .then_with(|| a.riot_id.cmp(&b.riot_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn credibility_starts_at_sixty_percent() {
        assert!(close(credibility(0), 0.60));
    }

    #[test]
    fn credibility_grows_to_full_at_fifteen_games() {
        assert!(close(credibility(5), 0.7333));
        assert!(close(credibility(10), 0.8667));
        assert!(close(credibility(15), 1.0));
    }

    #[test]
    fn credibility_stops_growing_after_fifteen_games() {
        assert!(close(credibility(16), 1.0));
        assert!(close(credibility(48), 1.0));
    }

    #[test]
    fn eligible_from_five_games() {
        assert!(!is_eligible(0));
        assert!(!is_eligible(4));
        assert!(is_eligible(5));
        assert!(is_eligible(20));
    }

    #[test]
    fn no_games_scores_thirty() {
        // base 50 (5 virtual wins out of 10) x 0.60
        assert!(close(headline_score(0, 0), 30.0));
    }

    #[test]
    fn matches_the_proposal_sample_records() {
        assert!(close(headline_score(5, 10), 43.33));
        assert!(close(headline_score(7, 10), 52.00));
        assert!(close(headline_score(8, 8), 58.74));
        assert!(close(headline_score(14, 20), 63.33));
        assert!(close(headline_score(10, 10), 65.00));
        assert!(close(headline_score(21, 27), 70.27));
    }

    #[test]
    fn an_even_record_at_full_credibility_scores_fifty() {
        assert!(close(headline_score(10, 20), 50.0));
        assert!(close(headline_score(15, 30), 50.0));
    }

    #[test]
    fn more_wins_with_the_same_games_scores_higher() {
        for games in [5, 10, 15, 24] {
            for wins in 0..games {
                assert!(headline_score(wins + 1, games) > headline_score(wins, games));
            }
        }
    }

    #[test]
    fn a_perfect_short_record_does_not_beat_a_long_strong_one() {
        // 4-0 looks lucky; 18-6 is a proven strong record
        assert!(headline_score(4, 4) < headline_score(18, 24));
    }

    #[test]
    fn same_win_rate_scores_higher_with_more_games() {
        assert!(headline_score(5, 10) > headline_score(2, 4));
        assert!(headline_score(10, 20) > headline_score(5, 10));
    }

    #[test]
    fn score_is_never_above_one_hundred() {
        assert!(headline_score(48, 48) < 100.0);
    }

    fn player(riot_id: &str, wins: i64, games: i64) -> PlayerStats {
        PlayerStats {
            riot_id: riot_id.to_string(),
            games,
            wins,
            kills: 0,
            deaths: 0,
            assists: 0,
        }
    }

    fn names(list: &[Standing]) -> Vec<&str> {
        list.iter().map(|s| s.riot_id.as_str()).collect()
    }

    #[test]
    fn standings_of_nobody_are_empty() {
        let result = standings(&[]);

        assert!(result.ranked.is_empty());
        assert!(result.provisional.is_empty());
    }

    #[test]
    fn five_games_is_ranked_and_four_is_provisional() {
        let result = standings(&[player("Five#NA1", 3, 5), player("Four#NA1", 3, 4)]);

        assert_eq!(names(&result.ranked), vec!["Five#NA1"]);
        assert_eq!(names(&result.provisional), vec!["Four#NA1"]);
    }

    #[test]
    fn ranked_players_are_sorted_by_score_highest_first() {
        let result = standings(&[
            player("Low#NA1", 4, 10),
            player("High#NA1", 9, 10),
            player("Mid#NA1", 6, 10),
        ]);

        assert_eq!(
            names(&result.ranked),
            vec!["High#NA1", "Mid#NA1", "Low#NA1"]
        );
    }

    #[test]
    fn provisional_players_are_sorted_by_score_too() {
        let result = standings(&[player("B#NA1", 1, 3), player("A#NA1", 3, 3)]);

        assert_eq!(names(&result.provisional), vec!["A#NA1", "B#NA1"]);
    }

    #[test]
    fn a_perfect_short_record_does_not_top_a_long_even_one() {
        // 5-0 looks perfect, but 10-10 over 20 games is the more credible record
        let result = standings(&[player("Hot#NA1", 5, 5), player("Steady#NA1", 10, 20)]);

        assert_eq!(names(&result.ranked), vec!["Steady#NA1", "Hot#NA1"]);
    }

    #[test]
    fn equal_scores_are_broken_by_more_games() {
        // 10-10 and 15-15 both score exactly 50.0; names are in the opposite order on purpose
        let result = standings(&[player("Amy#NA1", 10, 20), player("Zed#NA1", 15, 30)]);

        assert_eq!(result.ranked[0].score, result.ranked[1].score);
        assert_eq!(names(&result.ranked), vec!["Zed#NA1", "Amy#NA1"]);
    }

    #[test]
    fn equal_scores_and_games_are_ordered_by_name() {
        let result = standings(&[player("beta#NA1", 10, 20), player("Alpha#NA1", 10, 20)]);

        assert_eq!(names(&result.ranked), vec!["Alpha#NA1", "beta#NA1"]);
    }

    #[test]
    fn case_insensitive_name_ties_have_a_deterministic_order() {
        let result = standings(&[player("alex#NA1", 10, 20), player("Alex#NA1", 10, 20)]);

        assert_eq!(names(&result.ranked), vec!["Alex#NA1", "alex#NA1"]);
    }

    #[test]
    fn standings_carry_the_record_and_score() {
        let result = standings(&[player("Alex#NA1", 7, 10)]);

        let alex = &result.ranked[0];
        assert_eq!((alex.games, alex.wins), (10, 7));
        assert!(close(alex.score, 52.00));
    }
}
