#!/usr/bin/env python3
"""Compares the outputs of the two parity_bench programs.

    parity_compare.py CPP_OUTPUT RUST_OUTPUT

Prints a Markdown table: indexing time (median, min), entries, keystroke
latency (p50, p99, max over all keystrokes and sessions; also split into
first keystrokes, which scan everything, and the rest), and memory.
"""

import statistics
import sys


def parse(path):
    index, keys, mem = [], [], None
    with open(path) as f:
        for line in f:
            parts = line.split()
            if not parts:
                continue
            if parts[0] == "index":
                index.append((float(parts[1]), int(parts[2])))
            elif parts[0] == "key":
                keys.append((parts[1], float(parts[2])))
            elif parts[0] == "mem":
                mem = (int(parts[1]) / 1024, int(parts[2]) / 1024)
    return index, keys, mem


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, round(p / 100 * (len(values) - 1)))]


# Keystrokes that start a new query (nothing to refine from)
FRESH = {"s", "c", "p"}


def rows(index, keys, mem):
    times = [t for t, _ in index]
    fresh = [t for q, t in keys if q in FRESH]
    rest = [t for q, t in keys if q not in FRESH]
    every = [t for _, t in keys]
    return {
        "index median (ms)": statistics.median(times),
        "index min (ms)": min(times),
        "entries": index[-1][1],
        "keystroke p50, all (ms)": pct(every, 50),
        "keystroke p99, all (ms)": pct(every, 99),
        "keystroke max (ms)": max(every),
        "fresh query p50 (ms)": pct(fresh, 50),
        "refine/backspace p50 (ms)": pct(rest, 50),
        "refine/backspace p99 (ms)": pct(rest, 99),
        "RSS at end (MiB)": mem[0],
        "peak RSS (MiB)": mem[1],
    }


def main():
    cpp = rows(*parse(sys.argv[1]))
    rust = rows(*parse(sys.argv[2]))
    print("| | C++ | Rust | Rust/C++ |")
    print("|---|---:|---:|---:|")
    for key in cpp:
        c, r = cpp[key], rust[key]
        ratio = f"{r / c:.2f}" if c else "-"
        fmt = "{:.0f}" if key == "entries" else "{:.1f}"
        print(f"| {key} | {fmt.format(c)} | {fmt.format(r)} | {ratio} |")


if __name__ == "__main__":
    main()
