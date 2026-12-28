import assert from 'node:assert/strict';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { League, resultFor } from '../src/league.ts';
import type { GameResult } from '../src/league.ts';

function league(): League {
  return League.open(join(mkdtempSync(join(tmpdir(), 'league-')), 'league.rl'));
}

const game = (
  id: string,
  winner: 'Allied' | 'Axis' | null,
  allied: string,
  axis: string,
  more: Partial<GameResult> = {},
): GameResult => ({
  id,
  scenario: 'compass',
  seed: 5,
  turns: 12,
  winner,
  playedAt: new Date().toISOString(),
  players: [
    {
      player: allied,
      side: 'Allied' as const,
      result: resultFor('Allied', winner),
      orders: 60,
      refused: 4,
      model: 'glm-allied',
      mode: 'graph',
      recalls: 12,
      blocks: 9,
      learned: 5,
    },
    {
      player: axis,
      side: 'Axis' as const,
      result: resultFor('Axis', winner),
      orders: 50,
      refused: 2,
      model: 'glm-axis',
      mode: 'graph',
    },
  ],
  ...more,
});

test('a game is a node and each player an edge into it', () => {
  const l = league();
  l.record(game('g1', 'Axis', 'p-a', 'p-b'));
  const rows = l.leaderboard();
  assert.equal(rows.length, 2);
  const a = rows.find((r) => r.player === 'p-a')!;
  const b = rows.find((r) => r.player === 'p-b')!;
  assert.equal(a.wins, 0);
  assert.equal(a.games, 1);
  assert.equal(b.wins, 1);
  // Memory activity travels with the edge, so the table can show whether an arm
  // was ever actually consulted.
  assert.equal(a.recalls, 12);
  assert.equal(a.blocks, 9);
  assert.equal(a.learned, 5);
  l.close();
});

test('recording the same game twice does not double the table', () => {
  const l = league();
  l.record(game('g1', 'Allied', 'p-a', 'p-b'));
  l.record(game('g1', 'Allied', 'p-a', 'p-b'));
  const a = l.leaderboard().find((r) => r.player === 'p-a')!;
  assert.equal(a.games, 1);
  assert.equal(a.wins, 1);
  l.close();
});

test('with no winner both players draw', () => {
  assert.equal(resultFor('Allied', null), 'draw');
  assert.equal(resultFor('Axis', 'Axis'), 'win');
  assert.equal(resultFor('Allied', 'Axis'), 'loss');
});

test('player comparisons can be grouped by scenario and length', () => {
  const l = league();
  l.record(game('g1', 'Axis', 'p-a', 'p-b'));
  l.record(game('g2', 'Allied', 'p-a', 'p-b', {
    scenario: "Graziani's Offensive (\u00a760)",
    scenarioId: 'graziani',
    turns: 6,
    horizon: 6,
  }));
  assert.deepEqual(l.groups(), [
    { scenario_id: 'compass', scenario: 'compass', horizon: 12 },
    { scenario_id: 'graziani', scenario: "Graziani's Offensive (\u00a760)", horizon: 6 },
  ]);
  assert.equal(l.leaderboard().find((r) => r.player === 'p-a')!.games, 2);
  const short = l.leaderboard('graziani', 6).find((r) => r.player === 'p-a')!;
  assert.deepEqual([short.games, short.wins, short.draws], [1, 1, 0]);
  l.close();
});

const oldGame = (l: League, id: string, scenario: string, turns: number): void => {
  l.store.write(
    `MERGE (g:Game {id: $id})
       ON CREATE SET g.scenario = $scenario, g.seed = 5, g.turns = $turns,
                     g.winner = 'Axis', g.playedAt = datetime()
     WITH g
     MERGE (pl:Player {id: 'p-a'})
       ON CREATE SET pl.name = 'p-a'
     MERGE (pl)-[r:PLAYED]->(g)
       SET r.side = 'Allied', r.result = 'loss', r.orders = 0, r.refused = 0`,
    { id, scenario, turns },
  );
};

test('an old game node without an id or horizon still groups by name and turns', () => {
  const l = league();
  oldGame(l, 'old', 'compass', 12);
  assert.deepEqual(l.groups(), [{ scenario_id: 'compass', scenario: 'compass', horizon: 12 }]);
  assert.equal(l.leaderboard('compass', 12)[0].games, 1);
  l.close();
});

test('recording an old node again fills in its stable scenario id and horizon', () => {
  const l = league();
  oldGame(l, 'old', 'campaign', 20);
  l.record(game('old', 'Axis', 'p-a', 'p-b', {
    scenario: 'campaign',
    scenarioId: 'campaign',
    turns: 20,
    horizon: 111,
  }));
  assert.deepEqual(l.groups(), [{ scenario_id: 'campaign', scenario: 'campaign', horizon: 111 }]);
  assert.equal(l.leaderboard('campaign', 111)[0].games, 1);
  l.close();
});
