//! Game state and turn sequencing. The engine owns all mutation; agents only
//! submit [`Action`]s via [`GameState::apply`].

use crate::campaign::CampaignRules;
use crate::events::{Event, EventLog};
use crate::map::{Hex, Map};
use crate::rng::Rng;
use crate::scenario::{Scenario, UnitSpec};
use crate::side::Side;
use crate::unit::{SupplyStatus, Unit, UnitId, UnitType};
use crate::victory::{Outcome, VictoryReason};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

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
    /// The side each depot currently supplies. The map keeps the starting
    /// owner, so a captured port can be handed back and the scenario stays the
    /// same for every game reconstructed from it.
    #[serde(default)]
    pub(crate) depot_owners: HashMap<Hex, Side>,
    pub(crate) depot_stock: HashMap<Hex, u32>,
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
}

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
            let unit = Unit::new(
                next_id,
                &spec.name,
                spec.side,
                spec.nationality,
                spec.kind,
                spec.strength,
                spec.organization,
                spec.morale,
                hex,
            );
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
            depot_owners,
            depot_stock: HashMap::new(),
            trucks: HashMap::from(pool),
            truck_pool: pool,
            reinforcements: scenario.reinforcements,
            plans: BTreeMap::new(),
            rules: scenario.rules,
            city_stages: 0,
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

    /// Start a new Game-Turn (week): reinforcements, initiative, weekly supply and
    /// attrition for both sides, then the first Operations Stage.
    pub(crate) fn begin_week(&mut self) {
        self.withdraw_formations();
        self.place_reinforcements();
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
        self.axis_convoy = tons / 4;
        self.log.push(Event::Convoy {
            turn: self.turn,
            tons,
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
            self.run_supply();
            // Attrition is the price of a week without supply, and the opening week
            // has no previous week. Charging it on turn 1 punished a scenario's own
            // deployment: an Italian motorized division parked off the road lost both
            // its water points before either player moved, and a vehicle with no
            // water cannot move (§52.4), so it was refused every order it was given.
            if self.turn > 1 {
                self.weekly_attrition();
            }
        }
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
            let unit = Unit::new(
                id,
                &spec.name,
                spec.side,
                spec.nationality,
                spec.kind,
                spec.strength,
                spec.organization,
                spec.morale,
                hex,
            );
            self.log.push(Event::Reinforcement {
                turn: self.turn,
                unit: id,
                name: unit.name.clone(),
                side: unit.side,
                kind: unit.kind,
                strength: unit.strength,
                hex,
            });
            self.units.insert(id, unit);
        }
    }

    // ---- supply ----

    /// The side a depot currently supplies. Falls back to the map's starting
    /// owner so states saved before owners were tracked still load.
    pub fn depot_owner(&self, hex: Hex) -> Option<Side> {
        if let Some(&side) = self.depot_owners.get(&hex) {
            return Some(side);
        }
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .and_then(|s| s.depot())
            .map(|(side, _, _)| side)
    }

    /// Depots currently supplying `side`, in map order.
    pub fn depots_of(&self, side: Side) -> Vec<Hex> {
        self.map
            .depots
            .iter()
            .copied()
            .filter(|&hex| self.depot_owner(hex) == Some(side))
            .collect()
    }

    /// A depot's listed maximum weekly capacity, before damage or efficiency.
    pub fn depot_capacity(&self, hex: Hex) -> u32 {
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .and_then(|s| s.depot())
            .map(|(_, _, capacity)| capacity)
            .unwrap_or(0)
    }

    /// The published maximum efficiency of a port; 0 for a plain supply dump.
    pub fn depot_max_efficiency(&self, hex: Hex) -> u32 {
        self.map
            .get(hex)
            .and_then(|m| m.site.as_ref())
            .map(|s| s.depot_max_efficiency())
            .unwrap_or(0)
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
        self.depot_stock.clear();
        let axis_depots = self.depots_of(Side::Axis);
        let axis_cap: u32 = axis_depots.iter().map(|&d| self.depot_limit(d)).sum();
        for &d in &self.map.depots {
            let cap = self.depot_limit(d);
            let side = self.depot_owner(d).unwrap_or(Side::Axis);
            let stock = if side == Side::Axis {
                if axis_cap > 0 {
                    ((self.axis_convoy as u64 * cap as u64) / axis_cap as u64) as u32
                } else {
                    0
                }
            } else {
                cap
            };
            self.depot_stock.insert(d, stock);
        }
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

    fn run_supply(&mut self) {
        let side = self.active;
        let depots = self.depots_of(side);
        let budget = SUPPLY_ROUTE_CP
            .iter()
            .find(|(s, _)| *s == side)
            .map(|(_, cp)| *cp)
            .unwrap_or(60);
        let reach: Vec<HashMap<Hex, u32>> = depots
            .iter()
            .map(|&d| self.truck_reach(d, budget))
            .collect();

        // Sort units nearest-to-depot first so that, when a depot's stock runs
        // out, the farthest units starve first (physical delivery). Ties break on
        // unit id: the draw order decides who starves, so it must not depend on
        // HashMap iteration order (see tests/determinism.rs).
        let mut ids: Vec<UnitId> = self
            .units
            .values()
            .filter(|u| !u.eliminated() && u.side == side)
            .map(|u| u.id)
            .collect();
        ids.sort_by_key(|&id| {
            let hex = self.units[&id].hex.unwrap();
            (
                depots
                    .iter()
                    .map(|&d| hex.distance(d))
                    .min()
                    .unwrap_or(i32::MAX),
                id,
            )
        });

        for id in ids {
            let (hex, demand, name) = {
                let unit = self.units.get(&id).unwrap();
                let fuel_need = unit.fuel_capacity.saturating_sub(unit.fuel) as u32;
                let ammo_need = unit.ammo_capacity.saturating_sub(unit.ammo) as u32;
                let demand = unit.stores_draw() + unit.water_draw() + fuel_need + ammo_need;
                (unit.hex.unwrap(), demand, unit.name.clone())
            };

            // Draw from the nearest depot that traces to this unit (or that a
            // truck can reach) and has stock. Truck delivery consumes a truck point.
            let mut in_supply = false;
            for (i, &d) in depots.iter().enumerate() {
                let traced = hex == d || self.on_the_network_with(hex, d);
                let haul = reach[i].get(&hex).copied().filter(|cp| *cp <= budget);
                // Nearby ground is the depot's own delivery; past that, cargo rides.
                let on_foot = haul.map(|cp| cp <= FOOT_HAUL_CP).unwrap_or(false);
                let by_truck = !traced
                    && haul.is_some()
                    && !on_foot
                    && self.trucks.get(&side).copied().unwrap_or(0) > 0;
                if !traced && !on_foot && !by_truck {
                    continue;
                }
                if let Some(stock) = self.depot_stock.get_mut(&d) {
                    if *stock >= demand {
                        *stock -= demand;
                        if by_truck {
                            if let Some(t) = self.trucks.get_mut(&side) {
                                *t = t.saturating_sub(1);
                            }
                        }
                        in_supply = true;
                        break;
                    }
                }
            }

            let unit = self.units.get_mut(&id).unwrap();
            unit.supply = if in_supply {
                SupplyStatus::InSupply
            } else {
                SupplyStatus::OutOfSupply
            };
            self.log.push(Event::Supply {
                turn: self.turn,
                side,
                unit: id,
                name,
                status: if in_supply { "inSupply" } else { "outOfSupply" }.to_string(),
            });
        }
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

            // Refuel/rearm/resupply in-supply units from the supply line.
            if unit.supply == SupplyStatus::InSupply {
                unit.ammo = unit.ammo_capacity;
                unit.water = unit.water_capacity;
                if unit.fuel_capacity > 0 {
                    unit.fuel = unit.fuel_capacity;
                }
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
                    let w = unit.water_draw() as u8;
                    unit.water = unit.water.saturating_sub(w);
                }
            }

            // CNA signature: fuel evaporates each Game-Turn (research-corrected
            // 6% baseline / 9% Commonwealth through August 1941), rounded down (§49.3).
            if unit.fuel > 0 {
                let rate: u8 = unit.nationality.fuel_evaporation_percent(year, month);
                let amount = (unit.fuel as u32 * rate as u32 / 100) as u8;
                if amount > 0 {
                    unit.fuel = unit.fuel.saturating_sub(amount);
                    let subject = format!("{} (fuel {})", unit.name, unit.fuel);
                    self.log.push(Event::Evaporation {
                        turn: self.turn,
                        side,
                        subject,
                        amount: amount as u32,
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

            // Out-of-supply attrition.
            if unit.supply == SupplyStatus::OutOfSupply {
                unit.strength = unit.strength.saturating_sub(1);
                if unit.strength == 0 {
                    self.eliminate_unit(id, "attrition (out of supply)");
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
                u.assault_off,
                u.assault_def,
                u.hex,
                u.has_attacked,
            ));
        }

        let mut stock: Vec<(&Hex, &u32)> = self.depot_stock.iter().collect();
        stock.sort_by_key(|(h, _)| (h.r, h.q));
        for (h, v) in stock {
            out.push_str(&format!("stock={},{}=|{}\n", h.q, h.r, v));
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

        let mut trucks: Vec<(&Side, &u32)> = self.trucks.iter().collect();
        trucks.sort_by_key(|(s, _)| format!("{s:?}"));
        for (s, v) in trucks {
            out.push_str(&format!("trucks={s:?}|{v}\n"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::compass_scenario;
    use crate::side::Nationality;

    fn british_unit_with_fuel_capacity(state: &mut GameState, capacity: u8) -> UnitId {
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
        state.weekly_attrition();
        assert_eq!(state.units[&id].fuel, 94, "September 1941 should lose 6%");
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
}
