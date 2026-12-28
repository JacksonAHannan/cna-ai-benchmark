#!/usr/bin/env bash
# Print the league table from the memory service. The numbers come from the
# store, not from files in this repository: every finished game was posted as a
# Game node, and each player is a PLAYED edge into it. Games are grouped by
# scenario and length so players are only compared on the same game.
set -euo pipefail
. "$(dirname "$0")/env.sh"
need MEMORY_URL

MEMORY_URL="$MEMORY_URL" node -e '
const base = process.env.MEMORY_URL.replace(/\/$/, "");

const print = (rows) => {
  const sorted = [...rows].sort((a, b) => b.wins - a.wins || b.games - a.games);
  const head = ["player", "model", "arm", "games", "wins", "orders", "refused", "recalls", "learned"];
  const cells = sorted.map((r) => [
    r.player,
    (r.models ?? []).join(",") || "-",
    (r.modes ?? []).join(",") || "-",
    r.games,
    r.wins,
    r.orders,
    r.refused,
    `${r.blocks}/${r.recalls}`,
    r.learned,
  ]);
  const widths = head.map((h, i) => Math.max(h.length, ...cells.map((c) => String(c[i]).length)));
  const line = (row) => row.map((c, i) => String(c).padStart(widths[i])).join("  ");
  console.log(line(head));
  console.log(widths.map((w) => "-".repeat(w)).join("  "));
  for (const row of cells) console.log(line(row));
  const refused = sorted.reduce((n, r) => n + r.refused, 0);
  const orders = sorted.reduce((n, r) => n + r.orders, 0);
  console.log(`\n${sorted.length} players, ${refused} refused of ${orders} orders (${(100 * refused / Math.max(orders, 1)).toFixed(1)}%)`);
};

(async () => {
  const response = await fetch(`${base}/v1/league`);
  if (!response.ok) throw new Error(`league answered ${response.status}`);
  const body = await response.json();
  const groups = body.groups ?? [];
  if (groups.length === 0) return console.log("no games recorded yet");
  for (const group of groups) {
    const query = new URLSearchParams({ scenario: group.scenario_id, horizon: String(group.horizon) });
    const res = await fetch(`${base}/v1/league?${query}`);
    if (!res.ok) throw new Error(`league answered ${res.status}`);
    const rows = (await res.json()).rows ?? [];
    const weeks = group.horizon === 1 ? "week" : "weeks";
    console.log(`\n${group.scenario}, ${group.horizon} ${weeks}`);
    print(rows);
  }
})().catch((error) => {
  console.error(error.message ?? String(error));
  process.exit(1);
});
'
