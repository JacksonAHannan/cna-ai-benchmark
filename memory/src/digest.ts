/**
 * A week's numbers, written down while they are still numbers.
 *
 * The continuity probe found the distilled layer at chance on questions the raw
 * transcript answered perfectly: "16,000 tons arrived" had been summarised into
 * "a convoy arrived", and no amount of ranking gets that back. So every episode
 * now carries the arithmetic of its turn - tonnage, refusals by code, fuel
 * burned and lost to the desert, who starved, who left the map - alongside the
 * narrative line.
 *
 * The digest is the cheapest thing that makes a memory node answerable later,
 * which is also why it belongs in a brain used for work: a decision recorded
 * without its cost cannot be re-examined.
 */

/** Supply points of every commodity together; older records hold one number. */
export function stockTotal(stock: number | Record<string, number> | undefined): number {
  return typeof stock === 'object' ? Object.values(stock).reduce((sum, n) => sum + n, 0) : stock ?? 0;
}

export interface DigestEvent {
  type: string;
  turn?: number;
  side?: string;
  unit?: number;
  attacker?: number;
  defender?: number;
  name?: string;
  status?: string;
  reason?: string;
  demand?: number;
  by_truck?: boolean;
  strength_lost?: number;
  /** `dumpStocked`: points of `resource`. `dumpStock`, `dumpLost`: every commodity. */
  stock?: number | Record<string, number>;
  resource?: string;
  by?: string;
  units?: number[];
  amount?: number;
  rate_percent?: number;
  tons?: number;
  fuel_spent?: number;
  mp_spent?: number;
  error?: string;
  note?: string;
}

export interface TurnDigest {
  turn: number;
  convoyTons: number;
  moves: Record<string, number>;
  fuelBurned: number;
  attacks: number;
  refusals: Record<string, number>;
  evaporated: Record<string, number>;
  outOfSupply: Record<string, number>;
  shortageReasons: Record<string, number>;
  shortageUnits: string[];
  supplyStrengthLost: number;
  trucksUsed: number;
  dumpsLost: number;
  dumpSupplyLost: number;
  pastaDraws: number;
  eliminated: string[];
  reinforcementNames: string[];
}

/** Aggregate one turn's events. Undefined turns are ignored: they carry no week. */
export function digestTurn(events: DigestEvent[], turn: number): TurnDigest {
  const digest: TurnDigest = {
    turn,
    convoyTons: 0,
    moves: {},
    fuelBurned: 0,
    attacks: 0,
    refusals: {},
    evaporated: {},
    outOfSupply: {},
    shortageReasons: {},
    shortageUnits: [],
    supplyStrengthLost: 0,
    trucksUsed: 0,
    dumpsLost: 0,
    dumpSupplyLost: 0,
    pastaDraws: 0,
    eliminated: [],
    reinforcementNames: [],
  };
  for (const event of events) {
    if (event.turn !== turn) continue;
    switch (event.type) {
      case 'convoy':
        digest.convoyTons += event.tons ?? 0;
        break;
      case 'move':
        digest.fuelBurned += event.fuel_spent ?? 0;
        break;
      case 'attack':
        digest.attacks += 1;
        break;
      case 'illegalAction': {
        const code = (event.error ?? 'Unknown').split(':')[0];
        digest.refusals[code] = (digest.refusals[code] ?? 0) + 1;
        break;
      }
      case 'evaporation': {
        const side = event.side ?? 'unknown';
        digest.evaporated[side] = (digest.evaporated[side] ?? 0) + (event.amount ?? 0);
        break;
      }
      case 'supply':
        if (event.by_truck) digest.trucksUsed += 1;
        if (event.status === 'outOfSupply') {
          const side = event.side ?? 'unknown';
          digest.outOfSupply[side] = (digest.outOfSupply[side] ?? 0) + 1;
          const reason = event.reason ?? 'unknown';
          digest.shortageReasons[reason] = (digest.shortageReasons[reason] ?? 0) + 1;
          digest.shortageUnits.push(`${event.name ?? 'unit'} (${reason})`);
        }
        break;
      case 'supplyCost':
        digest.supplyStrengthLost += event.strength_lost ?? 0;
        break;
      case 'dumpLost':
        digest.dumpsLost += 1;
        digest.dumpSupplyLost += stockTotal(event.stock);
        break;
      case 'pasta':
        digest.pastaDraws += 1;
        break;
      case 'elimination':
        if (event.name) digest.eliminated.push(event.name);
        break;
      case 'reinforcement':
        if (event.name) digest.reinforcementNames.push(event.name);
        break;
      default:
        break;
    }
  }
  return digest;
}

const list = (counts: Record<string, number>, total: number, unit: string): string => {
  const parts = Object.entries(counts)
    .sort((a, b) => b[1] - a[1])
    .map(([key, n]) => `${key} ${n}`);
  return parts.length > 0 ? `${total} (${parts.join(', ')}) ${unit}` : `none`;
};

/**
 * One line, facts first. Deliberately dense: this text is what a later question
 * is scored against, so "convoy 16,000 t" must survive verbatim.
 */
export function renderDigest(digest: TurnDigest): string {
  const parts: string[] = [];
  if (digest.convoyTons > 0) parts.push(`convoy ${digest.convoyTons.toLocaleString('en-US')} t`);
  const refused = Object.values(digest.refusals).reduce((a, b) => a + b, 0);
  parts.push(`refusals ${list(digest.refusals, refused, 'orders')}`);
  parts.push(`attacks ${digest.attacks}`);
  if (digest.fuelBurned > 0) parts.push(`fuel burned on the move ${digest.fuelBurned}`);
  const evaporated = Object.values(digest.evaporated).reduce((a, b) => a + b, 0);
  if (evaporated > 0) parts.push(`evaporated ${list(digest.evaporated, evaporated, 'fuel')}`);
  const starving = Object.values(digest.outOfSupply).reduce((a, b) => a + b, 0);
  if (starving > 0) parts.push(`out of supply ${list(digest.outOfSupply, starving, 'unit-reports')}`);
  const shortageReasons = Object.values(digest.shortageReasons).reduce((a, b) => a + b, 0);
  if (shortageReasons > 0) {
    parts.push(`shortage reasons ${list(digest.shortageReasons, shortageReasons, 'unit-reports')}`);
    if (digest.shortageUnits.length > 0) parts.push(`shortages ${digest.shortageUnits.join(', ')}`);
  }
  if (digest.supplyStrengthLost > 0) {
    parts.push(`supply cost strength ${digest.supplyStrengthLost}`);
  }
  if (digest.trucksUsed > 0) parts.push(`trucks used ${digest.trucksUsed}`);
  if (digest.dumpsLost > 0) parts.push(`forward dumps lost ${digest.dumpsLost} (supply ${digest.dumpSupplyLost})`);
  if (digest.pastaDraws > 0) parts.push(`pasta water ${digest.pastaDraws}`);
  if (digest.eliminated.length > 0) parts.push(`eliminated ${digest.eliminated.join(', ')}`);
  if (digest.reinforcementNames.length > 0) parts.push(`arrived ${digest.reinforcementNames.join(', ')}`);
  return `Game-Turn ${digest.turn}: ${parts.join('; ')}.`;
}
