//! Published order-of-battle ratings, aggregated from the named-counter roster.
//!
//! The engine fields one counter per formation, while `docs/data/ob-sample*.md`
//! transcribes the published order of battle as one row per named counter. A
//! formation counter's ratings are therefore built from its named sub-units by
//! one rule, applied to both sides:
//!
//! * `strength` = total TOE points of the selected rows, summed across weapon
//!   components (`—` and `?` contribute nothing).
//! * `raw_off` / `raw_def` = total raw close-assault points, `sum(TOE ×
//!   published Assault off/def)`. Combat divides raw by 10 for actual strength
//!   (§11.3) and scales the totals by surviving TOE after losses.
//! * `aa` = total flak-capable anti-aircraft points, `TOE × AA` without dividing
//!   by ten (§3.5 / ob-map.md). Tank, infantry, recce and HQ AA fires only at
//!   fighters/strafe/dive-bombers, so it is not counted against bombing; the
//!   remaining flak is scaled by surviving TOE.
//! * `morale` = TOE-weighted average of the rows' basic morale, rounded half
//!   away from zero.
//!
//! `data/ob-aliases.tsv` names the OB rows belonging to each scenario counter
//! (a whole group, a parent slice, or named rows), so a counter such as a
//! division's brigade can be resolved without inventing a second hierarchy.
//! Ratings are resolved against the counters on the map at that deployment or
//! arrival, honouring withdrawals. When active counters overlap, shared rows
//! are removed from the larger selection; a later counter with an identical
//! selection replaces the earlier one on arrival. Ground counters with no
//! usable roster row take a peer average of the same side/size/type so they
//! stay on the TOE scale (air counters keep their aircraft-count placeholder).
//! Parenthesised restricted ratings (`(n)`) are counted at their printed value;
//! the §4.46a ammo-dependent restriction is not modelled.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const ROSTERS: [&str; 2] = [
    include_str!("../../../docs/data/ob-sample.md"),
    include_str!("../../../docs/data/ob-sample2.md"),
];
const ALIASES: &str = include_str!("../data/ob-aliases.tsv");

/// Ratings carried by an engine counter, at its full strength.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rating {
    pub strength: u8,
    pub morale: i8,
    pub aa: u8,
    /// Raw close-assault points, attacking: sum(TOE × published Assault off).
    pub raw_off: u16,
    /// Raw close-assault points, defending: sum(TOE × published Assault def).
    pub raw_def: u16,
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

/// Recompute every OB-backed counter in a scenario against the counters that
/// are on the map at the same time. Deployments and arrivals honour
/// withdrawals, so a parent does not lose rows to a brigade that arrives after
/// it has gone or only after it has been recalled. A later counter with the
/// same OB rows replaces the earlier counter on arrival. Ground counters with
/// no usable roster row take a peer average of the same side/size/type so they
/// stay on the TOE scale; air counters keep their aircraft-count placeholder.
pub fn apply_scenario(scenario: &mut crate::Scenario) {
    let t = table();
    let mut occurrences: Vec<(u32, crate::Side, String)> = Vec::new();
    for spec in &scenario.units {
        occurrences.push((1, spec.side, spec.name.clone()));
    }
    for (turn, spec) in &scenario.reinforcements {
        occurrences.push((*turn, spec.side, spec.name.clone()));
    }
    let max_turn = scenario
        .turn_horizon
        .max(occurrences.iter().map(|o| o.0).max().unwrap_or(1));

    let mut base: HashMap<String, Vec<Row>> = HashMap::new();
    for (_, _, name) in &occurrences {
        if base.contains_key(name) {
            continue;
        }
        let Some(alias) = t.aliases.get(name) else {
            continue;
        };
        if matches!(alias, Alias::Fallback) {
            continue;
        }
        if let Ok(rows) = t.select(alias) {
            base.insert(name.clone(), rows);
        }
    }
    let selection_keys: HashMap<String, String> = base
        .iter()
        .map(|(name, rows)| (name.clone(), selection_key(rows)))
        .collect();

    // Equal selections are the same formation twice. When a later counter
    // arrives while another is on the map, the arrival replaces it.
    let mut withdrawals = scenario.rules.withdrawals.clone();
    let mut replacement_withdrawals: Vec<crate::campaign::Withdrawal> = Vec::new();
    let mut active: Vec<(crate::Side, String)> = Vec::new();
    for turn in 1..=max_turn {
        let due: Vec<crate::campaign::Withdrawal> =
            withdrawals.iter().filter(|w| w.turn == turn).cloned().collect();
        for w in due {
            if let Some(pos) = active
                .iter()
                .position(|(s, n)| *s == w.side && *n == w.name)
            {
                active.remove(pos);
            }
        }
        for (_, side, name) in occurrences.iter().filter(|o| o.0 == turn) {
            if let Some(key) = selection_keys.get(name) {
                if let Some(pos) = active.iter().position(|(s, n)| {
                    *s == *side && n != name && selection_keys.get(n) == Some(key)
                }) {
                    let old = active[pos].1.clone();
                    let w = crate::campaign::Withdrawal {
                        turn,
                        side: *side,
                        name: old.clone(),
                    };
                    replacement_withdrawals.push(w.clone());
                    withdrawals.push(w);
                    active.remove(pos);
                }
            }
            active.push((*side, name.clone()));
        }
    }
    if !replacement_withdrawals.is_empty() {
        scenario.rules.withdrawals.extend(replacement_withdrawals);
        scenario.rules.withdrawals.sort_by_key(|w| w.turn);
    }

    // Snapshot the active roster before and after each turn's arrivals.
    let mut active_before: HashMap<u32, Vec<(crate::Side, String)>> = HashMap::new();
    let mut active_at: HashMap<u32, Vec<(crate::Side, String)>> = HashMap::new();
    active.clear();
    for turn in 1..=max_turn {
        let due: Vec<crate::campaign::Withdrawal> =
            withdrawals.iter().filter(|w| w.turn == turn).cloned().collect();
        for w in due {
            if let Some(pos) = active
                .iter()
                .position(|(s, n)| *s == w.side && *n == w.name)
            {
                active.remove(pos);
            }
        }
        let mut arrived = false;
        if occurrences.iter().any(|o| o.0 == turn) {
            active_before.insert(turn, active.clone());
        }
        for (_, side, name) in occurrences.iter().filter(|o| o.0 == turn) {
            active.push((*side, name.clone()));
            arrived = true;
        }
        if arrived {
            active_at.insert(turn, active.clone());
        }
    }

    let mut resolved: Vec<(crate::Side, crate::unit::Organization, crate::UnitType, Rating)> =
        Vec::new();
    let mut splits: Vec<crate::campaign::ObSplit> = Vec::new();
    for spec in &mut scenario.units {
        if let Some(r) = resolve_spec(spec, 1, &active_at, &base) {
            resolved.push((spec.side, spec.organization, spec.kind, r));
        }
    }
    for (turn, spec) in &mut scenario.reinforcements {
        let parent = split_parent_for(&spec.name, spec.side, *turn, &active_before, &base);
        if let Some(r) = resolve_spec(spec, *turn, &active_at, &base) {
            resolved.push((spec.side, spec.organization, spec.kind, r));
            if let Some(parent) = parent {
                splits.push(crate::campaign::ObSplit {
                    turn: *turn,
                    side: spec.side,
                    parent,
                    child: spec.name.clone(),
                    strength: r.strength,
                    aa: r.aa,
                    raw_off: r.raw_off,
                    raw_def: r.raw_def,
                });
            }
        }
    }
    scenario.rules.ob_splits.extend(splits);
    scenario.rules.ob_splits.sort_by_key(|s| s.turn);

    // Ground fallbacks are placed on the same TOE scale from resolved peers.
    for spec in &mut scenario.units {
        if !is_resolved_occurrence(&spec.name, 1, &active_at, &base) {
            if spec.kind != crate::UnitType::Air {
                if let Some(r) = estimate_fallback(spec, &resolved) {
                    apply_rating(spec, r);
                }
            }
        }
    }
    for (turn, spec) in &mut scenario.reinforcements {
        if !is_resolved_occurrence(&spec.name, *turn, &active_at, &base) {
            if spec.kind != crate::UnitType::Air {
                if let Some(r) = estimate_fallback(spec, &resolved) {
                    apply_rating(spec, r);
                }
            }
        }
    }
}

fn selection_key(rows: &[Row]) -> String {
    let mut names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    names.sort_unstable();
    names.join("\0")
}

fn split_parent_for(
    name: &str,
    side: crate::Side,
    turn: u32,
    active_before: &HashMap<u32, Vec<(crate::Side, String)>>,
    base: &HashMap<String, Vec<Row>>,
) -> Option<String> {
    let own = base.get(name)?;
    let own_names: HashSet<&str> = own.iter().map(|r| r.name.as_str()).collect();
    let active = active_before.get(&turn)?;
    active.iter().find_map(|(peer_side, peer_name)| {
        if *peer_side != side || peer_name == name {
            return None;
        }
        let peer = base.get(peer_name)?;
        if peer.len() <= own.len() {
            return None;
        }
        let peer_names: HashSet<&str> = peer.iter().map(|r| r.name.as_str()).collect();
        own_names
            .is_subset(&peer_names)
            .then(|| peer_name.clone())
    })
}

fn resolve_spec(
    spec: &mut crate::scenario::UnitSpec,
    turn: u32,
    active_at: &HashMap<u32, Vec<(crate::Side, String)>>,
    base: &HashMap<String, Vec<Row>>,
) -> Option<Rating> {
    let rows = selected_rows(&spec.name, spec.side, turn, active_at, base)?;
    let r = aggregate(&rows)?;
    apply_rating(spec, r);
    Some(r)
}

fn is_resolved_occurrence(
    name: &str,
    turn: u32,
    active_at: &HashMap<u32, Vec<(crate::Side, String)>>,
    base: &HashMap<String, Vec<Row>>,
) -> bool {
    active_at
        .get(&turn)
        .and_then(|active| {
            active
                .iter()
                .find(|(_, n)| n == name)
                .map(|(side, _)| *side)
        })
        .and_then(|side| selected_rows(name, side, turn, active_at, base))
        .is_some()
}

fn selected_rows(
    name: &str,
    side: crate::Side,
    turn: u32,
    active_at: &HashMap<u32, Vec<(crate::Side, String)>>,
    base: &HashMap<String, Vec<Row>>,
) -> Option<Vec<Row>> {
    let own = base.get(name)?;
    if own.is_empty() {
        return None;
    }
    let active = active_at.get(&turn)?;
    let own_names: HashSet<&str> = own.iter().map(|r| r.name.as_str()).collect();
    let mut drop: HashSet<&str> = HashSet::new();
    for (peer_side, peer_name) in active {
        if *peer_side != side || peer_name == name {
            continue;
        }
        let Some(peer) = base.get(peer_name) else {
            continue;
        };
        let peer_names: HashSet<&str> = peer.iter().map(|r| r.name.as_str()).collect();
        let shared: Vec<&str> = own_names.intersection(&peer_names).copied().collect();
        if shared.is_empty() {
            continue;
        }
        if peer.len() < own.len() {
            drop.extend(shared);
        } else if peer.len() == own.len() && name > peer_name.as_str() {
            // Equal selections should already be replacements; if two initial
            // counters match, the earlier name owns the rows.
            drop.extend(shared);
        }
    }
    let kept: Vec<Row> = own
        .iter()
        .filter(|r| !drop.contains(r.name.as_str()))
        .cloned()
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept)
    }
}

fn apply_rating(spec: &mut crate::scenario::UnitSpec, r: Rating) {
    spec.strength = r.strength;
    spec.morale = r.morale;
    spec.aa = r.aa;
    spec.raw_off = r.raw_off;
    spec.raw_def = r.raw_def;
}

fn estimate_fallback(
    spec: &crate::scenario::UnitSpec,
    pool: &[(crate::Side, crate::unit::Organization, crate::UnitType, Rating)],
) -> Option<Rating> {
    let pick = |filter: &dyn Fn(&(crate::Side, crate::unit::Organization, crate::UnitType, Rating)) -> bool| {
        let rows: Vec<Rating> = pool.iter().filter(|p| filter(p)).map(|p| p.3).collect();
        mean_rating(&rows)
    };
    pick(&|p| {
        p.0 == spec.side && p.1 == spec.organization && p.2 == spec.kind
    })
    .or_else(|| pick(&|p| p.0 == spec.side && p.2 == spec.kind))
    .or_else(|| pick(&|p| p.1 == spec.organization && p.2 == spec.kind))
    .or_else(|| pick(&|p| p.0 == spec.side))
    .or_else(|| pick(&|_| true))
}

fn mean_rating(rows: &[Rating]) -> Option<Rating> {
    if rows.is_empty() {
        return None;
    }
    let n = rows.len() as i64;
    let sum_strength: i64 = rows.iter().map(|r| i64::from(r.strength)).sum();
    let sum_morale: i64 = rows.iter().map(|r| i64::from(r.morale)).sum();
    let sum_aa: i64 = rows.iter().map(|r| i64::from(r.aa)).sum();
    let sum_off: i64 = rows.iter().map(|r| i64::from(r.raw_off)).sum();
    let sum_def: i64 = rows.iter().map(|r| i64::from(r.raw_def)).sum();
    Some(Rating {
        strength: round_div(sum_strength, n).clamp(1, i64::from(u8::MAX)) as u8,
        morale: round_div(sum_morale, n) as i8,
        aa: round_div(sum_aa, n).clamp(0, i64::from(u8::MAX)) as u8,
        raw_off: round_div(sum_off, n).clamp(0, i64::from(u16::MAX)) as u16,
        raw_def: round_div(sum_def, n).clamp(0, i64::from(u16::MAX)) as u16,
    })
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
    let kind = get("Type");
    Some(Row {
        group: group.to_string(),
        name: get("Unit").to_string(),
        parent: parent.to_string(),
        kind: kind.to_string(),
        toe: toe_vec.iter().sum(),
        raw_off: dot(&toe_vec, &off_vec),
        raw_def: dot(&toe_vec, &def_vec),
        // Tank/infantry/recce/HQ AA only fires at fighters, strafing and
        // dive-bombers; the engine's bombing mission sees flak-capable rows.
        aa: if kind.contains("AA") || kind == "Artillery" {
            dot(&toe_vec, &aa_vec)
        } else {
            0
        },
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
        raw_off: raw_off.min(u32::from(u16::MAX)) as u16,
        raw_def: raw_def.min(u32::from(u16::MAX)) as u16,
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
                aa: 0,
                raw_off: 125,
                raw_def: 143,
            }
        );
        let fourth_indian = formation("4th Indian Division").expect("4th Indian Division");
        assert_eq!(fourth_indian.strength, 80);
        assert_eq!(fourth_indian.morale, 1);
        assert_eq!(fourth_indian.aa, 0);
        assert_eq!((fourth_indian.raw_off, fourth_indian.raw_def), (76, 144));

        let ariete = formation("132nd Ariete Division").expect("Ariete");
        assert_eq!(ariete.strength, 71);
        assert_eq!(ariete.morale, 1);
    }

    #[test]
    fn a_brigade_is_built_from_its_own_slice_not_the_whole_division() {
        let brigade = formation("7th Armoured Bde").expect("7th Armoured Bde");
        let division = formation("7th Armoured Division").expect("7th Armoured Division");
        assert!(brigade.strength < division.strength);
        assert_eq!(brigade.strength, 15);
        assert_eq!(brigade.aa, 0);
        assert_eq!((brigade.raw_off, brigade.raw_def), (45, 45));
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
    fn active_sub_unit_is_removed_from_its_parent() {
        let scenario = crate::Scenario::by_id("crusader").expect("crusader");
        let division = scenario
            .units
            .iter()
            .find(|u| u.name == "15th Panzer Division")
            .expect("15th Panzer Division");
        assert!(division.strength < formation("15th Panzer Division").unwrap().strength);
        let support = scenario
            .units
            .iter()
            .find(|u| u.name == "7th Support Group")
            .expect("7th Support Group");
        assert!(support.strength < formation("7th Support Group").unwrap().strength);
    }

    #[test]
    fn non_concurrent_sub_unit_does_not_shrink_its_parent() {
        let campaign = crate::Scenario::by_id("campaign").expect("campaign");
        let fourth = campaign
            .units
            .iter()
            .find(|u| u.name == "4th Indian Division")
            .expect("4th Indian Division");
        assert_eq!(fourth.strength, formation("4th Indian Division").unwrap().strength);
        let sixth = campaign
            .units
            .iter()
            .find(|u| u.name == "6th Australian Division")
            .expect("6th Australian Division");
        assert_eq!(
            sixth.strength,
            formation("6th Australian Division").unwrap().strength
        );
        assert!(campaign.rules.ob_splits.iter().any(|s| {
            s.turn == 9
                && s.parent == "6th Australian Division"
                && s.child == "19th Australian Bde"
        }));
        let ninth = campaign
            .reinforcements
            .iter()
            .find(|(t, u)| *t == 86 && u.name == "9th Australian Division")
            .map(|(_, u)| u)
            .expect("9th Australian Division arrival");
        assert_eq!(
            ninth.strength,
            formation("9th Australian Division").unwrap().strength
        );
        for id in ["campaign", "graziani", "compass-full"] {
            let scenario = crate::Scenario::by_id(id).unwrap();
            let second_nz = scenario
                .units
                .iter()
                .find(|u| u.name == "2nd NZ Division")
                .unwrap_or_else(|| panic!("{id}: 2nd NZ Division"));
            assert_eq!(
                second_nz.strength,
                formation("2nd NZ Division").unwrap().strength,
                "{id}: initial NZ division is not shrunken by later brigades"
            );
        }
    }

    #[test]
    fn equal_selections_never_share_a_turn() {
        let t = table();
        for id in scenario_ids() {
            let scenario = crate::Scenario::by_id(id).expect(id);
            let mut base: HashMap<String, String> = HashMap::new();
            for spec in scenario
                .units
                .iter()
                .chain(scenario.reinforcements.iter().map(|(_, s)| s))
            {
                if base.contains_key(&spec.name) {
                    continue;
                }
                if let Some(alias) = t.aliases.get(&spec.name) {
                    if !matches!(alias, Alias::Fallback) {
                        if let Ok(rows) = t.select(alias) {
                            base.insert(spec.name.clone(), selection_key(&rows));
                        }
                    }
                }
            }
            let mut occurrences: Vec<(u32, crate::Side, String)> = Vec::new();
            for spec in &scenario.units {
                occurrences.push((1, spec.side, spec.name.clone()));
            }
            for (turn, spec) in &scenario.reinforcements {
                occurrences.push((*turn, spec.side, spec.name.clone()));
            }
            let max_turn = scenario
                .turn_horizon
                .max(occurrences.iter().map(|o| o.0).max().unwrap_or(1));
            let mut active: Vec<(crate::Side, String)> = Vec::new();
            for turn in 1..=max_turn {
                for w in scenario.rules.withdrawals.iter().filter(|w| w.turn == turn) {
                    if let Some(pos) = active
                        .iter()
                        .position(|(s, n)| *s == w.side && *n == w.name)
                    {
                        active.remove(pos);
                    }
                }
                for (_, side, name) in occurrences.iter().filter(|o| o.0 == turn) {
                    if let Some(key) = base.get(name) {
                        if let Some(other) = active.iter().find(|(s, n)| {
                            *s == *side && n != name && base.get(n) == Some(key)
                        }) {
                            panic!(
                                "{id} turn {turn}: {name} and {} share the same OB selection",
                                other.1
                            );
                        }
                    }
                    active.push((*side, name.clone()));
                }
            }
        }
    }

    #[test]
    fn equal_selection_replaces_the_earlier_counter() {
        let scenario = crate::default_scenario();
        assert!(scenario
            .rules
            .withdrawals
            .iter()
            .any(|w| w.turn == 3 && w.side == crate::Side::Axis && w.name == "21st Panzer Division"));
        assert_eq!(
            scenario
                .units
                .iter()
                .find(|u| u.name == "21st Panzer Division")
                .unwrap()
                .strength,
            formation("21st Panzer Division").unwrap().strength
        );
    }

    #[test]
    fn aa_counts_only_flak_capable_rows() {
        let seventh = formation("7th Armoured Division").unwrap();
        assert_eq!(seventh.aa, 0, "tank AA does not fire at bombing missions");
        let fifth_light = formation("5th Light Division").unwrap();
        assert!(fifth_light.aa > 0, "flak battalions contribute AA");
    }

    #[test]
    fn fallback_ground_counters_are_placed_on_the_toe_scale() {
        let scenario = crate::default_scenario();
        let fallback = scenario
            .units
            .iter()
            .find(|u| u.name == "10th Army Infantry")
            .expect("10th Army Infantry counter");
        assert!(formation("10th Army Infantry").is_none());
        assert!(fallback.strength > 20, "ground fallback uses peer TOE: {}", fallback.strength);
        assert!(fallback.raw_off > 0 && fallback.raw_def > 0);
        let air = scenario
            .units
            .iter()
            .find(|u| u.name == "RAF No.202 Group")
            .expect("air counter");
        assert_eq!(air.strength, 12, "air keeps its aircraft-count placeholder");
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
        assert_eq!(seventh.aa, 0);
        assert_eq!((seventh.raw_off, seventh.raw_def), (125, 143));
    }
}
