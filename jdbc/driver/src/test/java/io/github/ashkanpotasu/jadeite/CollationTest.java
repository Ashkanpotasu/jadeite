package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Kolumny bez rozróżniania wielkości liter ({@code COLLATE}): typowe loginy i e-maile przez JDBC. */
class CollationTest {
    @TempDir
    Path dir;

    private static String find(Connection c, String sql, String value) throws SQLException {
        try (PreparedStatement p = c.prepareStatement(sql)) {
            p.setString(1, value);
            try (ResultSet r = p.executeQuery()) {
                return r.next() ? r.getString(1) : null;
            }
        }
    }

    @Test
    void caseInsensitiveLogin() throws SQLException {
        String url = "jdbc:jadeite:" + dir.resolve("collate.jdt");
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)");
            s.execute("CREATE TABLE users (login VARCHAR(50) COLLATE ci PRIMARY KEY, name TEXT COLLATE \"pl-x-icu\")");
            s.execute("INSERT INTO users VALUES ('Anna', 'Żaba'), ('bob', 'Ćma'), ('Celina', 'Zebra')");
            SQLException e = assertThrows(SQLException.class, () -> s.execute("INSERT INTO users VALUES ('ANNA', '')"));
            assertEquals("23505", e.getSQLState());
        }
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            assertEquals("Anna", find(c, "SELECT login FROM users WHERE login = ?", "ANNA"));
            try (ResultSet r = s.executeQuery("SELECT string_agg(name, ',' ORDER BY name) FROM users")) {
                assertTrue(r.next());
                assertEquals("Ćma,Zebra,Żaba", r.getString(1));
            }
            try (ResultSet r = c.getMetaData().getColumns(null, null, "users", "login")) {
                assertTrue(r.next());
                assertEquals("varchar", r.getString("TYPE_NAME"));
                assertEquals(50, r.getInt("COLUMN_SIZE"));
                assertFalse(r.next());
            }
            // blokada wiersza szuka klucza tą samą regułą
            c.setAutoCommit(false);
            assertEquals("bob", find(c, "SELECT login FROM users WHERE login = ? FOR UPDATE", "BOB"));
            try (Connection d = DriverManager.getConnection(url); Statement other = d.createStatement()) {
                SQLException busy = assertThrows(SQLException.class,
                        () -> other.executeQuery("SELECT 1 FROM users WHERE login = 'Bob' FOR UPDATE NOWAIT"));
                assertEquals("55P03", busy.getSQLState());
            }
            c.commit();
        }
    }
}
