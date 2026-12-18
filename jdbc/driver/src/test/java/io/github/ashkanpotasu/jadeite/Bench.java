package io.github.ashkanpotasu.jadeite;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Comparator;
import java.util.stream.Stream;

/**
 * Pomiar sterownika (nie test): {@code mvn -q test-compile} i potem
 * {@code java --enable-native-access=ALL-UNNAMED -cp target/classes:target/classes/META-INF/versions/22:target/test-classes io.github.ashkanpotasu.jadeite.Bench}.
 * Te same operacje co „SQL ...” w {@code core/examples/bench.rs} – różnica to koszt warstwy JDBC i drogi do biblioteki.
 */
public final class Bench {
    private static final int N = 1_000_000;

    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("jadeite-bench");
        try {
            run(dir.resolve("bench.jdt"));
        } finally {
            try (Stream<Path> files = Files.walk(dir)) {
                files.sorted(Comparator.reverseOrder()).forEach(p -> p.toFile().delete());
            }
        }
    }

    private static void rate(String name, long ops, long start) {
        double s = (System.nanoTime() - start) / 1e9;
        System.out.printf("%-44s %8.2f s %14.0f op/s%n", name, s, ops / s);
    }

    private static long[] keys() {
        long[] k = new long[N];
        long x = 0x2545F4914F6CDD1DL;
        for (int i = 0; i < N; i++) {
            k[i] = i;
        }
        for (int i = N - 1; i > 0; i--) { // tasowanie (xorshift, powtarzalne)
            x ^= x << 13;
            x ^= x >>> 7;
            x ^= x << 17;
            int j = (int) Long.remainderUnsigned(x, i + 1);
            long t = k[i];
            k[i] = k[j];
            k[j] = t;
        }
        return k;
    }

    private static void run(Path file) throws SQLException {
        long[] keys = keys();
        byte[] value = new byte[100];
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + file + ";cachePages=32768")) {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE t (id BIGINT PRIMARY KEY, v BYTEA)");
            }
            long start = System.nanoTime();
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                for (int i = 0; i < N; i++) {
                    p.setLong(1, i);
                    p.setBytes(2, value);
                    p.executeUpdate();
                }
            }
            c.commit();
            c.setAutoCommit(true);
            rate("JDBC INSERT sekwencyjny (1 tx)", N, start);

            start = System.nanoTime();
            try (PreparedStatement p = c.prepareStatement("SELECT v FROM t WHERE id = ?")) {
                for (long k : keys) {
                    p.setLong(1, k);
                    try (ResultSet rs = p.executeQuery()) {
                        if (!rs.next() || rs.getBytes(1).length != 100) {
                            throw new IllegalStateException("missing row " + k);
                        }
                    }
                }
            }
            rate("JDBC SELECT po kluczu głównym", N, start);

            start = System.nanoTime();
            long n = 0;
            try (Statement s = c.createStatement()) {
                s.setFetchSize(1000);
                try (ResultSet rs = s.executeQuery("SELECT id, v FROM t WHERE id % 2 = 0")) {
                    while (rs.next()) {
                        n += rs.getLong(1) >= 0 ? 1 : 0;
                    }
                }
            }
            if (n != N / 2) {
                throw new IllegalStateException("scan returned " + n);
            }
            rate("JDBC pełny skan z filtrem (wiersze/s)", N, start);

            start = System.nanoTime();
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("UPDATE t SET v = ? WHERE id = ?")) {
                for (int i = 0; i < 200_000; i++) {
                    p.setBytes(1, value);
                    p.setLong(2, keys[i]);
                    p.executeUpdate();
                }
            }
            c.commit();
            c.setAutoCommit(true);
            rate("JDBC UPDATE po kluczu (1 tx)", 200_000, start);
        }
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + file + "-ac;sync=normal")) {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE a (id INT PRIMARY KEY, v TEXT)");
            }
            long start = System.nanoTime();
            try (PreparedStatement p = c.prepareStatement("INSERT INTO a VALUES (?, ?)")) {
                for (int i = 0; i < 20_000; i++) {
                    p.setInt(1, i);
                    p.setString(2, "x");
                    p.executeUpdate();
                }
            }
            rate("JDBC INSERT autocommit, sync=normal", 20_000, start);
        }
    }
}
