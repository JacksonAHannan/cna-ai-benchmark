//! Published order-of-battle ratings, aggregated from the named-counter roster.
//!
//! The engine fields one counter per formation, while `docs/data/ob-sample*.md`
//! transcribes the published order of battle as one row per named counter. A
//! formation counter's ratings are therefore built from its named sub-units by
//! one rule, applied to both sides:
//!
//! * `strength` = total TOE points of the selected rows, summed across weapon
//!   components (`—` and `?` contribute nothing).
//! * `assault_off` / `assault_def` = total raw close-assault points divided by
//!   total TOE, rounded half away from zero (the per-TOE rating the engine
//!   carries).
//! * `aa` = total published anti-aircraft points, `TOE × AA` without dividing
//!   by ten (§3.5 / ob-map.md).
//! * `morale` = TOE-weighted average of the rows' basic morale, rounded half
//!   away from zero.
//!
//! `data/ob-aliases.tsv` names the OB rows belonging to each scenario counter
//! (a whole group, a parent slice, or named rows), so a counter such as a
//! division's brigade can be resolved without inventing a second hierarchy.
//! When a scenario fields both a parent and a separately named sub-unit whose
//! OB selection is smaller and shares rows with the parent's, those shared rows
//! are removed from the larger selection before aggregation so the same troops
//! are not counted twice. Parenthesised restricted ratings (`(n)`) are counted at
//! their printed value; the §4.46a ammo-dependent restriction is not modelled.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const ROSTERS: [&str; 2] = [
    include_str!("../../../docs/data/ob-sample.md"),
    include_str!("../../../docs/data/ob-sample2.md"),
];
const ALIASES: &str = include_str!("../data/ob-aliases.tsv");

/// Ratings carried by an engine counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rating {
    pub strength: u8,
    pub morale: i8,
    pub aa: u8,
    pub assault_off: u8,
    pub assault_def: u8,
}

#[derive(Clone, Debug)]
struct Row {
    group: String,
    name: String,
    parent: String,
    kind: String,
    toe: u32,
    raw_off: u32,
    raw_def: u32,
    aa: u32,
    morale: Option<i32>,
}

#[derive(Clone, Debug)]
enum Alias {
    Group(String),
    Groups(Vec<String>),
    Rows(Vec<String>),
    Parent { group: String, code: String, hq: String },
    ReducedSabratha,
    Fallback,
}

#[derive(Default)]
struct Table {
    rows: Vec<Row>,
    groups: HashMap<String, Vec<usize>>,
    by_name: HashMap<String, usize>,
    aliases: HashMap<String, Alias>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

fn table() -> &'static Table {
    TABLE.get_or_init(build)
}

/// Look up a scenario counter's published aggregate. `None` means the roster
/// has no usable row for it (unknown join, air unit, or abstraction); callers
/// keep their existing placeholder ratings.
pub fn formation(name: &str) -> Option<Rating> {
    let t = table();
    let alias = t.aliases.get(name)?;
    let rows = t.select(alias).ok()?;
    aggregate(&rows)
}

/// Recompute every OB-backed counter in a scenario, excluding rows that a
/// separately fielded sub-unit in the same scenario already accounts for.
/// Fallback counters keep the placeholder ratings `UnitSpec::new` gave them.
pub fn apply_scenario(scenario: &mut crate::Scenario) {
    let t = table();
    let mut names: HashSet<String> = HashSet::new();
    for spec in &scenario.units {
        names.insert(spec.name.clone());
    }
    for (_, spec) in &scenario.reinforcements {
        names.insert(spec.name.clone());
    }
    let selected = t.scenario_selections(&names);
    for spec in &mut scenario.units {
        apply_selected(spec, &selected);
    }
    for (_, spec) in &mut scenario.reinforcements {
        apply_selected(spec, &selected);
    }
}

fn apply_selected(
    spec: &mut crate::scenario::UnitSpec,
    selected: &HashMap<String, Vec<Row>>,
) {
    let Some(rows) = selected.get(&spec.name) else {
        return;
    };
    if let Some(r) = aggregate(rows) {
        spec.strength = r.strength;
        spec.morale = r.morale;
        spec.aa = r.aa;
        spec.assault_off = r.assault_off;
        spec.assault_def = r.assault_def;
    }
}

fn build() -> Table {
    let mut table = Table::default();
    for text in ROSTERS {
        parse_roster(text, &mut table);
    }
    for line in ALIASES.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split('\t');
        let Some(name) = parts.next() else { continue };
        let Some(kind) = parts.next() else { continue };
        let args: Vec<String> = parts.map(str::to_string).collect();
        let alias = match kind {
            "group" if args.len() == 1 => Alias::Group(args[0].clone()),
            "groups" if !args.is_empty() => Alias::Groups(args),
            "rows" if !args.is_empty() => Alias::Rows(args),
            "parent" if args.len() == 3 => Alias::Parent {
                group: args[0].clone(),
                code: args[1].clone(),
                hq: args[2].clone(),
            },
            "reduced_sabratha" => Alias::ReducedSabratha,
            "fallback" => Alias::Fallback,
            other => panic!("bad alias kind {other:?} for {name:?}"),
        };
        table.aliases.insert(name.to_string(), alias);
    }
    table
}

fn parse_roster(text: &str, table: &mut Table) {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    let mut heading: Option<String> = None;
    while i < lines.len() {
        let line = lines[i];
        if let Some(h) = line.strip_prefix("### ") {
            heading = Some(h.trim().to_string());
            i += 1;
            continue;
        }
        if line.starts_with("## ") || line.starts_with("# ") {
            heading = None;
        }
        if heading.is_some()
            && line.starts_with('|')
            && i + 1 < lines.len()
            && is_separator(lines[i + 1])
        {
            let header = table_cells(line);
            if header.iter().any(|c| c == "Unit")
                && header.iter().any(|c| c == "TOE")
                && header.iter().any(|c| c == "Assault off")
                && header.iter().any(|c| c == "Morale basic")
            {
                let mut j = i + 2; // header + separator
                while j < lines.len() && lines[j].starts_with('|') {
                    let cells = table_cells(lines[j]);
                    if cells.len() == header.len() {
                        if let Some(row) =
                            make_row(heading.as_deref().unwrap(), &header, &cells)
                        {
                            let idx = table.rows.len();
                            if table.by_name.insert(row.name.clone(), idx).is_some() {
                                panic!("duplicate OB row {:?}", row.name);
                            }
                            table
                                .groups
                                .entry(row.group.clone())
                                .or_default()
                                .push(idx);
                            table.rows.push(row);
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

fn is_separator(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn make_row(group: &str, header: &[String], cells: &[String]) -> Option<Row> {
    let get = |name: &str| -> &str {
        header
            .iter()
            .position(|h| h == name)
            .and_then(|i| cells.get(i))
            .map(String::as_str)
            .unwrap_or("")
    };
    let parent = match header
        .iter()
        .position(|h| h == "Parent" || h == "Parent / attachment")
    {
        Some(i) => cells.get(i).map(String::as_str).unwrap_or(""),
        None => "",
    };
    let toe_vec = numbers(get("TOE"));
    let off_vec = numbers(get("Assault off"));
    let def_vec = numbers(get("Assault def"));
    let aa_vec = numbers(get("AA"));
    Some(Row {
        group: group.to_string(),
        name: get("Unit").to_string(),
        parent: parent.to_string(),
        kind: get("Type").to_string(),
        toe: toe_vec.iter().sum(),
        raw_off: dot(&toe_vec, &off_vec),
        raw_def: dot(&toe_vec, &def_vec),
        aa: dot(&toe_vec, &aa_vec),
        morale: parse_morale(get("Morale basic")),
    })
}

/// Parse semicolon-separated numeric cells. A printed `—` or `?` contributes
/// zero; parentheses around a value are restricted-rating marks, not values to
/// change, and `2 (overstrength)` reads as 2.
fn numbers(cell: &str) -> Vec<u32> {
    cell.split(';')
        .map(|part| {
            let p = part.replace('−', "-").replace(['(', ')'], " ");
            let p = p.trim();
            let mut digits = String::new();
            for (i, c) in p.chars().enumerate() {
                if c.is_ascii_digit() {
                    digits.push(c);
                } else if digits.is_empty() && (c.is_whitespace() || (i == 0 && c == '-')) {
                    continue;
                } else {
                    break;
                }
            }
            digits.parse::<u32>().unwrap_or(0)
        })
        .collect()
}

fn parse_morale(cell: &str) -> Option<i32> {
    let t = cell.trim().replace('−', "-");
    t.parse::<i32>().ok()
}

fn dot(toe: &[u32], rating: &[u32]) -> u32 {
    if toe.is_empty() || rating.is_empty() {
        return 0;
    }
    debug_assert!(
        toe.len() == rating.len() || rating.len() == 1 || toe.len() == 1,
        "mismatched OB rating vectors: TOE {toe:?} rating {rating:?}"
    );
    match (toe.len(), rating.len()) {
        (t, r) if t == r => toe.iter().zip(rating).map(|(a, b)| a * b).sum(),
        (_, 1) => toe.iter().sum::<u32>() * rating[0],
        (1, _) => toe[0] * rating.iter().sum::<u32>(),
        (t, r) => {
            let n = t.min(r);
            (0..n).map(|i| toe[i] * rating[i]).sum()
        }
    }
}

impl Table {
    fn scenario_selections(&self, names: &HashSet<String>) -> HashMap<String, Vec<Row>> {
        let mut base: HashMap<String, Vec<Row>> = HashMap::new();
        for name in names {
            let Some(alias) = self.aliases.get(name) else {
                continue;
            };
            if matches!(alias, Alias::Fallback) {
                continue;
            }
            if let Ok(rows) = self.select(alias) {
                base.insert(name.clone(), rows);
            }
        }
        let sets: HashMap<String, HashSet<String>> = base
            .iter()
            .map(|(name, rows)| {
                (
                    name.clone(),
                    rows.iter().map(|r| r.name.clone()).collect(),
                )
            })
            .collect();
        let mut excluded: HashMap<String, HashSet<String>> = HashMap::new();
        for (big_name, big) in &sets {
            let mut drop: HashSet<String> = HashSet::new();
            for (small_name, small) in &sets {
                if big_name != small_name && small.len() < big.len() {
                    drop.extend(big.intersection(small).cloned());
                }
            }
            excluded.insert(big_name.clone(), drop);
        }
        base.into_iter()
            .map(|(name, rows)| {
                let drop = excluded.get(&name);
                let kept = rows
                    .into_iter()
                    .filter(|row| drop.map_or(true, |d| !d.contains(&row.name)))
                    .collect();
                (name, kept)
            })
            .collect()
    }

    fn select(&self, alias: &Alias) -> Result<Vec<Row>, String> {
        match alias {
            Alias::Fallback => Ok(Vec::new()),
            Alias::Group(heading) => Ok(self.group(heading)?.into_iter().cloned().collect()),
            Alias::Groups(headings) => {
                let mut out = Vec::new();
                for h in headings {
                    out.extend(self.group(h)?.into_iter().cloned());
                }
                Ok(out)
            }
            Alias::Rows(names) => {
                let mut out = Vec::new();
                for name in names {
                    let &i = self
                        .by_name
                        .get(name)
                        .ok_or_else(|| format!("unknown OB row {name:?}"))?;
                    out.push(self.rows[i].clone());
                }
                Ok(out)
            }
            Alias::Parent { group, code, hq } => {
                let rows = self.group(group)?;
                if !rows.iter().any(|r| &r.name == hq) {
                    return Err(format!("unknown OB HQ row {hq:?} in {group:?}"));
                }
                Ok(rows
                    .into_iter()
                    .filter(|r| &r.parent == code || &r.name == hq)
                    .cloned()
                    .collect())
            }
            Alias::ReducedSabratha => {
                // §61.41: the Sabratha has lost its six infantry battalions;
                // its MG battalion and artillery regiment are each reduced to
                // 1 TOE point. Other counters stay as printed.
                let mut out = Vec::new();
                for row in self.group("60th Sabratha Division")? {
                    if row.kind == "Infantry" {
                        continue;
                    }
                    let mut row = row.clone();
                    if row.name == "60th Machinegun Bn" || row.name == "42 Artillery Regt" {
                        let old_toe = row.toe.max(1);
                        let scale = |v: u32| (v + old_toe / 2) / old_toe;
                        row.toe = 1;
                        row.raw_off = scale(row.raw_off);
                        row.raw_def = scale(row.raw_def);
                        row.aa = scale(row.aa);
                    }
                    out.push(row);
                }
                Ok(out)
            }
        }
    }

    fn group(&self, heading: &str) -> Result<Vec<&Row>, String> {
        let indices = self
            .groups
            .get(heading)
            .ok_or_else(|| format!("unknown OB heading {heading:?}"))?;
        Ok(indices.iter().map(|&i| &self.rows[i]).collect())
    }
}

fn aggregate(rows: &[Row]) -> Option<Rating> {
    let mut strength: u32 = 0;
    let mut raw_off: u32 = 0;
    let mut raw_def: u32 = 0;
    let mut aa: u32 = 0;
    let mut morale_sum: i64 = 0;
    let mut morale_weight: i64 = 0;

    for row in rows {
        strength += row.toe;
        raw_off += row.raw_off;
        raw_def += row.raw_def;
        aa += row.aa;
        if let Some(m) = row.morale {
            if row.toe > 0 {
                let w = i64::from(row.toe);
                morale_sum += i64::from(m) * w;
                morale_weight += w;
            }
        }
    }

    if strength == 0 || morale_weight == 0 {
        return None;
    }
    Some(Rating {
        strength: strength.min(u32::from(u8::MAX)) as u8,
        morale: round_div(morale_sum, morale_weight) as i8,
        aa: aa.min(u32::from(u8::MAX)) as u8,
        assault_off: round_div(i64::from(raw_off), i64::from(strength)) as u8,
        assault_def: round_div(i64::from(raw_def), i64::from(strength)) as u8,
    })
}

/// Round `numerator / denominator` to nearest integer, halves away from zero.
fn round_div(n: i64, d: i64) -> i64 {
    if d == 0 {
        return 0;
    }
    let (n, d) = if d < 0 { (-n, -d) } else { (n, d) };
    if n >= 0 {
        (2 * n + d) / (2 * d)
    } else {
        -((2 * -n + d) / (2 * d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_non_fallback_alias_resolves_to_a_rating() {
        let t = table();
        assert!(!t.aliases.is_empty());
        for (name, alias) in &t.aliases {
            if matches!(alias, Alias::Fallback) {
                continue;
            }
            let rows = t
                .select(alias)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(
                aggregate(&rows).is_some(),
                "{name}: selection has no usable TOE/morale"
            );
        }
    }

    #[test]
    fn published_formation_ratings_are_aggregated_from_the_rosters() {
        let seventh = formation("7th Armoured Division").expect("7th Armoured Division");
        assert_eq!(
            seventh,
            Rating {
                strength: 67,
                morale: 2,
                aa: 37,
                assault_off: 2,
                assault_def: 2,
            }
        );
        let fourth_indian = formation("4th Indian Division").expect("4th Indian Division");
        assert_eq!(fourth_indian.strength, 80);
        assert_eq!(fourth_indian.morale, 1);
        assert_eq!(fourth_indian.aa, 0);
        assert_eq!((fourth_indian.assault_off, fourth_indian.assault_def), (1, 2));

        let ariete = formation("132nd Ariete Division").expect("Ariete");
        assert_eq!(ariete.strength, 71);
        assert_eq!(ariete.morale, 1);
        assert_eq!(ariete.aa, 29);
        assert_eq!((ariete.assault_off, ariete.assault_def), (2, 2));
    }

    #[test]
    fn a_brigade_is_built_from_its_own_slice_not_the_whole_division() {
        let brigade = formation("7th Armoured Bde").expect("7th Armoured Bde");
        let division = formation("7th Armoured Division").expect("7th Armoured Division");
        assert!(brigade.strength < division.strength);
        assert_eq!(brigade.strength, 15);
        assert_eq!(brigade.aa, 15);
        assert_eq!((brigade.assault_off, brigade.assault_def), (3, 3));
    }

    #[test]
    fn reduced_sabratha_keeps_its_printed_reduction() {
        let full = formation("60th Sabratha Division").expect("full Sabratha");
        let reduced = formation("Sabratha Division (reduced)").expect("reduced Sabratha");
        assert_eq!(full.strength, 63);
        assert_eq!(reduced.strength, 9);
        assert_eq!(reduced.morale, -1);
    }

    #[test]
    fn missing_joins_do_not_invent_ratings() {
        assert!(formation("61st Sirte Division").is_none());
        assert!(formation("RAF No.202 Group").is_none());
    }

    const FALLBACK_NAMES: [&str; 9] = [
        "10th Army Infantry",
        "22nd Guards Bde",
        "22nd Guards Brigade",
        "32nd Army Tank Bde",
        "61st Sirte Division",
        "62nd Marmarica Division",
        "63rd Cirene Division",
        "RAF No.202 Group",
        "Regia Aeronautica",
    ];

    fn scenario_ids() -> impl Iterator<Item = &'static str> {
        crate::Scenario::ids()
            .iter()
            .copied()
            .chain(std::iter::once("el-alamein"))
    }

    #[test]
    fn every_scenario_counter_resolves_or_is_a_documented_fallback() {
        for id in scenario_ids() {
            let scenario = crate::Scenario::by_id(id).expect(id);
            let specs = scenario
                .units
                .iter()
                .chain(scenario.reinforcements.iter().map(|(_, s)| s));
            for spec in specs {
                let resolved = formation(&spec.name).is_some();
                let fallback = FALLBACK_NAMES.contains(&spec.name.as_str());
                assert!(
                    resolved || fallback,
                    "{id}: {} has no alias and is not a fallback",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn a_separately_fielded_sub_unit_is_not_counted_in_its_parent() {
        let t = table();
        for id in scenario_ids() {
            let scenario = crate::Scenario::by_id(id).expect(id);
            let names: HashSet<String> = scenario
                .units
                .iter()
                .chain(scenario.reinforcements.iter().map(|(_, s)| s))
                .map(|s| s.name.clone())
                .collect();
            let selected = t.scenario_selections(&names);
            let mut owner: HashMap<&str, &str> = HashMap::new();
            let mut overlaps = Vec::new();
            for (name, rows) in &selected {
                for row in rows {
                    if let Some(other) = owner.insert(&row.name, name) {
                        let a: HashSet<&str> =
                            selected[other].iter().map(|r| r.name.as_str()).collect();
                        let b: HashSet<&str> =
                            selected[name].iter().map(|r| r.name.as_str()).collect();
                        if a != b {
                            overlaps.push(format!(
                                "{id}: {other} and {name} both count OB row {}",
                                row.name
                            ));
                        }
                    }
                }
            }
            assert!(
                overlaps.is_empty(),
                "separately fielded sub-units still double-counted:\n{}",
                overlaps.join("\n")
            );
        }
    }

    #[test]
    fn scenario_counters_carry_the_published_ratings() {
        let scenario = crate::default_scenario();
        let seventh = scenario
            .units
            .iter()
            .find(|u| u.name == "7th Armoured Division")
            .expect("7th Armoured Division counter");
        assert_eq!(seventh.strength, 67);
        assert_eq!(seventh.morale, 2);
        assert_eq!(seventh.aa, 37);
        assert_eq!((seventh.assault_off, seventh.assault_def), (2, 2));

        let fallback = scenario
            .units
            .iter()
            .find(|u| u.name == "10th Army Infantry")
            .expect("10th Army Infantry counter");
        assert!(formation("10th Army Infantry").is_none());
        assert_eq!(fallback.strength, 5);
        assert_eq!(fallback.morale, -1);
    }
}
