package io.github.ashkanpotasu.jadeite.benchmark;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.SplittableRandom;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.stream.Stream;

/**
 * Jedna baza, jeden przebieg: ten sam kod JDBC i te same losowe dane dla wszystkich. Najpierw rozgrzewka JIT na małej
 * bazie. Wiersz wyniku: {@code RESULT <operacja> <sekundy> <liczba operacji> <suma kontrolna>}.
 */
public final class Workload {
    private static final int THREADS = 8;
    private static final int CATEGORIES = 1000;
    /** Przy 3 rundach pierwsze odczyty po zapisie trafiały na nieskompilowany jeszcze kod i wychodziły do 10% za wolno. */
    private static final int WARM_UP = 15;

    private final Target target;
    private final Path dir;
    private final int rows;
    private final boolean print;

    private Workload(Target target, Path dir, int rows, boolean print) {
        this.target = target;
        this.dir = dir;
        this.rows = rows;
        this.print = print;
    }

    public static void main(String[] args) throws Exception {
        Target target = Target.valueOf(args[0]);
        for (int i = 0; i < WARM_UP; i++) {
            inTempDir(target, 50_000, false);
        }
        inTempDir(target, Integer.parseInt(args[1]), true);
    }

    private static void inTempDir(Target target, int rows, boolean print) throws Exception {
        Path dir = Files.createTempDirectory("jadeite-bench");
        try {
            new Workload(target, dir, rows, print).run();
        } finally {
            try (Stream<Path> files = Files.walk(dir)) {
                files.sorted(java.util.Comparator.reverseOrder()).forEach(Workload::delete);
            }
        }
    }

    private static void delete(Path p) {
        try {
            Files.delete(p);
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    /** Operacja zwraca sumę kontrolną tego, co przeczytała albo zmieniła. */
    private void time(String op, long count, Callable<Long> body) throws Exception {
        long start = System.nanoTime();
        long check = body.call();
        report(op, (System.nanoTime() - start) / 1e9, count, check);
    }

    private void report(String op, double value, long count, long check) {
        if (print) {
            System.out.println("RESULT\t" + op + "\t" + value + "\t" + count + "\t" + check);
        }
    }

    private static String code(long id) {
        return "C-" + Long.toHexString(id * 0x9E3779B97F4A7C15L); // różne dla różnych id, kolejność losowa
    }

    private void run() throws Exception {
        int lookups = rows * 3 / 10;
        try (Connection c = target.open(dir, false); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE category (id " + target.idType() + " PRIMARY KEY, title VARCHAR(50) NOT NULL)");
            s.execute("CREATE TABLE item (id " + target.idType() + " PRIMARY KEY, code VARCHAR(40) NOT NULL, category_id BIGINT NOT NULL, "
                    + "price BIGINT NOT NULL, name VARCHAR(100) NOT NULL)");
            s.execute("CREATE UNIQUE INDEX item_code ON item (code)");
            s.execute("CREATE INDEX item_category ON item (category_id, id)");
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO category VALUES (?, ?)")) {
                for (int i = 0; i < CATEGORIES; i++) {
                    p.setLong(1, i);
                    p.setString(2, "category " + i);
                    p.executeUpdate();
                }
            }
            c.commit();
        }
        // razem z zamknięciem bazy: H2 i SQLite odkładają część zapisu na później
        time("bulk insert, 2 indexes", rows, this::load);
        long size = 0;
        try (Stream<Path> files = Files.list(dir)) {
            size = files.mapToLong(p -> p.toFile().length()).sum();
        }
        report("size after load", size / 1048576.0, 1, 0);

        try (Connection c = target.open(dir, false)) {
            scan(c); // wczytanie pliku do cache przed pomiarami
            time("select by primary key", lookups, () -> byId(c, lookups, 1));
            time("select by unique text index", lookups, () -> byCode(c, lookups));
            time("index range, 20 rows + join", lookups / 10, () -> page(c, lookups / 10));
            time("read all rows", rows, () -> scan(c));
            time("group by, 1000 groups", 3L * rows, () -> sum(c, "SELECT category_id, count(*), sum(price) FROM item GROUP BY category_id"));
            time("join + group by", 3L * rows, () -> sum(c, "SELECT c.id, count(*), sum(i.price) FROM item i JOIN category c ON c.id = i.category_id "
                    + "WHERE i.price >= 5000 GROUP BY c.id"));
            time("select by primary key, 8 threads", (long) lookups * THREADS, () -> parallel(lookups));
            time("update by primary key, 1 transaction", lookups, () -> update(c, lookups));
            time("delete by primary key, 1 transaction", lookups / 3, () -> deleteRows(c, lookups / 3));
            int commits = rows / 50;
            time("insert, commit per row", commits, () -> commits(c, commits, rows));
        }
        try (Connection c = target.open(dir, true)) {
            if (c != null) {
                int commits = Math.max(rows / 2000, 50);
                time("insert, durable commit per row", commits, () -> commits(c, commits, 2L * rows));
            }
        }
    }

    private long load() throws SQLException {
        long check = 0;
        SplittableRandom r = new SplittableRandom(42);
        try (Connection c = target.open(dir, false)) {
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO item VALUES (?, ?, ?, ?, ?)")) {
                for (int i = 0; i < rows; i++) {
                    check += bind(p, i, r);
                    p.addBatch();
                    if (i % 1000 == 999) {
                        p.executeBatch();
                    }
                }
                p.executeBatch();
            }
            c.commit();
        }
        return check;
    }

    private static long bind(PreparedStatement p, long id, SplittableRandom r) throws SQLException {
        long price = r.nextLong(10_000);
        p.setLong(1, id);
        p.setString(2, code(id));
        p.setLong(3, r.nextLong(CATEGORIES));
        p.setLong(4, price);
        p.setString(5, "Item " + id + " with a name of typical length, " + Long.toHexString(r.nextLong()));
        return price;
    }

    private long byId(Connection c, int n, long seed) throws SQLException {
        SplittableRandom r = new SplittableRandom(seed);
        long check = 0;
        try (PreparedStatement p = c.prepareStatement("SELECT id, code, category_id, price, name FROM item WHERE id = ?")) {
            for (int i = 0; i < n; i++) {
                p.setLong(1, r.nextLong(rows));
                check += read(p);
            }
        }
        return check;
    }

    private long byCode(Connection c, int n) throws SQLException {
        SplittableRandom r = new SplittableRandom(2);
        long check = 0;
        try (PreparedStatement p = c.prepareStatement("SELECT id, code, category_id, price, name FROM item WHERE code = ?")) {
            for (int i = 0; i < n; i++) {
                p.setString(1, code(r.nextLong(rows)));
                check += read(p);
            }
        }
        return check;
    }

    private static long read(PreparedStatement p) throws SQLException {
        long check = 0;
        try (ResultSet rs = p.executeQuery()) {
            while (rs.next()) {
                check += rs.getLong(1) + rs.getString(2).length() + rs.getLong(3) + rs.getLong(4) + rs.getString(5).length();
            }
        }
        return check;
    }

    private static long page(Connection c, int n) throws SQLException {
        SplittableRandom r = new SplittableRandom(3);
        long check = 0;
        try (PreparedStatement p = c.prepareStatement("SELECT i.id, i.code, i.category_id, i.price, c.title FROM item i "
                + "JOIN category c ON c.id = i.category_id WHERE i.category_id = ? ORDER BY i.id LIMIT 20")) {
            for (int i = 0; i < n; i++) {
                p.setLong(1, r.nextLong(CATEGORIES));
                check += read(p);
            }
        }
        return check;
    }

    private static long scan(Connection c) throws SQLException {
        try (PreparedStatement p = c.prepareStatement("SELECT id, code, category_id, price, name FROM item")) {
            return read(p);
        }
    }

    private static long sum(Connection c, String sql) throws SQLException {
        long check = 0;
        for (int i = 0; i < 3; i++) { // trzy razy: jedno wykonanie jest zbyt krótkie
            try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery(sql)) {
                while (rs.next()) {
                    check += rs.getLong(1) * 31 + rs.getLong(2) * 7 + rs.getLong(3);
                }
            }
        }
        return check;
    }

    private long parallel(int n) throws Exception {
        long check = 0;
        try (ExecutorService pool = Executors.newFixedThreadPool(THREADS)) {
            List<Future<Long>> all = new ArrayList<>();
            for (int t = 0; t < THREADS; t++) {
                long seed = 100 + t;
                all.add(pool.submit(() -> {
                    try (Connection c = target.open(dir, false)) {
                        return byId(c, n, seed);
                    }
                }));
            }
            for (Future<Long> f : all) {
                check += f.get();
            }
        }
        return check;
    }

    private long update(Connection c, int n) throws SQLException {
        SplittableRandom r = new SplittableRandom(4);
        long check = 0;
        c.setAutoCommit(false);
        try (PreparedStatement p = c.prepareStatement("UPDATE item SET price = price + ? WHERE id = ?")) {
            for (int i = 0; i < n; i++) {
                p.setLong(1, i % 7);
                p.setLong(2, r.nextLong(rows));
                check += p.executeUpdate();
            }
        }
        c.commit();
        c.setAutoCommit(true);
        return check;
    }

    private long deleteRows(Connection c, int n) throws SQLException {
        SplittableRandom r = new SplittableRandom(5);
        long check = 0;
        c.setAutoCommit(false);
        try (PreparedStatement p = c.prepareStatement("DELETE FROM item WHERE id = ?")) {
            for (int i = 0; i < n; i++) {
                p.setLong(1, r.nextLong(rows));
                check += p.executeUpdate();
            }
        }
        c.commit();
        c.setAutoCommit(true);
        return check;
    }

    private static long commits(Connection c, int n, long firstId) throws SQLException {
        SplittableRandom r = new SplittableRandom(6);
        long check = 0;
        try (PreparedStatement p = c.prepareStatement("INSERT INTO item VALUES (?, ?, ?, ?, ?)")) {
            for (int i = 0; i < n; i++) {
                bind(p, firstId + i, r);
                check += p.executeUpdate();
            }
        }
        return check;
    }
}
