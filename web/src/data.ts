// Talking to the server: fetch helpers, the shapes of its lists, and the hooks
// that turn a saved or a running game into a campaign.
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ControlInfo, DepotView, Event, GameMap, Hex, ModelCall, PlayerInfo, SeatUsage, Side, Unit, WsMessage } from './types';
import type { RecordDecision, RecordFile, Scene } from './story.ts';
import { buildCampaign } from './campaign.ts';
import type { Campaign } from './campaign.ts';

export async function getJson<T>(url: string): Promise<T> {
  const response = await fetch(url);
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error ?? `The server answered ${response.status}.`);
  return body as T;
}

export async function sendJson<T>(method: 'POST' | 'PUT' | 'DELETE', url: string, body?: unknown): Promise<T> {
  const response = await fetch(url, {
    method,
    headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const payload = await response.json().catch(() => null);
  if (!response.ok) throw new Error(payload?.error ?? `The server answered ${response.status}.`);
  return payload as T;
}

export const messageOf = (error: unknown): string => (error instanceof Error ? error.message : String(error));

export interface ScenarioInfo {
  id: string;
  name: string;
  turns: number;
  start_year: number;
  start_month: number;
}

export const scenarioWeeks = (turns: number): string => `${turns} ${turns === 1 ? 'week' : 'weeks'}`;

export const scenarioChoiceLabel = (scenario: ScenarioInfo): string =>
  `${scenario.name}, ${scenarioWeeks(scenario.turns)}`;

/** Blank means unlimited. `undefined` means the text is not a whole number of seconds. */
export function turnLimitSeconds(text: string): number | null | undefined {
  const trimmed = text.trim();
  if (!trimmed) return null;
  const value = Number(trimmed);
  return Number.isInteger(value) && value > 0 ? value : undefined;
}

export const listScenarios = (): Promise<ScenarioInfo[]> =>
  getJson<{ scenarios: ScenarioInfo[] }>('/api/scenarios').then((body) => body.scenarios);

export interface GameRow {
  id: number;
  allied: string;
  axis: string;
  scenario_id: string;
  scenario: string;
  horizon: number;
  turn: number;
  stage: number;
  waiting: boolean;
  running: boolean;
  finished: boolean;
  cancelled: boolean;
}

export interface Seat {
  name: string;
  model: string | null;
  memory: string | null;
  /** Missing for games saved before this was counted. */
  usage?: SeatUsage | null;
}

export interface ReplayRow {
  file: string;
  finished_ms: number;
  scenario_id: string;
  scenario: string;
  allied: Seat;
  axis: Seat;
  winner: Side | null;
  /** Stopped by the viewer; counts for nothing. */
  cancelled?: boolean;
  reason: string;
  allied_score: number;
  axis_score: number;
  turns: number;
  horizon: number;
  illegal_allied: number;
  illegal_axis: number;
  orders_allied: number;
  orders_axis: number;
}

export interface TournamentGame {
  axis: number;
  allied: number;
  status: 'next' | 'live' | 'done' | 'failed';
  game_id: number | null;
  file: string | null;
  winner: Side | null;
  axis_score: number;
  allied_score: number;
  turns: number;
  error: string | null;
}

export interface TournamentInfo {
  id: number;
  name: string;
  created_ms: number;
  scenario_id: string;
  scenario: string;
  horizon: number;
  turn_time_limit_secs?: number | null;
  both_sides: boolean;
  keep_memory: boolean;
  players: { id: string; name: string; model: string | null; memory: string | null }[];
  games: TournamentGame[];
  running: boolean;
  stopping: boolean;
  finished: boolean;
}

export const listPlayers = (): Promise<PlayerInfo[]> =>
  getJson<{ players: PlayerInfo[] }>('/api/players').then((body) => body.players);

/** Loads a list and keeps it fresh while the page is open. */
export function usePolled<T>(load: () => Promise<T>, everyMs = 0): { value: T | null; error: string; reload: () => void } {
  const [value, setValue] = useState<T | null>(null);
  const [error, setError] = useState('');
  const loader = useRef(load);
  loader.current = load;
  const alive = useRef(true);
  const reload = useCallback(() => {
    loader.current().then(
      (next) => {
        if (!alive.current) return;
        setValue(next);
        setError('');
      },
      (reason) => alive.current && setError(messageOf(reason)),
    );
  }, []);
  useEffect(() => {
    alive.current = true;
    reload();
    const timer = everyMs ? setInterval(reload, everyMs) : undefined;
    return () => {
      alive.current = false;
      clearInterval(timer);
    };
  }, [everyMs, reload]);
  return { value, error, reload };
}

interface Board {
  scenario: string;
  horizon: number;
  turn_time_limit_secs?: number | null;
  map: GameMap;
  objectives: Hex[];
  depots: DepotView[];
  allied: string;
  axis: string;
  units: Unit[];
  /** Set on live snapshots. */
  winner?: Side | null;
  game_over?: boolean;
  active?: Side;
}

const sceneOf = (board: Board): Scene => ({
  scenario: board.scenario,
  map: board.map,
  objectives: board.objectives,
  depots: board.depots,
  units: board.units,
  horizon: board.horizon,
});

let openingBoard: Promise<Campaign> | null = null;
/** The campaign at its start, for the pages that show the map without a game. */
export function useOpening(): Campaign | null {
  const [campaign, setCampaign] = useState<Campaign | null>(null);
  useEffect(() => {
    let alive = true;
    openingBoard ??= getJson<Board>('/api/board').then((b) => buildCampaign(sceneOf(b), { horizon: b.horizon, turns: 1 }));
    openingBoard.then((c) => alive && setCampaign(c)).catch(() => {
      openingBoard = null;
    });
    return () => {
      alive = false;
    };
  }, []);
  return campaign;
}

export interface GameSource {
  campaign: Campaign | null;
  names: Record<Side, string>;
  error: string;
  /** Everything the server said about the units, by week. Live games only. */
  details: Map<number, Unit[]>;
  finished: boolean;
  cancelled: boolean;
  /** The saved record, once there is one. */
  file: string | null;
  control: ControlInfo | null;
  /** Thinking time per turn in seconds, or null when unlimited. */
  timeLimitSecs: number | null;
  /** The side whose model is being asked for a plan, and since when. */
  planning: { side: Side; since: number } | null;
  /** What the models were asked and answered lately, oldest first. Live games only. */
  calls: ModelCall[];
  /** What each side's model has used so far. Live games only. */
  usage: Record<Side, SeatUsage> | null;
  /** The last plan asked for, when the model failed to give one. */
  failure: { side: Side; reason: string } | null;
}

const NO_DETAILS = new Map<number, Unit[]>();
const NO_CALLS: ModelCall[] = [];
/** For each side. */
const KEPT_CALLS = 8;
const UNNAMED: Record<Side, string> = { Axis: 'Axis', Allied: 'Allied' };

export function useReplay(file: string | null): GameSource {
  const [loaded, setLoaded] = useState<{ file: string; campaign: Campaign; names: Record<Side, string>; cancelled: boolean; timeLimitSecs: number | null } | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    setError('');
    if (!file) return undefined;
    let alive = true;
    const name = encodeURIComponent(file);
    Promise.all([getJson<Board>(`/api/board?file=${name}`), getJson<RecordFile>(`/api/replay/${name}`)]).then(
      ([board, record]) => {
        if (!alive) return;
        setLoaded({
          file,
          campaign: buildCampaign(sceneOf(board), record),
          names: { Axis: board.axis, Allied: board.allied },
          cancelled: record.cancelled ?? false,
          timeLimitSecs: board.turn_time_limit_secs ?? null,
        });
      },
      (reason) => alive && setError(messageOf(reason)),
    );
    return () => {
      alive = false;
    };
  }, [file]);
  const current = loaded?.file === file ? loaded : null;
  return {
    campaign: current?.campaign ?? null,
    names: current?.names ?? UNNAMED,
    error,
    details: NO_DETAILS,
    finished: true,
    cancelled: current?.cancelled ?? false,
    file,
    control: null,
    timeLimitSecs: current?.timeLimitSecs ?? null,
    planning: null,
    calls: NO_CALLS,
    usage: null,
    failure: null,
  };
}

interface LiveState {
  board: Board | null;
  events: Event[];
  decisions: RecordDecision[];
  details: Map<number, Unit[]>;
  control: ControlInfo | null;
  active: Side | null;
  calls: ModelCall[];
  usage: Record<Side, SeatUsage> | null;
  /** When the game last moved, as far as this page saw. */
  since: number;
  done: { winner: Side | null; turns: number; cancelled: boolean } | null;
}

/** The calls with one more piece: a new call, more of the last part, or a new part. */
export function withThought(calls: ModelCall[], { side, turn, part }: Pick<Extract<WsMessage, { type: 'thought' }>, 'side' | 'turn' | 'part'>): ModelCall[] {
  const own = calls.filter((call) => call.side === side);
  if (part.kind === 'asked') {
    const kept = own.length < KEPT_CALLS ? calls : calls.filter((call) => call !== own[0]);
    return [...kept, { side, turn, parts: [part] }];
  }
  const call = own[own.length - 1];
  if (!call) return calls;
  const last = call.parts[call.parts.length - 1];
  const parts =
    last?.kind === part.kind
      ? [...call.parts.slice(0, -1), { kind: part.kind, text: last.text + part.text }]
      : [...call.parts, part];
  return calls.map((c) => (c === call ? { ...call, parts } : c));
}

export function useLiveGame(id: number | null): GameSource {
  // Messages arrive in bursts, so they collect here and the page follows a few
  // times a second.
  const state = useRef<LiveState | null>(null);
  const [version, setVersion] = useState(0);
  const [error, setError] = useState('');

  useEffect(() => {
    setError('');
    if (id == null) return undefined;
    const live: LiveState = { board: null, events: [], decisions: [], details: new Map(), control: null, active: null, calls: [], usage: null, since: Date.now(), done: null };
    state.current = live;
    setVersion((v) => v + 1);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const touch = (): void => {
      timer ??= setTimeout(() => {
        timer = undefined;
        setVersion((v) => v + 1);
      }, 200);
    };
    let closed = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let socket: WebSocket;
    const connect = (): void => {
      const scheme = window.location.protocol === 'https:' ? 'wss' : 'ws';
      socket = new WebSocket(`${scheme}://${window.location.host}/ws/spectate/${id}`);
      socket.onmessage = (message) => {
        const msg = JSON.parse(message.data) as WsMessage;
        switch (msg.type) {
          case 'snapshot':
            // Also how a reconnected stream starts over.
            live.board = msg;
            live.active = msg.active ?? null;
            live.since = Date.now();
            live.events = [];
            live.decisions = [];
            live.calls = [];
            break;
          case 'history':
            live.events = msg.events;
            live.decisions = msg.decisions;
            break;
          case 'events':
            live.events = [...live.events, ...msg.events];
            break;
          case 'decision':
            live.decisions = [...live.decisions, msg.decision];
            live.since = Date.now();
            break;
          case 'state':
            live.details = new Map(live.details).set(msg.turn, msg.units);
            live.active = msg.active;
            break;
          case 'control':
            if (live.control?.waiting && !msg.waiting) live.since = Date.now();
            live.control = {
              turn: msg.turn,
              stage: msg.stage,
              waiting: msg.waiting,
              running: msg.running,
              finished: msg.finished,
              cancelled: msg.cancelled,
            };
            break;
          case 'transcript':
            live.calls = msg.calls;
            break;
          case 'usage':
            live.usage = { Axis: msg.axis, Allied: msg.allied };
            break;
          case 'thought':
            live.calls = withThought(live.calls, msg);
            break;
          case 'done':
            live.done = { winner: msg.winner, turns: msg.turns, cancelled: msg.cancelled };
            break;
          case 'error':
            closed = true;
            setError(msg.message);
            break;
        }
        touch();
      };
      socket.onclose = () => {
        if (!closed && !live.done && !live.control?.finished) retry = setTimeout(connect, 2000);
      };
    };
    connect();
    return () => {
      closed = true;
      clearTimeout(timer);
      clearTimeout(retry);
      socket.close();
    };
  }, [id]);

  const live = id == null ? null : state.current;
  const { board, events, decisions, done } = live ?? { board: null, events: [], decisions: [], done: null };
  // Joining after the end brings a final snapshot and no 'done'.
  const finished = Boolean(done || board?.game_over || live?.control?.finished);
  const campaign = useMemo(() => {
    if (!board) return null;
    let turns = done?.turns ?? 1;
    for (const event of events) turns = Math.max(turns, event.turn ?? 1);
    return buildCampaign(sceneOf(board), {
      horizon: board.horizon,
      turns,
      winner: done?.winner ?? board.winner ?? null,
      events,
      decisions,
    });
  }, [board, events, decisions, done]);
  void version;
  const control = live?.control ?? null;
  const lastPlan = decisions.filter((d) => !d.implicit).pop();
  return {
    campaign,
    names: board ? { Axis: board.axis, Allied: board.allied } : UNNAMED,
    error,
    details: live?.details ?? NO_DETAILS,
    finished,
    cancelled: Boolean(done?.cancelled || live?.control?.cancelled),
    file: finished && id != null ? `live_${id}.json` : null,
    control,
    timeLimitSecs: board?.turn_time_limit_secs ?? null,
    planning: live?.active && control && !control.waiting && !finished ? { side: live.active, since: live.since } : null,
    calls: live?.calls ?? NO_CALLS,
    usage: live?.usage ?? null,
    failure: lastPlan?.side && lastPlan.model_error ? { side: lastPlan.side, reason: lastPlan.model_error } : null,
  };
}
