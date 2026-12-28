package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.Statement;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Składnia z plików {@code pg_dump} (0.11.0, 23g2): ostrzeżenia, ustawienia i treść funkcji bez napisu. */
class DumpSyntaxTest {
    @TempDir
    Path dir;

    private interface Body {
        void run(Connection c) throws Exception;
    }

    private void both(Body body) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            body.run(c);
        }
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/dump.jdt")) {
            body.run(c);
        } finally {
            server.stop();
        }
    }

    private static String one(Statement s, String sql) throws SQLException {
        try (ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    @Test
    void ignoredClausesLeaveWarnings() throws Exception {
        both(c -> {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE t (id int PRIMARY KEY, name text)");
                assertNull(s.getWarnings());
                s.execute("ALTER TABLE public.t OWNER TO postgres");
                SQLWarning w = s.getWarnings();
                assertEquals("OWNER TO is ignored: role \"postgres\" does not exist", w.getMessage());
                assertEquals("01000", w.getSQLState());
                assertNull(w.getNextWarning());
                s.execute("SET statement_timeout = 5000");
                assertTrue(s.getWarnings().getMessage().contains("statement_timeout"));
                s.execute("SET statement_timeout = 0");
                assertNull(s.getWarnings());
                assertEquals("42704", assertThrows(SQLException.class, () -> s.execute("GRANT SELECT ON t TO jan")).getSQLState());
            }
        });
    }

    @Test
    void ownParametersFollowTheTransaction() throws Exception {
        both(c -> {
            try (Statement s = c.createStatement(); PreparedStatement p = c.prepareStatement("SELECT set_config('app.user', ?, ?)")) {
                for (Object[] v : List.of(new Object[] {"jan", false}, new Object[] {"ewa", true})) {
                    p.setString(1, (String) v[0]);
                    p.setBoolean(2, (Boolean) v[1]);
                    p.executeQuery().close();
                    assertEquals("jan", one(s, "SELECT current_setting('app.user')")); // lokalna znika z końcem instrukcji
                }
                c.setAutoCommit(false);
                p.executeQuery().close();
                assertEquals("ewa", one(s, "SELECT current_setting('app.user')"));
                c.commit();
                assertEquals("jan", one(s, "SELECT current_setting('app.user')"));
                s.execute("SET app.user = 'ola'");
                c.rollback();
                assertEquals("jan", one(s, "SHOW app.user"));
                c.rollback();
                c.setAutoCommit(true);
            }
        });
    }

    @Test
    void atomicBodiesStayInOneStatement() throws Exception {
        String body = "CREATE FUNCTION f(x int) RETURNS text\nBEGIN ATOMIC SELECT 'a;'; SELECT CASE WHEN x > 1 THEN CASE x WHEN 2 THEN 'two' ELSE 'more' END ELSE 'one' END; END";
        assertEquals(List.of("SELECT 1", " " + body, " SELECT 2"), SqlText.split("SELECT 1; " + body + "; SELECT 2;"));
        // napis w następnej linii jest dalszym ciągiem E'...', więc też zna \\
        assertEquals(List.of("SELECT E'a' -- b\n 'c\\';d'", " x"), SqlText.split("SELECT E'a' -- b\n 'c\\';d'; x"));
        assertEquals(List.of("SELECT E'a' 'c\\'", "d'; x"), SqlText.split("SELECT E'a' 'c\\';d'; x"));
        assertEquals(List.of("SELECT t.atomic", " BEGIN", " SELECT atomic", " END"), SqlText.split("SELECT t.atomic; BEGIN; SELECT atomic; END;"));
        assertEquals(List.of("begin /* x */ atomic select t.end; select \"end\"; end", "x"), SqlText.split("begin /* x */ atomic select t.end; select \"end\"; end;x"));
        both(c -> {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE t (id int); " + body + "; INSERT INTO t VALUES (1), (2);");
                assertEquals("two", one(s, "SELECT f(id) FROM t WHERE id = 2"));
            }
        });
    }
}
