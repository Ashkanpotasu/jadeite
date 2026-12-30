#!/usr/bin/env bash
# Czy nowy JAR czyta i zmienia pliki wszystkich wydanych wersji (30f). Pobiera ok. 650 MB, potem trwa ok. minuty.
#   scripts/compat/run.sh jdbc/driver/target/jadeite-1.0.0-SNAPSHOT.jar <katalog roboczy>
set -euo pipefail
new=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$2/jars" "$2/classes" "$2/out"
cd "$2"
base=https://repo1.maven.org/maven2/io/github/ashkanpotasu/jadeite
versions=$(curl -sf "$base/maven-metadata.xml" | sed -n 's:.*<version>\(.*\)</version>.*:\1:p')
for v in $versions; do
    [ -f "jars/$v.jar" ] && continue
    curl -sf -o "jars/$v.part" "$base/$v/jadeite-$v.jar"
    [ "$(shasum "jars/$v.part" | cut -c1-40)" = "$(curl -sf "$base/$v/jadeite-$v.jar.sha1" | cut -c1-40)" ] || { echo "$v: zła suma"; exit 1; }
    mv "jars/$v.part" "jars/$v.jar"
done
javac -d classes -cp "$new" "$here/Compat.java"
compat() { java --enable-native-access=ALL-UNNAMED -cp "classes:$1" Compat "$2" "$here/groups.sql" "${@:3}" 2>&1; }
one() {
    rm -rf "db-${1:?}"
    compat "jars/$1.jar" create "db-$1" && compat "$new" check "db-$1" && compat "jars/$1.jar" refuse "db-$1"
}
running=0
for v in $versions; do
    { one "$v" || echo "  NIEZGODNE: program przerwany"; } > "out/$v.txt" &
    running=$((running + 1))
    if [ $((running % 5)) = 0 ]; then wait; fi
done
wait
rm -rf db-chain
i=0
for v in $versions new; do
    jar=jars/$v.jar mode=clean
    [ "$v" = new ] && jar=$new
    [ $((i % 2)) = 1 ] && mode=crash
    compat "$jar" chain db-chain "$v" $mode || echo "  NIEZGODNE: program przerwany"
    i=$((i + 1))
done > out/chain.txt
for v in $versions chain; do echo "$v: zgodnych $(grep -c '^  zgodne' "out/$v.txt"), niezgodnych $(grep -c 'NIEZGODNE' "out/$v.txt" || true)"; done
! grep -h NIEZGODNE out/*.txt
