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
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Typy geometryczne (0.15.0, 27a i 27b): w Javie są tekstem jak w PostgreSQL. */
class GeometryTest {

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            figures(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/g.jdt")) {
                figures(c);
            }
        }
    }

    private static void figures(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE shop (id int PRIMARY KEY, at point, area polygon, rooms box[], reach circle)");
        }
        try (var p = c.prepareStatement("INSERT INTO shop VALUES (?, ?, ?, ?, ?)")) {
            assertEquals("point", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setObject(2, "(1.5,2)", Types.OTHER);
            p.setObject(3, "((0,0),(4,0),(0,4))", Types.OTHER);
            p.setArray(4, c.createArrayOf("box", new Object[] {"(1,1),(0,0)", null, "(5,5),(2,2)"}));
            p.setObject(5, "<(0,0),3>", Types.OTHER);
            assertEquals(1, p.executeUpdate());
            p.setInt(1, 2);
            p.setNull(2, Types.OTHER);
            p.setNull(3, Types.OTHER);
            p.setNull(4, Types.ARRAY);
            p.setNull(5, Types.OTHER);
            assertEquals(1, p.executeUpdate());
            p.setInt(1, 3);
            p.setObject(2, "(1.5", Types.OTHER);
            SQLException e = assertThrows(SQLException.class, p::executeUpdate);
            assertEquals("22P02", e.getSQLState());
        }
        try (var p = c.prepareStatement("SELECT at, area, rooms, reach, at <-> ?::point FROM shop WHERE at <@ ?::circle OR at IS NULL ORDER BY id")) {
            p.setString(1, "(1.5,5)");
            p.setString(2, "<(0,0),9>");
            try (ResultSet r = p.executeQuery()) {
                var meta = r.getMetaData();
                assertEquals("point", meta.getColumnTypeName(1));
                assertEquals(Types.OTHER, meta.getColumnType(1));
                assertEquals("_box", meta.getColumnTypeName(3));
                assertTrue(r.next());
                assertEquals("(1.5,2)", r.getString(1));
                assertEquals("(1.5,2)", r.getObject(1));
                assertEquals("((0,0),(4,0),(0,4))", r.getObject(2));
                assertEquals("{(1,1),(0,0);NULL;(5,5),(2,2)}", r.getString(3));
                assertEquals("box", r.getArray(3).getBaseTypeName());
                assertArrayEquals(new Object[] {"(1,1),(0,0)", null, "(5,5),(2,2)"}, (Object[]) r.getArray(3).getArray());
                assertEquals("<(0,0),3>", r.getString(4));
                assertEquals(3.0, r.getDouble(5));
                assertTrue(r.next());
                assertNull(r.getObject(1));
                assertFalse(r.next());
            }
        }
        // znaki zapytania w nazwach operatorów podwaja się, jak w pgjdbc
        try (var p = c.prepareStatement("SELECT lseg '[(0,0),(2,2)]' ??# lseg '[(0,2),(2,0)]', ??- lseg '[(0,0),(1,0)]' WHERE 1 = ?")) {
            p.setInt(1, 1);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertTrue(r.getBoolean(1));
                assertTrue(r.getBoolean(2));
            }
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "shop", "at")) {
            assertTrue(r.next());
            assertEquals("point", r.getString("TYPE_NAME"));
            assertEquals(Types.OTHER, r.getInt("DATA_TYPE"));
        }
        nearest(c);
    }

    /** Indeks `gist` (27b): najbliższe miejsca z punktem podanym parametrem i zakaz nakładania się. */
    private static void nearest(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE stand (id int PRIMARY KEY, place box, CONSTRAINT free EXCLUDE USING gist (place WITH &&))");
            s.execute("INSERT INTO stand SELECT x * 50 + y, box(point(x, y), point(x + 0.5, y + 0.5)) FROM generate_series(0, 49) x, generate_series(0, 49) y");
            SQLException e = assertThrows(SQLIntegrityConstraintViolationException.class, () -> s.execute("INSERT INTO stand VALUES (-1, '(3.2,3.2),(2.9,2.9)')"));
            assertEquals("23P01", e.getSQLState());
        }
        try (var p = c.prepareStatement("SELECT id FROM stand ORDER BY place <-> ?::point LIMIT ?")) {
            for (int round = 0; round < 3; round++) {
                for (int x = 0; x < 50; x += 7) {
                    p.setString(1, "(" + x + ".1,20.2)");
                    p.setInt(2, 1);
                    try (ResultSet r = p.executeQuery()) {
                        assertTrue(r.next());
                        assertEquals(x * 50 + 20, r.getInt(1));
                        assertFalse(r.next());
                    }
                }
            }
        }
        try (var p = c.prepareStatement("SELECT id FROM stand WHERE place && ?::box ORDER BY id")) {
            p.setObject(1, "(4.6,7.1),(4.4,6.9)", Types.OTHER);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals(207, r.getInt(1));
                assertFalse(r.next());
            }
        }
    }
}
