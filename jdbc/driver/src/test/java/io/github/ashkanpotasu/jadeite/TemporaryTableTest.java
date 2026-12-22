package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Savepoint;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Tabele tymczasowe przez JDBC (0.10.0, 22c): każde połączenie ma własne, znikają z połączeniem. */
class TemporaryTableTest {

    private static void run(Connection c, String... statements) throws SQLException {
        try (var s = c.createStatement()) {
            for (String sql : statements) {
                s.execute(sql);
            }
        }
    }

    private static String one(Connection c, String sql) throws SQLException {
        try (var s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    private static List<String> tables(Connection c, String... types) throws SQLException {
        List<String> found = new ArrayList<>();
        try (ResultSet r = c.getMetaData().getTables(null, null, "%", types.length == 0 ? null : types)) {
            while (r.next()) {
                found.add(r.getString("TABLE_NAME") + " " + r.getString("TABLE_TYPE"));
            }
        }
        return found;
    }

    private static void missing(Connection c, String table) {
        assertEquals("42P01", assertThrows(SQLException.class, () -> one(c, "SELECT count(*) FROM " + table)).getSQLState());
    }

    private static void scenario(String url) throws SQLException {
        try (Connection a = DriverManager.getConnection(url); Connection b = DriverManager.getConnection(url)) {
            run(a, "CREATE TABLE item (id INT PRIMARY KEY, v TEXT)", "INSERT INTO item VALUES (1, 'permanent')",
                    "CREATE TEMP TABLE item (id INT PRIMARY KEY, v TEXT)", "CREATE TEMP VIEW short AS SELECT v FROM item");
            try (var ps = a.prepareStatement("INSERT INTO item VALUES (?, ?)")) {
                for (int i = 1; i <= 3; i++) {
                    ps.setInt(1, i);
                    ps.setString(2, "temp" + i);
                    ps.addBatch();
                }
                assertEquals(3, ps.executeBatch().length);
            }
            assertEquals("3", one(a, "SELECT count(*) FROM short"));
            assertEquals("permanent", one(b, "SELECT v FROM item WHERE id = 1"));
            missing(b, "short");

            assertEquals(List.of("item TABLE", "item TEMPORARY TABLE", "short TEMPORARY VIEW"), tables(a));
            assertEquals(List.of("item TEMPORARY TABLE"), tables(a, "TEMPORARY TABLE"));
            assertEquals(List.of("item TABLE"), tables(a, "TABLE", "VIEW"));
            assertEquals(List.of("item TABLE"), tables(b));
            String schema = one(a, "SELECT table_schema FROM information_schema.tables WHERE table_name = 'short'");
            try (ResultSet r = a.getMetaData().getIndexInfo(null, schema, "item", false, false)) {
                assertTrue(r.next());
            }
            try (ResultSet r = b.getMetaData().getIndexInfo(null, schema, "item", false, false)) {
                assertEquals(false, r.next());
            }

            // ON COMMIT w transakcji JDBC
            a.setAutoCommit(false);
            run(a, "CREATE TEMP TABLE work (id INT) ON COMMIT DROP", "CREATE TEMP TABLE batch (id INT) ON COMMIT DELETE ROWS",
                    "INSERT INTO work VALUES (1)", "INSERT INTO batch VALUES (1), (2)");
            Savepoint sp = a.setSavepoint();
            run(a, "DROP TABLE work", "INSERT INTO batch VALUES (3)");
            a.rollback(sp);
            assertEquals("1", one(a, "SELECT count(*) FROM work"));
            assertEquals("2", one(a, "SELECT count(*) FROM batch"));
            a.commit();
            missing(a, "work");
            a.rollback();
            assertEquals("0", one(a, "SELECT count(*) FROM batch"));
            run(a, "CREATE TEMP TABLE undone (id INT)");
            a.rollback();
            missing(a, "undone");
            a.rollback();
        }
        // po zamknięciu połączeń nic nie zostaje, a nowe zaczyna od zera
        try (Connection c = DriverManager.getConnection(url)) {
            assertEquals("permanent", one(c, "SELECT v FROM item"));
            missing(c, "batch");
            assertEquals(List.of("item TABLE"), tables(c));
            run(c, "DROP TABLE item");
        }
    }

    @Test
    void connectionsHaveTheirOwnTables(@TempDir Path dir) throws SQLException {
        scenario("jdbc:jadeite:" + dir.resolve("temp.jdt"));
        scenario("jdbc:jadeite:mem:temporary;keepAlive=true");
        try (var c = DriverManager.getConnection("jdbc:jadeite:mem:temporary")) {
            c.unwrap(JadeiteConnection.class).stopKeepAlive();
        }
    }

    @Test
    void connectionsHaveTheirOwnTablesOverTcp(@TempDir Path dir) throws SQLException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try {
            scenario("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/temp.jdt");
        } finally {
            server.stop();
        }
    }
}
