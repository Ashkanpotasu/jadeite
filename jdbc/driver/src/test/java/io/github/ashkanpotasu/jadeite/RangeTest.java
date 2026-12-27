package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.time.LocalDate;
import java.time.LocalTime;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Zakresy (0.12.0, 24c): wartości jako tekst PostgreSQL, nazwy typów w metadanych. */
class RangeTest {

    @Test
    void local() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            all(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/r.jdt")) {
                all(c);
            }
        }
    }

    private static void all(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE booking (id int PRIMARY KEY, days daterange, at tstzrange, free int4multirange, more daterange[])");
        }
        try (var p = c.prepareStatement("INSERT INTO booking VALUES (?, ?, ?, ?, ?)")) {
            assertEquals("daterange", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setObject(2, "[2026-12-24,2026-12-26]", Types.OTHER);
            p.setObject(3, "[2026-12-24 10:00+00,)", Types.OTHER);
            p.setObject(4, "{[1,3),[3,5),[9,9]}", Types.OTHER);
            p.setArray(5, c.createArrayOf("daterange", new Object[] {"[2026-01-01,2026-01-02]", null, "empty"}));
            assertEquals(1, p.executeUpdate());
            p.setInt(1, 2);
            for (int i = 2; i <= 5; i++) {
                p.setNull(i, Types.OTHER);
            }
            assertEquals(1, p.executeUpdate());
        }
        try (var p = c.prepareStatement("SELECT days, at, free, more, upper(days) AS until FROM booking WHERE days @> ?::date")) {
            p.setObject(1, LocalDate.of(2026, 12, 25));
            try (ResultSet r = p.executeQuery()) {
                var meta = r.getMetaData();
                assertEquals("daterange", meta.getColumnTypeName(1));
                assertEquals(Types.OTHER, meta.getColumnType(1));
                assertEquals("java.lang.String", meta.getColumnClassName(1));
                assertEquals("int4multirange", meta.getColumnTypeName(3));
                assertEquals("_daterange", meta.getColumnTypeName(4));
                assertTrue(r.next());
                assertEquals("[2026-12-24,2026-12-27)", r.getString(1));
                assertEquals("[2026-12-24,2026-12-27)", r.getObject(1));
                assertEquals("[\"2026-12-24 10:00:00+00\",)", r.getString(2));
                assertEquals("{[1,5),[9,10)}", r.getString(3));
                assertArrayEquals(new Object[] {"[2026-01-01,2026-01-03)", null, "empty"}, (Object[]) r.getArray(4).getArray());
                assertEquals("daterange", r.getArray(4).getBaseTypeName());
                assertEquals(LocalDate.of(2026, 12, 27), r.getObject("until", LocalDate.class));
                assertFalse(r.next());
            }
        }
        try (var p = c.prepareStatement("SELECT id FROM booking WHERE days && daterange(?, ?) AND days = ANY (?)")) {
            p.setObject(1, LocalDate.of(2026, 12, 26));
            p.setObject(2, null);
            p.setArray(3, c.createArrayOf("daterange", new Object[] {"[2026-12-24,2026-12-27)"}));
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals(1, r.getInt(1));
            }
        }
        try (Statement s = c.createStatement()) {
            s.execute("SET TIME ZONE 'Europe/Warsaw'");
            try (ResultSet r = s.executeQuery("SELECT at, days FROM booking ORDER BY id")) {
                assertTrue(r.next());
                assertEquals("[\"2026-12-24 11:00:00+01\",)", r.getString(1));
                assertTrue(r.next());
                assertNull(r.getObject(2));
                assertTrue(r.wasNull());
            }
            assertEquals("22000", assertThrows(SQLException.class, () -> s.execute("SELECT '[3,1]'::int4range")).getSQLState());
        }
        own(c);
        try (ResultSet r = c.getMetaData().getColumns(null, null, "booking", "%")) {
            StringBuilder types = new StringBuilder();
            while (r.next()) {
                types.append(r.getString("TYPE_NAME")).append(' ').append(r.getInt("DATA_TYPE")).append(' ');
            }
            assertEquals("int4 4 daterange 1111 tstzrange 1111 int4multirange 1111 _daterange 2003 ", types.toString());
        }
    }

    /** Własny typ zakresu (0.14.0, 26f2). */
    private static void own(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TYPE shift AS RANGE (subtype = time, multirange_type_name = shifts)");
            s.execute("CREATE TABLE duty (id int PRIMARY KEY, at shift, free shifts, more shift[], EXCLUDE USING gist (at WITH &&))");
        }
        try (var p = c.prepareStatement("INSERT INTO duty VALUES (?, ?, ?, ?)")) {
            assertEquals("shift", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setObject(2, "[08:00,16:00)", Types.OTHER);
            p.setObject(3, "{[6:00,7:00),[7:00,8:00)}", Types.OTHER);
            p.setArray(4, c.createArrayOf("shift", new Object[] {"[1:00,2:00]", null}));
            assertEquals(1, p.executeUpdate());
            p.setInt(1, 2);
            assertEquals("23P01", assertThrows(SQLException.class, p::executeUpdate).getSQLState());
        }
        try (var p = c.prepareStatement("SELECT at, free, more, upper(at) FROM duty WHERE at @> ? AND free = ANY (?)")) {
            p.setObject(1, LocalTime.of(9, 30));
            p.setArray(2, c.createArrayOf("shifts", new Object[] {"{[6:00,8:00)}"}));
            try (ResultSet r = p.executeQuery()) {
                var meta = r.getMetaData();
                assertEquals("shift", meta.getColumnTypeName(1));
                assertEquals(Types.OTHER, meta.getColumnType(1));
                assertEquals("shifts", meta.getColumnTypeName(2));
                assertEquals("_shift", meta.getColumnTypeName(3));
                assertTrue(r.next());
                assertEquals("[08:00:00,16:00:00)", r.getObject(1));
                assertEquals("{[06:00:00,08:00:00)}", r.getString(2));
                assertArrayEquals(new Object[] {"[01:00:00,02:00:00]", null}, (Object[]) r.getArray(3).getArray());
                assertEquals(LocalTime.of(16, 0), r.getObject(4, LocalTime.class));
                assertFalse(r.next());
            }
        }
        try (ResultSet r = c.getMetaData().getUDTs(null, "public", "%", null)) {
            assertTrue(r.next());
            assertEquals("shift", r.getString("TYPE_NAME"));
            assertEquals(Types.OTHER, r.getInt("DATA_TYPE"));
            assertFalse(r.next());
        }
    }
}
