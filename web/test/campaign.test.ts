import test from 'node:test';
import assert from 'node:assert/strict';
import { buildCampaign, heldArea, resultText, sideTotals, weekOrders, weekStory, weekUpkeep } from '../src/campaign.ts';
import type { Scene, RecordFile } from '../src/story.ts';

const unit = (id: number, name: string, side: 'Axis' | 'Allied', q: number, r: number) => ({
  id, name, side, nationality: 'x', kind: 'Infantry', strength: 4, max_strength: 5, movement: 1, movement_allowance: 1,
  fuel: 1, fuel_capacity: 1, supply: 'InSupply', missions: 0, missions_allowance: 0, ammo: 1, ammo_capacity: 1,
  water: 1, hex: { q, r }, has_attacked: false,
});

const scene: Scene = {
  map: { rows: 1, cols: 1, depots: [], objectives: [], hexes: [
    { hex: { q: 0, r: 0 }, terrain: 'Clear', name: 'Tobruk', site: null },
    { hex: { q: 0, r: 20 }, terrain: 'Clear', name: 'Cairo', site: null },
  ] },
  objectives: [{ q: 0, r: 0 }, { q: 0, r: 20 }],
  depots: [],
  units: [unit(1, 'Ariete', 'Axis', 0, 3), unit(2, '7th Armoured', 'Allied', 0, 20)],
  horizon: 10,
};
const record: RecordFile = {
  horizon: 10,
  turns: 3,
  winner: 'Axis',
  decisions: [
    { turn: 1, side: 'Axis', accepted: [{ type: 'move', unit: 1, path: [{ q: 0, r: 1 }, { q: 0, r: 0 }] }],
      rejected: [{ action: { type: 'attack', attacker: 1, target: 2 }, error: 'NotAdjacent: too far' }] },
  ],
  events: [
    { type: 'move', turn: 1, unit: 1, from: { q: 0, r: 3 }, to: { q: 0, r: 0 } },
    { type: 'pasta', turn: 1, unit: 1, name: 'Ariete' },
    { type: 'supply', turn: 2, unit: 1, side: 'Axis', status: 'outOfSupply' },
    { type: 'attack', turn: 3, attacker: 1, defender: 2, attacker_losses: 1, defender_losses: 4 },
    { type: 'elimination', turn: 3, unit: 2, name: '7th Armoured', side: 'Allied' },
  ],
};

test('one frame per week, with the opening position first', () => {
  const c = buildCampaign(scene, record);
  assert.deepEqual(c.frames.map((f) => f.week), [0, 1, 2, 3]);
  assert.deepEqual(c.frames.map((f) => f.owners), [[null, 'Allied'], ['Axis', 'Allied'], ['Axis', 'Allied'], ['Axis', null]]);
  assert.equal(c.frames[3].units[0].cutSince, 2);
  assert.equal(c.frames[3].units[0].strength, 3);
  assert.deepEqual(c.losses, [{ week: 3, side: 'Allied', name: '7th Armoured' }]);
});

test('a detached sub-unit reduces parent strength and maximum strength', () => {
  const detached: RecordFile = {
    horizon: 10,
    turns: 1,
    winner: null,
    decisions: [],
    events: [
      { type: 'detached', turn: 1, parent: 1, child: 3, strength: 2, max_strength: 3 },
      { type: 'reinforcement', turn: 1, unit: 3, name: '19th Brigade', side: 'Axis', kind: 'Infantry', strength: 1, max_strength: 3, hex: { q: 0, r: 1 } },
    ],
  };
  const c = buildCampaign(scene, detached);
  const parent = c.frames[1].units.find((u) => u.id === 1)!;
  const child = c.frames[1].units.find((u) => u.id === 3)!;
  assert.equal(parent.strength, 2);
  assert.equal(parent.maxStrength, 2);
  assert.equal(child.strength, 1);
  assert.equal(child.maxStrength, 3);
});

test('later frames do not change earlier ones', () => {
  const c = buildCampaign(scene, record);
  assert.deepEqual(c.frames[0].units[0].hex, { q: 0, r: 3 });
  assert.equal(c.frames[1].units[0].cutSince, null);
});

test('orders name units and places and say why one was refused', () => {
  const rows = weekOrders(buildCampaign(scene, record), 1);
  assert.equal(rows[0].text, 'Ariete moves to Tobruk');
  assert.equal(rows[1].refused, 'the target was not adjacent');
});

test('supply orders and shortages appear in the weekly views', () => {
  const withSupply: RecordFile = {
    horizon: 10,
    turns: 2,
    winner: null,
    decisions: [
      {
        turn: 1,
        side: 'Axis',
        accepted: [
          { type: 'supplyOrder', units: [1] },
          { type: 'truckOrder', assignments: [{ unit: 1, points: 1 }] },
        ],
        ended_turn: true,
      },
      { turn: 2, side: 'Axis', ended_turn: true },
    ],
    events: [
      { type: 'truckOrder', turn: 1, side: 'Axis', assignments: [{ unit: 1, points: 1 }] },
      { type: 'supply', turn: 2, side: 'Axis', unit: 1, name: 'Ariete', status: 'outOfSupply', reason: 'noStock', demand: 6 },
      { type: 'supply', turn: 2, side: 'Axis', unit: 2, name: '7th Armoured', status: 'inSupply', by_truck: true },
      { type: 'supplyCost', turn: 2, side: 'Axis', unit: 1, name: 'Ariete', strength_lost: 1 },
    ],
  };
  const c = buildCampaign(scene, withSupply);
  assert.deepEqual(c.story.weeks[0].sides.Axis.supply_order, [1]);
  assert.deepEqual(c.story.weeks[1].sides.Axis.supply_order, [1], 'standing order lasts until replaced');
  assert.deepEqual(c.story.weeks[1].sides.Axis.truck_order, [{ unit: 1, points: 1 }]);
  assert.equal(weekOrders(c, 1)[0].text, 'Supply order: Ariete');
  assert.equal(weekOrders(c, 1)[1].text, 'Truck order: Ariete (1 truck)');
  const upkeep = weekUpkeep(c, 2);
  assert.deepEqual(upkeep.shortages, [
    { name: 'Ariete', reason: 'no stock', demand: 6, strengthLost: 1 },
  ]);
  assert.deepEqual(upkeep.trucked, ['7th Armoured']);
});

test('a route truck assignment names the depot in the weekly view', () => {
  const withDepot = { ...scene, depots: [{ hex: { q: 0, r: 0 }, name: 'Tobruk', side: 'Axis' as const, capacity: 100 }] };
  const record: RecordFile = {
    horizon: 10,
    turns: 1,
    winner: null,
    decisions: [
      {
        turn: 1,
        side: 'Axis',
        accepted: [
          { type: 'truckOrder', assignments: [{ route: { q: 0, r: 0 }, points: 2 }] },
        ],
        ended_turn: true,
      },
    ],
    events: [
      { type: 'truckOrder', turn: 1, side: 'Axis', assignments: [{ route: { q: 0, r: 0 }, points: 2 }] },
    ],
  };
  const c = buildCampaign(withDepot, record);
  assert.equal(weekOrders(c, 1)[0].text, 'Truck order: route from Tobruk (2 trucks)');
  assert.deepEqual(c.story.weeks[0].sides.Axis.truck_order, [
    { route: { q: 0, r: 0 }, points: 2 },
  ]);
});

test('forward dump stock and losses appear in the weekly views', () => {
  const withDumps: RecordFile = {
    horizon: 10,
    turns: 3,
    winner: null,
    decisions: [
      {
        turn: 1,
        side: 'Axis',
        accepted: [
          { type: 'buildDump', unit: 1 },
          { type: 'stockDump', from: { q: 0, r: 0 }, to: { q: 0, r: 3 }, resource: 'stores', points: 10 },
        ],
        ended_turn: true,
      },
      { turn: 2, side: 'Axis', ended_turn: true },
      { turn: 3, side: 'Allied', ended_turn: true },
    ],
    events: [
      { type: 'dumpBuilt', turn: 1, side: 'Axis', hex: { q: 0, r: 3 }, capacity: { ammo: 0, fuel: 0, stores: 1000, water: 0 } },
      { type: 'dumpStocked', turn: 1, side: 'Axis', from: { q: 0, r: 0 }, to: { q: 0, r: 3 }, resource: 'stores', amount: 10, stock: 10 },
      { type: 'dumpStock', turn: 2, side: 'Axis', hex: { q: 0, r: 3 }, stock: { ammo: 0, fuel: 0, stores: 7, water: 0 } },
      { type: 'dumpLost', turn: 3, side: 'Axis', by: 'Allied', hex: { q: 0, r: 3 }, stock: { ammo: 0, fuel: 0, stores: 7, water: 0 } },
    ],
  };
  const c = buildCampaign(scene, withDumps);
  assert.deepEqual(c.story.weeks[0].dumps, [{ hex: { q: 0, r: 3 }, side: 'Axis', stock: { ammo: 0, fuel: 0, stores: 10, water: 0 } }]);
  assert.deepEqual(c.story.weeks[1].dumps, [{ hex: { q: 0, r: 3 }, side: 'Axis', stock: { ammo: 0, fuel: 0, stores: 7, water: 0 } }]);
  assert.deepEqual(c.story.weeks[2].dumps, []);
  const orders = weekOrders(c, 1);
  assert.equal(orders[0].text, 'Ariete builds a forward supply dump');
  assert.equal(
    orders[1].text,
    'Stocks the forward dump at near Tobruk: 10 stores points from Tobruk',
  );
  assert.deepEqual(weekUpkeep(c, 3).dumpLosses, [{ name: 'near Tobruk', stock: 7, by: 'Allied' }]);
});

test('totals, chart and result wording', () => {
  const c = buildCampaign(scene, record);
  const axis = sideTotals(c, 'Axis');
  assert.equal(axis.attacks, 1);
  assert.equal(axis.weeksCut, 2);
  assert.equal(axis.illegal, 1);
  assert.equal(axis.pasta, 1);
  assert.equal(heldArea(c, 'Allied', 2), 'M0 2V1H1V1H2V2Z');
  assert.equal(heldArea(c, 'Axis', 1), 'M0 0V1H1V0Z');
  assert.equal(resultText('Axis', 'Elimination', 0, 0), 'wins by elimination');
  assert.equal(resultText('Axis', 'ObjectiveControl', 2, 0), 'wins 2 to 0');
  assert.equal(resultText('Axis', 'Points', 320, 110), 'wins 320 to 110');
  assert.equal(resultText('Allied', 'Automatic', 40, 90), 'wins outright');
  assert.equal(resultText('Axis', 'Conditions', 3, 0), 'wins on the victory conditions');
  assert.ok(weekStory(c, 3).title);
});
