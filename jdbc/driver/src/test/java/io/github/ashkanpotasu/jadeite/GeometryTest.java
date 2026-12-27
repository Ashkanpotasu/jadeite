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
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Typy geometryczne (0.15.0, 27a): w Javie są tekstem jak w PostgreSQL. */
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
    }
}
