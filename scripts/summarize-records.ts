#!/usr/bin/env node
/**
 * Turn a directory of game records into the tables the benchmark needs.
 *
 * Reads record v2 files anywhere under <root>, from the bench (game_N.json) or
 * the server (live_N.json). Prints:
 *
 *   - per-arm aggregates: wins by side, refusals, events and decisions,
 *   - per-player aggregates: objective margin, legality rate, tokens, cost and
 *     model time per decision — the numbers that compare two player setups,
 *   - a per-game table, because within an arm the first game is played by a
 *     blank brain and later ones by a brain that remembers them.
 *
 * Records without usage report the usage columns as `missing`, never zero.
 * Also writes <root>/summary.md, which is the thing worth committing.
 */

import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { basename, join, relative, resolve, sep } from 'node:path';

interface SeatUsage {
  agentTurns?: number;
  inputTokens?: number;
  outputTokens?: number;
  modelMs?: number;
  costUsd?: number;
  estimated?: boolean;
  uncounted?: number;
}

interface Seat {
  name?: string;
  config?: { model?: string };
}

interface Decision {
  side?: string;
  proposed?: unknown[];
  rejected?: unknown[];
  implicit?: boolean;
  model_error?: string;
}

interface GameOverEvent {
  type?: string;
  outcome?: { allied_score?: number; axis_score?: number };
}

interface GameRecord {
  version?: number;
  scenario?: string;
  seed?: number;
  turns?: number;
  winner?: string | null;
  allied?: Seat;
  axis?: Seat;
  decisions?: Decision[];
  events?: GameOverEvent[];
  memory?: { side?: string; mode?: string }[];
  usage?: { allied?: SeatUsage; axis?: SeatUsage } | null;
}

interface Row {
  arm: string;
  seed: string;
  scenario: string;
  turns: number;
  winner: string;
  refusals: number;
  illegalEvents: number;
  events: number;
  decisions: number;
}

interface PlayerAgg {
  name: string;
  models: Set<string>;
  arms: Set<string>;
  games: number;
  wins: number;
  draws: number;
  losses: number;
  marginSum: number;
  marginGames: number;
  proposed: number;
  refused: number;
  usageGames: number;
  usageDecisions: number;
  agentTurns: number;
  uncounted: number;
  tokens: number;
  modelMs: number;
  costSum: number;
  costGames: number;
  estimated: boolean;
}

const SIDES = [
  { key: 'allied', label: 'Allied' },
  { key: 'axis', label: 'Axis' },
] as const;

function main(): void {
  const root = resolve(process.argv[2] ?? 'eval');
  const rows: Row[] = [];
  const players = new Map<string, PlayerAgg>();

  // Two layouts are in use: eval/<arm>/game_N.json (one run per arm, players kept
  // across it) and eval/<arm>/<seed>/game_N.json (one run per seed). Server games
  // land flat in games/ as live_N.json. Walk, and do not assume which is on disk.
  for (const file of recordFiles(root)) {
    const parts = relative(root, file).split(sep);
    const arm = parts.length >= 2 ? parts[0] : basename(root) || 'records';
    const record = parseRecord(file);
    if (!record) continue;
    // The arm and per-game tables keep raw record counts (driver-inserted
    // endTurns included); the per-player metrics count only the player's own
    // decisions.
    const refusals = (record.decisions ?? []).reduce(
      (total, decision) => total + (decision.rejected?.length ?? 0),
      0,
    );
    rows.push({
      arm,
      seed: String(record.seed ?? parts[parts.length - 2] ?? '?'),
      scenario: record.scenario ?? '?',
      turns: record.turns ?? 0,
      winner: record.winner ?? 'unfinished',
      refusals,
      illegalEvents: (record.events ?? []).filter((event) => /illegal/i.test(event.type ?? '')).length,
      events: (record.events ?? []).length,
      decisions: (record.decisions ?? []).length,
    });
    // A mirror match has one name on both seats; it says nothing about how two
    // setups compare, and counting both seats would double the player's games.
    if ((record.allied?.name || 'allied') === (record.axis?.name || 'axis')) continue;
    for (const side of SIDES) addPlayerGame(players, record, side.key, side.label, arm);
  }

  if (rows.length === 0) {
    console.error(`no records under ${root}`);
    process.exit(1);
  }

  rows.sort((a, b) => a.arm.localeCompare(b.arm) || Number(a.seed) - Number(b.seed));

  const arms = [...new Set(rows.map((row) => row.arm))];
  const summary = arms.map((arm) => {
    const mine = rows.filter((row) => row.arm === arm);
    const wins = new Map<string, number>();
    for (const row of mine) wins.set(row.winner, (wins.get(row.winner) ?? 0) + 1);
    return [
      arm,
      String(mine.length),
      [...wins.entries()].map(([side, count]) => `${side} ${count}`).join(', '),
      mean(mine.map((row) => row.refusals)).toFixed(2),
      mean(mine.map((row) => row.illegalEvents)).toFixed(2),
      mean(mine.map((row) => row.events)).toFixed(1),
      mean(mine.map((row) => row.decisions)).toFixed(1),
    ];
  });

  const playerRows = [...players.values()].sort((a, b) => a.name.localeCompare(b.name));

  const lines = [
    '| arm | games | wins | refusals/game | illegal events/game | events/game | decisions/game |',
    '| --- | --- | --- | --- | --- | --- | --- |',
    ...summary.map((cells) => `| ${cells.join(' | ')} |`),
    '',
    '| player | model | arm | games | W-D-L | objective margin | refused/orders | legality | tokens/decision | cost/decision | model ms/decision | usage |',
    '| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |',
    ...playerRows.map(playerCells),
    '',
    '| arm | seed | winner | refusals | illegal events | events | decisions |',
    '| --- | --- | --- | --- | --- | --- | --- |',
    ...rows.map(
      (row) =>
        `| ${row.arm} | ${row.seed} | ${row.winner} | ${row.refusals} | ${row.illegalEvents} | ${row.events} | ${row.decisions} |`,
    ),
  ];

  console.log(lines.join('\n'));
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, 'summary.md'), `${lines.join('\n')}\n`);
  console.error(`wrote ${join(root, 'summary.md')}`);
}

function playerCells(player: PlayerAgg): string {
  const hasUsage = player.usageGames > 0 && player.usageDecisions > 0;
  const margin = player.marginGames > 0 ? signed(player.marginSum / player.marginGames) : 'missing';
  const legality =
    player.proposed > 0 ? `${((1 - player.refused / player.proposed) * 100).toFixed(1)}%` : 'missing';
  // A seat the provider never counted, or every call of which it left uncounted,
  // has no token figure; do not turn that into zero.
  const tokens = !hasUsage || player.uncounted >= player.agentTurns
    ? 'missing'
    : `${player.uncounted > 0 ? '≥' : ''}${formatNumber(player.tokens / player.usageDecisions)}`;
  const cost =
    hasUsage && player.costGames === player.usageGames
      ? `${player.estimated ? '~' : ''}${player.uncounted > 0 ? '≥' : ''}${formatCost(
          player.costSum / player.usageDecisions,
        )}`
      : 'missing';
  const ms = hasUsage ? `${formatNumber(player.modelMs / player.usageDecisions)} ms` : 'missing';
  const usage = `${player.usageGames}/${player.games}`;
  return [
    player.name,
    [...player.models].sort().join(', ') || '-',
    [...player.arms].sort().join(', ') || '-',
    String(player.games),
    `${player.wins}-${player.draws}-${player.losses}`,
    margin,
    `${player.refused}/${player.proposed}`,
    legality,
    tokens,
    cost,
    ms,
    usage,
  ]
    .map((cell) => `| ${cell}`)
    .join(' ')
    .concat(' |');
}

function addPlayerGame(
  players: Map<string, PlayerAgg>,
  record: GameRecord,
  side: 'allied' | 'axis',
  label: string,
  pathArm: string,
): void {
  const seat = record[side];
  const name = seat?.name || side;
  const memory = (record.memory ?? []).find((entry) => entry.side === label);
  const arm = memory?.mode ?? pathArm;
  // The same name can play under several memory arms; each arm is a setup of
  // its own and gets its own row.
  const key = `${arm}\0${name}`;
  let player = players.get(key);
  if (!player) {
    player = {
      name,
      models: new Set(),
      arms: new Set(),
      games: 0,
      wins: 0,
      draws: 0,
      losses: 0,
      marginSum: 0,
      marginGames: 0,
      proposed: 0,
      refused: 0,
      usageGames: 0,
      usageDecisions: 0,
      agentTurns: 0,
      uncounted: 0,
      tokens: 0,
      modelMs: 0,
      costSum: 0,
      costGames: 0,
      estimated: false,
    };
    players.set(key, player);
  }
  if (seat?.config?.model) player.models.add(seat.config.model);
  player.arms.add(arm);
  player.games += 1;
  if (record.winner === label) player.wins += 1;
  else if (record.winner == null) player.draws += 1;
  else player.losses += 1;

  const outcome = [...(record.events ?? [])].reverse().find((event) => event.type === 'gameOver')?.outcome;
  const alliedScore = outcome?.allied_score;
  const axisScore = outcome?.axis_score;
  if (typeof alliedScore === 'number' && typeof axisScore === 'number') {
    player.marginSum += side === 'allied' ? alliedScore - axisScore : axisScore - alliedScore;
    player.marginGames += 1;
  }

  // Driver-issued endTurns (`implicit`) are not the player's orders: they have
  // no model call behind them and would inflate both orders proposed and the
  // per-decision denominators.
  const decisions = (record.decisions ?? []).filter(
    (decision) => decision.side === label && !decision.implicit,
  );
  const proposed = decisions.reduce((total, decision) => total + (decision.proposed?.length ?? 0), 0);
  const refused = decisions.reduce((total, decision) => total + (decision.rejected?.length ?? 0), 0);
  player.proposed += proposed;
  player.refused += refused;

  const usage = record.usage?.[side];
  // The game's usage may be present while this seat made no calls (a mock seat
  // beside a real one), and that is missing usage, not zero tokens.
  if (!usage || !(usage.agentTurns ?? 0)) return;
  player.usageGames += 1;
  player.usageDecisions += decisions.length;
  player.agentTurns += usage.agentTurns ?? 0;
  player.uncounted += usage.uncounted ?? 0;
  player.estimated ||= usage.estimated ?? false;
  player.tokens += (usage.inputTokens ?? 0) + (usage.outputTokens ?? 0);
  player.modelMs += usage.modelMs ?? 0;
  if (typeof usage.costUsd === 'number') {
    player.costSum += usage.costUsd;
    player.costGames += 1;
  }
}

function parseRecord(file: string): GameRecord | null {
  let value: unknown;
  try {
    value = JSON.parse(readFileSync(file, 'utf8'));
  } catch {
    console.error(`skipping unreadable record ${file}`);
    return null;
  }
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const record = value as GameRecord;
  // Config files (agents.json etc.) sit beside records in some directories.
  if (typeof record.version !== 'number' && !Array.isArray(record.decisions) && !Array.isArray(record.events)) {
    return null;
  }
  return record;
}

function signed(value: number): string {
  return `${value >= 0 ? '+' : ''}${value.toFixed(2)}`;
}

function formatNumber(value: number): string {
  return Math.round(value).toLocaleString('en-US');
}

function formatCost(value: number): string {
  const digits = value === 0 ? 2 : value < 0.001 ? 6 : value < 1 ? 4 : 2;
  return `$${value.toFixed(digits)}`;
}

function mean(values: number[]): number {
  return values.length === 0 ? 0 : values.reduce((total, value) => total + value, 0) / values.length;
}

function recordFiles(path: string, found: string[] = []): string[] {
  let entries: string[];
  try {
    entries = readdirSync(path);
  } catch {
    return found;
  }
  for (const entry of entries.sort()) {
    if (entry === 'node_modules' || entry.startsWith('.')) continue;
    const full = join(path, entry);
    if (statSync(full).isDirectory()) recordFiles(full, found);
    else if (entry.endsWith('.json') && entry !== 'summary.md') found.push(full);
  }
  return found;
}

main();
