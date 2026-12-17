#[derive(Debug, PartialEq)]
pub enum Tier {
    Iron,
    Bronze,
    Silver,
    Gold,
    Platinum,
    Emerald,
    Diamond,
}

#[derive(Debug, PartialEq)]
pub enum Division {
    IV,
    III,
    II,
    I,
}

#[derive(Debug, PartialEq)]
pub enum Rank {
    Standard(Tier, Division),
    Apex(u32),
}

pub fn rank_to_lp(rank: Rank) -> u32 {
    match rank {
        Rank::Standard(tier, division) => {
            let base_lp = match tier {
                Tier::Iron => 0,
                Tier::Bronze => 400,
                Tier::Silver => 800,
                Tier::Gold => 1200,
                Tier::Platinum => 1600,
                Tier::Emerald => 2000,
                Tier::Diamond => 2400,
            };
            let division_offset = match division {
                Division::IV => 0,
                Division::III => 100,
                Division::II => 200,
                Division::I => 300,
            };
            base_lp + division_offset
        }
        Rank::Apex(lp) => 2800 + lp,
    }
}

pub fn parse_rank(input: &str) -> Result<Rank, String> {
    let lowercase = input.to_lowercase();
    let parts: Vec<&str> = lowercase.split_whitespace().collect();

    if parts.len() != 2 {
        return Err(format!("Invalid rank format: {}", input));
    }

    if matches!(parts[0], "master" | "grandmaster" | "challenger") {
        let lp: u32 = parts[1]
            .parse()
            .map_err(|_| format!("Invalid LP value: {}", parts[1]))?;
        if lp > 10000 {
            return Err(format!("LP value too high: {}", lp));
        }
        return Ok(Rank::Apex(lp));
    }

    let tier = match parts[0] {
        "iron" => Tier::Iron,
        "bronze" => Tier::Bronze,
        "silver" => Tier::Silver,
        "gold" => Tier::Gold,
        "platinum" => Tier::Platinum,
        "emerald" => Tier::Emerald,
        "diamond" => Tier::Diamond,
        _ => return Err(format!("Unknown tier: {}", parts[0])),
    };

    let division = match parts[1] {
        "4" => Division::IV,
        "3" => Division::III,
        "2" => Division::II,
        "1" => Division::I,
        _ => return Err(format!("Unknown division: {}", parts[1])),
    };

    Ok(Rank::Standard(tier, division))
}

/// Where Grandmaster and Challenger start, as LP above the bottom of Master.
///
/// Riot moves these every day (they are the LP of the 700th and 300th best player), so they are
/// set in the environment instead of being built in: `GRANDMASTER_LP=1416`, `CHALLENGER_LP=2049`.
/// Master starts at 2800 MMR in this tracker, so Grandmaster starts at 2800 + 1416 = 4216.
/// Without them everyone at 2800 and above gets the Master crest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ApexCutoffs {
    pub grandmaster: Option<i64>,
    pub challenger: Option<i64>,
}

/// MMR where Master begins (Diamond I tops out at 2799).
pub const MASTER_MMR: i64 = 2800;

impl ApexCutoffs {
    pub fn new(grandmaster: Option<i64>, challenger: Option<i64>) -> Result<Self, String> {
        for (name, value) in [("GRANDMASTER_LP", grandmaster), ("CHALLENGER_LP", challenger)] {
            if matches!(value, Some(v) if v <= 0) {
                return Err(format!("{} must be more than 0", name));
            }
        }
        if let (Some(g), Some(c)) = (grandmaster, challenger) {
            if c <= g {
                return Err(format!(
                    "CHALLENGER_LP ({}) must be higher than GRANDMASTER_LP ({})",
                    c, g
                ));
            }
        }
        Ok(Self { grandmaster, challenger })
    }

    /// The crest name (as Community Dragon calls it) and a label for a starting MMR.
    pub fn crest_for(&self, mmr: i64) -> (&'static str, String) {
        const TIERS: [&str; 7] = ["iron", "bronze", "silver", "gold", "platinum", "emerald", "diamond"];
        const NAMES: [&str; 7] = ["Iron", "Bronze", "Silver", "Gold", "Platinum", "Emerald", "Diamond"];
        const DIVS: [&str; 4] = ["IV", "III", "II", "I"];
        if mmr >= MASTER_MMR {
            let lp = mmr - MASTER_MMR;
            let (key, name) = match (self.grandmaster, self.challenger) {
                (_, Some(c)) if lp >= c => ("challenger", "Challenger"),
                (Some(g), _) if lp >= g => ("grandmaster", "Grandmaster"),
                _ => ("master", "Master"),
            };
            return (key, format!("{} {} LP", name, lp));
        }
        let m = mmr.max(0);
        let t = ((m / 400) as usize).min(6);
        let d = (((m - t as i64 * 400) / 100) as usize).min(3);
        (TIERS[t], format!("{} {}", NAMES[t], DIVS[d]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rank_to_lp() {
        assert_eq!(rank_to_lp(Rank::Standard(Tier::Iron, Division::I)), 300);
        assert_eq!(rank_to_lp(Rank::Standard(Tier::Bronze, Division::IV)), 400);
        assert_eq!(rank_to_lp(Rank::Standard(Tier::Silver, Division::III)), 900);
        assert_eq!(rank_to_lp(Rank::Standard(Tier::Gold, Division::II)), 1400);
        assert_eq!(
            rank_to_lp(Rank::Standard(Tier::Platinum, Division::I)),
            1900
        );
        assert_eq!(
            rank_to_lp(Rank::Standard(Tier::Emerald, Division::IV)),
            2000
        );
        assert_eq!(
            rank_to_lp(Rank::Standard(Tier::Diamond, Division::III)),
            2500
        );
        assert_eq!(rank_to_lp(Rank::Apex(50)), 2850);
        assert_eq!(rank_to_lp(Rank::Apex(100)), 2900);
        assert_eq!(rank_to_lp(Rank::Apex(200)), 3000);
    }

    #[test]
    fn parses_standard_ranks() {
        assert_eq!(
            parse_rank("gold 2"),
            Ok(Rank::Standard(Tier::Gold, Division::II))
        );
        assert_eq!(
            parse_rank("  Diamond 4 "),
            Ok(Rank::Standard(Tier::Diamond, Division::IV))
        );
    }

    #[test]
    fn parses_apex_ranks() {
        assert_eq!(parse_rank("master 250"), Ok(Rank::Apex(250)));
        assert_eq!(parse_rank("  GrandMaster   600 "), Ok(Rank::Apex(600)));
        assert_eq!(parse_rank("challenger 1200"), Ok(Rank::Apex(1200)));
        assert_eq!(parse_rank("master 0"), Ok(Rank::Apex(0)));
        assert_eq!(parse_rank("master 10000"), Ok(Rank::Apex(10000)));
    }

    #[test]
    fn rejects_invalid_input() {
        let inputs = [
            "",
            "gold",
            "gold 5",
            "wood 2",
            "gold 2 extra",
            "250",
            "master",
            "masters 250",
            "master abc",
            "master -1",
            "master 10001",
            "master 999999",
            "challengerxyz 5",
        ];
        for input in inputs {
            assert!(parse_rank(input).is_err(), "should reject: {:?}", input);
        }
    }

    #[test]
    fn without_cutoffs_everyone_in_the_apex_is_master() {
        let none = ApexCutoffs::default();
        assert_eq!(none.crest_for(2800).0, "master");
        assert_eq!(none.crest_for(9000).0, "master");
    }

    #[test]
    fn the_cutoffs_are_lp_above_master() {
        let c = ApexCutoffs::new(Some(1416), Some(2049)).unwrap();
        assert_eq!(c.crest_for(2800 + 1415).0, "master");
        assert_eq!(c.crest_for(2800 + 1416).0, "grandmaster");
        assert_eq!(c.crest_for(2800 + 2048).0, "grandmaster");
        assert_eq!(c.crest_for(2800 + 2049).0, "challenger");
        assert_eq!(c.crest_for(2800 + 2049).1, "Challenger 2049 LP");
    }

    #[test]
    fn one_cutoff_alone_works() {
        let only_c = ApexCutoffs::new(None, Some(2000)).unwrap();
        assert_eq!(only_c.crest_for(2800 + 1999).0, "master");
        assert_eq!(only_c.crest_for(2800 + 2000).0, "challenger");
        let only_g = ApexCutoffs::new(Some(1000), None).unwrap();
        assert_eq!(only_g.crest_for(2800 + 5000).0, "grandmaster");
    }

    #[test]
    fn bad_cutoffs_are_refused() {
        assert!(ApexCutoffs::new(Some(0), None).is_err());
        assert!(ApexCutoffs::new(Some(-5), Some(10)).is_err());
        assert!(ApexCutoffs::new(Some(2000), Some(1500)).is_err());
        assert!(ApexCutoffs::new(Some(1500), Some(1500)).is_err());
    }

    #[test]
    fn ordinary_ranks_keep_their_tier_and_division() {
        let c = ApexCutoffs::default();
        assert_eq!(c.crest_for(0), ("iron", "Iron IV".to_string()));
        assert_eq!(c.crest_for(1250), ("gold", "Gold IV".to_string()));
        assert_eq!(c.crest_for(1450), ("gold", "Gold II".to_string()));
        assert_eq!(c.crest_for(2799), ("diamond", "Diamond I".to_string()));
        assert_eq!(c.crest_for(-50).0, "iron");
    }
}
