// A model's reply, read as the orders it holds.
//
// The server decides what counts as a plan (`parse_plan` in
// `crates/models/src/adapter.rs`). This reads the same spellings for display
// only, and reads them while the reply is still arriving.

import { hexDistance, whereabouts, worldX, worldY } from './campaign.ts';
import type { Campaign, FrameUnit } from './campaign.ts';
import type { Hex } from './types';

export type OrderKind = 'move' | 'plan' | 'attack' | 'airRecon' | 'bomb' | 'pass' | 'endTurn';

export interface PlanOrder {
  kind: OrderKind;
  unit: number | null;
  /** A hex, a unit, or a place the model named instead of a hex. */
  target: Hex | number | string | null;
  note: string;
  airSupport: number[];
}

type Json = Record<string, unknown>;

const KINDS: Record<string, OrderKind> = {
  move: 'move', march: 'move', advance: 'move', movetounit: 'move', relocate: 'move',
  attack: 'attack', assault: 'attack', engage: 'attack',
  airrecon: 'airRecon', recon: 'airRecon', reconnaissance: 'airRecon', airreconn: 'airRecon',
  bomb: 'bomb', bombing: 'bomb', airbomb: 'bomb', bombard: 'bomb',
  plan: 'plan', setplan: 'plan', intent: 'plan', setobjective: 'plan',
  pass: 'pass', hold: 'pass', skip: 'pass',
  endturn: 'endTurn', end: 'endTurn', done: 'endTurn', finishturn: 'endTurn',
};

const asId = (value: unknown): number | null => (typeof value === 'number' ? value : null);

function asTarget(value: unknown): PlanOrder['target'] {
  if (typeof value === 'number') return value;
  if (typeof value === 'string') {
    const pair = /^\s*(-?\d+)[\s,;]+(-?\d+)\s*$/.exec(value);
    return pair ? { q: Number(pair[1]), r: Number(pair[2]) } : value.trim() || null;
  }
  if (Array.isArray(value)) {
    return value.length === 2 && value.every((n) => typeof n === 'number') ? { q: value[0], r: value[1] } : null;
  }
  const { q, r } = (value ?? {}) as Json;
  return typeof q === 'number' && typeof r === 'number' ? { q, r } : null;
}

function asOrder(o: Json): PlanOrder | null {
  const named = [o.type, o.action, o.kind, o.name, o.command].find((v) => typeof v === 'string') as string | undefined;
  const key = (named ?? '').toLowerCase().replace(/[^a-z0-9]/g, '');
  const kind = Object.prototype.hasOwnProperty.call(KINDS, key) ? KINDS[key] : null;
  if (!kind) return null;
  const path = Array.isArray(o.path) ? o.path[o.path.length - 1] : undefined;
  const target =
    kind === 'move' ? path ?? o.to ?? o.target ?? o.destination
    : kind === 'plan' ? o.goal ?? o.to ?? o.target ?? o.destination
    : o.target ?? o.victim ?? o.defender;
  const actor = kind === 'attack' ? o.attacker : kind === 'airRecon' || kind === 'bomb' ? o.squadron : undefined;
  return {
    kind,
    unit: asId(actor ?? o.unit ?? o.unitId ?? o.unit_id ?? o.id),
    target: asTarget(target),
    note: typeof o.note === 'string' ? o.note.trim() : '',
    airSupport: Array.isArray(o.airSupport) ? o.airSupport.filter((n): n is number => typeof n === 'number') : [],
  };
}

/** Every finished order in the text, in the order written. Prose and half-written orders are passed over. */
export function readOrders(text: string): PlanOrder[] {
  const orders: PlanOrder[] = [];
  const starts: number[] = [];
  let quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '\\') i++;
      else if (c === '"') quoted = false;
    } else if (c === '"') quoted = starts.length > 0;
    else if (c === '{') starts.push(i);
    else if (c === '}' && starts.length) {
      const start = starts.pop()!;
      try {
        const order = asOrder(JSON.parse(text.slice(start, i + 1)) as Json);
        if (order) orders.push(order);
      } catch {
        // Not JSON, so not an order.
      }
    }
  }
  return orders;
}

const ACTION_KEYS = new Set(['actions', 'plan', 'orders', 'moves']);

/** End of the balanced JSON block starting at `start`, or null while it is unterminated. */
function jsonEnd(text: string, start: number): number | null {
  const closers: string[] = [];
  let quoted = false;
  let escaped = false;
  for (let i = start; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (escaped) escaped = false;
      else if (c === '\\') escaped = true;
      else if (c === '"') quoted = false;
      continue;
    }
    if (c === '"') quoted = true;
    else if (c === '[') closers.push(']');
    else if (c === '{') closers.push('}');
    else if (c === ']' || c === '}') {
      if (closers.pop() !== c) return null;
      if (!closers.length) return i;
    }
  }
  return null;
}

/** Whether an unterminated bracket looks like the start of the JSON plan, not prose. */
function looksLikeJson(text: string, start: number): boolean {
  const rest = text.slice(start);
  return /^\[\s*([{"\]]|$)/.test(rest) || /^\{\s*(["}]|$)/.test(rest);
}

/** A wrapper object's own prose fields, such as {"commentary": ..., "actions": [...]}. */
function wrapperProse(value: unknown): string {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return '';
  const obj = value as Json;
  if (asOrder(obj)) return '';
  return Object.entries(obj)
    .filter(([key, v]) => !ACTION_KEYS.has(key) && typeof v === 'string')
    .map(([, v]) => (v as string).trim())
    .filter(Boolean)
    .join('\n\n');
}

/** Text the model wrote outside the JSON orders, including a wrapper's own prose fields. */
export function readProse(text: string): string {
  const chunks: string[] = [];
  let cursor = 0;
  let i = 0;
  while (i < text.length) {
    if (text[i] !== '[' && text[i] !== '{') {
      i++;
      continue;
    }
    const end = jsonEnd(text, i);
    if (end === null) {
      if (looksLikeJson(text, i)) {
        chunks.push(text.slice(cursor, i));
        cursor = text.length;
        break;
      }
      i++;
      continue;
    }
    const slice = text.slice(i, end + 1);
    if (readOrders(slice).length) {
      chunks.push(text.slice(cursor, i));
      try {
        const commentary = wrapperProse(JSON.parse(slice) as unknown);
        if (commentary) chunks.push(commentary);
      } catch {
        // Not whole JSON, so no wrapper fields to read.
      }
      cursor = end + 1;
      i = end + 1;
      continue;
    }
    i++;
  }
  chunks.push(text.slice(cursor));
  return chunks.join('').replace(/```[a-zA-Z0-9_-]*/g, '').replace(/\n{3,}/g, '\n\n').trim();
}

export interface PlanLine {
  kind: OrderKind;
  text: string;
  note: string;
  /** For a move: how far, and which way on the map in degrees clockwise from east. */
  hexes: number | null;
  heading: number | null;
}

/** Orders given one after another to the same unit. */
export interface PlanGroup {
  id: number | null;
  name: string;
  unit: FrameUnit | null;
  lines: PlanLine[];
}

/** The orders in words, with units where they stood when week `turn` began. */
export function describePlan(campaign: Campaign | null, turn: number, orders: PlanOrder[]): PlanGroup[] {
  const units = new Map<number, FrameUnit>();
  for (const u of campaign?.frames[0]?.units ?? []) units.set(u.id, u);
  const before = campaign && campaign.frames[Math.min(Math.max(turn - 1, 0), campaign.frames.length - 1)];
  const at = new Map<number, Hex>();
  for (const u of before?.units ?? []) {
    units.set(u.id, u);
    at.set(u.id, u.hex);
  }
  const nameOf = (id: number): string => units.get(id)?.name ?? `Unit ${id}`;
  const place = (target: PlanOrder['target']): string => {
    if (target === null) return 'an unclear target';
    if (typeof target === 'number') return nameOf(target);
    if (typeof target === 'string') return target;
    return campaign ? whereabouts(campaign, target) : `hex ${target.q}, ${target.r}`;
  };

  const groups: PlanGroup[] = [];
  for (const { kind, unit: id, target, note, airSupport } of orders) {
    const line: PlanLine = { kind, text: '', note, hexes: null, heading: null };
    if (kind === 'move') {
      line.text = `Move to ${place(target)}`;
      const from = id !== null ? at.get(id) : undefined;
      if (from && target !== null && typeof target === 'object') {
        line.hexes = hexDistance(from, target);
        if (line.hexes > 0) {
          line.heading = Math.round((Math.atan2(worldY(target) - worldY(from), worldX(target) - worldX(from)) * 180) / Math.PI);
        }
        at.set(id!, target);
      }
    } else if (kind === 'plan') line.text = `Goal: ${place(target)}`;
    else if (kind === 'attack') {
      line.text = `Attack ${place(target)}`;
      if (airSupport.length) line.text += `, with air support from ${airSupport.map(nameOf).join(' and ')}`;
    } else if (kind === 'airRecon') line.text = `Scout ${place(target)}`;
    else if (kind === 'bomb') line.text = `Bomb ${place(target)}`;
    else line.text = kind === 'pass' ? 'Pass' : 'End the week';

    const owner = kind === 'pass' || kind === 'endTurn' ? null : id;
    const last = groups[groups.length - 1];
    if (last && owner !== null && last.id === owner) last.lines.push(line);
    else {
      const name = owner !== null ? nameOf(owner) : kind === 'pass' || kind === 'endTurn' ? '' : 'Unnamed unit';
      groups.push({ id: owner, name, unit: owner !== null ? units.get(owner) ?? null : null, lines: [line] });
    }
  }
  return groups;
}
