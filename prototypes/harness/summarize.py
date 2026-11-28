#!/usr/bin/env python3
"""Prints the median of each metric across runs from results.json as a Markdown table."""
import json, os, statistics
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
d = json.load(open(os.path.join(ROOT, "results.json")))
med = lambda runs, f: statistics.median(f(r) for r in runs)
rows = [
    ("Binary size", lambda v, r: f"{v['size_bytes']/1024:,.0f} KB"),
    ("Startup to connected (ms)", lambda v, r: f"{med(r, lambda x: x['startup_ms']):.1f}"),
    ("Idle RSS (KB)", lambda v, r: f"{med(r, lambda x: x['idle']['rss_kb']):,.0f}"),
    ("Idle private memory (KB)", lambda v, r: f"{med(r, lambda x: x['idle']['private_kb']):,.0f}"),
    ("Idle PSS (KB)", lambda v, r: f"{med(r, lambda x: x['idle']['pss_kb']):,.0f}"),
    ("RSS after load (KB)", lambda v, r: f"{med(r, lambda x: x['loaded']['rss_kb']):,.0f}"),
    ("Private after load (KB)", lambda v, r: f"{med(r, lambda x: x['loaded']['private_kb']):,.0f}"),
    ("Peak RSS (KB)", lambda v, r: f"{med(r, lambda x: x['loaded']['peak_rss_kb']):,.0f}"),
    ("Threads", lambda v, r: f"{med(r, lambda x: x['loaded']['threads']):.0f}"),
    ("Ping round trip p50 (µs)", lambda v, r: f"{med(r, lambda x: x['ping_p50_us']):.0f}"),
    ("Ping round trip p99 (µs)", lambda v, r: f"{med(r, lambda x: x['ping_p99_us']):.0f}"),
    ("Script command p50 (µs)", lambda v, r: f"{med(r, lambda x: x['exec_p50_us']):.0f}"),
    ("Script command p99 (µs)", lambda v, r: f"{med(r, lambda x: x['exec_p99_us']):.0f}"),
    ("Agent CPU for whole workload (ms)", lambda v, r: f"{med(r, lambda x: x['cpu_ms']):.0f}"),
    ("Errors / invalid rejected", lambda v, r: f"{sum(x['errors'] for x in r)} / {sum(x['rejected'] for x in r)}"),
]
names = list(d["results"])
print("| Metric | " + " | ".join(names) + " |")
print("|---|" + "---|" * len(names))
for label, f in rows:
    print(f"| {label} | " + " | ".join(f(d['results'][n], d['results'][n]['runs']) for n in names) + " |")
