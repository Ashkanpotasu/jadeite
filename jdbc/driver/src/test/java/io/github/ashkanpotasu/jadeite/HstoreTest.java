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

/** Rozszerzenie {@code hstore} przez JDBC lokalnie i po TCP (0.15.0, 27e3). */
class HstoreTest {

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
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/h.jdt")) {
                check(c);
            }
        }
    }

    private static void check(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            assertThrows(SQLException.class, () -> s.execute("CREATE TABLE early (a hstore)"));
            s.execute("CREATE EXTENSION hstore");
            s.execute("CREATE TABLE item (id int PRIMARY KEY, attrs hstore, hist hstore[])");
            s.execute("CREATE INDEX item_attrs_gin ON item USING gin (attrs)");
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO item VALUES (?, ?, ?)")) {
            assertEquals("hstore", p.getParameterMetaData().getParameterTypeName(2));
            p.setInt(1, 1);
            p.setObject(2, "color=>red, size=>L, note=>NULL", Types.OTHER);
            p.setArray(3, c.createArrayOf("hstore", new Object[] {"v=>1", null}));
            p.addBatch();
            p.setInt(1, 2);
            p.setObject(2, "color=>blue, weight=>10", Types.OTHER);
            p.setArray(3, c.createArrayOf("hstore", new Object[] {"v=>2"}));
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
        }
        assertEquals(1, count(c, "attrs ?? ?", p -> p.setString(1, "size")));
        assertEquals(2, count(c, "attrs ??| ?", p -> p.setArray(1, c.createArrayOf("text", new Object[] {"size", "weight"}))));
        assertEquals(1, count(c, "attrs ??& ?", p -> p.setArray(1, c.createArrayOf("text", new Object[] {"color", "note"}))));
        assertEquals(1, count(c, "attrs @> ?", p -> p.setObject(1, "color=>blue", Types.OTHER)));

        try (Statement s = c.createStatement()) {
            s.execute("INSERT INTO item (id, attrs) SELECT g, hstore('fill' || g, g::text) FROM generate_series(10, 80) g");
        }
        try (PreparedStatement p = c.prepareStatement("EXPLAIN SELECT id FROM item WHERE attrs ?? ?")) {
            p.setString(1, "size");
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertTrue(r.getString(1).contains("item_attrs_gin"), r.getString(1));
            }
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT attrs, hist, attrs -> 'color' FROM item WHERE id <= 2 ORDER BY id")) {
            assertEquals("hstore", r.getMetaData().getColumnTypeName(1));
            assertEquals("_hstore", r.getMetaData().getColumnTypeName(2));
            assertEquals(Types.OTHER, r.getMetaData().getColumnType(1));
            assertEquals("text", r.getMetaData().getColumnTypeName(3));
            assertTrue(r.next());
            assertEquals("\"note\"=>NULL, \"size\"=>\"L\", \"color\"=>\"red\"", r.getString(1));
            assertEquals("\"note\"=>NULL, \"size\"=>\"L\", \"color\"=>\"red\"", r.getObject(1));
            assertArrayEquals(new Object[] {"\"v\"=>\"1\"", null}, (Object[]) r.getArray(2).getArray());
            assertEquals("red", r.getString(3));
            assertTrue(r.next());
            assertFalse(r.next());
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "item", "attrs")) {
            assertTrue(r.next());
            assertEquals("hstore", r.getString("TYPE_NAME"));
            assertEquals(Types.OTHER, r.getInt("DATA_TYPE"));
        }
        try (Statement s = c.createStatement()) {
            s.execute("CREATE SCHEMA ext; ALTER EXTENSION hstore SET SCHEMA ext");
        }
        assertEquals(1, count(c, "attrs OPERATOR(ext.??) ?", p -> p.setString(1, "weight")));
    }

    private interface Setter {
        void set(PreparedStatement p) throws SQLException;
    }

    private static int count(Connection c, String where, Setter setter) throws SQLException {
        try (PreparedStatement p = c.prepareStatement("SELECT count(*) FROM item WHERE " + where)) {
            setter.set(p);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                return r.getInt(1);
            }
        }
    }
}
