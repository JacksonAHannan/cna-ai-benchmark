import test from 'node:test';
import assert from 'node:assert/strict';
import { describePlan, readOrders, readProse } from '../src/plan.ts';
import { buildCampaign } from '../src/campaign.ts';
import type { Scene } from '../src/story.ts';

const REPLY = `[
  {"type":"plan","unit":6,"goal":{"q":0,"r":0},"note":"Maletti: take {Tobruk}, \\"then\\" hold"},
{"type":"move","unit":6,"to":{"q":0,"r":2}},{"type":"move","unit":6,"to":{"q":0,"r":0}},
{"type":"attack","attacker":7,"target":9,"airSupport":[6]},
{"type":"endTurn"}
]`;

test('orders are read in order, from whole, wrapped and half-written replies', () => {
  const kinds = (text: string) => readOrders(text).map((o) => o.kind);
  assert.deepEqual(kinds(REPLY), ['plan', 'move', 'move', 'attack', 'endTurn']);
  assert.deepEqual(kinds(`Here's my "plan" }:\n\`\`\`json\n{"actions":${REPLY}}\n\`\`\``), ['plan', 'move', 'move', 'attack', 'endTurn']);
  assert.deepEqual(kinds(REPLY.slice(0, REPLY.indexOf('"attack"') + 20)), ['plan', 'move', 'move']);
  assert.deepEqual(kinds('{"actions":[{"type":"pass"},{"type":"mo'), ['pass']);
  assert.deepEqual(kinds('I would rather not.'), []);
});

test('prose around the plan is kept separate from the orders', () => {
  assert.equal(readProse('We hold Tobruk and probe east.\n```json\n[{"type":"pass"},{"type":"endTurn"}]\n```\n'), 'We hold Tobruk and probe east.');
  assert.equal(readProse('[{"type":"pass"},{"type":"endTurn"}]'), '');
  assert.equal(readProse('Note [for the staff]: push now.\n{"actions":[{"type":"pass"}]}'), 'Note [for the staff]: push now.');
  assert.equal(readProse('{"commentary":"Hold the port.","actions":[{"type":"pass"}]}'), 'Hold the port.');
  assert.equal(readProse('Hold the port.\n[{"type":"mo'), 'Hold the port.');
});

test('an example order in prose does not replace the selected plan', () => {
  const text = 'Ending with {"type":"endTurn"} as required:\n[{"type":"pass"},{"type":"endTurn"}]';
  assert.deepEqual(readOrders(text).map((o) => o.kind), ['pass', 'endTurn']);
  assert.equal(readProse(text), 'Ending with {"type":"endTurn"} as required:');
  const draft = 'Draft: [{"type":"pass"}]\nFinal: [{"type":"endTurn"}]';
  assert.deepEqual(readOrders(draft).map((o) => o.kind), ['endTurn']);
  assert.equal(readProse(draft), 'Draft: [{"type":"pass"}]\nFinal:');
});

test('prose braces and quotes do not hide the plan', () => {
  const text = 'Bring up {the 6" guns.\n[{"type":"pass"},{"type":"endTurn"}]';
  assert.deepEqual(readOrders(text).map((o) => o.kind), ['pass', 'endTurn']);
  assert.equal(readProse(text), 'Bring up {the 6" guns.');
  assert.deepEqual(readOrders('[{"type":"pass"},{"type":"endTurn"},]'), []);
});

test('the spellings the server accepts are read too', () => {
  const [move, recon, goal] = readOrders(
    '[{"action":"March","unitId":3,"path":["1,2",[3,4]]},{"type":"recon","unit":4,"target":"5, -6"},{"type":"setPlan","unit":3,"to":"Tobruk"}]',
  );
  assert.deepEqual([move.kind, move.unit, move.target], ['move', 3, { q: 3, r: 4 }]);
  assert.deepEqual([recon.kind, recon.unit, recon.target], ['airRecon', 4, { q: 5, r: -6 }]);
  assert.deepEqual([goal.kind, goal.target], ['plan', 'Tobruk']);
});

const unit = (id: number, name: string, side: 'Axis' | 'Allied', q: number, r: number) => ({
  id, name, side, nationality: 'x', kind: 'Infantry', strength: 4, max_strength: 5, movement: 1, movement_allowance: 1,
  fuel: 1, fuel_capacity: 1, supply: 'InSupply', missions: 0, missions_allowance: 0, ammo: 1, ammo_capacity: 1,
  water: 1, water_capacity: 1, hex: { q, r }, has_attacked: false,
});
const scene: Scene = {
  map: { rows: 1, cols: 1, depots: [], objectives: [], hexes: [{ hex: { q: 0, r: 0 }, terrain: 'Clear', name: 'Tobruk', site: null }] },
  objectives: [{ q: 0, r: 0 }],
  depots: [],
  units: [unit(6, 'Maletti', 'Axis', 0, 5), unit(9, '7th Armoured', 'Allied', 0, 20)],
  horizon: 10,
};

test('supply orders are read as a priority list and explained in the plan', () => {
  const orders = readOrders('[{"type":"supplyOrder","units":[9,6]},{"type":"endTurn"}]');
  assert.deepEqual(orders.map((o) => o.kind), ['supplyOrder', 'endTurn']);
  assert.deepEqual(orders[0].units, [9, 6]);
  const groups = describePlan(buildCampaign(scene, { horizon: 10, turns: 0, winner: null, decisions: [], events: [] }), 1, orders);
  assert.deepEqual(groups.map((g) => g.name), ['Supply order', '']);
  assert.equal(groups[0].lines[0].text, 'Supply order: 7th Armoured → Maletti');
  const cleared = readOrders('[{"type":"supplyOrder","units":[]}]');
  assert.equal(describePlan(null, 1, cleared)[0].lines[0].text, 'Supply order: none (all units go short)');
  const alias = readOrders('[{"type":"supply_order","unit":6}]');
  assert.deepEqual(alias[0].units, [6]);
  const aliasId = readOrders('[{"type":"supplyOrder","unitId":7}]');
  assert.deepEqual(aliasId[0].units, [7]);
  const aliasSnake = readOrders('[{"type":"supplyOrder","unit_id":8}]');
  assert.deepEqual(aliasSnake[0].units, [8]);
});

test('truck orders show formation and route points in the plan', () => {
  const orders = readOrders(
    '[{"type":"truckOrder","assignments":[{"unit":6,"points":1},{"route":{"q":0,"r":0},"points":2}]},{"type":"endTurn"}]',
  );
  assert.deepEqual(orders.map((o) => o.kind), ['truckOrder', 'endTurn']);
  assert.deepEqual(orders[0].assignments, [
    { unit: 6, points: 1 },
    { route: { q: 0, r: 0 }, points: 2 },
  ]);
  const withDepot: Scene = {
    ...scene,
    depots: [{ hex: { q: 0, r: 0 }, name: 'Tobruk', side: 'Axis', capacity: 100 }],
  };
  const groups = describePlan(
    buildCampaign(withDepot, { horizon: 10, turns: 0, winner: null, decisions: [], events: [] }),
    1,
    orders,
  );
  assert.deepEqual(groups.map((g) => g.name), ['Truck order', '']);
  assert.equal(
    groups[0].lines[0].text,
    'Truck order: Maletti (1 truck), route from Tobruk (2 trucks)',
  );
  const cleared = readOrders('[{"type":"truckOrder","assignments":[]}]');
  assert.equal(describePlan(null, 1, cleared)[0].lines[0].text, 'Truck order: none (no trucks assigned)');
  const alias = readOrders('[{"type":"truck_assignments","trucks":[{"unit":6,"points":1}]}]');
  assert.deepEqual(alias[0].assignments, [{ unit: 6, points: 1 }]);
  const single = readOrders('[{"type":"truckOrder","order":{"unit":6,"points":2}}]');
  assert.deepEqual(single[0].assignments, [{ unit: 6, points: 2 }]);
  const loose = readOrders(
    '[{"type":"truckOrder","assignments":[{"unitId":"6","points":"1"},{"depot":{"q":0,"r":0},"points":"2"}]}]',
  );
  assert.deepEqual(loose[0].assignments, [
    { unit: 6, points: 1 },
    { route: { q: 0, r: 0 }, points: 2 },
  ]);
  const topSingle = readOrders('[{"type":"trucks","unitId":7,"points":"1"}]');
  assert.deepEqual(topSingle[0].assignments, [{ unit: 7, points: 1 }]);
});

test('forward dump orders are read and explained in the plan', () => {
  const orders = readOrders(
    '[{"type":"buildDump","unit":6},{"type":"stockDump","from":{"q":0,"r":0},"to":{"q":0,"r":5},"points":10}]',
  );
  assert.deepEqual(orders.map((o) => o.kind), ['buildDump', 'stockDump']);
  assert.deepEqual([orders[1].from, orders[1].to, orders[1].points], [{ q: 0, r: 0 }, { q: 0, r: 5 }, 10]);
  const groups = describePlan(
    buildCampaign(scene, { horizon: 10, turns: 0, winner: null, decisions: [], events: [] }),
    1,
    orders,
  );
  assert.deepEqual(groups.map((g) => g.name), ['Maletti', 'Stock dump']);
  assert.equal(groups[0].lines[0].text, 'Build a forward supply dump');
  assert.equal(groups[1].lines[0].text, 'Stock dump: move 10 supply from Tobruk to near Tobruk');
  const alias = readOrders('[{"type":"supply_dump","from":"0,0","to":"0,5","points":"4"}]');
  assert.equal(alias[0].kind, 'stockDump');
  assert.equal(alias[0].points, 4);
});

test('a unit\'s orders are grouped, named and measured from where it stands', () => {
  const groups = describePlan(buildCampaign(scene, { horizon: 10, turns: 0, winner: null, decisions: [], events: [] }), 1, readOrders(REPLY));
  assert.deepEqual(groups.map((g) => g.name), ['Maletti', 'Unit 7', '']);
  assert.deepEqual(groups[0].lines.map((l) => [l.text, l.hexes]), [['Goal: Tobruk', null], ['Move to near Tobruk', 3], ['Move to Tobruk', 2]]);
  assert.equal(groups[0].lines[0].note, 'Maletti: take {Tobruk}, "then" hold');
  assert.ok(Math.abs(groups[0].lines[1].heading!) > 90, 'heads west');
  assert.equal(groups[1].lines[0].text, 'Attack 7th Armoured, with air support from Maletti');
  assert.equal(groups[2].lines[0].text, 'End the week');
  assert.equal(describePlan(null, 1, readOrders(REPLY))[0].lines[0].text, 'Goal: hex 0, 0');
});
