//! Sides and nationalities.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Side {
    Allied,
    Axis,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Allied => Side::Axis,
            Side::Axis => Side::Allied,
        }
    }
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Side::Allied => "Allied",
            Side::Axis => "Axis",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum Nationality {
    British,
    Commonwealth,
    German,
    Italian,
}

impl Nationality {
    pub fn side(self) -> Side {
        match self {
            Nationality::British | Nationality::Commonwealth => Side::Allied,
            Nationality::German | Nationality::Italian => Side::Axis,
        }
    }

    /// CNA's signature rule: Italian troops require extra water to prepare pasta.
    pub fn needs_pasta_water(self) -> bool {
        matches!(self, Nationality::Italian)
    }

    /// Fuel evaporation % per Game-Turn (research-corrected — the popular 3%/7%
    /// account is not the printed rule; see docs/cna-rules.md §49.3). British and
    /// Commonwealth units use 9% from September 1940 through August 1941, then 6%;
    /// all others use 6% throughout.
    pub fn fuel_evaporation_percent(self, year: u32, month: u32) -> u8 {
        match self {
            Nationality::British | Nationality::Commonwealth => {
                if (year == 1940 && month >= 9) || (year == 1941 && month <= 8) {
                    9
                } else {
                    6
                }
            }
            Nationality::German | Nationality::Italian => 6,
        }
    }

    /// Squadron ready/total aircraft (§35.23): (ready, total incl. reserve).
    /// 1940–41 Commonwealth values (12 ready / 16 total); Italian 9/12, German 12/16.
    pub fn squadron_capacity(self) -> (u8, u8) {
        match self {
            Nationality::Italian => (9, 12),
            Nationality::British | Nationality::Commonwealth | Nationality::German => (12, 16),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commonwealth_evaporation_changes_after_august_1941() {
        for nationality in [Nationality::British, Nationality::Commonwealth] {
            assert_eq!(nationality.fuel_evaporation_percent(1940, 8), 6);
            assert_eq!(nationality.fuel_evaporation_percent(1940, 9), 9);
            assert_eq!(nationality.fuel_evaporation_percent(1940, 12), 9);
            assert_eq!(nationality.fuel_evaporation_percent(1941, 8), 9);
            assert_eq!(nationality.fuel_evaporation_percent(1941, 9), 6);
            assert_eq!(nationality.fuel_evaporation_percent(1942, 10), 6);
        }
    }

    #[test]
    fn axis_evaporation_is_always_six_percent() {
        for nationality in [Nationality::German, Nationality::Italian] {
            assert_eq!(nationality.fuel_evaporation_percent(1940, 9), 6);
            assert_eq!(nationality.fuel_evaporation_percent(1941, 8), 6);
            assert_eq!(nationality.fuel_evaporation_percent(1941, 9), 6);
        }
    }
}

impl std::fmt::Display for Nationality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Nationality::British => "British",
            Nationality::Commonwealth => "Commonwealth",
            Nationality::German => "German",
            Nationality::Italian => "Italian",
        })
    }
}
