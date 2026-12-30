//! The append-only event log — the replay source and the substrate for the live
//! spectator report.

use crate::action::{Action, TruckAssignment};
use crate::map::Hex;
use crate::side::Side;
use crate::unit::{SupplyShortageReason, UnitId, UnitType};
use crate::victory::{Outcome, VictoryReason};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    GameStart {
        scenario: String,
        seed: u64,
        turn_horizon: u32,
    },
    TurnStart {
        turn: u32,
        side: Side,
    },
    PhaseStart {
        turn: u32,
        side: Side,
        phase: String,
    },
    Supply {
        turn: u32,
        side: Side,
        unit: UnitId,
        name: String,
        status: String,
        /// Why the unit got no supply; absent when it was supplied.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<SupplyShortageReason>,
        /// Supplies the unit needed; 0 when supplied.
        #[serde(default, skip_serializing_if = "is_zero")]
        demand: u32,
        /// Whether this unit's supply was delivered by spending a truck point.
        #[serde(default, skip_serializing_if = "is_false")]
        by_truck: bool,
    },
    /// A side replaced its standing supply priority order.
    SupplyOrder {
        turn: u32,
        side: Side,
        units: Vec<UnitId>,
    },
    /// A side replaced its standing truck assignments.
    TruckOrder {
        turn: u32,
        side: Side,
        assignments: Vec<TruckAssignment>,
    },
    /// A side built a forward supply dump on a unit's hex.
    DumpBuilt {
        turn: u32,
        side: Side,
        hex: Hex,
        capacity: u32,
    },
    /// A side moved supply points from an owned depot into a forward dump.
    DumpStocked {
        turn: u32,
        side: Side,
        from: Hex,
        to: Hex,
        amount: u32,
        /// Stock remaining in the dump after the transfer.
        stock: u32,
        /// The transfer (and `stock`) is in Fuel Points.
        #[serde(default)]
        fuel: bool,
    },
    /// A forward dump's stock after a supply phase drew on it.
    DumpStock {
        turn: u32,
        side: Side,
        hex: Hex,
        stock: u32,
        #[serde(default)]
        fuel_stock: u32,
    },
    /// A forward dump overrun by the enemy: the dump and its stock are lost.
    DumpLost {
        turn: u32,
        side: Side,
        /// The side that overran the hex.
        by: Side,
        hex: Hex,
        stock: u32,
    },
    /// What a week without supply cost one unit.
    SupplyCost {
        turn: u32,
        side: Side,
        unit: UnitId,
        name: String,
        water_lost: u32,
        strength_lost: u32,
    },
    /// Weekly Axis convoy tonnage delivered by sea.
    Convoy {
        turn: u32,
        tons: u32,
        /// Share of the tonnage loaded as fuel.
        #[serde(default)]
        fuel_percent: u8,
    },
    /// The Axis player changed the fuel share of coming convoys.
    ConvoyOrder {
        turn: u32,
        fuel_percent: u8,
    },
    /// Fuel evaporation — CNA's signature 6% / 9%-Commonwealth detail.
    Evaporation {
        turn: u32,
        side: Side,
        subject: String,
        amount: u32,
        rate_percent: u8,
    },
    Pasta {
        turn: u32,
        unit: UnitId,
        name: String,
        note: String,
    },
    Move {
        turn: u32,
        unit: UnitId,
        from: Hex,
        to: Hex,
        mp_spent: u8,
        fuel_spent: u32,
    },
    Attack {
        turn: u32,
        attacker: UnitId,
        defender: UnitId,
        odds_numerator: u32,
        odds_denominator: u32,
        result: String,
        attacker_losses: u8,
        defender_losses: u8,
    },
    Retreat {
        turn: u32,
        unit: UnitId,
        from: Hex,
        to: Hex,
    },
    Elimination {
        turn: u32,
        unit: UnitId,
        name: String,
        side: Side,
    },
    AirSupport {
        turn: u32,
        squadron: UnitId,
        target: Hex,
    },
    AirRecon {
        turn: u32,
        squadron: UnitId,
        target: Hex,
        revealed: Vec<UnitId>,
    },
    Bomb {
        turn: u32,
        squadron: UnitId,
        target: Hex,
        intercepted: bool,
        supply_hit: u32,
        /// Port efficiency levels lost (0 for non-port targets).
        #[serde(default)]
        capacity_hit: u32,
    },
    AirCombat {
        turn: u32,
        attacker: UnitId,
        defender: UnitId,
        attacker_losses: u8,
        defender_losses: u8,
    },
    Reinforcement {
        turn: u32,
        unit: UnitId,
        name: String,
        side: Side,
        kind: UnitType,
        strength: u8,
        /// Full TOE at arrival; absent in older records, where it equals strength.
        #[serde(default)]
        max_strength: u8,
        hex: Hex,
    },
    /// A sub-unit split its OB rows from an already-deployed parent.
    Detached {
        turn: u32,
        parent: UnitId,
        parent_name: String,
        child: UnitId,
        child_name: String,
        /// Current strength removed from the parent.
        strength: u8,
        /// TOE removed from the parent's maximum strength.
        max_strength: u8,
    },
    /// A formation recalled from the theatre by the high command.
    Withdrawal {
        turn: u32,
        unit: UnitId,
        name: String,
        side: Side,
    },
    /// A supply depot taken by the side standing on it.
    DepotCaptured {
        turn: u32,
        hex: Hex,
        name: String,
        /// The new owner.
        side: Side,
    },
    IllegalAction {
        turn: u32,
        side: Side,
        action: Action,
        error: String,
    },
    TurnEnd {
        turn: u32,
        side: Side,
    },
    Victory {
        turn: u32,
        side: Side,
        reason: VictoryReason,
    },
    GameOver {
        outcome: Outcome,
    },
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EventLog {
    pub events: Vec<Event>,
    pub seq: u64,
}

impl EventLog {
    pub fn push(&mut self, e: Event) {
        self.seq += 1;
        self.events.push(e);
    }

    pub fn iter(&self) -> impl Iterator<Item = &Event> {
        self.events.iter()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}
