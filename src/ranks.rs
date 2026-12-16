//! Shared ranks for the boards: players who are level get the same rank ("T-2" on the page),
//! and the next player skips ahead (1, 2, 2, 4), like a sports table.

/// `items` must already be sorted best first. `level(a, b)` says whether two neighbours are tied.
/// Returns, for each item, its rank and whether it shares that rank with someone.
pub fn competition_ranks<T>(items: &[T], level: impl Fn(&T, &T) -> bool) -> Vec<(usize, bool)> {
    let mut ranks: Vec<usize> = Vec::with_capacity(items.len());
    for i in 0..items.len() {
        let rank = if i > 0 && level(&items[i - 1], &items[i]) {
            ranks[i - 1]
        } else {
            i + 1
        };
        ranks.push(rank);
    }
    (0..items.len())
        .map(|i| {
            let shared = (i > 0 && ranks[i - 1] == ranks[i])
                || (i + 1 < items.len() && ranks[i + 1] == ranks[i]);
            (ranks[i], shared)
        })
        .collect()
}

/// Two scores count as level when they differ by less than this.
pub fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nobody_tied_gets_ranks_one_to_n() {
        let r = competition_ranks(&[9, 7, 5], |a, b| a == b);
        assert_eq!(r, [(1, false), (2, false), (3, false)]);
    }

    #[test]
    fn level_players_share_a_rank_and_the_next_one_skips() {
        let r = competition_ranks(&[9, 7, 7, 7, 5, 4, 4], |a, b| a == b);
        assert_eq!(
            r,
            [
                (1, false),
                (2, true),
                (2, true),
                (2, true),
                (5, false),
                (6, true),
                (6, true)
            ]
        );
    }

    #[test]
    fn everyone_level_means_everyone_is_first() {
        let r = competition_ranks(&[3, 3, 3], |a, b| a == b);
        assert!(r.iter().all(|(rank, shared)| *rank == 1 && *shared));
    }

    #[test]
    fn empty_and_single_lists_work() {
        assert!(competition_ranks::<i32>(&[], |a, b| a == b).is_empty());
        assert_eq!(competition_ranks(&[1], |a, b| a == b), [(1, false)]);
    }

    #[test]
    fn scores_that_only_differ_by_rounding_noise_are_level() {
        assert!(same(0.1 + 0.2, 0.3));
        assert!(!same(1.0, 1.001));
    }
}
