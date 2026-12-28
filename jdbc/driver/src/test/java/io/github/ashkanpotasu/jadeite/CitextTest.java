package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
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
import java.sql.Types;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Tekst bez wielkości liter z rozszerzenia {@code citext} (0.15.0, 27e1). */
class CitextTest {

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            check(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/c.jdt")) {
                check(c);
            }
        }
    }

    private static void check(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            assertThrows(SQLException.class, () -> s.execute("CREATE TABLE early (a citext)"));
            s.execute("CREATE EXTENSION citext");
            s.execute("CREATE TABLE person (id int PRIMARY KEY, email citext UNIQUE, tags citext[])");
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO person VALUES (?, ?, ?)")) {
            assertEquals("citext", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setString(2, "Ala@Example.com");
            p.setArray(3, c.createArrayOf("citext", new Object[] {"Kot", null}));
            p.addBatch();
            p.setInt(1, 2);
            p.setObject(2, "Ola@Example.com", Types.OTHER);
            p.setArray(3, c.createArrayOf("text", new Object[] {"Pies"}));
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
            p.setInt(1, 3);
            p.setString(2, "ALA@EXAMPLE.COM");
            p.setNull(3, Types.ARRAY);
            assertEquals("23505", assertThrows(SQLException.class, p::executeUpdate).getSQLState());
        }
        // jak w PostgreSQL: parametr z typem `varchar` porównuje się jako tekst, a bez typu jako `citext`
        assertEquals(0, count(c, "email = ?", p -> p.setString(1, "ALA@EXAMPLE.COM")));
        assertEquals(1, count(c, "email = ?", p -> p.setString(1, "Ala@Example.com")));
        assertEquals(1, count(c, "email = ?::citext", p -> p.setString(1, "ALA@EXAMPLE.COM")));
        assertEquals(1, count(c, "email = ?", p -> p.setObject(1, "ALA@EXAMPLE.COM", Types.OTHER)));
        // to samo, gdy typ leży poza ścieżką sesji, a zapytanie jest powtarzane z innym rodzajem parametru
        try (Statement s = c.createStatement(); PreparedStatement p = c.prepareStatement("SELECT count(*) FROM person WHERE email = ? AND id < ?")) {
            s.execute("CREATE SCHEMA ext; ALTER EXTENSION citext SET SCHEMA ext");
            for (int i = 0; i < 6; i++) {
                if (i % 3 == 0) {
                    p.setString(1, "OLA@example.com");
                } else {
                    p.setObject(1, "OLA@example.com", Types.OTHER);
                }
                p.setInt(2, 10);
                try (ResultSet r = p.executeQuery()) {
                    assertTrue(r.next());
                    assertEquals(i % 3 == 0 ? 0 : 1, r.getInt(1));
                }
            }
            s.execute("ALTER EXTENSION citext SET SCHEMA public");
        }
        try (PreparedStatement p = c.prepareStatement("EXPLAIN SELECT id FROM person WHERE email = ?")) {
            p.setObject(1, "OLA@example.com", Types.OTHER);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertTrue(r.getString(1).contains("person_email_key"), r.getString(1));
            }
        }
        assertEquals(2, count(c, "email LIKE ?", p -> p.setString(1, "%EXAMPLE%")));
        assertEquals(1, count(c, "tags @> ?", p -> p.setArray(1, c.createArrayOf("citext", new Object[] {"KOT"}))));
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT email, tags, lower(email) FROM person ORDER BY id")) {
            assertEquals("citext", r.getMetaData().getColumnTypeName(1));
            assertEquals("_citext", r.getMetaData().getColumnTypeName(2));
            assertEquals(Types.OTHER, r.getMetaData().getColumnType(1)); // jak pgjdbc
            assertEquals("text", r.getMetaData().getColumnTypeName(3));
            assertTrue(r.next());
            assertEquals("Ala@Example.com", r.getString(1));
            assertEquals("Ala@Example.com", r.getObject(1));
            assertEquals("Ala@Example.com", r.getObject(1, String.class));
            assertArrayEquals(new Object[] {"Kot", null}, (Object[]) r.getArray(2).getArray());
            assertTrue(r.next());
            assertFalse(r.next());
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "person", "email")) {
            assertTrue(r.next());
            assertEquals("citext", r.getString("TYPE_NAME"));
            assertEquals(Types.OTHER, r.getInt("DATA_TYPE"));
        }
    }

    private interface Setter {
        void set(PreparedStatement p) throws SQLException;
    }

    private static int count(Connection c, String where, Setter setter) throws SQLException {
        try (PreparedStatement p = c.prepareStatement("SELECT count(*) FROM person WHERE " + where)) {
            setter.set(p);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                return r.getInt(1);
            }
        }
    }
}
