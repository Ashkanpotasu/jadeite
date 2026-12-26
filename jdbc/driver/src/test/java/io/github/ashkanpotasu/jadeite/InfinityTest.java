package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigDecimal;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.Date;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.Period;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** {@code infinity} w datach i interwałach, {@code NaN} w {@code numeric} (0.14.0, 26c): te same wartości Javy co w sterowniku PostgreSQL. */
class InfinityTest {
    /** Umówione liczby milisekund ({@code PGStatement.DATE_POSITIVE_INFINITY} i {@code DATE_NEGATIVE_INFINITY}). */
    private static final long MAX = 9_223_372_036_825_200_000L;
    private static final long MIN = -9_223_372_036_832_400_000L;

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            all(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/i.jdt")) {
                all(c);
            }
        }
    }

    private static void all(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            for (String zone : new String[] {"UTC", "Asia/Tokyo", "America/New_York"}) {
                s.execute("SET TIME ZONE '" + zone + "'");
                read(c);
                write(c);
            }
        }
        numbers(c);
        arrays(c);
    }

    private static void read(Connection c) throws Exception {
        String sql = "SELECT 'infinity'::date, 'infinity'::timestamp, 'infinity'::timestamptz, 'infinity'::interval, "
                + "'-infinity'::date, '-infinity'::timestamp, '-infinity'::timestamptz, '-infinity'::interval";
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            for (int i = 1; i <= 8; i++) {
                assertEquals(i <= 4 ? "infinity" : "-infinity", r.getString(i));
            }
            assertEquals(new Date(MAX), r.getObject(1));
            assertEquals(new Timestamp(MAX), r.getObject(2));
            assertEquals(new Timestamp(MAX), r.getObject(3));
            assertEquals("infinity", r.getObject(4));
            for (int i = 1; i <= 3; i++) {
                assertEquals(MAX, r.getDate(i).getTime());
                assertEquals(MAX, r.getTimestamp(i).getTime());
                assertEquals(MIN, r.getDate(i + 4).getTime());
                assertEquals(MIN, r.getTimestamp(i + 4).getTime());
                assertEquals(LocalDate.MAX, r.getObject(i, LocalDate.class));
                assertEquals(LocalDateTime.MAX, r.getObject(i, LocalDateTime.class));
                assertEquals(OffsetDateTime.MAX, r.getObject(i, OffsetDateTime.class));
                assertEquals(Instant.MIN, r.getObject(i + 4, Instant.class));
                assertEquals(LocalDate.MIN, r.getObject(i + 4, LocalDate.class));
                assertEquals(OffsetDateTime.MIN, r.getObject(i + 4, OffsetDateTime.class));
                int column = i;
                assertThrows(SQLException.class, () -> r.getTime(column));
                assertThrows(SQLException.class, () -> r.getObject(column, LocalTime.class));
            }
            assertThrows(SQLException.class, () -> r.getObject(4, Duration.class));
            assertThrows(SQLException.class, () -> r.getObject(8, Period.class));
        }
    }

    private static void write(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE w (d date, t timestamp, tz timestamptz)");
        }
        Object[][] rows = {
            {LocalDate.MAX, LocalDateTime.MAX, OffsetDateTime.MAX},
            {new Date(MAX), new Timestamp(MAX), new Timestamp(MAX)},
            {LocalDate.MAX, LocalDateTime.MAX, Instant.MAX},
        };
        try (var p = c.prepareStatement("INSERT INTO w VALUES (?, ?, ?)")) {
            for (Object[] row : rows) {
                for (int i = 0; i < 3; i++) {
                    p.setObject(i + 1, row[i]);
                }
                p.executeUpdate();
            }
            p.setObject(1, "infinity", Types.DATE);
            p.setObject(2, "infinity", Types.TIMESTAMP);
            p.setObject(3, "infinity", Types.TIMESTAMP_WITH_TIMEZONE);
            p.executeUpdate();
            p.setDate(1, new Date(MIN));
            p.setTimestamp(2, new Timestamp(MIN));
            p.setObject(3, OffsetDateTime.MIN);
            p.executeUpdate();
        }
        try (Statement s = c.createStatement()) {
            try (ResultSet r = s.executeQuery("SELECT DISTINCT d::text, t::text, tz::text FROM w ORDER BY 1")) {
                for (String want : new String[] {"-infinity", "infinity"}) {
                    assertTrue(r.next());
                    for (int i = 1; i <= 3; i++) {
                        assertEquals(want, r.getString(i));
                    }
                }
                assertTrue(!r.next());
            }
            s.execute("DROP TABLE w");
        }
    }

    private static void numbers(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE n (id int PRIMARY KEY, x numeric)");
        }
        try (var p = c.prepareStatement("INSERT INTO n VALUES (?, ?)")) {
            Object[] values = {Double.NaN, Double.POSITIVE_INFINITY, "-Infinity", new BigDecimal("1.50"), null};
            for (int i = 0; i < values.length; i++) {
                p.setInt(1, i);
                p.setObject(2, values[i], Types.NUMERIC);
                p.executeUpdate();
            }
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT x FROM n ORDER BY id")) {
            assertTrue(r.next());
            assertEquals(Double.NaN, r.getObject(1));
            assertEquals("NaN", r.getString(1));
            assertTrue(Double.isNaN(r.getDouble(1)));
            assertEquals("22003", assertThrows(SQLException.class, () -> r.getBigDecimal(1)).getSQLState());
            assertThrows(SQLException.class, () -> r.getInt(1));
            assertTrue(r.next());
            assertEquals(Double.POSITIVE_INFINITY, r.getObject(1));
            assertEquals("Infinity", r.getString(1));
            assertTrue(r.next());
            assertEquals(Float.NEGATIVE_INFINITY, r.getFloat(1));
            assertTrue(r.next());
            assertEquals(new BigDecimal("1.50"), r.getObject(1));
            assertTrue(r.next());
            assertNull(r.getObject(1));
        }
    }

    private static void arrays(Connection c) throws Exception {
        String sql = "SELECT ARRAY['NaN', 1.5, 'Infinity']::numeric[], ARRAY['infinity', '2024-01-02']::date[], ARRAY['-infinity']::timestamptz[]";
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            assertEquals("{NaN,1.5,Infinity}", r.getString(1));
            assertArrayEquals(new Double[] {Double.NaN, 1.5, Double.POSITIVE_INFINITY}, r.getObject(1, Double[].class));
            assertArrayEquals(new LocalDate[] {LocalDate.MAX, LocalDate.of(2024, 1, 2)}, r.getObject(2, LocalDate[].class));
            assertArrayEquals(new OffsetDateTime[] {OffsetDateTime.MIN}, r.getObject(3, OffsetDateTime[].class));
            assertEquals("{infinity,2024-01-02}", r.getString(2));
        }
        try (var p = c.prepareStatement("SELECT ?::numeric[]::text, ?::date[]::text, ?::timestamptz[]::text")) {
            p.setArray(1, c.createArrayOf("numeric", new Object[] {"NaN", BigDecimal.ONE, Double.NEGATIVE_INFINITY}));
            p.setArray(2, c.createArrayOf("date", new Object[] {LocalDate.MIN, "infinity", new Date(MAX)}));
            p.setArray(3, c.createArrayOf("timestamptz", new Object[] {OffsetDateTime.MAX, "-infinity", new Timestamp(MAX), Instant.MIN}));
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals("{NaN,1,-Infinity}", r.getString(1));
                assertEquals("{-infinity,infinity,infinity}", r.getString(2));
                assertEquals("{infinity,-infinity,infinity,-infinity}", r.getString(3));
            }
        }
    }
}
