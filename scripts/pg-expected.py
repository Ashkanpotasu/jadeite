#!/usr/bin/env python3
"""Liczy pliki *.expected z *.sql na prawdziwym PostgreSQL (opis w core/tests/data/postgres/README.md).

Użycie: pg-expected.py <katalog> <psql...>   np. pg-expected.py core/tests/data/postgres psql -d jd
"""
import os
import subprocess
import sys
from pathlib import Path


def escape(s):
    return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t")


def run(psql, expr, zone):
    # jedno wywołanie na wyrażenie: błąd nie przerywa reszty, a stan sesji nie przechodzi dalej
    p = subprocess.run(
        psql + ["-X", "-A", "-t", "-q", "-v", "VERBOSITY=sqlstate", "-P", "null=<NULL>", "-c", "SELECT " + expr],
        capture_output=True, text=True, env=os.environ | ({"PGTZ": zone} if zone else {}),
    )
    if p.returncode != 0:
        # psql z VERBOSITY=sqlstate pisze „ERROR:  22023”; wcześniejsze linie to ostrzeżenia (NOTICE), nie błąd –
        # np. puste zapytanie tekstowe daje NOTICE i zwykły wynik
        code = "?"
        for line in p.stderr.splitlines():
            words = line.split()
            if len(words) > 1 and words[0] == "ERROR:":
                code = words[1]
        return "ERROR " + code
    out = p.stdout
    if out.endswith("\n"):
        out = out[:-1]
    return escape(out)


def main():
    directory, psql = Path(sys.argv[1]), sys.argv[2:]
    for sql in sorted(directory.glob("*.sql")):
        lines, zone = [], None
        for line in sql.read_text(encoding="utf-8").splitlines():
            expr = line.strip()
            if expr.startswith("-- timezone: "):
                zone = expr.removeprefix("-- timezone: ")  # strefa sesji dla następnych wyrażeń
            if not expr or expr.startswith("--"):
                continue
            if "\t" in expr:
                sys.exit(f"{sql}: tabulator w wyrażeniu: {expr}")
            lines.append(expr + "\t" + run(psql, expr, zone))
        sql.with_suffix(".expected").write_text("\n".join(lines) + "\n", encoding="utf-8")
        print(f"{sql.with_suffix('.expected')}: {len(lines)} wyrażeń")


main()
