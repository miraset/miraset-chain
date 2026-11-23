"""Per-view timeline from the view trace (TODO 8.5.3, src/observability/view_trace.rs).

Merges the `miraset_chain::view_trace` debug lines of OUT_DIR/node0.log..node4.log (runs with
scripts/devnet/view-trace.yml) and summarizes committed and timed-out views: who led, payload
size, when the last validator received the proposal, how many votes the next leader saw, and
which validators missed proposals.
Usage: python3 -I view_trace_summary.py OUT_DIR
"""

import re
import sys
from collections import defaultdict

EVENT = re.compile(r"view_trace: (\w+) (.*)$")
FIELD = re.compile(r"(\w+)=(\S+)")


def load(out):
    views = defaultdict(lambda: defaultdict(list))  # view -> event -> [(node, ts_ms, fields)]
    for node in range(5):
        try:
            with open(f"{out}/node{node}.log", errors="replace") as lines:
                for line in lines:
                    match = EVENT.search(line)
                    if not match:
                        continue
                    fields = dict(FIELD.findall(match.group(2)))
                    try:
                        view, ts = int(fields["view"]), int(fields["ts_ms"])
                    except (KeyError, ValueError):
                        continue  # truncated or malformed line
                    views[view][match.group(1)].append((node, ts, fields))
        except OSError:
            continue
    return views


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * p))] if values else None


def main(out):
    views = load(out)
    rows = []
    for view in sorted(views):
        events = views[view]
        starts = [t for _, t, _ in events.get("start_view", [])]
        if not starts:
            continue
        start = min(starts)
        proposals = events.get("propose", [])
        leader = proposals[0][0] if proposals else None
        size = int(proposals[0][2].get("payload_bytes", 0)) if proposals else None
        receipts = {n: t - start for n, t, _ in events.get("receive_proposal", [])}
        votes = sorted(t - start for _, t, _ in events.get("receive_vote", []))
        certified = bool(events.get("collect_pc"))
        rows.append(dict(view=view, leader=leader, size=size, receipts=receipts, votes=votes,
                         timed_out=bool(events.get("view_timeout")) and not certified))
    if not rows:
        print("no view trace lines (run with scripts/devnet/view-trace.yml)")
        return 1
    timed_out = [r for r in rows if r["timed_out"]]
    print(f"views {len(rows)}, timed out {len(timed_out)} ({len(timed_out) / len(rows):.0%})")
    by_leader = defaultdict(lambda: [0, 0])
    for r in rows:
        by_leader[r["leader"]][0] += 1
        by_leader[r["leader"]][1] += r["timed_out"]
    print("by leader (views, timed out):", {k: tuple(v) for k, v in sorted(by_leader.items(), key=str)})
    missed = defaultdict(int)
    for r in rows:
        if r["leader"] is not None:
            for node in range(5):
                if node not in r["receipts"]:
                    missed[node] += 1
    print("proposals missed per node:", dict(sorted(missed.items())))
    for label, sel in (("certified", [r for r in rows if not r["timed_out"]]), ("timed out", timed_out)):
        props = [r for r in sel if r["leader"] is not None]
        if not props:
            continue
        last = [max(r["receipts"].values()) for r in props if r["receipts"]]
        print(f"\n{label}: {len(sel)} views, {len(props)} with a proposal")
        print("  payload MB p50/p90:", pct([r["size"] / 1e6 for r in props], .5), pct([r["size"] / 1e6 for r in props], .9))
        print("  last proposal receipt ms after view start p50/p90/max:", pct(last, .5), pct(last, .9), max(last, default=None))
        counts = [len(r["votes"]) for r in props]
        print("  votes seen by the next leader:", {k: counts.count(k) for k in sorted(set(counts))})
    print("\nfirst 15 timed-out views (leader, MB, receipt ms per node, vote ms):")
    for r in timed_out[:15]:
        size = None if r["size"] is None else round(r["size"] / 1e6, 2)
        print(f"  v{r['view']} leader {r['leader']} {size} {dict(sorted(r['receipts'].items()))} {r['votes']}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
