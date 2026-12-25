package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.junit.jupiter.api.io.TempDir;

/** Role (0.13.0, 25a1) przez JDBC: {@code SET ROLE} w obu trybach zatwierdzania i osobno w każdym połączeniu. */
class RoleTest {

    private static String one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); var r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    @Test
    void roleBelongsToTheConnection() throws SQLException {
        try (Connection a = DriverManager.getConnection("jdbc:jadeite:mem:roles"); Connection b = DriverManager.getConnection("jdbc:jadeite:mem:roles");
                Statement s = a.createStatement()) {
            s.execute("CREATE ROLE anna");
            s.execute("CREATE TABLE note (id int PRIMARY KEY, who text DEFAULT current_user)");
            s.execute("GRANT INSERT ON note TO anna");
            s.execute("SET ROLE anna");
            assertEquals("anna", one(a, "SELECT current_user"));
            assertEquals("jadeite", one(b, "SELECT current_user"));
            for (Connection c : new Connection[] {a, b}) {
                try (var p = c.prepareStatement("INSERT INTO note (id) VALUES (?)")) {
                    for (int i = 0; i < 3; i++) {
                        p.setInt(1, (c == a ? 0 : 10) + i);
                        p.addBatch();
                    }
                    p.executeBatch();
                }
            }
            assertEquals("anna:3,jadeite:3", one(b, "SELECT string_agg(who || ':' || n, ',' ORDER BY who) FROM (SELECT who, count(*) AS n FROM note GROUP BY who) x"));
            s.execute("RESET ROLE");
            assertEquals("jadeite", one(a, "SELECT current_user"));
        }
    }

    /** Uprawnienia (25a2) obowiązują każdą drogę wykonania w JDBC, w procesie i przez TCP. */
    @Test
    void privilegesAreChecked(@TempDir Path dir) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            checkPrivileges(c);
        }
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/p.jdt")) {
            checkPrivileges(c);
        } finally {
            server.stop();
        }
    }

    private static void refused(Executable what) {
        SQLException e = assertThrows(SQLException.class, what);
        assertEquals("42501", (e instanceof BatchUpdateException b ? b.getNextException() == null ? b : b.getNextException() : e).getSQLState(), e.getMessage());
    }

    /** Wiersze metadanych poza uprawnieniami roli {@code without}. */
    private static String rows(ResultSet r, String a, String b, String c, String without) throws SQLException {
        List<String> out = new ArrayList<>();
        try (r) {
            while (r.next()) {
                assertEquals("jadeite", r.getString("GRANTOR"));
                if (!r.getString("GRANTEE").equals(without)) {
                    out.add(r.getString(a) + ":" + r.getString(b) + ":" + r.getString(c));
                }
            }
        }
        return String.join(",", out);
    }

    private static void checkPrivileges(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE ROLE anna");
            s.execute("CREATE TABLE t (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a int, b int)");
            s.execute("CREATE PROCEDURE p() LANGUAGE sql AS 'DELETE FROM t'");
            s.execute("GRANT INSERT (a), SELECT (id, a) ON t TO anna");
            s.execute("GRANT DELETE ON t TO PUBLIC");
            var meta = c.getMetaData();
            assertEquals("DELETE:PUBLIC:NO", rows(meta.getTablePrivileges(null, "public", "t"), "PRIVILEGE", "GRANTEE", "IS_GRANTABLE", "jadeite"));
            assertEquals("a:INSERT:anna,a:SELECT:anna,id:SELECT:anna", rows(meta.getColumnPrivileges(null, "public", "t", "%"), "COLUMN_NAME", "PRIVILEGE", "GRANTEE", "jadeite"));
            s.execute("REVOKE DELETE ON t FROM PUBLIC");
            s.execute("SET ROLE anna");
            try (var p = c.prepareStatement("INSERT INTO t (a) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
                p.setInt(1, 5);
                refused(p::executeUpdate); // RETURNING * czyta też kolumnę b
            }
            try (var p = c.prepareStatement("INSERT INTO t (a) VALUES (?)", new String[] {"id"})) {
                p.setInt(1, 5);
                assertEquals(1, p.executeUpdate());
            }
            for (String column : new String[] {"a", "b"}) {
                try (var p = c.prepareStatement("INSERT INTO t (" + column + ") VALUES (?)")) {
                    for (int i = 0; i < 3; i++) {
                        p.setInt(1, i);
                        p.addBatch();
                    }
                    if (column.equals("a")) {
                        assertEquals(3, p.executeBatch().length);
                    } else {
                        refused(p::executeBatch);
                    }
                }
            }
            assertEquals("4", one(c, "SELECT count(*) FROM t"));
            refused(() -> one(c, "SELECT b FROM t"));
            refused(() -> s.execute("CALL p()"));
            c.setAutoCommit(false);
            refused(() -> one(c, "SELECT id FROM t FOR UPDATE"));
            c.rollback();
            refused(() -> s.executeUpdate("DELETE FROM t"));
            c.rollback();
            s.execute("SET ROLE none");
            s.execute("GRANT DELETE ON t TO anna");
            s.execute("SET ROLE anna"); // uprawnienie z tej samej, niezatwierdzonej transakcji
            assertEquals(4, s.executeUpdate("DELETE FROM t"));
            c.rollback();
            c.setAutoCommit(true);
            assertEquals("4", one(c, "SELECT count(*) FROM t"));
        }
    }

    @Test
    void rollbackRestoresTheRole() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE ROLE anna");
            c.setAutoCommit(false);
            s.execute("CREATE ROLE fresh");
            s.execute("SET ROLE fresh"); // rola z tej samej, niezatwierdzonej transakcji
            assertEquals("fresh", one(c, "SELECT current_user"));
            assertEquals("fresh", one(c, "SHOW role"));
            c.rollback();
            assertEquals("jadeite", one(c, "SELECT current_user"));
            s.execute("SET LOCAL ROLE anna");
            assertEquals("anna", one(c, "SELECT current_user"));
            c.commit();
            assertEquals("none", one(c, "SHOW role"));
            s.execute("SET ROLE anna");
            c.commit();
            assertEquals("anna", one(c, "SELECT current_user"));
            var e = assertThrows(SQLException.class, () -> s.execute("CREATE ROLE other"));
            assertEquals("42501", e.getSQLState());
            c.rollback();
            assertEquals("anna", one(c, "SELECT current_user"));
        }
    }

    /** Funkcja {@code SECURITY DEFINER} i widok działają z prawami właściciela, {@code security_invoker} z prawami pytającego. */
    @Test
    void functionsAndViewsOfTheOwner() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE ROLE anna");
            s.execute("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO anna");
            s.execute("CREATE TABLE secret (id int PRIMARY KEY)");
            s.execute("CREATE TABLE seen (id int PRIMARY KEY)");
            s.execute("REVOKE SELECT ON secret FROM anna");
            s.execute("CREATE VIEW mine WITH (security_invoker = true) AS SELECT * FROM secret");
            s.execute("CREATE VIEW theirs AS SELECT * FROM secret");
            s.execute("CREATE PROCEDURE add(INOUT x int) LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN INSERT INTO secret VALUES (x); x := x + 1; END $$");
            s.execute("SET ROLE anna");
            for (int i = 1; i <= 3; i++) {
                try (var call = c.prepareCall("{call add(?)}")) {
                    call.setInt(1, i);
                    call.registerOutParameter(1, java.sql.Types.INTEGER);
                    call.execute();
                    assertEquals(i + 1, call.getInt(1));
                }
                assertEquals("anna", one(c, "SELECT current_user"));
                refused(() -> one(c, "SELECT count(*) FROM mine"));
                assertEquals(String.valueOf(i), one(c, "SELECT count(*) FROM theirs"));
            }
            assertEquals("0", one(c, "SELECT count(*) FROM seen"));
            s.execute("RESET ROLE");
            s.execute("DROP OWNED BY anna");
            s.execute("DROP ROLE anna");
        }
    }
    /** Polityki wierszy działają na każdej drodze sterownika: zwykłe i przygotowane instrukcje, wsad, klucze generowane, {@code FOR UPDATE}. */
    @Test
    void rowSecurity() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE ROLE anna");
            s.execute("CREATE TABLE note (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, who text DEFAULT current_user, body text)");
            s.execute("INSERT INTO note (who, body) VALUES ('anna', 'a'), ('jan', 'b')");
            s.execute("GRANT ALL ON note TO anna");
            s.execute("CREATE POLICY own ON note USING (who = current_user)");
            s.execute("ALTER TABLE note ENABLE ROW LEVEL SECURITY");
            assertEquals("2", one(c, "SELECT count(*) FROM note"));
            s.execute("SET ROLE anna");
            assertEquals("1", one(c, "SELECT count(*) FROM note"));
            try (var p = c.prepareStatement("INSERT INTO note (who, body) VALUES (?, ?)")) {
                for (String who : new String[] {"anna", "anna", "jan"}) {
                    p.setString(1, who);
                    p.setString(2, "x");
                    p.addBatch();
                }
                c.setAutoCommit(false);
                var e = assertThrows(BatchUpdateException.class, p::executeBatch);
                assertEquals("42501", e.getSQLState());
                c.rollback();
                c.setAutoCommit(true);
                p.setString(1, "jan");
                refused(p::executeUpdate);
            }
            try (var p = c.prepareStatement("INSERT INTO note (body) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
                p.setString(1, "new");
                assertEquals(1, p.executeUpdate());
                assertTrue(p.getGeneratedKeys().next());
            }
            c.setAutoCommit(false);
            try (var rows = s.executeQuery("SELECT id FROM note ORDER BY id FOR UPDATE")) {
                assertTrue(rows.next());
                assertEquals(1, rows.getInt(1));
                assertTrue(rows.next());
                assertFalse(rows.next());
            }
            assertEquals(2, s.executeUpdate("UPDATE note SET body = 'z'"));
            c.commit();
            c.setAutoCommit(true);
            s.execute("RESET ROLE");
            assertEquals("b", one(c, "SELECT body FROM note WHERE who = 'jan'"));
        }
    }
}
