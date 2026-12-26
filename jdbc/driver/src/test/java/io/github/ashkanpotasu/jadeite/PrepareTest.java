package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** PREPARE i EXECUTE w SQL, LOCK TABLE, DISCARD i ON CONFLICT DO SELECT przez JDBC, lokalnie i po TCP. */
class PrepareTest {

    @TempDir
    Path dir;

    @Test
    void locally() throws Exception {
        scenario("jdbc:jadeite:" + dir.resolve("prepare.jdt"));
    }

    @Test
    void withSeveralWriters() throws Exception {
        scenario("jdbc:jadeite:" + dir.resolve("writers.jdt") + ";concurrentWrites=true");
    }

    @Test
    void overTcp() throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            scenario("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/prepare.jdt");
        }
    }

    private static void scenario(String url) throws SQLException {
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int PRIMARY KEY, name varchar(20))");
            s.execute("INSERT INTO t VALUES (1, 'one'), (2, 'two')");
            statements(c, s);
            generated(c);
            locks(url, c, s);
        }
    }

    private static void statements(Connection c, Statement s) throws SQLException {
        assertEquals(0, s.executeUpdate("PREPARE by_id (int) AS SELECT name FROM t WHERE id = $1"));
        assertEquals("two", one(s, "EXECUTE by_id(2)"));
        try (var p = c.prepareStatement("EXECUTE by_id(?)")) {
            assertEquals(1, p.getParameterMetaData().getParameterCount());
            assertEquals(Types.VARCHAR, p.getMetaData().getColumnType(1));
            for (int id = 1; id <= 2; id++) {
                p.setInt(1, id);
                try (ResultSet r = p.executeQuery()) {
                    assertTrue(r.next());
                    assertEquals(id == 1 ? "one" : "two", r.getString("name"));
                }
            }
        }
        s.execute("PREPARE ins (int, text) AS INSERT INTO t VALUES ($1, $2)");
        assertEquals(1, s.executeUpdate("EXECUTE ins(3, 'three')"));
        try (var p = c.prepareStatement("EXECUTE ins(?, ?)")) {
            for (int id = 4; id <= 5; id++) {
                p.setInt(1, id);
                p.setString(2, "n" + id);
                p.addBatch();
            }
            int[] counts = p.executeBatch();
            assertEquals(2, counts.length);
            assertEquals(1, counts[0]);
        }
        assertState("23505", () -> s.execute("EXECUTE ins(3, 'again')"));
        assertState("26000", () -> s.execute("EXECUTE missing"));
        // kilka instrukcji w jednym tekście, w transakcji i po powrocie do savepointu
        s.execute("PREPARE n AS SELECT count(*) FROM t; EXECUTE n");
        c.setAutoCommit(false);
        assertEquals(1, s.executeUpdate("EXECUTE ins(6, 'six')"));
        assertEquals("6", one(s, "EXECUTE n"));
        c.rollback();
        assertEquals("5", one(s, "EXECUTE n"));
        assertState("25001", () -> s.execute("DISCARD ALL"));
        c.rollback();
        c.setAutoCommit(true);
        assertEquals("3", one(s, "SELECT count(*) FROM pg_prepared_statements"));
        s.execute("DISCARD ALL");
        assertEquals("0", one(s, "SELECT count(*) FROM pg_prepared_statements"));
    }

    private static void generated(Connection c) throws SQLException {
        try (var p = c.prepareStatement("INSERT INTO t VALUES (?, ?) ON CONFLICT (id) DO SELECT RETURNING name")) {
            p.setInt(1, 1);
            p.setString(2, "other");
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals("one", r.getString(1));
            }
        }
    }

    private static void locks(String url, Connection c, Statement s) throws SQLException {
        assertState("25P01", () -> s.execute("LOCK TABLE t"));
        c.setAutoCommit(false);
        s.execute("LOCK TABLE t IN EXCLUSIVE MODE");
        try (Connection other = DriverManager.getConnection(url); Statement o = other.createStatement()) {
            assertEquals("5", one(o, "SELECT count(*) FROM t"));
            other.setAutoCommit(false);
            SQLException e = assertThrows(SQLException.class, () -> o.execute("LOCK TABLE t IN EXCLUSIVE MODE NOWAIT"));
            assertEquals("55P03", e.getSQLState());
            assertTrue(e.getMessage().contains("could not obtain lock on relation"), e.getMessage());
            other.rollback();
            s.execute("UPDATE t SET name = 'locked' WHERE id = 1");
            c.commit();
            o.execute("LOCK TABLE t IN EXCLUSIVE MODE NOWAIT");
            other.commit();
            other.setReadOnly(true);
            assertEquals("locked", one(o, "SELECT name FROM t WHERE id = 1"));
            other.rollback();
        }
        c.setAutoCommit(true);
    }

    private static String one(Statement s, String sql) throws SQLException {
        try (ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    private interface Action {
        void run() throws SQLException;
    }

    private static void assertState(String state, Action action) {
        assertEquals(state, assertThrows(SQLException.class, action::run).getSQLState());
    }
}
