#!/usr/bin/env python3
"""Tabela dla rozszerzenia `unaccent`: znaki z reguł Latin-ASCII z CLDR, których nie da się wyliczyć z rozkładu Unicode.

Litery ze znakami (`ą` -> `a`) liczy sam silnik (`core/src/sql/extension/unaccent.rs`), więc tutaj zostają tylko pary takie jak `ł` -> `l`.

Użycie: scripts/latin-ascii.py Latin-ASCII.xml > core/src/sql/extension/latin-ascii.rules
Plik wejściowy: https://github.com/unicode-org/cldr/blob/main/common/transforms/Latin-ASCII.xml (licencja Unicode-3.0, patrz NOTICE).
"""

import re
import sys
import unicodedata
import xml.etree.ElementTree as ET


def is_plain(c):
    return "a" <= c <= "z" or "A" <= c <= "Z" or "\u03b1" <= c <= "\u03c9" or "\u0391" <= c <= "\u03a9"


def is_derived(c):
    parts = unicodedata.normalize("NFKD", c)
    return c.isalpha() and is_plain(parts[0]) and all(is_plain(p) or unicodedata.category(p)[0] == "M" for p in parts)


def main():
    rules = {}
    for line in ET.parse(sys.argv[1]).getroot().find("./transforms/transform/tRule").text.splitlines():
        # `źródło → wynik ; # komentarz`, z jednym znakiem po lewej, także jako \uXXXX
        found = re.match(r"(\\u[0-9a-fA-F]{4}|.) → (.+?) ;(?: |$)", line)
        if not found:
            continue
        source, target = found.groups()
        source = chr(int(source[2:], 16)) if len(source) > 1 else source
        if len(target) > 1 and target[0] == target[-1] == "'":
            target = target[1:-1]
        target = target.replace("\\'", "'").replace('\\"', '"')
        # ℌ ma w CLDR błędny wynik (CLDR-17656)
        if not source.isspace() and not target.isspace() and source != "\u210c" and not is_derived(source):
            rules[source] = target
    print("# Unicode CLDR, Latin-ASCII. Copyright © 1991-2026 Unicode, Inc. SPDX-License-Identifier: Unicode-3.0. Plik tworzy scripts/latin-ascii.py.")
    for source, target in sorted(rules.items()):
        quoted = '"' + target.replace('"', '""') + '"' if re.search(r'[ "]', target) else target
        print(f"{source}\t{quoted}")


main()
