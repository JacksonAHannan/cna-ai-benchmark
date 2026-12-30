//! Where water is found (§52.11): the wells of major cities, villages, birs and
//! oases, classified from the named places in `docs/data/map-features.md`.

use std::collections::HashMap;
use std::sync::OnceLock;

const FEATURES: &str = include_str!("../../../docs/data/map-features.md");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Well {
    /// Major cities, oases and the Tripoli box never run out (§52.13).
    Unlimited,
    Village,
    Bir,
}

/// §52.7: Water Points drawn by die roll, 1 to 6.
pub const VILLAGE_YIELD: [u32; 6] = [100, 150, 200, 300, 350, 500];
pub const BIR_YIELD: [u32; 6] = [50, 100, 150, 200, 300, 400];

/// A major city or oasis. Large enough never to run out, small enough to add up.
pub const UNLIMITED_WATER: u32 = 1_000_000;

fn table() -> &'static HashMap<&'static str, Well> {
    static TABLE: OnceLock<HashMap<&'static str, Well>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut wells = HashMap::from([("Tripoli", Well::Unlimited)]);
        for line in FEATURES.lines() {
            let mut cells = line.split('|').map(str::trim).skip(1);
            let (Some(name), Some(kind)) = (cells.next(), cells.next()) else {
                continue;
            };
            let kinds: Vec<&str> = kind.split(';').map(str::trim).collect();
            let well = if kinds.iter().any(|k| *k == "major city" || *k == "oasis") {
                Well::Unlimited
            } else if kinds.contains(&"village") {
                Well::Village
            } else if kinds.iter().any(|k| k.starts_with("bir")) {
                Well::Bir
            } else {
                continue;
            };
            wells.entry(name).or_insert(well);
        }
        wells
    })
}

/// The well at a named place. Scenario depot names carry a "dump" or "base"
/// suffix around the place name.
pub fn well_at(name: &str) -> Option<Well> {
    if name.contains("Tripoli") {
        return Some(Well::Unlimited);
    }
    let place = name.strip_suffix(" dump").unwrap_or(name);
    table().get(place).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wells_come_from_the_map_table() {
        assert_eq!(well_at("Tobruk"), Some(Well::Unlimited));
        assert_eq!(well_at("Ras el Ali (Tripoli base)"), Some(Well::Unlimited));
        assert_eq!(well_at("Mechili dump"), Some(Well::Village));
        assert_eq!(well_at("Sollum"), None);
    }
}
