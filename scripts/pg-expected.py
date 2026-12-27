#!/usr/bin/env python3
"""Liczy pliki *.expected z *.sql na prawdziwym PostgreSQL (opis w core/tests/data/postgres/README.md).

Użycie: pg-expected.py <katalog> <psql...>   np. pg-expected.py core/tests/data/postgres psql -d jd
"""
import os
import re
import subprocess
import sys
from pathlib import Path


def escape(s):
    return s.replace("\\", "\\\\").replace("\n", "\\n").replace("\t", "\\t")


def run(psql, sql, zone, search_path=None, statement_mode=False, role=None):
    # jedno wywołanie na wyrażenie/instrukcję: błąd nie przerywa reszty, a stan sesji nie przechodzi dalej
    cmd = sql if statement_mode else "SELECT " + sql
    extra = ["-c", f"SET search_path = {search_path}"] if search_path is not None else []
    if role is not None:
        extra += ["-c", f"SET ROLE {role}"]
    p = subprocess.run(
        psql + ["-X", "-A", "-t", "-q", "-v", "VERBOSITY=sqlstate", "-P", "null=<NULL>"] + extra + ["-c", cmd],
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
    # numer procesu przy powiadomieniach (NOTIFY) jest za każdym razem inny
    return escape(re.sub(r"server process with PID \d+", "server process with PID N", out))


def probe_psql_args(psql, db_name):
    args = list(psql)
    for i, a in enumerate(args):
        if a == "-d" and i + 1 < len(args):
            args[i + 1] = db_name
            return args
        if a.startswith("-d") and len(a) > 2:
            args[i] = "-d" + db_name
            return args
    return args + ["-d", db_name]


def install_word_lists(directory, psql):
    """Kopiuje nasze listy słów i reguł do katalogu, w którym szuka ich PostgreSQL (należy do roota, stąd sudo)."""
    files = sorted((directory / "tsearch_data").glob("*.*"))
    if not files:
        return
    query = "SELECT setting FROM pg_config WHERE name = 'SHAREDIR'"
    share = subprocess.run(psql + ["-X", "-A", "-t", "-c", query], check=True, capture_output=True, text=True).stdout.strip()
    target = Path(share) / "tsearch_data"
    sudo = [] if os.access(target, os.W_OK) else ["sudo", "-n"]
    subprocess.run(sudo + ["install", "-m", "644"] + [str(f) for f in files] + [str(target)], check=True)


def main():
    directory, psql = Path(sys.argv[1]), sys.argv[2:]
    install_word_lists(directory, psql)
    for sql in sorted(directory.glob("*.sql")):
        raw_lines = [l.strip() for l in sql.read_text(encoding="utf-8").splitlines()]
        first = next((l for l in raw_lines if l), "")
        statement_mode = first == "-- mode: statements"
        target_psql = psql
        if statement_mode:
            probe_db = "jd_probe"
            # zwykle tej bazy nie ma; bez SET każdy plik dopisywałby do dziennika NOTICE „does not exist, skipping”
            subprocess.run(psql + ["-X", "-q", "-c", "SET client_min_messages = warning", "-c", f"DROP DATABASE IF EXISTS {probe_db}"], check=True)
            subprocess.run(
                psql + ["-X", "-q", "-c", f"CREATE DATABASE {probe_db} TEMPLATE template0 ENCODING 'UTF8' LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8'"],
                check=True,
            )
            target_psql = probe_psql_args(psql, probe_db)
        try:
            lines, zone, search_path, role = [], None, None, None
            for expr in raw_lines:
                if expr.startswith("-- timezone: "):
                    zone = expr.removeprefix("-- timezone: ")  # strefa sesji dla następnych wyrażeń
                if expr.startswith("-- search_path: "):
                    value = expr.removeprefix("-- search_path: ").strip()
                    search_path = None if value.lower() == "default" else value
                if expr.startswith("-- role: "):
                    value = expr.removeprefix("-- role: ").strip()
                    role = None if value.lower() == "default" else value
                if not expr or expr.startswith("--"):
                    continue
                if "\t" in expr:
                    sys.exit(f"{sql}: tabulator w wyrażeniu: {expr}")
                lines.append(expr + "\t" + run(target_psql, expr, zone, search_path, statement_mode, role))
            sql.with_suffix(".expected").write_text("\n".join(lines) + "\n", encoding="utf-8")
            print(f"{sql.with_suffix('.expected')}: {len(lines)} {'instrukcji' if statement_mode else 'wyrażeń'}")
        finally:
            if statement_mode:
                subprocess.run(psql + ["-X", "-q", "-c", "DROP DATABASE IF EXISTS jd_probe"], check=True)


main()
