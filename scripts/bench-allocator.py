#!/usr/bin/env python3
"""Porównanie alokatorów pamięci w bibliotece natywnej: systemowy `malloc` i `mimalloc` (próba przed decyzją).

Projekt nie zależy od `mimalloc`: skrypt buduje w katalogu tymczasowym małą bibliotekę z `jadeite-ffi` w środku, raz z nim
i raz bez niego (te same wersje zależności), a potem uruchamia `Workload` z jdbc/benchmark na zmianę z każdą z nich.

    cd jdbc && ./mvnw -q -DskipTests package -pl benchmark -am && cd ..
    python3 scripts/bench-allocator.py build /tmp/alloc
    python3 scripts/bench-allocator.py run /tmp/alloc      # zmienne BENCH_ROWS (1000000), BENCH_ROUNDS (5)

Osobno, bo na Alpine buduje jeden kontener, a uruchamia drugi. Wynik: tabela median, także w podsumowaniu zadania CI.
"""

import os
import pathlib
import platform
import shutil
import statistics
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
VARIANTS = ["system", "mimalloc"]
PACKAGE = """[package]
name = "alloc-bench"
version = "0.0.0"
edition = "2024"

[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
jadeite-ffi = {{ path = "{ffi}" }}
# `local_dynamic_tls`: bibliotekę ładuje działająca już Java (dlopen)
mimalloc = {{ version = "=0.1.52", features = ["local_dynamic_tls"], optional = true }}
"""
SOURCE = """#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub use jadeite_native::*;
"""


def build(out):
    crate = out / "crate"
    (crate / "src").mkdir(parents=True, exist_ok=True)
    (crate / "Cargo.toml").write_text(PACKAGE.format(ffi=(ROOT / "ffi").as_posix()))
    (crate / "src/lib.rs").write_text(SOURCE)
    shutil.copy(ROOT / "Cargo.lock", crate / "Cargo.lock")
    suffix = ".dylib" if sys.platform == "darwin" else ".so"
    for v in VARIANTS:
        features = ["--features", v] if v != "system" else []
        subprocess.run(["cargo", "build", "--release", *features], cwd=crate, check=True)
        shutil.copy(crate / f"target/release/liballoc_bench{suffix}", out / f"{v}.lib")


def workload(lib, rows):
    """Jeden przebieg w osobnym procesie: {operacja: (sekundy, liczba operacji, suma kontrolna)} i szczyt pamięci w MiB."""
    classes = [ROOT / "jdbc/driver/target/classes", ROOT / "jdbc/benchmark/target/classes"]
    command = [
        "java", "-Xms1g", "-Xmx1g", "-XX:+AlwaysPreTouch",  # sterta zawsze tak samo duża, więc różnica pamięci to różnica alokatorów
        "--enable-native-access=ALL-UNNAMED", f"-Djadeite.native.path={lib}", "-cp", os.pathsep.join(map(str, classes)),
        "io.github.ashkanpotasu.jadeite.benchmark.Workload", "JADEITE", str(rows),
    ]
    p = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)
    results = {}
    for line in p.stdout:
        if line.startswith("RESULT\t"):
            _, op, value, count, check = line.rstrip("\n").split("\t")
            results[op] = (float(value), int(count), check)
    _, status, usage = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(status)
    if p.returncode != 0 or not results:
        sys.exit(f"{lib}: exit code {p.returncode}, {len(results)} results")
    return results, usage.ru_maxrss / (1 << 20 if sys.platform == "darwin" else 1 << 10)


def run(out):
    rows, rounds = int(os.environ.get("BENCH_ROWS", 1_000_000)), int(os.environ.get("BENCH_ROUNDS", 5))
    times, counts, checks, memory = {}, {}, {}, {v: [] for v in VARIANTS}
    for r in range(rounds):
        for v in VARIANTS if r % 2 == 0 else reversed(VARIANTS):
            print(f"round {r + 1}/{rounds}: {v}", file=sys.stderr, flush=True)
            results, peak = workload(out / f"{v}.lib", rows)
            memory[v].append(peak)
            for op, (value, count, check) in results.items():
                if checks.setdefault(op, check) != check:
                    sys.exit(f"{op}: {v} returned a different result")
                counts[op] = count
                times.setdefault(op, {}).setdefault(v, []).append(value)
    libc = "musl" if list(pathlib.Path("/lib").glob("ld-musl-*")) else platform.libc_ver()[0] or platform.system()
    lines = [f"**{platform.machine()}, {libc}, {os.cpu_count()} CPU, rows {rows}, rounds {rounds}**", "",
             "| operation | system | mimalloc | change |", "|---|---|---|---|"]

    def cell(values, show):
        m = statistics.median(values)
        return f"{show(m)} ({(max(values) - min(values)) / m * 100:.0f}%)"

    for op, by in times.items():
        if op.startswith("size"):
            continue
        a, b = (statistics.median(by[v]) for v in VARIANTS)
        cells = [cell(by[v], lambda s: f"{counts[op] / s:,.0f}/s") for v in VARIANTS]
        lines.append(f"| {op} | {cells[0]} | {cells[1]} | {(a / b - 1) * 100:+.0f}% |")
    a, b = (statistics.median(memory[v]) for v in VARIANTS)
    cells = [cell(memory[v], lambda m: f"{m:,.0f} MiB") for v in VARIANTS]
    lines.append(f"| peak memory (with 1 GiB Java heap) | {cells[0]} | {cells[1]} | {(b / a - 1) * 100:+.0f}% |")
    text = "\n".join(lines)
    print(text)
    (out / "result.md").write_text(text + "\n")


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in ("build", "run"):
        sys.exit(__doc__)
    {"build": build, "run": run}[sys.argv[1]](pathlib.Path(sys.argv[2]).resolve())
