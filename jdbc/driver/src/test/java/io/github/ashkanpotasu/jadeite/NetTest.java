package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.net.InetAddress;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Time;
import java.sql.Types;
import java.time.LocalTime;
import java.time.OffsetTime;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Adresy {@code inet}/{@code cidr} i godzina ze strefą {@code timetz} (0.12.0, 24f). */
class NetTest {

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            addresses(c);
            times(c);
            hardware(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/n.jdt")) {
                addresses(c);
                times(c);
                hardware(c);
            }
        }
    }

    private static void addresses(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE host (id int PRIMARY KEY, ip inet, net cidr, other inet[])");
        }
        InetAddress v4 = InetAddress.getByName("192.168.1.5");
        InetAddress v6 = InetAddress.getByName("2001:db8::1");
        try (var p = c.prepareStatement("INSERT INTO host VALUES (?, ?, ?, ?)")) {
            assertEquals("inet", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setObject(2, v4);
            p.setObject(3, "192.168.1.0/24", Types.OTHER);
            p.setArray(4, c.createArrayOf("inet", new Object[] {"10.0.0.1/8", null, "::1"}));
            p.addBatch();
            p.setInt(1, 2);
            p.setObject(2, v6);
            p.setObject(3, null);
            p.setNull(4, Types.ARRAY);
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
        }
        try (var p = c.prepareStatement("SELECT ip, net, other FROM host WHERE ip << ?::cidr OR ip = ? ORDER BY id")) {
            p.setString(1, "192.168.0.0/16");
            p.setObject(2, v6);
            try (ResultSet r = p.executeQuery()) {
                var meta = r.getMetaData();
                assertEquals("inet", meta.getColumnTypeName(1));
                assertEquals("cidr", meta.getColumnTypeName(2));
                assertEquals("_inet", meta.getColumnTypeName(3));
                assertEquals(Types.OTHER, meta.getColumnType(1));
                assertTrue(r.next());
                assertEquals("192.168.1.5", r.getString(1));
                assertEquals("192.168.1.5", r.getObject(1));
                assertEquals(v4, r.getObject(1, InetAddress.class));
                assertEquals("192.168.1.0/24", r.getObject(2));
                assertEquals(InetAddress.getByName("192.168.1.0"), r.getObject(2, InetAddress.class));
                assertArrayEquals(new Object[] {"10.0.0.1/8", null, "::1"}, (Object[]) r.getArray(3).getArray());
                assertThrows(SQLException.class, () -> r.getObject(3, InetAddress.class));
                assertTrue(r.next());
                assertEquals("2001:db8::1", r.getString(1));
                assertEquals(v6, r.getObject(1, InetAddress.class));
                assertFalse(r.next());
            }
        }
        assertEquals("ip inet 1111, net cidr 1111, other _inet 2003", columns(c, "host", "ip", "net", "other"));
    }

    private static void times(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE shift (id int PRIMARY KEY, t timetz, p timetz(0), l time, list timetz[])");
        }
        OffsetTime at = OffsetTime.parse("10:15:30.123456+02:00");
        // środek dnia, żeby strefa JVM nie przeniosła godziny na inną dobę
        Time sql = Time.valueOf("12:30:00");
        try (var p = c.prepareStatement("INSERT INTO shift VALUES (?, ?, ?, ?, ?)")) {
            p.setInt(1, 1);
            p.setObject(2, at);
            p.setObject(3, at, Types.TIME_WITH_TIMEZONE);
            p.setTime(4, sql);
            p.setArray(5, c.createArrayOf("timetz", new Object[] {at, "08:00+01", null}));
            p.executeUpdate();
            p.setInt(1, 2);
            p.setTime(2, sql);
            p.setObject(3, "24:00-03:30", Types.OTHER);
            p.setObject(4, LocalTime.of(7, 0));
            p.setNull(5, Types.ARRAY);
            p.executeUpdate();
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT t, p, l, list FROM shift ORDER BY id")) {
            var meta = r.getMetaData();
            assertEquals("timetz", meta.getColumnTypeName(1));
            assertEquals(Types.TIME_WITH_TIMEZONE, meta.getColumnType(1));
            assertEquals("java.sql.Time", meta.getColumnClassName(1));
            assertEquals(0, meta.getScale(2));
            assertEquals("_timetz", meta.getColumnTypeName(4));
            assertTrue(r.next());
            assertEquals("10:15:30.123456+02", r.getString(1));
            assertEquals(at, r.getObject(1, OffsetTime.class));
            assertEquals(LocalTime.parse("10:15:30.123456"), r.getObject(1, LocalTime.class));
            assertEquals(r.getTime(1), r.getObject(1));
            assertEquals("10:15:30+02", r.getString(2));
            assertEquals(sql, r.getTime(3));
            assertEquals("{10:15:30.123456+02,08:00:00+01,NULL}", r.getString(4));
            assertArrayEquals(new OffsetTime[] {at, OffsetTime.parse("08:00+01:00"), null}, r.getObject(4, OffsetTime[].class));
            assertTrue(r.next());
            // `java.sql.Time` wraca jako ta sama wartość niezależnie od strefy sesji
            assertEquals(sql, r.getTime(1));
            assertEquals(sql, r.getObject(1));
            assertEquals("24:00:00-03:30", r.getString(2));
            assertEquals("07:00:00", r.getString(3));
            assertThrows(SQLException.class, () -> r.getObject(3, OffsetTime.class));
        }
        try (var p = c.prepareStatement("SELECT id FROM shift WHERE t = ?")) {
            p.setTime(1, sql);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals(2, r.getInt(1));
            }
            p.setObject(1, at);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals(1, r.getInt(1));
            }
        }
        assertEquals("t timetz 2013, p timetz 2013, list _timetz 2003", columns(c, "shift", "t", "p", "list"));
    }

    /** Adresy kart sieciowych: tekst, jak w pgjdbc. */
    private static void hardware(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE card (m macaddr PRIMARY KEY, l macaddr8, a macaddr[])");
        }
        try (var p = c.prepareStatement("INSERT INTO card VALUES (?, ?, ?)")) {
            assertEquals("macaddr", p.getParameterMetaData().getParameterTypeName(1));
            p.setObject(1, "08-00-2b-01-02-03", Types.OTHER);
            p.setObject(2, "08:00:2b:01:02:03", Types.OTHER);
            p.setArray(3, c.createArrayOf("macaddr", new Object[] {"8:0:2b:1:2:3", null}));
            assertEquals(1, p.executeUpdate());
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT * FROM card")) {
            assertEquals("macaddr", r.getMetaData().getColumnTypeName(1));
            assertTrue(r.next());
            assertEquals("08:00:2b:01:02:03", r.getObject(1));
            assertEquals("08:00:2b:ff:fe:01:02:03", r.getString(2));
            assertArrayEquals(new Object[] {"08:00:2b:01:02:03", null}, (Object[]) r.getArray(3).getArray());
        }
        assertEquals("m macaddr 1111, l macaddr8 1111, a _macaddr 2003", columns(c, "card", "m", "l", "a"));
    }

    /** Nazwa, typ i kod typu wybranych kolumn według {@code DatabaseMetaData}. */
    private static String columns(Connection c, String table, String... names) throws SQLException {
        StringBuilder out = new StringBuilder();
        for (String name : names) {
            try (ResultSet r = c.getMetaData().getColumns(null, null, table, name)) {
                assertTrue(r.next());
                out.append(out.isEmpty() ? "" : ", ").append(name).append(' ').append(r.getString("TYPE_NAME")).append(' ').append(r.getInt("DATA_TYPE"));
            }
        }
        return out.toString();
    }
}
