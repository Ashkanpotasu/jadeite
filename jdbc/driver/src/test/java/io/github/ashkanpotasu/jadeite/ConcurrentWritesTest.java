package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Savepoint;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Kilka transakcji piszących naraz ({@code concurrentWrites=true}; 0.13.0, 25d). */
class ConcurrentWritesTest {

    private static String url(String name) {
        return "jdbc:jadeite:mem:" + name + ";concurrentWrites=true";
    }

    private static Connection open(String url) throws SQLException {
        return DriverManager.getConnection(url);
    }

    private static int exec(Connection c, String... sql) throws SQLException {
        int n = 0;
        try (Statement s = c.createStatement()) {
            for (String one : sql) {
                n = s.executeUpdate(one);
            }
        }
        return n;
    }

    private static String one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    @Test
    void transactionsDoNotWaitForEachOther() throws SQLException {
        writeAtOnce(url("writers"));
    }

    @Test
    void transactionsDoNotWaitForEachOtherOverTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            writeAtOnce("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/w.jdt;concurrentWrites=true");
        }
    }

    private static void writeAtOnce(String url) throws SQLException {
        try (Connection a = open(url + ";busyTimeout=200"); Connection b = open(url)) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY, n INT)", "INSERT INTO t VALUES (1, 0), (2, 0)");
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            exec(a, "UPDATE t SET n = 1 WHERE id = 1");
            exec(b, "UPDATE t SET n = 2 WHERE id = 2");
            exec(a, "INSERT INTO t VALUES (3, 1)");
            exec(b, "INSERT INTO t VALUES (4, 2)");
            assertEquals("3", one(a, "SELECT count(*) FROM t"));
            // ten sam wiersz: druga czeka, tu do końca busyTimeout
            assertEquals("55P03", assertThrows(SQLException.class, () -> exec(b, "UPDATE t SET n = 5 WHERE id = 1")).getSQLState());
            b.rollback();
            exec(b, "UPDATE t SET n = 2 WHERE id = 2");
            a.commit();
            assertEquals("1", one(b, "SELECT n FROM t WHERE id = 1")); // READ COMMITTED
            b.commit();
            assertEquals("2", one(a, "SELECT n FROM t WHERE id = 2"));
            a.commit();
        }
    }

    @Test
    void savepointsBatchesAndKeys() throws SQLException {
        try (Connection a = open(url("batch") + ";busyTimeout=200"); Connection b = open(url("batch"))) {
            exec(a, "CREATE TABLE t (id INT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, v TEXT UNIQUE)");
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            exec(a, "INSERT INTO t (v) VALUES ('a')");
            Savepoint point = a.setSavepoint();
            for (Connection c : List.of(a, b)) {
                try (PreparedStatement p = c.prepareStatement("INSERT INTO t (v) VALUES (?)")) {
                    for (int i = 0; i < 300; i++) {
                        p.setString(1, (c == a ? "a" : "b") + i);
                        p.addBatch();
                    }
                    assertEquals(300, p.executeBatch().length);
                }
            }
            assertThrows(SQLException.class, () -> exec(a, "INSERT INTO t (v) VALUES ('a7')"));
            a.rollback(point);
            try (PreparedStatement p = b.prepareStatement("INSERT INTO t (v) VALUES ('a7')", Statement.RETURN_GENERATED_KEYS)) {
                p.executeUpdate(); // wartość jest znowu wolna
                try (ResultSet r = p.getGeneratedKeys()) {
                    assertTrue(r.next());
                    assertTrue(r.getInt(1) > 601);
                }
            }
            a.commit();
            b.commit();
            assertEquals("302", one(a, "SELECT count(*) FROM t"));
        }
    }

    /** SERIALIZABLE i zmiana schematu mają bazę dla siebie: czekają, aż skończą ci, którzy już coś zmienili. */
    @Test
    void serializableAndSchemaChangesWait() throws SQLException {
        try (Connection a = open(url("alone") + ";busyTimeout=200"); Connection b = open(url("alone"))) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY)", "CREATE TABLE other (id INT)");
            a.setAutoCommit(false);
            exec(a, "INSERT INTO t VALUES (1)");
            assertEquals("55P03", assertThrows(SQLException.class, () -> exec(b, "ALTER TABLE other ADD COLUMN x INT")).getSQLState());
            b.setTransactionIsolation(Connection.TRANSACTION_SERIALIZABLE);
            b.setAutoCommit(false);
            assertEquals("55P03", assertThrows(SQLException.class, () -> one(b, "SELECT 1")).getSQLState());
            b.rollback();
            a.commit();
            assertEquals("1", one(b, "SELECT count(*) FROM t"));
            assertEquals("55P03", assertThrows(SQLException.class, () -> exec(a, "INSERT INTO t VALUES (2)")).getSQLState());
            a.rollback();
            exec(b, "ALTER TABLE other ADD COLUMN x INT");
            b.commit();
        }
    }

    /** Liczniki zmieniane z wielu wątków, z przerwą w środku transakcji: żadna zmiana nie ginie. */
    @Test
    void manyThreads(@TempDir Path dir) throws Exception {
        String url = "jdbc:jadeite:" + dir.resolve("w.jdt") + ";concurrentWrites=true;sync=normal";
        ExecutorService pool = Executors.newFixedThreadPool(8);
        try (Connection c = open(url)) {
            exec(c, "CREATE TABLE counter (id INT PRIMARY KEY, n INT)", "INSERT INTO counter SELECT g, 0 FROM generate_series(1, 16) g",
                    "CREATE TABLE log (counter INT REFERENCES counter, who INT)");
            List<Future<?>> tasks = new ArrayList<>();
            for (int t = 0; t < 8; t++) {
                int who = t;
                tasks.add(pool.submit(() -> {
                    try (Connection mine = open(url); PreparedStatement up = mine.prepareStatement("UPDATE counter SET n = n + 1 WHERE id = ?");
                            PreparedStatement in = mine.prepareStatement("INSERT INTO log VALUES (?, ?)")) {
                        mine.setAutoCommit(false);
                        for (int i = 0; i < 50; i++) {
                            up.setInt(1, 1 + (who * 7 + i) % 16);
                            up.executeUpdate();
                            Thread.sleep(1);
                            in.setInt(1, 1 + (who * 7 + i) % 16);
                            in.setInt(2, who);
                            in.executeUpdate();
                            mine.commit();
                        }
                    }
                    return null;
                }));
            }
            for (Future<?> task : tasks) {
                task.get(60, TimeUnit.SECONDS);
            }
            assertEquals("400", one(c, "SELECT sum(n) FROM counter"));
            assertEquals("0", one(c, "SELECT count(*) FROM counter c WHERE n <> (SELECT count(*) FROM log WHERE counter = c.id)"));
        } finally {
            pool.shutdownNow();
        }
        assertTrue(Files.exists(dir.resolve("w.jdt")));
    }

    @Test
    void theOptionIsABoolean() {
        assertEquals("22023", assertThrows(SQLException.class, () -> open("jdbc:jadeite:mem:bad;concurrentWrites=maybe")).getSQLState());
    }

    @Test
    void createAndDropIndexConcurrently(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            for (String target : List.of(url("conc_idx"), "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/ci.jdt;concurrentWrites=true")) {
                try (Connection c = open(target)) {
                    exec(c, "CREATE TABLE ci (id INT PRIMARY KEY, v INT)", "INSERT INTO ci SELECT g, g * 2 FROM generate_series(1, 200) g");
                    exec(c, "CREATE INDEX CONCURRENTLY ci_v ON ci (v)");
                    assertEquals("1", one(c, "SELECT count(*) FROM pg_indexes WHERE indexname = 'ci_v'"));
                    assertEquals("10", one(c, "SELECT count(*) FROM ci WHERE v BETWEEN 2 AND 20"));
                    c.setAutoCommit(false);
                    assertEquals("25001", assertThrows(SQLException.class, () -> exec(c, "CREATE INDEX CONCURRENTLY ci_v2 ON ci (v)")).getSQLState());
                    c.rollback();
                    assertEquals("25001", assertThrows(SQLException.class, () -> exec(c, "DROP INDEX CONCURRENTLY ci_v")).getSQLState());
                    c.rollback();
                    c.setAutoCommit(true);
                    exec(c, "DROP INDEX CONCURRENTLY ci_v");
                    assertEquals("0", one(c, "SELECT count(*) FROM pg_indexes WHERE indexname = 'ci_v'"));
                }
            }
        }
    }
}
