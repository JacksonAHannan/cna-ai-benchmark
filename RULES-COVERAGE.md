# RULES-COVERAGE.md

Honest accounting of what the engine implements, relative to SPI's *The Campaign for North Africa*
(1978). The reference game is under copyright (Decision Games); this project implements **mechanics**
only, in original expression, with original map/counter art and no copied rulebook text.

The published-rules reference (`docs/cna-rules.md`) and the extracted chart data (`docs/data/*.md`)
are the authority for the numeric values below.

**Coverage status:** `faithful` = mechanic structurally matches CNA and uses the published chart
values; `reconstructed` = implemented from public descriptions where exact chart values were not
available, marked and judgment-filled; `approximated` = deliberately simplified; `pending` = not yet
implemented.

## Implemented

| Subsystem | Status | Notes |
|---|---|---|
| Turn = 1 week = 3 Operations Stages | faithful | Per-stage initiative roll; weekly supply/attrition, per-stage CP reset |
| Phase order: Supply → Attrition → Movement → Combat → Air → RearArea | faithful | Order fixed by engine |
| Close-assault CRT | faithful | Exact 18-column table + dice-sum effects: capture, Engaged, 1/2/3-hex retreat (`charts.rs`, `docs/data/crt.md`) |
| Combat column modifiers | faithful | Terrain shifts, organization (stacking points §9.4/§15.53), morale difference (§15.61), 2:1 raw strength (§15.51), air support |
| Prisoners / capture | faithful | Shared §15.89 table (10/25/33/50/50/75%) resolves captured fraction of losses |
| Engaged contact | faithful | Attacker's Engaged result locks both sides in contact; engaged units can only attack |
| Hex movement + terrain costs | faithful | Exact §8.37 chart: full terrain set (clear/gravel, desert, rough, mountain, salt marsh, heavy vegetation, delta, swamp, escarpment) + motorized/non-motorized costs + assault-defense shifts |
| Vehicle fuel (§49.11–49.14) | approximated | Fuel Points with per-weapon rates (§4.47–4.49): burn per 5 CP and tank capacity scale with surviving TOE; engine movement allowance per unit type stands in for vehicle CPA; guns and artillery do not burn fuel (§49.12 says they should) |
| Fuel supply (§49.15–49.18, §54, §56) | approximated | Separate depot/dump fuel stock (8 points a ton), Axis chooses the convoy fuel share a week ahead, trucks haul 120 points each; not the in-hex physical delivery of §49.15 |
| Fuel evaporation per turn | faithful | 6% baseline / 9% Commonwealth through Aug 1941, rounded down (research-corrected §49.3); hot-weather +5% and depot-stock evaporation not modeled |
| Italian extra water demand ("pasta rule") | faithful | +1 water for Italian battalions; waterless units can't move/attack, defend at half strength |
| Supply: fuel/ammo/stores/water | approximated | 4 resources, per-depot stock depleted by draw, resource weights (§54.5), but supply is a player-directed priority order (no order means no supply) rather than full physical delivery; forward dumps are supported |
| Player-directed supply orders | approximated | Standing per-side ordered list of units; units left out go short with reason (`noOrder`, `noStock`, `noTrucks`, `outOfReach`), weekly forecast, and cost report; the opening week and new arrivals start with full stocks |
| Forward supply dumps | approximated | A side builds a dump on one of its ground units' hexes (`buildDump`) and moves supply into it from an owned depot within haul reach (`stockDump`); dump stock persists across weeks, is reported in the observation/live view, and is destroyed when an enemy ground unit overruns the hex; capacity uses published §54.5 dump maxima summed across resource points (village 14,500, other terrain 8,500, major city unlimited), no construction-unit requirement |
| Water sources | approximated | Oases and major cities refill water in place (§52); wells, pipelines and water-drawing CP are pending |
| Truck delivery | approximated | Standing per-side truck assignments give weekly points to formations or depot routes; truck-served units spend one point, plus one per 120 Fuel Points hauled (formation assignment before route), replenished weekly, and unassigned truck deliveries go short with `noTrucks`; no physical load or route-movement model yet |
| Air: squadrons, refit, sorties | faithful | Squadron ready/reserve capacities (§35.23), refit table (§38.37), per-turn sorties |
| Air: air-to-air, scramble, bombing, AA | faithful | TacAir kill table (§45.5), scramble by distance (§40.4), supply-dump bombing table (§41.5), flak bands + destroyed/aborted (§46) |
| Naval: convoy tonnage + lanes | approximated | Monthly tonnage chart (§56.4–5) arrives weekly and is shared across ports by capacity; port capacity and efficiency damage/recovery use §55.3, but cargo mix, lane interdiction and shipping losses are not modelled |
| Rear-area reinforcements on schedule | faithful | Reinforcement schedule is scenario data |
| Fog-of-war: side intel + detection + air recon | faithful | Per-role *observation partition*; one Agent per side acts for all roles |
| Team play (5v5) | faithful | Five roles per side (`Role::controls`), role-scoped observations, `run_streaming_team` loop |
| Victory: §60.81, §63.91–92, §64.71–73 conditions | faithful | `graziani`, `last-chance`, `long-retreat`, `campaign`, `campaign-rommel` |
| Victory: objective control at horizon / elimination | reconstructed | The other scenarios; §61.8 and §62.8 are not implemented |
| Campaign arrivals and withdrawals (§64) | partial | Printed schedules, one counter per formation; no replacement points or voluntary withdrawal |

## Not yet implemented (later phases)

| Subsystem | Status |
|---|---|
| Full ~1,800-counter roster and 9.5-ft map | faithful (full map loaded — 7,010/7,010 hexes — + playable `compass_scenario`; OB 1,162 named counters reconciled; non-combat markers remain as low-value refinement) |
| Physical truck/dump/well/pipeline delivery | partial (priority supply orders, per-depot stock, water sources, truck assignments and forward dumps done; convoy cargo mix, wells and pipeline construction pending) |
| Dynamic morale check (§17.4 disorganization table) | pending (static per-unit morale −3..+3; shift = difference is wired) |
| Per-role *agents* (5v5 Elo) | partial (role partition + team loop + `--teams` done; per-role Elo round-robin config pending) |
| Client-side WASM engine for interactive replay | pending (Phase 1 = server-authoritative spectator) |

## Order-of-battle ratings

- **Strength, morale, anti-aircraft and close-assault ratings** for every scenario counter with a
  published roster row come from the order of battle (`docs/data/ob-sample*.md`) through
  `crates/engine/src/ob.rs` and `crates/engine/data/ob-aliases.tsv`. One engine counter covers a
  formation, so its ratings are aggregated over the selected OB rows: strength is total TOE points,
  close-assault carries raw assault points (`sum(TOE × rating)`), AA is summed flak-capable
  `TOE × AA` (tank/infantry/recce/HQ AA is not used against bombing), and morale is the
  TOE-weighted average of basic morale. Ratings are resolved against counters on the map at that
  deployment or arrival, honouring withdrawals and tracking each OB row to one live counter.
  A later sub-unit splits its overlapping rows from every parent that still holds them, moving
  the same fraction of current TOE so it inherits the parent's loss ratio; a parent left at zero
  is eliminated, and the split is logged with a `Detached` event. A larger parent arriving later
  excludes rows an active child already holds. The same rule applies to both sides. Combat uses
  published actual strength `round(raw / 10)` (§3.5), scales raw/AA totals by surviving TOE, and
  applies losses as TOE percentages (§15.83).
- Nine counters have no usable published row: `10th Army Infantry`, `22nd Guards Bde`,
  `22nd Guards Brigade`, `32nd Army Tank Bde`, `61st Sirte Division`, `62nd Marmarica Division`,
  `63rd Cirene Division`, `RAF No.202 Group` and `Regia Aeronautica`. Ground counters take a peer
  average of the same side/organization/type, keeping them on the TOE scale; the two air groups
  keep their aircraft-count placeholders.
- **Reduced teaching scenario (`compass`)**: uses hand-picked weekly port capacities; the full-map
  scenarios use the published §55.3 chart (tons per Operations Stage × 3 stages/week, with
  efficiency scaling, bomb damage and recovery).

## Reconstruction log

- **Scenario rosters**: real formation names (e.g. 7th Armoured, Afrika Korps) at reduced counter
  counts; published OB ratings are aggregated onto one counter per formation. The nine unresolved
  names above use peer TOE averages on the ground and aircraft counts for the two air groups.
- **Tonnage units**: convoys convert the monthly chart tonnage to weekly supply points (1 point ≈ 1 ton)
  by dividing by four weeks to a month; there is no ÷500 scale. Full-map port capacities use the
  published §55.3 per-stage tonnage multiplied by the three Operations Stages in a week.
- **Supply orders**: the printed game delivers supply physically from dumps, trucks, rail and aircraft.
  The engine's standing unit priority order is an abstraction: unlisted units go short, and depot
  reach is a truck-CP haul budget rather than a full route plan.
- **Truck assignments**: truck points are an abstraction of the printed lorry counters. A side assigns
  its weekly pool to formations or to a depot's route; a truck-reached unit
  beyond foot haul spends one point, and an unassigned delivery reports `noTrucks` instead of using the
  pool automatically.
- **Forward supply dumps**: a player-built dump is an abstraction of the printed dump counters and
  construction rules. `buildDump` places one on an own ground unit's hex at the §54.5 terrain capacity
  (ammo/stores/water summed into one stock; fuel is held separately, up to its own §54 maximum); `stockDump` moves
  supply into it from an owned depot within the side's haul reach; enemy ground overrun destroys the
  dump and its stock, and the loss is reported in the digest and live view.
