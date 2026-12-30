import java.nio.file.*;
import java.sql.*;
import java.util.*;

/**
 * Zgodnosc plikow miedzy wydaniami (30f). Uruchamia go run.sh: stara wersja tworzy bazy (create), nowa je czyta, zmienia i odzyskuje
 * (check), stara dostaje plik zmieniony przez nowa (refuse), a jeden plik przechodzi przez wszystkie wersje po kolei (chain).
 *
 * <p>groups.sql: "## nazwa", potem instrukcje tworzace (po jednej w linii; grupa, ktorej wersja nie zna, jest pomijana), "? zapytanie",
 * "! zmiana" i "!E23505 instrukcja, ktora ma dac ten blad".
 */
public class Compat {
    record Group(String name, List<String> setup, List<String> steps) {}

    static List<Group> groups(String file) throws Exception {
        var all = new ArrayList<Group>();
        for (String l : Files.readAllLines(Path.of(file))) {
            if (l.isBlank()) continue;
            if (l.startsWith("## ")) all.add(new Group(l.substring(3), new ArrayList<>(), new ArrayList<>()));
            else if (l.startsWith("? ") || l.startsWith("!")) all.getLast().steps.add(l);
            else all.getLast().setup.add(l);
        }
        return all;
    }

    static Connection open(String path, String extra) throws SQLException {
        return DriverManager.getConnection("jdbc:jadeite:" + path + extra);
    }

    static String q(Statement s, String sql, boolean sorted) {
        try (ResultSet r = s.executeQuery(sql)) {
            int n = r.getMetaData().getColumnCount();
            var rows = new ArrayList<String>();
            while (r.next()) {
                var b = new StringBuilder();
                for (int i = 1; i <= n; i++) {
                    String v = r.getString(i);
                    b.append(v != null && v.length() > 200 ? v.length() + "#" + v.hashCode() : v).append('|');
                }
                rows.add(b.toString());
            }
            if (sorted) Collections.sort(rows);
            return String.join("\n", rows);
        } catch (SQLException e) {
            return "BLAD " + e.getSQLState() + " " + e.getMessage().lines().findFirst().orElse("");
        }
    }

    /** Wszystkie tabele i zapytania kontrolne grup sprzed pierwszej zmiany. */
    static String dump(Connection c, List<Group> gs, boolean probes) throws SQLException {
        var out = new StringBuilder();
        try (Statement s = c.createStatement()) {
            try { s.execute("SET hnsw.ef_search = 400"); } catch (SQLException e) { }
            var tables = new TreeSet<String>();
            try (ResultSet r = s.executeQuery("SELECT table_schema, table_name, table_type FROM information_schema.tables")) {
                while (r.next()) if (!r.getString(1).equals("information_schema") && !r.getString(1).startsWith("pg_") && r.getString(3).equals("BASE TABLE"))
                    tables.add(r.getString(1).equals("public") ? r.getString(2) : r.getString(1) + "." + r.getString(2));
            }
            for (String t : tables) out.append("=== ").append(t).append('\n').append(q(s, "SELECT * FROM " + t, true)).append('\n');
            if (probes) for (Group g : gs) for (String st : g.steps) {
                if (st.startsWith("!")) break;
                out.append("--- ").append(st).append('\n').append(q(s, st.substring(2), false)).append('\n');
            }
        }
        return out.toString();
    }

    /** Kroki grupy: zmiany, oczekiwane bledy i zapytania. */
    static String steps(Connection c, List<Group> gs) throws SQLException {
        var out = new StringBuilder();
        try (Statement s = c.createStatement()) {
            for (Group g : gs) for (String st : g.steps) {
                if (st.startsWith("? ")) { out.append(st).append('\n').append(q(s, st.substring(2), false)).append('\n'); continue; }
                String want = st.startsWith("!E") ? st.substring(2, 7) : null, sql = st.substring(want == null ? 2 : 8), got = null, msg = "";
                try { s.execute(sql); } catch (SQLException e) { got = e.getSQLState(); msg = e.getMessage(); }
                out.append(st).append(" -> ").append(got).append('\n');
                if (!Objects.equals(want, got)) System.out.println("  NIEZGODNE [" + g.name + "] " + st + " -> " + got + " " + msg);
            }
        }
        return out.toString();
    }

    static List<Group> create(Connection c, List<Group> gs, boolean must) throws SQLException {
        var ok = new ArrayList<Group>();
        c.setAutoCommit(false);
        for (Group g : gs) {
            try (Statement s = c.createStatement()) {
                String now = "";
                try {
                    for (String sql : g.setup) { now = sql; s.execute(sql); }
                    c.commit();
                    ok.add(g);
                } catch (SQLException e) {
                    c.rollback();
                    System.out.println((must ? "  NIEZGODNE " : "  bez ") + g.name + ": " + e.getSQLState() + " " + e.getMessage().lines().findFirst().orElse("") + (must ? " w " + now : ""));
                }
            }
        }
        c.setAutoCommit(true);
        return ok;
    }

    static void copy(Path from, Path to) throws Exception {
        for (String e : new String[] {"", "-wal"}) {
            Path f = Path.of(from + e);
            if (Files.exists(f)) Files.copy(f, Path.of(to + e), StandardCopyOption.REPLACE_EXISTING);
        }
    }

    static List<Group> named(List<Group> all, Path list) throws Exception {
        var names = Files.readAllLines(list);
        return all.stream().filter(g -> names.contains(g.name)).toList();
    }

    static int format(Path p) throws Exception {
        try (var in = Files.newInputStream(p)) { byte[] b = in.readNBytes(20); return b[8] == 'J' ? b[16] & 255 : -1; }
    }

    static void same(String what, String a, String b) throws Exception {
        if (a.equals(b)) { System.out.println("  zgodne: " + what + " (" + a.lines().count() + " linii)"); return; }
        System.out.println("  NIEZGODNE " + what);
        var x = a.lines().toList(); var y = b.lines().toList();
        String head = "";
        for (int i = 0, n = 0; i < Math.max(x.size(), y.size()) && n < 12; i++) {
            String l = i < x.size() ? x.get(i) : "<brak>", m = i < y.size() ? y.get(i) : "<brak>";
            if (l.startsWith("---") || l.startsWith("===") || l.startsWith("? ")) head = l;
            if (!l.equals(m)) { System.out.println("     " + head + "\n       stara: " + l + "\n       nowa:  " + m); n++; }
        }
    }

    public static void main(String[] a) throws Exception {
        var all = groups(a[1]);
        Path d = Path.of(a[2]);
        switch (a[0]) {
            case "create" -> {
                Files.createDirectories(d.resolve("arch"));
                String plain = d + "/plain.jdt";
                List<Group> ok;
                try (Connection c = open(plain, ";walArchive=" + d + "/arch")) {
                    int half = all.size() / 2;
                    ok = new ArrayList<>(create(c, all.subList(0, half), false));
                    Class<?> jc = Class.forName("io.github.ashkanpotasu.jadeite.JadeiteConnection");
                    Object u = c.unwrap(jc);
                    var m = Arrays.stream(jc.getMethods()).filter(x -> x.getName().equals("backupTo") && x.getParameterCount() == 1).findFirst().get();
                    m.invoke(u, m.getParameterTypes()[0] == Path.class ? d.resolve("backup.jdt") : (Object) (d + "/backup.jdt"));
                    ok.addAll(create(c, all.subList(half, all.size()), false));
                    Files.write(d.resolve("groups"), ok.stream().map(Group::name).toList());
                    Files.writeString(d.resolve("dump"), dump(c, ok, true));
                    copy(Path.of(plain), d.resolve("crash.jdt"));
                }
                try (Connection c = open(d + "/enc.jdt", ";password=haslo")) { create(c, ok, true); }
                System.out.println("  format " + format(Path.of(plain)) + ", grup " + ok.size() + "/" + all.size());
            }
            case "check" -> {
                var gs = named(all, d.resolve("groups"));
                String old = Files.readString(d.resolve("dump"));
                for (String f : new String[] {"plain", "crash", "enc"}) {
                    String pw = f.equals("enc") ? ";password=haslo" : "";
                    Path w = d.resolve("new-" + f + ".jdt");
                    copy(d.resolve(f + ".jdt"), w);
                    try (Connection c = open(w.toString(), pw)) { same(f + ", odczyt", old, dump(c, gs, true)); }
                    // odzyskiwanie ze starego pliku
                    var r = io.github.ashkanpotasu.jadeite.JadeiteDriver.recover(d.resolve(f + ".jdt"), d.resolve("rec-" + f + ".jdt"), pw.isEmpty() ? null : "haslo");
                    if (!r.warnings().isEmpty()) System.out.println("  ostrzezenia recover: " + r.warnings());
                    try (Connection c = open(d + "/rec-" + f + ".jdt", pw)) { same(f + ", recover", old, dump(c, gs, true)); }
                    // te same zmiany na starym pliku i na bazie zrobionej od zera nowa wersja
                    try (Connection c = open(w.toString(), pw); Connection n = open("mem:", "")) {
                        if (f.equals("crash")) try (Statement s = c.createStatement()) {
                            s.execute("REINDEX DATABASE"); s.execute("VACUUM");
                            same(f + ", REINDEX i VACUUM", old, dump(c, gs, true));
                        }
                        create(n, gs, true);
                        same(f + ", zmiany", steps(n, gs), steps(c, gs));
                        same(f + ", stan po zmianach", dump(n, gs, false), dump(c, gs, false));
                        // reszta nowych funkcji na starym pliku
                        var rest = all.stream().filter(g -> !gs.contains(g)).toList();
                        create(c, rest, true); create(n, rest, true);
                        same(f + ", nowe funkcje", steps(n, rest), steps(c, rest));
                        String before = dump(c, all, false);
                        try (Statement s = c.createStatement()) { s.execute("VACUUM"); }
                        same(f + ", VACUUM", before, dump(c, all, false));
                        Files.writeString(d.resolve("after-" + f), before);
                    }
                    try (Connection c = open(w.toString(), pw)) { same(f + ", ponowne otwarcie", Files.readString(d.resolve("after-" + f)), dump(c, all, false)); }
                    System.out.println("  format po zmianach " + format(w));
                }
                var r = io.github.ashkanpotasu.jadeite.JadeiteDriver.restore(d.resolve("pitr.jdt"), d.resolve("backup.jdt"), d.resolve("arch"), io.github.ashkanpotasu.jadeite.RestoreTarget.latest(), null);
                try (Connection c = open(d + "/pitr.jdt", "")) { same("kopia + archiwum " + r, old, dump(c, gs, true)); }
            }
            // stara wersja dostaje plik zmieniony przez nowa
            case "refuse" -> {
                for (String f : new String[] {"plain", "enc"})
                    try (Connection c = open(d + "/new-" + f + ".jdt", f.equals("enc") ? ";password=haslo" : "")) { System.out.println("  otworzyla nowy plik"); }
                    catch (SQLException e) { System.out.println("  odmowa: " + e.getSQLState() + " " + e.getMessage()); }
            }
            // jeden plik przechodzi przez wszystkie wersje: a[3] = wersja, a[4] = "crash" zostawia WAL
            case "chain" -> {
                Path f = d.resolve("chain.jdt"), names = d.resolve("chain.groups"), last = d.resolve("chain.dump");
                Files.createDirectories(d);
                var had = Files.exists(names) ? named(all, names) : List.<Group>of();
                try (Connection c = open(f.toString(), "")) {
                    if (!had.isEmpty()) same("lancuch, odczyt w " + a[3], Files.readString(last), dump(c, had, true));
                    var now = new ArrayList<>(had);
                    now.addAll(create(c, all.stream().filter(g -> !had.contains(g)).toList(), false));
                    now.sort(Comparator.comparingInt(all::indexOf));
                    try (Statement s = c.createStatement()) {
                        s.execute("CREATE TABLE IF NOT EXISTS chain_log (id int GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, v text, j jsonb, w tsvector, e vector(3))");
                        if (had.isEmpty()) for (String x : List.of("CREATE INDEX cl_v ON chain_log (v, id)", "CREATE INDEX cl_j ON chain_log USING gin (j)", "CREATE INDEX cl_w ON chain_log USING gin (w)", "CREATE INDEX cl_e ON chain_log USING hnsw (e vector_l2_ops)")) s.execute(x);
                        s.execute("INSERT INTO chain_log (v, j, w, e) SELECT '" + a[3] + "-' || g, ('{\"n\": ' || g || '}')::jsonb, to_tsvector('simple', 'w' || (g % 9) || ' x'), ('[' || g || ',1,2]')::vector FROM generate_series(1, 200) g");
                        s.execute("DELETE FROM chain_log WHERE id % 7 = 3");
                        s.execute("UPDATE chain_log SET v = v || 'u', w = to_tsvector('simple', 'zmiana'), e = '[1,1,1]' WHERE id % 11 = 5");
                        System.out.println("  chain_log: " + q(s, "SELECT count(*), sum(id) FROM chain_log", false));
                    }
                    Files.write(names, now.stream().map(Group::name).toList());
                    Files.writeString(last, dump(c, now, true));
                    if (a[4].equals("crash")) copy(f, d.resolve("chain-crash.jdt"));
                }
                if (a[4].equals("crash")) { Files.deleteIfExists(Path.of(f + "-wal")); copy(d.resolve("chain-crash.jdt"), f); }
            }
        }
    }
}
