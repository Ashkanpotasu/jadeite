package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;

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
}
