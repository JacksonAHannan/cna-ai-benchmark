//! Game state and turn sequencing. The engine owns all mutation; agents only
//! submit [`Action`]s via [`GameState::apply`].

use crate::action::TruckAssignment;
use crate::campaign::CampaignRules;
use crate::charts::{DUMP_MAXIMA, FUEL_POINTS_PER_TON, TRUCK_CAPACITY};
use crate::events::{Event, EventLog};
use crate::map::{Hex, Map, Terrain};
use crate::rng::Rng;
use crate::scenario::{Scenario, UnitSpec};
use crate::side::Side;
use crate::unit::{SupplyShortageReason, SupplyStatus, Unit, UnitId, UnitType};
use crate::victory::{Outcome, VictoryReason};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Phase {
    Supply,
    Attrition,
    Movement,
    Combat,
    Air,
    RearArea,
    GameOver,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameState {
    /// Stable scenario id — what a replay needs to reconstruct the game.
    pub scenario_id: String,
    pub scenario_name: String,
    pub turn_horizon: u32,
    pub start_year: u32,
    pub start_month: u32,
    pub seed: u64,
    pub map: Map,
    pub units: HashMap<UnitId, Unit>,
    pub turn: u32,
    pub stage: u8,
    pub phase: Phase,
    pub active: Side,
    pub(crate) first_this_turn: Side,
    pub winner: Option<Side>,
    pub game_over: bool,
    pub log: EventLog,
    pub(crate) rng: Rng,
    pub(crate) next_unit_id: UnitId,
    /// Hexes revealed by air reconnaissance (persistent strategic picture).
    pub(crate) recon: HashMap<Side, HashSet<Hex>>,
    /// Port efficiency levels lost (or, for a plain supply dump, capacity
    /// points lost). A port heals one level per undamaged Operations Stage.
    pub(crate) depot_damage: HashMap<Hex, u32>,
    /// Ports bombed during the current Operations Stage; they do not heal at
    /// its end.
    #[serde(default)]
    pub(crate) depot_bombed_stage: HashSet<Hex>,
    pub(crate) axis_convoy: u32,
    /// Fuel Points in this week's Axis convoy.
    pub(crate) axis_convoy_fuel: u32,
    /// Standing Axis order: percent of convoy tonnage loaded as fuel.
    pub(crate) fuel_percent: u8,
    /// Fuel Points held per depot; `depot_stock` holds everything else.
    pub(crate) fuel_stock: HashMap<Hex, u32>,
    /// The side each depot currently supplies. The map keeps the starting
    /// owner, so a captured port can be handed back and the scenario stays the
    /// same for every game reconstructed from it.
    #[serde(default)]
    pub(crate) depot_owners: HashMap<Hex, Side>,
    pub(crate) depot_stock: HashMap<Hex, u32>,
    /// Forward supply dumps built by the sides. Map depots keep their printed
    /// owners in `depot_owners`/the map; these are player-built and disappear when
    /// the enemy overruns their hex. Stock lives in `depot_stock`.
    #[serde(default)]
    pub(crate) forward_dumps: HashMap<Hex, ForwardDump>,
    /// Each side's standing supply priority. Units are fed in list order;
    /// units left out go short.
    #[serde(default)]
    pub(crate) supply_orders: HashMap<Side, Vec<UnitId>>,
    /// Each side's standing truck point assignments: formations and depot
    /// routes, with the points each can draw on in a supply phase.
    #[serde(default)]
    pub(crate) truck_assignments: HashMap<Side, Vec<TruckAssignment>>,
    /// This week's shortage report per side, filled in with costs by attrition.
    #[serde(default)]
    pub(crate) supply_shortages: HashMap<Side, Vec<SupplyShortage>>,
    pub(crate) trucks: HashMap<Side, u32>,
    /// The week's truck allowance per side, from the scenario's printed lorries.
    pub(crate) truck_pool: [(Side, u32); 2],
    pub(crate) reinforcements: Vec<(u32, UnitSpec)>,
    /// The standing intent each unit is executing, as the side that owns it wrote
    /// it. Ordered by unit id so the observation is byte-identical across runs.
    pub(crate) plans: BTreeMap<UnitId, Plan>,
    /// The scenario's own rules beyond the engine's defaults.
    #[serde(default)]
    pub(crate) rules: CampaignRules,
    /// Consecutive stage ends at which the Axis held every Delta city hex.
    #[serde(default)]
    pub(crate) city_stages: u8,
    /// Static terrain reach from each depot, keyed by (depot, budget). The map
    /// never changes during a game, so the costly per-phase Dijkstra is shared
    /// by supply, attrition, observations and forecasts.
    #[serde(skip)]
    pub(crate) reach_cache: ReachCache,
}

type ReachMap = HashMap<Hex, u32>;
type ReachCache = Arc<Mutex<HashMap<(Hex, u32), Arc<ReachMap>>>>;

/// A player-built forward supply dump. Unlike a map port it is not replenished
/// weekly; stock arrives only through `stockDump` and is lost if the dump is
/// overrun.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardDump {
    pub side: Side,
    pub capacity: u32,
}

/// One unit that went short in a supply phase, why, and what the week cost it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplyShortage {
    pub unit: UnitId,
    pub name: String,
    pub reason: SupplyShortageReason,
    /// Supplies the unit needed and did not get.
    pub demand: u32,
    /// Water points lost when the week's attrition ran.
    #[serde(default)]
    pub water_lost: u32,
    /// Strength steps lost when the week's attrition ran.
    #[serde(default)]
    pub strength_lost: u32,
}

/// One unit's outcome in a supply allocation pass.
struct SupplyDecision {
    unit: UnitId,
    name: String,
    supplied: bool,
    by_truck: bool,
    reason: Option<SupplyShortageReason>,
    demand: u32,
    /// Fuel Points delivered into the unit's tanks.
    fuel: u32,
}

/// What a supply phase leaves behind in the depots and the truck pool.
struct Allocation {
    decisions: Vec<SupplyDecision>,
    stocks: HashMap<Hex, u32>,
    fuel_stocks: HashMap<Hex, u32>,
    trucks: u32,
}

/// Convoy fuel share until the Axis player orders otherwise.
pub const DEFAULT_FUEL_PERCENT: u8 = 50;

/// A unit's standing intent. It is the model's own sentence about what it is doing,
/// not the engine's guess: the engine only remembers it, echoes it, and points the
/// move menu at it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub goal: Hex,
    #[serde(default)]
    pub note: Option<String>,
    /// The week it was written, so a stale plan is visible as stale.
    pub turn: u32,
}

/// Supply reach, in truck CP.
///
/// The rulebook puts no radius on a depot — delivery is physical (§49.15-18,
/// 50.15-17, 51.12-17): cargo has to be hauled to the consumer's hex by truck,
/// rail or aircraft. The only numbers it puts on a supply route are in the
/// victory clauses, which require a side to trace "≤ 60 truck CP" (Commonwealth)
/// or "≤ 90" (Axis) to be considered supplied to the Delta or to Alexandria.
/// Those are the haul budgets here, and terrain costs are the ones movement
/// already uses, so a hex of desert costs a truck the same 4 CP it costs a tank.
///
/// It replaces a flat 4-hex off-road / 12-hex truck range, which starved every
/// deployment fought away from the coast road — which, in this theatre, is all of
/// them — and a unit that runs dry cannot move to reach supply, so the board
/// froze one hex at a time.
const SUPPLY_ROUTE_CP: [(Side, u32); 2] = [(Side::Allied, 60), (Side::Axis, 90)];

/// How far a unit is fed without a lorry being spent on it: the depot's own
/// delivery, or the unit's attached first-line transport. 16 CP is four hexes of
/// desert for a motorized column, which is the radius the engine used before it
/// had a haul budget at all. Beyond that the cargo has to be carried, so it
/// costs a truck point — and a side with no lorries left is as far as its depots
/// reach, no further.
const FOOT_HAUL_CP: u32 = 16;
/// Per-side truck points a week, when the scenario does not print its own totals
/// (§54). Scenarios transcribed from the rulebook carry the printed lorry counts.
const TRUCK_POOL: [(Side, u32); 2] = [(Side::Allied, 6), (Side::Axis, 4)];
/// Operations Stages in a Game-Turn of one week.
const STAGES_PER_WEEK: u32 = 3;

/// The assignment a truck-delivered unit spends: its own formation assignment
/// first, then a route assignment from the depot it draws on.
fn truck_credit(
    credits: &[(Option<UnitId>, Option<Hex>, u32)],
    unit: UnitId,
    depot: Hex,
) -> Option<usize> {
    if let Some(index) = credits
        .iter()
        .position(|(target, _, left)| *left > 0 && *target == Some(unit))
    {
        return Some(index);
    }
    credits
        .iter()
        .position(|(_, route, left)| *left > 0 && *route == Some(depot))
}

impl GameState {
    pub fn new(scenario: Scenario, seed: u64) -> Self {
        // A scenario transcribed from the print carries that print's lorry count;
        // the reduced scenarios fall back to the engine's own allowance.
        let pool: [(Side, u32); 2] = if scenario.trucks.iter().any(|(_, n)| *n > 0) {
            [
                (Side::Allied, scenario.trucks.iter().filter(|(s, _)| *s == Side::Allied).map(|(_, n)| *n).sum()),
                (Side::Axis, scenario.trucks.iter().filter(|(s, _)| *s == Side::Axis).map(|(_, n)| *n).sum()),
            ]
        } else {
            TRUCK_POOL
        };
        let mut units = HashMap::new();
        let mut next_id: UnitId = 1;
        for spec in &scenario.units {
            let hex = Hex::from_offset(spec.row, spec.col);
            let unit = Unit::rated(
                next_id,
                &spec.name,
                spec.side,
                spec.nationality,
                spec.kind,
                spec.strength,
                spec.organization,
                spec.morale,
                spec.aa,
                spec.raw_off,
                spec.raw_def,
                hex,
            )
            .with_fuel_rate(spec.fuel_rate);
            units.insert(next_id, unit);
            next_id += 1;
        }

        let mut rng = Rng::new(seed);
        let first = if rng.below(2) == 0 {
            Side::Allied
        } else {
            Side::Axis
        };

        let depot_owners = scenario
            .map
            .depots
            .iter()
            .filter_map(|&hex| {
                scenario
                    .map
                    .get(hex)
                    .and_then(|m| m.site.as_ref())
                    .and_then(|s| s.depot())
                    .map(|(side, _, _)| (hex, side))
            })
            .collect();

        let mut state = GameState {
            scenario_id: scenario.id,
            scenario_name: scenario.name,
            turn_horizon: scenario.turn_horizon,
            start_year: scenario.start_year,
            start_month: scenario.start_month,
            seed,
            map: scenario.map,
            units,
            turn: 1,
            stage: 1,
            phase: Phase::Supply,
            active: first,
            first_this_turn: first,
            winner: None,
            game_over: false,
            log: EventLog::default(),
            rng,
            next_unit_id: next_id,
            recon: HashMap::from([
                (Side::Allied, HashSet::new()),
                (Side::Axis, HashSet::new()),
            ]),
            depot_damage: HashMap::new(),
            depot_bombed_stage: HashSet::new(),
            axis_convoy: 0,
            axis_convoy_fuel: 0,
            fuel_percent: DEFAULT_FUEL_PERCENT,
            fuel_stock: HashMap::new(),
            depot_owners,
            forward_dumps: HashMap::new(),
            depot_stock: HashMap::new(),
            supply_orders: HashMap::new(),
            truck_assignments: HashMap::new(),
            supply_shortages: HashMap::new(),
            trucks: HashMap::from(pool),
            truck_pool: pool,
            reinforcements: scenario.reinforcements,
            plans: BTreeMap::new(),
            rules: scenario.rules,
            city_stages: 0,
            reach_cache: Arc::new(Mutex::new(HashMap::new())),
        };

        state.log.push(Event::GameStart {
            scenario: state.scenario_name.clone(),
            seed,
            turn_horizon: state.turn_horizon,
        });
        state.begin_week();
        state
    }

    // ---- turn sequencing (also called from rules on EndTurn) ----

    fn roll_first(&mut self) -> Side {
        if self.rng.below(2) == 0 {
            Side::Allied
        } else {
            Side::Axis
        }
    }

    /// Start a new Game-Turn (week): initiative, weekly supply and attrition
    /// for both sides, reinforcements, then the first Operations Stage. New
    /// arrivals land after supply with their own stocks; they are not added to
    /// the supply order, so the side must list them before their first weekly
    /// supply phase.
    pub(crate) fn begin_week(&mut self) {
        self.withdraw_formations();
        self.prune_truck_assignments();
        self.stage = 1;
        self.first_this_turn = self.roll_first();
        let (year, month) = self.current_month();
        let tons = crate::charts::monthly_tonnage(year, month, self.rng.between(1, 6) as u8)
            .unwrap_or(0);
        // Monthly tonnage to weekly supply points at 1 point ≈ 1 ton. The old
        // ÷500 reduced the arriving tonnage but not what units consume (4 stores
        // per unit per week, 1-2 water, plus fuel and ammo top-ups), so depot
        // stock came out an order of magnitude below demand: every Axis unit was
        // OutOfSupply on week 1, water drained to zero, and a waterless unit
        // cannot move — the board froze while the models passed their turns.
        (self.axis_convoy, self.axis_convoy_fuel) = self.load_convoy(tons / 4);
        self.log.push(Event::Convoy {
            turn: self.turn,
            tons,
            fuel_percent: self.fuel_percent,
        });
        self.replenish_depots();
        for (s, n) in self.truck_pool {
            self.trucks.insert(s, n);
        }
        self.log.push(Event::TurnStart {
            turn: self.turn,
            side: self.first_this_turn,
        });
        for side in [Side::Allied, Side::Axis] {
            self.active = side;
            // The opening week deploys with full stocks and no previous supply
            // order to apply. Attrition is the price of a week without supply,
            // and the opening week has no previous week: charging it on turn 1
            // punished a scenario's own deployment before either player moved.
            if self.turn > 1 {
                self.run_supply();
                self.weekly_attrition();
            } else {
                self.supply_shortages.insert(side, Vec::new());
            }
        }
        self.place_reinforcements();
        self.active = self.first_this_turn;
        self.reset_stage();
        self.phase = Phase::Movement;
    }

    pub(crate) fn end_side_turn(&mut self) {
        self.log.push(Event::TurnEnd {
            turn: self.turn,
            side: self.active,
        });
        if self.check_elimination() {
            return;
        }
        self.capture_depots();
        if self.active == self.first_this_turn.other() {
            self.recover_ports();
            if let Some(outcome) = self.automatic_victory() {
                self.finish(outcome);
                return;
            }
            // Both sides have acted this Operations Stage.
            if self.stage >= 3 {
                if self.turn >= self.turn_horizon {
                    self.resolve_horizon();
                    return;
                }
                self.turn += 1;
                self.begin_week();
            } else {
                self.stage += 1;
                self.first_this_turn = self.roll_first();
                self.active = self.first_this_turn;
                self.reset_stage();
            }
        } else {
            self.active = self.first_this_turn.other();
            self.reset_stage();
        }
    }

    fn place_reinforcements(&mut self) {
        let mut to_place = Vec::new();
        let mut remaining = Vec::new();
        for (turn, spec) in std::mem::take(&mut self.reinforcements) {
            if turn <= self.turn {
                to_place.push(spec);
            } else {
                remaining.push((turn, spec));
            }
        }
        self.reinforcements = remaining;

        for spec in to_place {
            let hex = self.arrival_hex(Hex::from_offset(spec.row, spec.col));
            let id = self.next_unit_id;
            self.next_unit_id += 1;
            let splits: Vec<crate::campaign::ObSplit> = self
                .rules
                .ob_splits
                .iter()
                .filter(|s| {
                    s.turn == self.turn && s.side == spec.side && s.child == spec.name
                })
                .cloned()
                .collect();
            let mut overlap_max: u32 = 0;
            let mut overlap_current: u32 = 0;
            let mut detached = Vec::new();
            let mut eliminated_parents = Vec::new();
            for split in splits {
                let Some((parent_id, parent)) = self.units.iter_mut().find(|(_, u)| {
                    !u.eliminated() && u.side == split.side && u.name == split.parent
                }) else {
                    continue;
                };
                let parent_id = *parent_id;
                let removed_max = u32::from(split.strength).min(u32::from(parent.max_strength));
                let moved = if parent.max_strength > 0 {
                    let scaled = (u32::from(parent.strength) * removed_max
                        + u32::from(parent.max_strength) / 2)
                        / u32::from(parent.max_strength);
                    scaled.min(u32::from(parent.strength))
                } else {
                    0
                };
                parent.max_strength -= removed_max as u8;
                parent.strength -= moved as u8;
                parent.fuel_rate = parent.fuel_rate.saturating_sub(split.fuel_rate);
                parent.sync_fuel();
                parent.raw_off = parent.raw_off.saturating_sub(split.raw_off);
                parent.raw_def = parent.raw_def.saturating_sub(split.raw_def);
                parent.aa = parent.aa.saturating_sub(split.aa);
                overlap_max += removed_max;
                overlap_current += moved;
                detached.push((
                    parent_id,
                    parent.name.clone(),
                    moved as u8,
                    removed_max as u8,
                ));
                if parent.strength == 0 && !eliminated_parents.contains(&parent_id) {
                    eliminated_parents.push(parent_id);
                }
            }
            for (parent_id, parent_name, strength, max_strength) in detached {
                self.log.push(Event::Detached {
                    turn: self.turn,
                    parent: parent_id,
                    parent_name,
                    child: id,
                    child_name: spec.name.clone(),
                    strength,
                    max_strength,
                });
            }
            for parent_id in eliminated_parents {
                self.eliminate_unit(parent_id, "OB split");
            }
            let child_strength = {
                let full = u32::from(spec.strength);
                let detached_full = overlap_max.min(full);
                (full - detached_full + overlap_current).min(full) as u8
            };
            let mut unit = Unit::rated(
                id,
                &spec.name,
                spec.side,
                spec.nationality,
                spec.kind,
                spec.strength,
                spec.organization,
                spec.morale,
                spec.aa,
                spec.raw_off,
                spec.raw_def,
                hex,
            );
            unit = unit.with_fuel_rate(spec.fuel_rate);
            unit.strength = child_strength;
            unit.refill_tanks();
            self.log.push(Event::Reinforcement {
                turn: self.turn,
                unit: id,
                name: unit.name.clone(),
                side: unit.side,
                kind: unit.kind,
                strength: unit.strength,
                max_strength: unit.max_strength,
                hex,
            });
            self.units.insert(id, unit);
        }
    }

    // ---- supply ----

    /// The side a depot currently supplies. Falls back to the map's starting
    /// owner so states saved before owners were tracked still load.
    pub fn depot_owner(&self, hex: Hex) -> Option<Side> {
        if let Some(dump) = self.forward_dumps.get(&hex) {
            return Some(dump.side);
        }
        if let Some(&side) = self.depot_owners.get(&hex) {
            return Some(side);
        }
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .and_then(|s| s.depot())
            .map(|(side, _, _)| side)
    }

    /// Whether `hex` is a player-built forward dump.
    pub fn is_forward_dump(&self, hex: Hex) -> bool {
        self.forward_dumps.contains_key(&hex)
    }

    /// Forward dumps, sorted by hex for deterministic observations and digests.
    pub fn forward_dumps(&self) -> Vec<(Hex, Side)> {
        let mut dumps: Vec<(Hex, Side)> = self
            .forward_dumps
            .iter()
            .map(|(&hex, dump)| (hex, dump.side))
            .collect();
        dumps.sort_by_key(|(hex, _)| (hex.r, hex.q));
        dumps
    }

    /// A depot's display name: its printed name on the map, or "Forward dump".
    pub fn depot_name(&self, hex: Hex) -> Option<String> {
        if self.map.get(hex).and_then(|m| m.site.as_ref()).and_then(|s| s.depot()).is_some() {
            return self
                .map
                .get(hex)
                .and_then(|m| m.site.as_ref())
                .and_then(|s| s.depot())
                .map(|(_, name, _)| name.to_string());
        }
        self.is_forward_dump(hex).then(|| "Forward dump".to_string())
    }

    /// Depots currently supplying `side`, map depots first in map order, then
    /// forward dumps in hex order.
    pub fn depots_of(&self, side: Side) -> Vec<Hex> {
        let mut depots: Vec<Hex> = self
            .map
            .depots
            .iter()
            .copied()
            .filter(|&hex| self.depot_owner(hex) == Some(side))
            .collect();
        depots.extend(
            self.forward_dumps()
                .into_iter()
                .filter(|(_, dump_side)| *dump_side == side)
                .map(|(hex, _)| hex),
        );
        depots
    }

    /// A depot's listed maximum weekly capacity, before damage or efficiency.
    pub fn depot_capacity(&self, hex: Hex) -> u32 {
        if let Some(dump) = self.forward_dumps.get(&hex) {
            return dump.capacity;
        }
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .and_then(|s| s.depot())
            .map(|(_, _, capacity)| capacity)
            .unwrap_or(0)
    }

    /// The published maximum efficiency of a port; 0 for a plain supply dump
    /// (including every forward dump).
    pub fn depot_max_efficiency(&self, hex: Hex) -> u32 {
        if self.forward_dumps.contains_key(&hex) {
            return 0;
        }
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .map(|s| s.depot_max_efficiency())
            .unwrap_or(0)
    }

    /// Published §54.5 dump maxima, summed across ammo/fuel/stores/water points
    /// because the engine keeps one supply-point stock per depot.
    pub(crate) fn forward_dump_capacity(terrain: Terrain) -> u32 {
        match terrain {
            Terrain::MajorCity => u32::MAX,
            Terrain::Village => 14_500,
            _ => 8_500,
        }
    }

    /// Fuel Points a depot may hold: the §54 dump maximum for a forward dump,
    /// the port's tonnage otherwise.
    pub fn fuel_limit(&self, hex: Hex) -> u32 {
        if !self.is_forward_dump(hex) {
            return self.depot_limit(hex).saturating_mul(FUEL_POINTS_PER_TON);
        }
        let row = match self.map.get(hex).map(|cell| cell.terrain) {
            Some(Terrain::MajorCity) => 2,
            Some(Terrain::Village) => 0,
            _ => 1,
        };
        DUMP_MAXIMA[row][1]
    }

    /// A port's current efficiency level (0 for a non-port depot).
    pub fn depot_efficiency(&self, hex: Hex) -> u32 {
        let max = self.depot_max_efficiency(hex);
        if max == 0 {
            return max;
        }
        let damage = self.depot_damage.get(&hex).copied().unwrap_or(0);
        max.saturating_sub(damage.min(max))
    }

    /// Current weekly supply a depot can deliver. Ports scale by current/max
    /// efficiency (§55.3), rounding each Operations Stage's tonnage upward;
    /// plain dumps lose capacity points directly.
    pub fn depot_limit(&self, hex: Hex) -> u32 {
        let max_cap = self.depot_capacity(hex);
        let max_eff = self.depot_max_efficiency(hex);
        let damage = self.depot_damage.get(&hex).copied().unwrap_or(0);
        if max_eff == 0 {
            return max_cap.saturating_sub(damage);
        }
        let eff = max_eff.saturating_sub(damage.min(max_eff));
        let per_stage = max_cap / STAGES_PER_WEEK;
        let current_stage = (per_stage * eff + max_eff - 1) / max_eff;
        current_stage * STAGES_PER_WEEK
    }

    /// Bomb damage heals one efficiency level per undamaged Operations Stage
    /// (§55.3).
    fn recover_ports(&mut self) {
        let bombed = std::mem::take(&mut self.depot_bombed_stage);
        let ports: Vec<Hex> = self
            .map
            .depots
            .iter()
            .copied()
            .filter(|&d| self.depot_max_efficiency(d) > 0)
            .collect();
        for d in ports {
            if bombed.contains(&d) {
                continue;
            }
            if let Some(dmg) = self.depot_damage.get_mut(&d) {
                *dmg = dmg.saturating_sub(1);
            }
            if self.depot_damage.get(&d) == Some(&0) {
                self.depot_damage.remove(&d);
            }
        }
    }

    /// Map the 1-based Game-Turn to a (year, month), four weeks per month,
    /// starting from the scenario's calendar date.
    fn current_month(&self) -> (u32, u32) {
        let months_elapsed = self.turn.saturating_sub(1) / 4;
        let total = self.start_month + months_elapsed; // 1-based
        let year = self.start_year + (total - 1) / 12;
        let month = (total - 1) % 12 + 1;
        (year, month)
    }

    /// Replenish each depot's weekly stock. Allies draw on unlimited reserves
    /// (bounded by port capacity); Axis supply arrives by sea and is allocated
    /// proportionally to port capacity, capped by the weekly convoy tonnage.
    pub(crate) fn replenish_depots(&mut self) {
        self.depot_stock = self.stocked_depots(self.axis_convoy, false);
        self.fuel_stock = self.stocked_depots(self.axis_convoy_fuel, true);
    }

    /// The stocks a depot network would hold with the given weekly Axis convoy,
    /// without mutating the game state. Used by replenishment and the forecast.
    fn stocked_depots(&self, axis_convoy: u32, fuel: bool) -> HashMap<Hex, u32> {
        let held = if fuel {
            &self.fuel_stock
        } else {
            &self.depot_stock
        };
        let mut stocks = HashMap::new();
        let axis_cap: u32 = self
            .map
            .depots
            .iter()
            .copied()
            .filter(|&d| self.depot_owner(d) == Some(Side::Axis))
            .map(|d| self.depot_limit(d))
            .sum();
        for &d in &self.map.depots {
            let cap = self.depot_limit(d);
            let side = self.depot_owner(d).unwrap_or(Side::Axis);
            let stock = if side == Side::Axis {
                if axis_cap > 0 {
                    ((axis_convoy as u64 * cap as u64) / axis_cap as u64) as u32
                } else {
                    0
                }
            } else if fuel {
                cap.saturating_mul(FUEL_POINTS_PER_TON)
            } else {
                cap
            };
            stocks.insert(d, stock);
        }
        // Forward dumps are not replenished from the convoy: they keep whatever
        // stock the side moved into them.
        for &hex in self.forward_dumps.keys() {
            stocks.insert(hex, held.get(&hex).copied().unwrap_or(0));
        }
        stocks
    }

    /// Split a week's tonnage into general supply points (1 per ton) and Fuel
    /// Points (8 per ton) by the standing fuel share.
    fn load_convoy(&self, tons: u32) -> (u32, u32) {
        let fuel_tons = (u64::from(tons) * u64::from(self.fuel_percent) / 100) as u32;
        (tons - fuel_tons, fuel_tons * FUEL_POINTS_PER_TON)
    }

    /// The Axis convoy expected next week, for the supply forecast. Same-month
    /// weeks reuse this week's tonnage; a month roll uses the chart's median die.
    fn forecast_axis_convoy(&self) -> (u32, u32) {
        let next_turn = self.turn + 1;
        let months_elapsed = next_turn.saturating_sub(1) / 4;
        let total = self.start_month + months_elapsed;
        let year = self.start_year + (total - 1) / 12;
        let month = (total - 1) % 12 + 1;
        let (current_year, current_month) = self.current_month();
        if year == current_year && month == current_month {
            // Same tonnage, reloaded to the current order.
            self.load_convoy(self.axis_convoy + self.axis_convoy_fuel / FUEL_POINTS_PER_TON)
        } else {
            self.load_convoy(crate::charts::monthly_tonnage(year, month, 3).unwrap_or(0) / 4)
        }
    }

    /// The side's haul budget in truck CP for supply and dump transfers.
    pub(crate) fn route_budget(&self, side: Side) -> u32 {
        SUPPLY_ROUTE_CP
            .iter()
            .find(|(s, _)| *s == side)
            .map(|(_, cp)| *cp)
            .unwrap_or(60)
    }

    /// Whether a depot's stock can be hauled to `to`: same hex, the road/coast
    /// network, or within the side's truck-CP budget.
    pub(crate) fn depot_route_reaches(&self, from: Hex, to: Hex, side: Side) -> bool {
        from == to
            || self.on_the_network_with(to, from)
            || self
                .cached_truck_reach(from, self.route_budget(side))
                .contains_key(&to)
    }

    /// The side's weekly truck allowance.
    pub(crate) fn truck_pool_for(&self, side: Side) -> u32 {
        self.truck_pool
            .iter()
            .find(|(s, _)| *s == side)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    }

    /// The railhead rule: a unit on the road/coast network draws from any depot on
    /// it, however far, because the cargo travels by rail and lorry along the
    /// network rather than across the desert.
    fn on_the_network_with(&self, unit_hex: Hex, depot: Hex) -> bool {
        let uh = self.map.get(unit_hex).map(|m| m.terrain);
        let dh = self.map.get(depot).map(|m| m.terrain);
        match (uh, dh) {
            (Some(uh), Some(dh)) => uh.is_road_network() && dh.is_road_network(),
            _ => false,
        }
    }

    /// Cached truck reach for a depot; the terrain part of reach never changes.
    fn cached_truck_reach(&self, depot: Hex, budget: u32) -> Arc<ReachMap> {
        let key = (depot, budget);
        if let Ok(cache) = self.reach_cache.lock() {
            if let Some(found) = cache.get(&key) {
                return found.clone();
            }
        }
        let computed = Arc::new(self.truck_reach(depot, budget));
        if let Ok(mut cache) = self.reach_cache.lock() {
            cache.insert(key, computed.clone());
        }
        computed
    }

    /// What a truck spends reaching each hex from one depot, in CP, capped at the
    /// side's haul budget. Multi-source Dijkstra over passable ground; the map is
    /// a few thousand hexes, so this is cheaper than it looks and it is computed
    /// once per supply phase, not per unit.
    pub(crate) fn truck_reach(&self, depot: Hex, budget: u32) -> HashMap<Hex, u32> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        let mut best: HashMap<Hex, u32> = HashMap::from([(depot, 0)]);
        let mut heap: BinaryHeap<Reverse<(u32, i16, i16)>> = BinaryHeap::new();
        let (r0, c0) = depot.to_offset();
        heap.push(Reverse((0, r0, c0)));
        while let Some(Reverse((cp, row, col))) = heap.pop() {
            let hex = Hex::from_offset(row, col);
            if cp > *best.get(&hex).unwrap_or(&u32::MAX) {
                continue;
            }
            for next in hex.neighbors() {
                if !self.map.enterable(next) {
                    continue;
                }
                let total = cp + u32::from(self.map.entry_cost(next, true));
                if total > budget {
                    continue;
                }
                if total < *best.get(&next).unwrap_or(&u32::MAX) {
                    best.insert(next, total);
                    let (nr, nc) = next.to_offset();
                    heap.push(Reverse((total, nr, nc)));
                }
            }
        }
        best
    }

    /// The side's standing supply priority order, as stored.
    pub fn supply_order(&self, side: Side) -> &[UnitId] {
        self.supply_orders
            .get(&side)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The side's standing truck assignments, as stored.
    pub fn truck_assignments(&self, side: Side) -> &[TruckAssignment] {
        self.truck_assignments
            .get(&side)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Drop standing truck assignments whose target is gone: eliminated own
    /// units and depots no longer owned. A pruned order is logged as a new
    /// standing order so the record and live view stay in step with the state.
    pub(crate) fn prune_truck_assignments(&mut self) {
        let mut changed: Vec<(Side, Vec<TruckAssignment>)> = Vec::new();
        for side in [Side::Allied, Side::Axis] {
            let current = self.truck_assignments.get(&side).cloned().unwrap_or_default();
            if current.is_empty() {
                continue;
            }
            let kept: Vec<TruckAssignment> = current
                .iter()
                .filter(|assignment| match (assignment.unit, assignment.route) {
                    (Some(id), None) => self
                        .units
                        .get(&id)
                        .is_some_and(|u| u.side == side && !u.eliminated()),
                    (None, Some(route)) => self.depots_of(side).contains(&route),
                    _ => false,
                })
                .cloned()
                .collect();
            if kept != current {
                changed.push((side, kept));
            }
        }
        for (side, kept) in changed {
            self.truck_assignments.insert(side, kept.clone());
            self.log.push(Event::TruckOrder {
                turn: self.turn,
                side,
                assignments: kept,
            });
        }
    }

    /// One unit's draw for a supply phase, in supply points.
    fn supply_demand(&self, id: UnitId) -> (Hex, u32, String) {
        let unit = self.units.get(&id).unwrap();
        let ammo_need = unit.ammo_capacity.saturating_sub(unit.ammo) as u32;
        let demand = unit.stores_draw() + unit.water_draw() + ammo_need;
        (unit.hex.unwrap(), demand, unit.name.clone())
    }

    /// One unit's outcome in a supply allocation.
    fn allocate_supply(
        &self,
        side: Side,
        mut stocks: HashMap<Hex, u32>,
        mut fuel_stocks: HashMap<Hex, u32>,
        mut trucks: u32,
        skip: &HashSet<UnitId>,
    ) -> Allocation {
        let depots = self.depots_of(side);
        let budget = SUPPLY_ROUTE_CP
            .iter()
            .find(|(s, _)| *s == side)
            .map(|(_, cp)| *cp)
            .unwrap_or(60);
        let reach: Vec<Arc<HashMap<Hex, u32>>> = depots
            .iter()
            .map(|&d| self.cached_truck_reach(d, budget))
            .collect();
        // Per-assignment points left this pass. The standing order is cloned as
        // plain triples so a consumed point never mutates the standing order.
        let mut credits: Vec<(Option<UnitId>, Option<Hex>, u32)> = self
            .truck_assignments(side)
            .iter()
            .map(|a| (a.unit, a.route, a.points))
            .filter(|(_, _, points)| *points > 0)
            .collect();

        // The standing order decides who is fed, and in what order. Units left
        // out are listed after the ordered ones with NoOrder, sorted by id so
        // the report never depends on HashMap iteration order.
        let mut ordered: Vec<UnitId> = Vec::new();
        if let Some(list) = self.supply_orders.get(&side) {
            for &id in list {
                if let Some(unit) = self.units.get(&id) {
                    if !unit.eliminated() && unit.side == side && !ordered.contains(&id) {
                        ordered.push(id);
                    }
                }
            }
        }
        let mut unlisted: Vec<UnitId> = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == side && !ordered.contains(&u.id))
            .map(|u| u.id)
            .collect();
        unlisted.sort_unstable();
        let ordered_set: HashSet<UnitId> = ordered.iter().copied().collect();
        let mut ids = ordered;
        ids.extend(unlisted);

        let mut decisions = Vec::with_capacity(ids.len());
        for id in ids {
            if skip.contains(&id) {
                continue;
            }
            let Some(hex) = self.units.get(&id).and_then(|u| u.hex) else {
                continue;
            };
            let (_, demand, name) = self.supply_demand(id);
            if !ordered_set.contains(&id) {
                decisions.push(SupplyDecision {
                    unit: id,
                    name,
                    supplied: false,
                    by_truck: false,
                    reason: Some(SupplyShortageReason::NoOrder),
                    demand,
                    fuel: 0,
                });
                continue;
            }

            let mut supplied = false;
            let mut used_truck = false;
            let mut tried = false;
            let mut truck_blocked_with_stock = false;
            let mut candidates: Vec<(usize, bool)> = Vec::new();
            for i in 0..depots.len() {
                let d = depots[i];
                let traced = hex == d || self.on_the_network_with(hex, d);
                let haul = reach[i].get(&hex).copied();
                let on_foot = haul.map(|cp| cp <= FOOT_HAUL_CP).unwrap_or(false);
                if !traced && haul.is_none() {
                    continue;
                }
                candidates.push((i, !traced && !on_foot));
            }
            // A depot that reaches the unit on foot or over the network never
            // costs a truck point; try those first so a route credit is kept
            // for a unit that has no free depot.
            candidates.sort_by_key(|(_, by_truck)| *by_truck);
            for &(i, by_truck) in &candidates {
                let d = depots[i];
                tried = true;
                let stock = stocks.get(&d).copied().unwrap_or(0);
                if by_truck {
                    let blocked = trucks == 0 || truck_credit(&credits, id, d).is_none();
                    if blocked {
                        if stock >= demand {
                            truck_blocked_with_stock = true;
                        }
                        continue;
                    }
                }
                if stock >= demand {
                    if by_truck {
                        let credit = truck_credit(&credits, id, d)
                            .expect("truck credit checked before delivery");
                        credits[credit].2 -= 1;
                        trucks = trucks.saturating_sub(1);
                        used_truck = true;
                    }
                    if let Some(s) = stocks.get_mut(&d) {
                        *s -= demand;
                    }
                    supplied = true;
                    break;
                }
            }
            // Fuel is its own stock: tanks fill from whatever reachable depots
            // hold, and hauling it costs a truck point per 120 (§54).
            let unit = &self.units[&id];
            let mut need = unit.fuel_capacity.saturating_sub(unit.fuel);
            let mut fuel = 0;
            for &(i, by_truck) in &candidates {
                if need == 0 {
                    break;
                }
                let d = depots[i];
                let stock = fuel_stocks.get(&d).copied().unwrap_or(0);
                let mut take = need.min(stock);
                if by_truck {
                    let mut hauled = 0;
                    while hauled < take && trucks > 0 {
                        let Some(credit) = truck_credit(&credits, id, d) else {
                            break;
                        };
                        credits[credit].2 -= 1;
                        trucks -= 1;
                        hauled += TRUCK_CAPACITY[1].fuel;
                        used_truck = true;
                    }
                    take = take.min(hauled);
                }
                if take > 0 {
                    fuel_stocks.insert(d, stock - take);
                    need -= take;
                    fuel += take;
                }
            }

            let reason = if supplied && need > 0 {
                Some(SupplyShortageReason::NoFuel)
            } else if supplied {
                None
            } else if truck_blocked_with_stock {
                Some(SupplyShortageReason::NoTrucks)
            } else if tried {
                Some(SupplyShortageReason::NoStock)
            } else {
                Some(SupplyShortageReason::OutOfReach)
            };
            decisions.push(SupplyDecision {
                unit: id,
                name,
                supplied,
                by_truck: used_truck,
                reason,
                demand,
                fuel,
            });
        }
        Allocation {
            decisions,
            stocks,
            fuel_stocks,
            trucks,
        }
    }

    fn run_supply(&mut self) {
        let side = self.active;
        let stocks = self.depot_stock.clone();
        let fuel_stocks = self.fuel_stock.clone();
        let before_dumps: Vec<(Hex, u32, u32)> = self
            .forward_dumps()
            .into_iter()
            .filter(|(_, dump_side)| *dump_side == side)
            .map(|(hex, _)| {
                let held = |s: &HashMap<Hex, u32>| s.get(&hex).copied().unwrap_or(0);
                (hex, held(&stocks), held(&fuel_stocks))
            })
            .collect();
        let trucks = self.trucks.get(&side).copied().unwrap_or(0);
        let skipped = HashSet::new();
        let Allocation {
            decisions,
            stocks,
            fuel_stocks,
            trucks,
        } = self.allocate_supply(side, stocks, fuel_stocks, trucks, &skipped);
        self.depot_stock = stocks;
        self.fuel_stock = fuel_stocks;
        self.trucks.insert(side, trucks);
        for (hex, before, fuel_before) in before_dumps {
            let after = self.depot_stock.get(&hex).copied().unwrap_or(0);
            let fuel_after = self.fuel_stock.get(&hex).copied().unwrap_or(0);
            if after != before || fuel_after != fuel_before {
                self.log.push(Event::DumpStock {
                    turn: self.turn,
                    side,
                    hex,
                    stock: after,
                    fuel_stock: fuel_after,
                });
            }
        }

        let mut shortages = Vec::new();
        for decision in decisions {
            let unit = self.units.get_mut(&decision.unit).unwrap();
            unit.fuel += decision.fuel;
            unit.supply = if decision.supplied {
                SupplyStatus::InSupply
            } else {
                SupplyStatus::OutOfSupply
            };
            self.log.push(Event::Supply {
                turn: self.turn,
                side,
                unit: decision.unit,
                name: decision.name.clone(),
                status: if decision.supplied {
                    "inSupply"
                } else {
                    "outOfSupply"
                }
                .to_string(),
                reason: decision.reason,
                demand: if decision.supplied {
                    0
                } else {
                    decision.demand
                },
                by_truck: decision.by_truck,
            });
            if let Some(reason) = decision.reason {
                shortages.push(SupplyShortage {
                    unit: decision.unit,
                    name: decision.name,
                    reason,
                    demand: decision.demand,
                    water_lost: 0,
                    strength_lost: 0,
                });
            }
        }
        shortages.sort_by_key(|s| s.unit);
        self.supply_shortages.insert(side, shortages);
    }

    /// Units that will go short in the next supply phase under the current
    /// standing orders, using next week's replenished depots and truck pool.
    pub(crate) fn supply_forecast(&self, side: Side) -> Vec<SupplyShortage> {
        if self.turn >= self.turn_horizon {
            return Vec::new();
        }
        let withdrawn: HashSet<UnitId> = self
            .rules
            .withdrawals
            .iter()
            .filter(|w| w.turn == self.turn + 1 && w.side == side)
            .filter_map(|w| {
                self.units
                    .values()
                    .filter(|u| u.side == w.side && !u.eliminated() && u.name == w.name)
                    .map(|u| u.id)
                    .min()
            })
            .collect();
        let (general, fuel) = self.forecast_axis_convoy();
        let stocks = self.stocked_depots(general, false);
        let fuel_stocks = self.stocked_depots(fuel, true);
        let trucks = self.truck_pool_for(side);
        let decisions = self
            .allocate_supply(side, stocks, fuel_stocks, trucks, &withdrawn)
            .decisions;
        let mut shortages: Vec<SupplyShortage> = decisions
            .into_iter()
            .filter_map(|decision| {
                let reason = decision.reason?;
                Some(SupplyShortage {
                    unit: decision.unit,
                    name: decision.name,
                    reason,
                    demand: decision.demand,
                    water_lost: 0,
                    strength_lost: 0,
                })
            })
            .collect();
        shortages.sort_by_key(|s| s.unit);
        shortages
    }

    fn weekly_attrition(&mut self) {
        let side = self.active;
        let (year, month) = self.current_month();

        // Collect ids first to satisfy the borrow checker, in id order so the
        // event log (and with it every observation's recent history) is
        // reproducible run to run.
        let mut ids: Vec<UnitId> = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == side)
            .map(|u| u.id)
            .collect();
        ids.sort_unstable();

        for id in ids {
            let unit = self.units.get_mut(&id).unwrap();
            let was_out = unit.supply == SupplyStatus::OutOfSupply;
            let mut water_lost = 0u32;
            let mut strength_lost = 0u32;

            // Refuel/rearm/resupply in-supply units from the supply line.
            if unit.supply == SupplyStatus::InSupply {
                unit.ammo = unit.ammo_capacity;
                unit.water = unit.water_capacity;
            } else {
                // Out of supply: water depletes — unless the unit sits on an
                // oasis or major city, which provide unlimited water (§52).
                let on_source = unit
                    .hex
                    .map(|h| {
                        self.map
                            .get(h)
                            .map(|m| m.terrain.is_water_source())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if on_source {
                    unit.water = unit.water_capacity;
                } else {
                    let before = unit.water;
                    let w = unit.water_draw() as u8;
                    unit.water = unit.water.saturating_sub(w);
                    water_lost = before.saturating_sub(unit.water) as u32;
                }
            }

            // CNA signature: fuel evaporates each Game-Turn (research-corrected
            // 6% baseline / 9% Commonwealth through August 1941), rounded down (§49.3).
            if unit.fuel > 0 {
                let rate: u8 = unit.nationality.fuel_evaporation_percent(year, month);
                let amount = unit.fuel * u32::from(rate) / 100;
                if amount > 0 {
                    unit.fuel = unit.fuel.saturating_sub(amount);
                    let subject = format!("{} (fuel {})", unit.name, unit.fuel);
                    self.log.push(Event::Evaporation {
                        turn: self.turn,
                        side,
                        subject,
                        amount,
                        rate_percent: rate,
                    });
                }
            }

            // Pasta rule: Italian units draw extra water.
            if unit.nationality.needs_pasta_water() {
                let name = unit.name.clone();
                self.log.push(Event::Pasta {
                    turn: self.turn,
                    unit: id,
                    name,
                    note: "extra water demand for pasta (+1 supply draw)".to_string(),
                });
            }

            // Out-of-supply attrition: roughly one TOE per ten points of
            // current strength (one per battalion-equivalent), rounded up.
            if was_out {
                let before = unit.strength;
                let loss = attrition_loss(unit.strength);
                unit.strength = unit.strength.saturating_sub(loss);
                unit.sync_fuel();
                strength_lost = before.saturating_sub(unit.strength) as u32;
                if unit.strength == 0 {
                    self.eliminate_unit(id, "attrition (out of supply)");
                }
            }
            if was_out {
                let name = self
                    .units
                    .get(&id)
                    .map(|u| u.name.clone())
                    .unwrap_or_default();
                self.log.push(Event::SupplyCost {
                    turn: self.turn,
                    side,
                    unit: id,
                    name,
                    water_lost,
                    strength_lost,
                });
                if let Some(list) = self.supply_shortages.get_mut(&side) {
                    if let Some(entry) = list.iter_mut().find(|s| s.unit == id) {
                        entry.water_lost = water_lost;
                        entry.strength_lost = strength_lost;
                    }
                }
            }
        }

        // Air squadrons refit (separate pass to avoid holding a unit borrow
        // across the RNG): recover a share of the reserve (§38.37).
        let air_ids: Vec<UnitId> = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == side && u.kind == UnitType::Air)
            .map(|u| u.id)
            .collect();
        for id in air_ids {
            let reserve = {
                let u = &self.units[&id];
                u.max_strength.saturating_sub(u.strength)
            };
            if reserve == 0 {
                continue;
            }
            let pct = crate::charts::refit_percent(self.rng.between(1, 9) as u8);
            let recovered = ((reserve as u32 * pct as u32 + 99) / 100) as u8;
            let u = self.units.get_mut(&id).unwrap();
            u.strength = u.strength.saturating_add(recovered.max(1));
            u.sync_fuel();
        }
    }

    /// Per-Operations-Stage reset: fresh CP allowance, missions, and attack flag.
    fn reset_stage(&mut self) {
        let side = self.active;
        let ids: Vec<UnitId> = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == side)
            .map(|u| u.id)
            .collect();
        for id in ids {
            let unit = self.units.get_mut(&id).unwrap();
            let mut allowance = unit.kind.movement_allowance();
            if unit.supply == SupplyStatus::OutOfSupply {
                allowance = (allowance / 2).max(1);
            }
            unit.movement_allowance = allowance;
            unit.movement = allowance;
            unit.missions = unit.missions_allowance;
            unit.has_attacked = false;
        }
    }

    pub(crate) fn eliminate_unit(&mut self, id: UnitId, _cause: &str) {
        let unit = self.units.get_mut(&id).unwrap();
        unit.hex = None;
        unit.strength = 0;
        unit.movement = 0;
        let name = unit.name.clone();
        let side = unit.side;
        self.log.push(Event::Elimination {
            turn: self.turn,
            unit: id,
            name,
            side,
        });
    }

    // ---- victory ----

    pub fn check_elimination(&mut self) -> bool {
        let allied = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == Side::Allied)
            .count()
            + self.still_to_come(Side::Allied);
        let axis = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == Side::Axis)
            .count()
            + self.still_to_come(Side::Axis);

        if allied == 0 && axis == 0 {
            self.finish(Outcome {
                winner: None,
                reason: VictoryReason::Draw,
                allied_score: 0,
                axis_score: 0,
                grade: None,
            });
            return true;
        }
        if allied == 0 {
            self.finish(Outcome {
                winner: Some(Side::Axis),
                reason: VictoryReason::Elimination,
                allied_score: 0,
                axis_score: self.objectives_controlled(Side::Axis),
                grade: None,
            });
            return true;
        }
        if axis == 0 {
            self.finish(Outcome {
                winner: Some(Side::Allied),
                reason: VictoryReason::Elimination,
                allied_score: self.objectives_controlled(Side::Allied),
                axis_score: 0,
                grade: None,
            });
            return true;
        }
        false
    }

    /// Formations still at sea that will land before the game ends. In an open theatre
    /// they keep a side in the war; the shorter scenarios end when the last unit
    /// on the map is gone.
    fn still_to_come(&self, side: Side) -> usize {
        if !self.rules.open_theatre {
            return 0;
        }
        self.reinforcements.iter().filter(|(turn, spec)| spec.side == side && *turn <= self.turn_horizon).count()
    }

    pub fn objectives_controlled(&self, side: Side) -> i32 {
        let mut score = 0;
        for &hex in &self.map.objectives {
            let occupant = self
                .units
                .values()
                .find(|u| !u.eliminated() && u.hex == Some(hex));
            if let Some(u) = occupant {
                if u.side == side {
                    score += 1;
                }
            }
        }
        score
    }

    fn resolve_horizon(&mut self) {
        if let Some(outcome) = self.judge() {
            self.finish(outcome);
            return;
        }
        let allied = self.objectives_controlled(Side::Allied);
        let axis = self.objectives_controlled(Side::Axis);
        let (winner, reason) = if allied > axis {
            (Some(Side::Allied), VictoryReason::ObjectiveControl)
        } else if axis > allied {
            (Some(Side::Axis), VictoryReason::ObjectiveControl)
        } else {
            (None, VictoryReason::Draw)
        };
        self.finish(Outcome {
            winner,
            reason,
            allied_score: allied,
            axis_score: axis,
            grade: None,
        });
    }

    fn finish(&mut self, outcome: Outcome) {
        self.winner = outcome.winner;
        self.game_over = true;
        self.phase = Phase::GameOver;
        if let Some(w) = outcome.winner {
            self.log.push(Event::Victory {
                turn: self.turn,
                side: w,
                reason: outcome.reason,
            });
        }
        self.log.push(Event::GameOver { outcome });
    }

    pub fn is_over(&self) -> bool {
        self.game_over
    }
}

impl GameState {
    /// Canonical, order-independent dump of the mutable state.
    ///
    /// `GameState` cannot go through `serde_json` — its maps are keyed by hexes,
    /// which JSON cannot express — so a replay check compares this instead: equal
    /// digests mean an identical position. Field order is fixed and every
    /// collection is sorted, so the digest never depends on hash-map iteration
    /// order. Hash it (fnv/sha) when a short fingerprint is wanted; the string
    /// itself is for debugging a mismatch.
    pub fn digest(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "state|{}|{}|seed={}|turn={}|stage={}|phase={:?}|active={:?}|first={:?}|winner={:?}|over={}|convoy={}|next_unit={}|rng={:016x}\n",
            self.scenario_id,
            self.scenario_name,
            self.seed,
            self.turn,
            self.stage,
            self.phase,
            self.active,
            self.first_this_turn,
            self.winner,
            self.game_over,
            self.axis_convoy,
            self.next_unit_id,
            self.rng.state(),
        ));

        let mut ids: Vec<UnitId> = self.units.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let u = &self.units[&id];
            out.push_str(&format!(
                "unit={id}|{:?}|{:?}|str={}/{}|mp={}/{}|fuel={}/{}|ammo={}/{}|water={}/{}|supply={:?}|morale={}|contact={}|aa={}|assault={}/{}|hex={:?}|attacked={}\n",
                u.side,
                u.kind,
                u.strength,
                u.max_strength,
                u.movement,
                u.movement_allowance,
                u.fuel,
                u.fuel_capacity,
                u.ammo,
                u.ammo_capacity,
                u.water,
                u.water_capacity,
                u.supply,
                u.morale,
                u.contact,
                u.aa,
                u.raw_off,
                u.raw_def,
                u.hex,
                u.has_attacked,
            ));
        }

        let mut stock: Vec<(&Hex, &u32)> = self.depot_stock.iter().collect();
        stock.sort_by_key(|(h, _)| (h.r, h.q));
        for (h, v) in stock {
            out.push_str(&format!("stock={},{}=|{}\n", h.q, h.r, v));
        }

        out.push_str(&format!(
            "convoy_fuel={}|percent={}\n",
            self.axis_convoy_fuel, self.fuel_percent
        ));
        let mut fuel: Vec<(&Hex, &u32)> = self.fuel_stock.iter().collect();
        fuel.sort_by_key(|(h, _)| (h.r, h.q));
        for (h, v) in fuel {
            out.push_str(&format!("fuel={},{}=|{}\n", h.q, h.r, v));
        }

        let mut damage: Vec<(&Hex, &u32)> = self.depot_damage.iter().collect();
        damage.sort_by_key(|(h, _)| (h.r, h.q));
        for (h, v) in damage {
            out.push_str(&format!("damage={},{}=|{}\n", h.q, h.r, v));
        }
        let mut bombed: Vec<(i16, i16)> = self
            .depot_bombed_stage
            .iter()
            .map(|h| (h.r, h.q))
            .collect();
        bombed.sort_unstable();
        if !bombed.is_empty() {
            out.push_str(&format!("port_bombed={bombed:?}\n"));
        }

        let mut dumps: Vec<(&Hex, &ForwardDump)> = self.forward_dumps.iter().collect();
        dumps.sort_by_key(|(h, _)| (h.r, h.q));
        for (h, dump) in dumps {
            out.push_str(&format!(
                "forward_dump={},{}|{:?}|cap={}\n",
                h.q, h.r, dump.side, dump.capacity
            ));
        }

        let mut trucks: Vec<(&Side, &u32)> = self.trucks.iter().collect();
        trucks.sort_by_key(|(s, _)| format!("{s:?}"));
        for (s, v) in trucks {
            out.push_str(&format!("trucks={s:?}|{v}\n"));
        }

        for side in [Side::Allied, Side::Axis] {
            let order = self.supply_order(side);
            out.push_str(&format!("supply_order={side:?}|{order:?}\n"));
            let assignments = self.truck_assignments(side);
            if !assignments.is_empty() {
                out.push_str(&format!("truck_order={side:?}|{assignments:?}\n"));
            }
            let mut shortages = self
                .supply_shortages
                .get(&side)
                .cloned()
                .unwrap_or_default();
            shortages.sort_by_key(|s| s.unit);
            for s in shortages {
                out.push_str(&format!(
                    "shortage={side:?}|{}|{}|{:?}|demand={}|water={}|strength={}\n",
                    s.unit, s.name, s.reason, s.demand, s.water_lost, s.strength_lost
                ));
            }
        }

        let mut recon: Vec<(String, Vec<(i16, i16)>)> = self
            .recon
            .iter()
            .map(|(side, hexes)| {
                let mut hexes: Vec<(i16, i16)> = hexes.iter().map(|h| (h.r, h.q)).collect();
                hexes.sort_unstable();
                (format!("{side:?}"), hexes)
            })
            .collect();
        recon.sort_by(|a, b| a.0.cmp(&b.0));
        for (side, hexes) in recon {
            out.push_str(&format!("recon={side}|{hexes:?}\n"));
        }

        out.push_str(&format!("reinforcements={}\n", self.reinforcements.len()));
        // Only where the state exists, so the older scenarios' digests stand.
        if self.rules.automatic.is_some() {
            out.push_str(&format!("city_stages={}\n", self.city_stages));
        }
        if self.rules.open_theatre {
            for side in [Side::Allied, Side::Axis] {
                let mut depots: Vec<(i16, i16)> =
                    self.depots_of(side).iter().map(|h| (h.r, h.q)).collect();
                depots.sort_unstable();
                out.push_str(&format!("depots={side:?}|{depots:?}\n"));
            }
        } else {
            // Defensive for states whose owners were changed without the
            // open-theatre rule: list only hands that differ, so legacy
            // scenarios' digests stand.
            let mut changed: Vec<(i16, i16, Side)> = self
                .map
                .depots
                .iter()
                .filter_map(|&hex| {
                    let starting = self
                        .map
                        .get(hex)
                        .and_then(|m| m.site.as_ref())
                        .and_then(|s| s.depot())
                        .map(|(side, _, _)| side);
                    let current = self.depot_owner(hex)?;
                    (Some(current) != starting).then_some((hex.r, hex.q, current))
                })
                .collect();
            changed.sort_unstable_by_key(|&(r, q, _)| (r, q));
            for (r, q, side) in changed {
                out.push_str(&format!("owner={q},{r}=|{side:?}\n"));
            }
        }
        out
    }
}

/// Weekly out-of-supply loss: about one TOE per ten current strength points.
fn attrition_loss(strength: u8) -> u8 {
    ((u32::from(strength) + 9) / 10).max(1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::compass_scenario;
    use crate::side::Nationality;

    fn british_unit_with_fuel_capacity(state: &mut GameState, capacity: u32) -> UnitId {
        let (id, _) = state
            .units
            .iter_mut()
            .find(|(_, u)| u.side == Side::Allied)
            .map(|(id, u)| {
                u.nationality = Nationality::British;
                u.supply = SupplyStatus::InSupply;
                u.fuel_capacity = capacity;
                u.fuel = capacity;
                (*id, ())
            })
            .expect("compass deploys Allied units");
        state.active = Side::Allied;
        id
    }

    #[test]
    fn commonwealth_fuel_evaporation_drops_to_six_percent_after_august_1941() {
        let mut state = GameState::new(compass_scenario(), 3);
        let id = british_unit_with_fuel_capacity(&mut state, 100);

        // Four turns per month from September 1940: turn 48 is August 1941.
        state.turn = 48;
        state.weekly_attrition();
        assert_eq!(state.units[&id].fuel, 91, "August 1941 should still lose 9%");

        // Turn 49 is September 1941, the first 6% turn.
        state.turn = 49;
        state.units.get_mut(&id).unwrap().fuel = 100;
        state.weekly_attrition();
        assert_eq!(state.units[&id].fuel, 94, "September 1941 should lose 6%");
    }

    #[test]
    fn tanks_and_burn_follow_the_vehicle_fuel_rate() {
        let state = GameState::new(compass_scenario(), 3);
        let template = state.units.values().next().unwrap();
        let mut tank = Unit::rated(
            template.id,
            "tanks",
            Side::Allied,
            template.nationality,
            UnitType::Armor,
            10,
            template.organization,
            0,
            0,
            0,
            0,
            template.hex.unwrap(),
        )
        .with_fuel_rate(40);
        // §49.14: CPA 25 / 5 x 40; §49.13: 40 per five CP or fraction.
        assert_eq!((tank.fuel, tank.fuel_capacity), (200, 200));
        assert_eq!(tank.fuel_for(12), 120);

        // Losing half the tanks halves the burn, the capacity and their fuel.
        tank.strength = 5;
        tank.sync_fuel();
        assert_eq!((tank.fuel, tank.fuel_capacity), (100, 100));
        assert_eq!(tank.fuel_for(5), 20);
    }

    #[test]
    fn fuel_evaporation_rounds_down_and_does_not_round_up_to_one() {
        let mut state = GameState::new(compass_scenario(), 3);
        let id = british_unit_with_fuel_capacity(&mut state, 10);
        state.turn = 49; // 6% rate
        state.weekly_attrition();
        assert_eq!(state.units[&id].fuel, 10, "6% of 10 rounds down to zero");
    }

    fn depot_by_name(state: &GameState, name: &str) -> Hex {
        state
            .map
            .depots
            .iter()
            .copied()
            .find(|&h| {
                state
                    .map
                    .get(h)
                    .and_then(|m| m.site.as_ref())
                    .and_then(|s| s.depot())
                    .map(|(_, n, _)| n == name)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| panic!("no depot named {name}"))
    }

    #[test]
    fn full_map_ports_use_the_published_capacity_and_efficiency() {
        let scenario = compass_scenario();
        for (name, capacity, efficiency) in [
            ("Alexandria", 15_000 * 3, 10),
            ("Benghazi", 2_500 * 3, 3),
            ("Tobruk", 1_700 * 3, 5),
            ("Bardia", 400 * 3, 1),
            ("Mersa Matruh", 250 * 3, 1),
            ("Sollum", 250 * 3, 1),
            ("Derna", 300 * 3, 1),
        ] {
            let site = scenario
                .map
                .depots
                .iter()
                .filter_map(|&h| scenario.map.get(h)?.site.as_ref())
                .find(|s| s.depot().is_some_and(|(_, n, _)| n == name))
                .unwrap_or_else(|| panic!("no port named {name}"));
            let (_, _, got_capacity) = site.depot().unwrap();
            assert_eq!(got_capacity, capacity, "{name} capacity");
            assert_eq!(site.depot_max_efficiency(), efficiency, "{name} efficiency");
        }
        let cairo = scenario
            .map
            .hexes
            .iter()
            .find(|m| m.site.as_ref().and_then(|s| s.depot()).is_some_and(|(_, n, _)| n == "Cairo"))
            .unwrap();
        assert_eq!(
            cairo.site.as_ref().unwrap().depot_max_efficiency(),
            0,
            "Cairo is a city supply source, not a §55.3 port"
        );

        let campaign = crate::scenario::campaign_scenario();
        let base = campaign
            .map
            .depots
            .iter()
            .filter_map(|&h| campaign.map.get(h)?.site.as_ref())
            .find(|s| s.depot().is_some_and(|(_, n, _)| n == "Ras el Ali (Tripoli base)"))
            .unwrap();
        let (_, _, capacity) = base.depot().unwrap();
        assert_eq!(capacity, 15_000 * 3);
        assert_eq!(base.depot_max_efficiency(), 10);
    }

    #[test]
    fn port_capacity_scales_with_efficiency_and_recovers_one_level_per_undamaged_stage() {
        let mut state = GameState::new(compass_scenario(), 7);
        let tobruk = depot_by_name(&state, "Tobruk");
        let benghazi = depot_by_name(&state, "Benghazi");

        assert_eq!(state.depot_capacity(tobruk), 5_100);
        assert_eq!(state.depot_max_efficiency(tobruk), 5);
        assert_eq!(state.depot_limit(tobruk), 5_100);

        // Tobruk at efficiency 5 -> 3 of 5: 1700 * 3/5 = 1020/stage, x3 stages.
        state.depot_damage.insert(tobruk, 2);
        assert_eq!(state.depot_efficiency(tobruk), 3);
        assert_eq!(state.depot_limit(tobruk), 1_020 * 3);

        // Benghazi at 2 of 3: 2500 * 2/3 rounds up to 1667 per stage.
        state.depot_damage.insert(benghazi, 1);
        assert_eq!(state.depot_efficiency(benghazi), 2);
        assert_eq!(state.depot_limit(benghazi), 1_667 * 3);

        // A stage in which the port was bombed does not heal it.
        state.depot_bombed_stage.insert(tobruk);
        state.recover_ports();
        assert_eq!(state.depot_damage.get(&tobruk), Some(&2));
        assert!(state.depot_bombed_stage.is_empty());

        // The next undamaged stage heals one level, and a damage of zero is dropped.
        state.recover_ports();
        assert_eq!(state.depot_damage.get(&tobruk), Some(&1));
        state.recover_ports();
        assert_eq!(state.depot_efficiency(tobruk), 5);
        assert!(!state.depot_damage.contains_key(&tobruk));
    }

    #[test]
    fn a_completed_operations_stage_recovers_port_efficiency() {
        let mut state = GameState::new(compass_scenario(), 7);
        let tobruk = depot_by_name(&state, "Tobruk");
        state.depot_damage.insert(tobruk, 2);
        state.first_this_turn = Side::Allied;
        state.active = Side::Allied;

        state.apply(Side::Allied, &crate::action::Action::EndTurn).unwrap();
        assert_eq!(state.depot_damage.get(&tobruk), Some(&2), "half a stage is not a stage");
        state.apply(Side::Axis, &crate::action::Action::EndTurn).unwrap();
        assert_eq!(state.depot_damage.get(&tobruk), Some(&1));
    }

    fn allied_infantry_state(stock: u32) -> (GameState, Hex, UnitId, UnitId) {
        let mut state = GameState::new(compass_scenario(), 3);
        let depot = state.depots_of(Side::Allied)[0];
        state.units.clear();
        for (id, name) in [(1, "First"), (2, "Second")] {
            state.units.insert(
                id,
                Unit::new(
                    id,
                    name,
                    Side::Allied,
                    Nationality::British,
                    UnitType::Infantry,
                    4,
                    crate::unit::Organization::Brigade,
                    0,
                    depot,
                ),
            );
        }
        state.depot_stock.clear();
        for &d in &state.map.depots {
            state.depot_stock.insert(d, 0);
        }
        state.depot_stock.insert(depot, stock);
        state.trucks.insert(Side::Allied, 6);
        state.active = Side::Allied;
        state.turn = 2;
        (state, depot, 1, 2)
    }

    #[test]
    fn supply_order_priority_serves_the_first_unit_and_reports_no_stock() {
        let (mut state, _depot, first, second) = allied_infantry_state(2);
        state
            .supply_orders
            .insert(Side::Allied, vec![second, first]);
        state.run_supply();

        assert_eq!(state.units[&second].supply, SupplyStatus::InSupply);
        assert_eq!(state.units[&first].supply, SupplyStatus::OutOfSupply);
        let report = &state.supply_shortages[&Side::Allied];
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].unit, first);
        assert_eq!(report[0].reason, SupplyShortageReason::NoStock);
        assert_eq!(report[0].demand, 2, "infantry draws 1 store + 1 water");
    }

    #[test]
    fn units_left_out_of_the_order_go_short_and_pay_the_cost() {
        let (mut state, _depot, first, second) = allied_infantry_state(100);
        state.supply_orders.insert(Side::Allied, vec![second]);
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::OutOfSupply);
        assert_eq!(state.units[&second].supply, SupplyStatus::InSupply);

        state.weekly_attrition();
        assert_eq!(state.units[&first].water, 1, "lost one water");
        assert_eq!(state.units[&first].strength, 3, "lost one strength step");
        let report = &state.supply_shortages[&Side::Allied];
        let entry = report.iter().find(|s| s.unit == first).unwrap();
        assert_eq!(entry.reason, SupplyShortageReason::NoOrder);
        assert_eq!(entry.water_lost, 1);
        assert_eq!(entry.strength_lost, 1);
        assert!(state.log.events.iter().any(|e| matches!(
            e,
            Event::SupplyCost { unit, water_lost: 1, strength_lost: 1, .. } if *unit == first
        )));
    }

    #[test]
    fn a_supply_order_re_supplies_a_stranded_reachable_unit_next_week() {
        let (mut state, _depot, first, second) = allied_infantry_state(100);
        state.supply_orders.insert(Side::Allied, vec![second]);
        state.run_supply();
        state.weekly_attrition();
        assert_eq!(state.units[&first].water, 1);
        assert_eq!(state.units[&first].strength, 3);

        state.turn = 3;
        state
            .supply_orders
            .insert(Side::Allied, vec![first, second]);
        state.run_supply();
        state.weekly_attrition();
        assert_eq!(state.units[&first].supply, SupplyStatus::InSupply);
        assert_eq!(
            state.units[&first].water, 2,
            "water is restored by the order"
        );
        assert_eq!(
            state.units[&first].strength, 3,
            "already-lost strength stays lost"
        );
    }

    #[test]
    fn forecast_lists_next_weeks_shortages_under_the_current_order() {
        let (mut state, _depot, first, second) = allied_infantry_state(100);
        state.supply_orders.insert(Side::Allied, vec![first]);
        let forecast = state.supply_forecast(Side::Allied);
        assert_eq!(forecast.len(), 1);
        assert_eq!(forecast[0].unit, second);
        assert_eq!(forecast[0].reason, SupplyShortageReason::NoOrder);
        assert_eq!(forecast[0].water_lost, 0, "a forecast has no costs yet");
    }

    #[test]
    fn a_truck_only_unit_goes_short_without_trucks_and_is_fed_with_one() {
        let (mut state, depot, first, second) = allied_infantry_state(100);
        state.units.remove(&second);
        let reach = state.truck_reach(depot, 60);
        let far = reach
            .iter()
            .filter(|(hex, cp)| {
                **cp > FOOT_HAUL_CP && **cp <= 60 && !state.on_the_network_with(**hex, depot)
            })
            .min_by_key(|(_, cp)| **cp)
            .map(|(hex, _)| *hex)
            .expect("a hex beyond foot haul for a truck test");
        state.units.get_mut(&first).unwrap().hex = Some(far);
        state.supply_orders.insert(Side::Allied, vec![first]);

        state.trucks.insert(Side::Allied, 0);
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::OutOfSupply);
        assert_eq!(
            state.supply_shortages[&Side::Allied][0].reason,
            SupplyShortageReason::NoTrucks
        );

        // A truck in the pool is not spent without a standing assignment.
        state.depot_stock.insert(depot, 100);
        state.trucks.insert(Side::Allied, 1);
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::OutOfSupply);
        assert_eq!(
            state.supply_shortages[&Side::Allied][0].reason,
            SupplyShortageReason::NoTrucks
        );
        assert_eq!(state.trucks[&Side::Allied], 1, "unassigned truck stays free");

        state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(first),
                        route: None,
                        points: 1,
                    }],
                },
            )
            .expect("own formation assignment is legal");
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::InSupply);
        assert_eq!(
            state.trucks[&Side::Allied],
            0,
            "truck delivery spends a truck point"
        );
        assert!(
            state.log.events.iter().any(|event| matches!(
                event,
                Event::Supply {
                    unit,
                    by_truck: true,
                    ..
                } if *unit == first
            )),
            "the supply event records the truck delivery"
        );
    }

    fn truck_only_hexes(state: &GameState, depot: Hex) -> Vec<Hex> {
        let reach = state.truck_reach(depot, 60);
        let mut hexes: Vec<(Hex, u32)> = reach
            .into_iter()
            .filter(|(hex, cp)| {
                *cp > FOOT_HAUL_CP && *cp <= 60 && !state.on_the_network_with(*hex, depot)
            })
            .collect();
        hexes.sort_by_key(|(hex, cp)| (*cp, hex.r, hex.q));
        hexes.into_iter().map(|(hex, _)| hex).collect()
    }

    #[test]
    fn route_assignment_pays_for_multiple_truck_deliveries_in_order() {
        let (mut state, depot, first, second) = allied_infantry_state(100);
        let far = truck_only_hexes(&state, depot);
        assert!(far.len() >= 2, "need two truck-only hexes");
        state.units.get_mut(&first).unwrap().hex = Some(far[0]);
        state.units.get_mut(&second).unwrap().hex = Some(far[1]);
        state.supply_orders.insert(Side::Allied, vec![first, second]);
        state.trucks.insert(Side::Allied, 2);

        state.truck_assignments.insert(
            Side::Allied,
            vec![TruckAssignment {
                unit: None,
                route: Some(depot),
                points: 1,
            }],
        );
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::InSupply);
        assert_eq!(state.units[&second].supply, SupplyStatus::OutOfSupply);
        assert_eq!(
            state.supply_shortages[&Side::Allied][0].reason,
            SupplyShortageReason::NoTrucks
        );
        assert_eq!(state.trucks[&Side::Allied], 1, "one route point was spent");

        state.run_supply();
        assert_eq!(
            state.units[&second].supply,
            SupplyStatus::OutOfSupply,
            "the standing one-point route assignment still only covers one delivery"
        );

        state.depot_stock.insert(depot, 100);
        state.trucks.insert(Side::Allied, 2);
        state.truck_assignments.insert(
            Side::Allied,
            vec![TruckAssignment {
                unit: None,
                route: Some(depot),
                points: 2,
            }],
        );
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::InSupply);
        assert_eq!(state.units[&second].supply, SupplyStatus::InSupply);
        assert_eq!(state.trucks[&Side::Allied], 0);
    }

    #[test]
    fn a_free_depot_is_preferred_before_spending_a_route_point() {
        let mut map = Map::new_grid(1, 24);
        map.fill_terrain(0..1, 0..24, crate::map::Terrain::Desert);
        let near = map.add_depot(0, 0, Side::Allied, "A", 100);
        let foot = map.add_depot(0, 6, Side::Allied, "B", 100);
        let mut state = GameState::new(
            Scenario {
                id: "route-preference".to_string(),
                name: "Route preference".to_string(),
                turn_horizon: 3,
                start_year: 1940,
                start_month: 9,
                map,
                units: Vec::new(),
                reinforcements: Vec::new(),
                trucks: Vec::new(),
                rules: CampaignRules::default(),
            },
            7,
        );
        state.units.clear();
        for (id, name, col) in [(1, "First", 5), (2, "Second", 14)] {
            let mut unit = Unit::new(
                id,
                name,
                Side::Allied,
                Nationality::British,
                UnitType::Infantry,
                4,
                crate::unit::Organization::Brigade,
                0,
                near,
            );
            unit.hex = Some(Hex::from_offset(0, col));
            state.units.insert(id, unit);
        }
        state.depot_stock.clear();
        state.depot_stock.insert(near, 100);
        state.depot_stock.insert(foot, 100);
        state.trucks.insert(Side::Allied, 1);
        state.supply_orders.insert(Side::Allied, vec![1, 2]);
        state.truck_assignments.insert(
            Side::Allied,
            vec![TruckAssignment {
                unit: None,
                route: Some(near),
                points: 1,
            }],
        );
        state.turn = 2;
        state.run_supply();
        assert_eq!(state.units[&1].supply, SupplyStatus::InSupply);
        assert_eq!(
            state.units[&2].supply,
            SupplyStatus::InSupply,
            "First drew from the foot depot, leaving the route point for Second"
        );
        assert_eq!(state.trucks[&Side::Allied], 0);
        assert!(
            state.log.events.iter().any(|event| matches!(
                event,
                Event::Supply { unit, by_truck: true, .. } if *unit == 2
            )),
            "Second was the one supplied by truck"
        );
    }

    #[test]
    fn captured_depots_drop_their_standing_route_assignments() {
        let (mut state, depot, first, _second) = allied_infantry_state(100);
        state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![
                        TruckAssignment {
                            unit: Some(first),
                            route: None,
                            points: 1,
                        },
                        TruckAssignment {
                            unit: None,
                            route: Some(depot),
                            points: 1,
                        },
                    ],
                },
            )
            .unwrap();
        state.rules.open_theatre = true;
        state.depot_owners.insert(depot, Side::Axis);
        state.prune_truck_assignments();
        assert_eq!(
            state.truck_assignments(Side::Allied),
            &[TruckAssignment {
                unit: Some(first),
                route: None,
                points: 1,
            }],
            "the lost depot's route assignment is dropped, the live formation kept"
        );
        assert!(state.log.events.iter().any(|event| matches!(
            event,
            Event::TruckOrder { side: Side::Allied, assignments, .. } if assignments.len() == 1
        )));
    }

    #[test]
    fn observation_history_hides_the_other_sides_supply_and_truck_orders() {
        let mut state = GameState::new(compass_scenario(), 3);
        let enemy = state
            .units
            .values()
            .find(|u| u.side == Side::Axis && !u.eliminated())
            .unwrap()
            .id;
        state.log.push(Event::TruckOrder {
            turn: state.turn,
            side: Side::Axis,
            assignments: vec![TruckAssignment {
                unit: Some(enemy),
                route: None,
                points: 1,
            }],
        });
        state.log.push(Event::SupplyOrder {
            turn: state.turn,
            side: Side::Axis,
            units: vec![enemy],
        });
        let allied = state.observation(Side::Allied);
        assert!(
            !allied.recent_events.iter().any(|event| matches!(
                event,
                Event::TruckOrder { side: Side::Axis, .. }
                    | Event::SupplyOrder { side: Side::Axis, .. }
            )),
            "the opponent's order events must not leak through recent_events"
        );
        let axis = state.observation(Side::Axis);
        assert!(axis.recent_events.iter().any(|event| matches!(
            event,
            Event::TruckOrder { side: Side::Axis, .. }
        )));
    }

    #[test]
    fn a_formation_assignment_is_used_before_a_route_assignment() {
        let (mut state, depot, first, second) = allied_infantry_state(100);
        let far = truck_only_hexes(&state, depot);
        assert!(far.len() >= 2, "need two truck-only hexes");
        state.units.get_mut(&first).unwrap().hex = Some(far[0]);
        state.units.get_mut(&second).unwrap().hex = Some(far[1]);
        state.supply_orders.insert(Side::Allied, vec![second, first]);
        state.trucks.insert(Side::Allied, 2);
        state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![
                        TruckAssignment {
                            unit: None,
                            route: Some(depot),
                            points: 1,
                        },
                        TruckAssignment {
                            unit: Some(second),
                            route: None,
                            points: 1,
                        },
                    ],
                },
            )
            .unwrap();
        state.run_supply();
        assert_eq!(
            state.units[&second].supply,
            SupplyStatus::InSupply
        );
        assert_eq!(
            state.units[&first].supply,
            SupplyStatus::InSupply,
            "Second's formation point leaves the route point for First"
        );
        assert_eq!(state.trucks[&Side::Allied], 0);
    }

    #[test]
    fn truck_order_validation_rejects_bad_targets_and_over_allocation() {
        let (mut state, depot, first, _second) = allied_infantry_state(100);
        let error = state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(first),
                        route: None,
                        points: 0,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::InvalidAssignment);

        let error = state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(first),
                        route: Some(depot),
                        points: 1,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::InvalidAssignment);

        let error = state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(9999),
                        route: None,
                        points: 1,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::UnknownUnit);

        let pool = state.truck_pool_for(Side::Allied);
        let error = state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: None,
                        route: Some(depot),
                        points: pool + 1,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::InvalidAssignment);
        assert!(
            error.message.contains("weekly pool"),
            "pool error should explain the limit: {}",
            error.message
        );

        let error = state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: None,
                        route: Some(Hex { q: 999, r: 999 }),
                        points: 1,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::UnknownHex);

        let mut compass = GameState::new(compass_scenario(), 3);
        compass.active = Side::Allied;
        let enemy = compass
            .units
            .values()
            .find(|u| u.side == Side::Axis)
            .unwrap()
            .id;
        let error = compass
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(enemy),
                        route: None,
                        points: 1,
                    }],
                },
            )
            .unwrap_err();
        assert_eq!(error.code, crate::ActionErrorKind::NotYourUnit);
    }

    #[test]
    fn forecast_no_trucks_clears_after_a_truck_assignment() {
        let (mut state, depot, first, second) = allied_infantry_state(100);
        state.units.remove(&second);
        let far = truck_only_hexes(&state, depot);
        let hex = *far.first().expect("a truck-only hex");
        state.units.get_mut(&first).unwrap().hex = Some(hex);
        state.supply_orders.insert(Side::Allied, vec![first]);

        let forecast = state.supply_forecast(Side::Allied);
        assert_eq!(forecast.len(), 1);
        assert_eq!(forecast[0].reason, SupplyShortageReason::NoTrucks);

        state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![TruckAssignment {
                        unit: Some(first),
                        route: None,
                        points: 1,
                    }],
                },
            )
            .unwrap();
        assert!(
            state.supply_forecast(Side::Allied).is_empty(),
            "the assigned truck point covers the forecast"
        );
    }

    #[test]
    fn an_unreachable_unit_is_reported_out_of_reach() {
        let (mut state, _depot, first, second) = allied_infantry_state(100);
        for depot in state.map.depots.clone() {
            state.depot_owners.insert(depot, Side::Axis);
        }
        state.supply_orders.insert(Side::Allied, vec![first]);
        state.run_supply();
        assert_eq!(state.units[&first].supply, SupplyStatus::OutOfSupply);
        let report = &state.supply_shortages[&Side::Allied];
        assert_eq!(
            report.iter().find(|s| s.unit == first).unwrap().reason,
            SupplyShortageReason::OutOfReach
        );
        assert_eq!(
            report.iter().find(|s| s.unit == second).unwrap().reason,
            SupplyShortageReason::NoOrder
        );
    }

    #[test]
    fn observation_shows_depot_stock_trucks_and_shortage_costs() {
        let (mut state, depot, first, second) = allied_infantry_state(2);
        state.supply_orders.insert(Side::Allied, vec![second, first]);
        state.run_supply();
        state.weekly_attrition();
        let obs = state.observation(Side::Allied);
        assert_eq!(obs.supply.orders, vec![second, first]);
        assert_eq!(obs.supply.trucks_free, 6);
        assert_eq!(obs.supply.trucks_weekly, 6);
        state
            .apply(
                Side::Allied,
                &crate::action::Action::TruckOrder {
                    assignments: vec![
                        TruckAssignment {
                            unit: Some(first),
                            route: None,
                            points: 1,
                        },
                        TruckAssignment {
                            unit: None,
                            route: Some(depot),
                            points: 2,
                        },
                    ],
                },
            )
            .unwrap();
        let obs = state.observation(Side::Allied);
        assert_eq!(obs.supply.trucks_assigned, 3);
        assert_eq!(obs.supply.truck_assignments.len(), 2);
        assert_eq!(obs.supply.truck_assignments[0].unit, Some(first));
        assert_eq!(obs.supply.truck_assignments[1].route, Some(depot));
        assert!(obs.supply.truck_assignments[1].route_name.is_some());
        let stock = obs
            .supply
            .depots
            .iter()
            .find(|d| d.hex == depot)
            .expect("the owned depot is listed");
        assert_eq!(stock.stock, 0);
        assert!(stock.capacity > 0);
        let shortage = obs
            .supply
            .shortages_this_week
            .iter()
            .find(|s| s.unit == first)
            .expect("the unserved unit is reported");
        assert_eq!(shortage.reason, SupplyShortageReason::NoStock);
        assert_eq!(shortage.demand, 2);
        assert_eq!(shortage.water_lost, 1);
        assert_eq!(shortage.strength_lost, 1);
    }

    #[test]
    fn forecast_skips_units_that_withdraw_before_next_weeks_supply() {
        let (mut state, _depot, first, second) = allied_infantry_state(2);
        state.supply_orders.insert(Side::Allied, vec![second, first]);
        state.rules.withdrawals.push(crate::campaign::Withdrawal {
            turn: state.turn + 1,
            side: Side::Allied,
            name: "Second".to_string(),
        });
        let forecast = state.supply_forecast(Side::Allied);
        assert!(
            forecast.is_empty(),
            "Second is gone before next week's supply, so First gets the stock: {forecast:?}"
        );
    }

    #[test]
    fn forecast_is_empty_on_the_last_week() {
        let (mut state, _depot, _first, _second) = allied_infantry_state(100);
        state.turn_horizon = state.turn;
        assert!(state.supply_forecast(Side::Allied).is_empty());
    }

    #[test]
    fn forecast_convoy_uses_the_median_die_across_a_month_roll() {
        let mut state = GameState::new(compass_scenario(), 3);
        state.turn = 4;
        let (year, month) = state.current_month();
        let (next_year, next_month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let expected = crate::charts::monthly_tonnage(next_year, next_month, 3).unwrap_or(0) / 4;
        assert_eq!(state.forecast_axis_convoy(), state.load_convoy(expected));
    }

    #[test]
    fn late_ob_split_reduces_the_parent_when_the_child_lands() {
        let mut state = GameState::new(crate::Scenario::by_id("campaign").unwrap(), 7);
        let (parent_id, before_max, before_strength) = {
            let parent = state
                .units
                .values()
                .find(|u| u.name == "6th Australian Division")
                .expect("6th Australian Division");
            (parent.id, parent.max_strength, parent.strength)
        };
        let child_strength = state
            .reinforcements
            .iter()
            .find(|(t, s)| *t == 9 && s.name == "19th Australian Bde")
            .map(|(_, s)| s.strength)
            .expect("19th Australian Bde arrival");
        let damaged = before_strength * 3 / 4;
        state.units.get_mut(&parent_id).unwrap().strength = damaged;
        state.turn = 9;
        state.place_reinforcements();
        let parent = state.units.get(&parent_id).unwrap();
        let child = state
            .units
            .values()
            .find(|u| u.name == "19th Australian Bde")
            .expect("child arrived");
        assert_eq!(parent.max_strength + child.max_strength, before_max);
        assert_eq!(parent.max_strength + child_strength, before_max);
        assert_eq!(parent.strength + child.strength, damaged, "split moves TOE, not creates it");
        let expected_child = ((u32::from(damaged) * u32::from(child_strength)
            + u32::from(before_max) / 2)
            / u32::from(before_max)) as u8;
        assert_eq!(child.strength, expected_child, "child inherits parent's loss ratio");
        assert_eq!(child.max_strength, child_strength);
        assert!(
            state.log.iter().any(|e| matches!(
                e,
                Event::Detached { parent: p, child: c, strength, .. }
                    if *p == parent_id && *c == child.id && *strength == expected_child
            )),
            "the parent reduction is logged for replay views"
        );
    }

    #[test]
    fn late_ob_split_eliminates_a_parent_left_at_zero() {
        let mut state = GameState::new(crate::Scenario::by_id("campaign").unwrap(), 7);
        let parent_id = state
            .units
            .values()
            .find(|u| u.name == "6th Australian Division")
            .expect("6th Australian Division")
            .id;
        state.units.get_mut(&parent_id).unwrap().strength = 0;
        state.turn = 9;
        state.place_reinforcements();
        let parent = state.units.get(&parent_id).unwrap();
        assert!(parent.eliminated(), "a parent left at zero is eliminated");
        assert!(parent.hex.is_none());
    }

    #[test]
    fn late_ob_split_rows_come_from_each_parent() {
        let mut state = GameState::new(crate::Scenario::by_id("campaign").unwrap(), 7);
        state.turn = 48;
        state.place_reinforcements();
        let splits: Vec<crate::campaign::ObSplit> = state
            .rules
            .ob_splits
            .iter()
            .filter(|s| s.turn == 49 && s.child == "200th Rifle Regt")
            .cloned()
            .collect();
        assert_eq!(splits.len(), 2);
        let before: Vec<(String, u8, u16, u16, u8)> = splits
            .iter()
            .map(|split| {
                let parent = state
                    .units
                    .values()
                    .find(|u| u.name == split.parent && !u.eliminated())
                    .unwrap_or_else(|| panic!("missing parent {}", split.parent));
                (
                    split.parent.clone(),
                    parent.max_strength,
                    parent.raw_off,
                    parent.raw_def,
                    parent.aa,
                )
            })
            .collect();
        state.turn = 49;
        state.place_reinforcements();
        let child = state
            .units
            .values()
            .find(|u| u.name == "200th Rifle Regt")
            .expect("200th Rifle Regt arrived");
        let total: u32 = splits.iter().map(|s| u32::from(s.strength)).sum();
        assert_eq!(u32::from(child.max_strength), total);
        for (split, (name, max, raw_off, raw_def, aa)) in splits.iter().zip(before) {
            let parent = state.units.values().find(|u| u.name == name).unwrap();
            assert_eq!(parent.max_strength, max - split.strength, "{name} max");
            assert_eq!(parent.raw_off, raw_off - split.raw_off, "{name} raw_off");
            assert_eq!(parent.raw_def, raw_def - split.raw_def, "{name} raw_def");
            assert_eq!(parent.aa, aa - split.aa, "{name} aa");
        }
    }

    #[test]
    fn out_of_supply_attrition_scales_with_toe_strength() {
        assert_eq!(attrition_loss(60), 6);
        assert_eq!(attrition_loss(96), 10);
        assert_eq!(attrition_loss(4), 1);
        assert_eq!(attrition_loss(1), 1);
    }

    #[test]
    fn reinforcements_land_after_supply_and_must_then_be_ordered() {
        let mut state = GameState::new(crate::scenario::default_scenario(), 7);
        state.turn = 4;
        for side in [Side::Allied, Side::Axis] {
            let mut ids: Vec<UnitId> = state
                .units
                .values()
                .filter(|u| u.side == side && !u.eliminated())
                .map(|u| u.id)
                .collect();
            ids.sort_unstable();
            state.supply_orders.insert(side, ids);
        }
        state.begin_week();
        let arrived = state
            .units
            .values()
            .find(|u| u.name == "2nd Armoured Division")
            .expect("turn-4 reinforcement arrived");
        let id = arrived.id;
        assert_eq!(arrived.supply, SupplyStatus::InSupply, "lands after supply");
        assert!(
            !state.supply_orders[&Side::Allied].contains(&id),
            "arrival is not added to the standing order"
        );

        state.turn = 5;
        state.begin_week();
        assert_eq!(state.units[&id].supply, SupplyStatus::OutOfSupply);
        assert!(state.supply_shortages[&Side::Allied]
            .iter()
            .any(|s| s.unit == id && s.reason == SupplyShortageReason::NoOrder));
    }
}
