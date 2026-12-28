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

/** Rozszerzenie {@code ltree} przez JDBC lokalnie i po TCP (0.15.0, 27e4). */
class LtreeTest {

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
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/lt.jdt")) {
                check(c);
            }
        }
    }

    private static void check(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            assertThrows(SQLException.class, () -> s.execute("CREATE TABLE early (p ltree)"));
            s.execute("CREATE EXTENSION ltree");
            s.execute("CREATE TABLE node (id int PRIMARY KEY, path ltree, tags ltree[], pat lquery, tq ltxtquery)");
            s.execute("CREATE INDEX node_path_gist ON node USING gist (path gist_ltree_ops(siglen = 64))");
            s.execute("CREATE INDEX node_tags_gist ON node USING gist (tags gist__ltree_ops(siglen = 64))");
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO node VALUES (?, ?, ?, ?, ?)")) {
            assertEquals("ltree", p.getParameterMetaData().getParameterTypeName(2));
            assertEquals("lquery", p.getParameterMetaData().getParameterTypeName(4));
            assertEquals("ltxtquery", p.getParameterMetaData().getParameterTypeName(5));
            p.setInt(1, 1);
            p.setObject(2, "Top.Science.Astronomy", Types.OTHER);
            p.setArray(3, c.createArrayOf("ltree", new Object[] {"Top.Science", "Lib.Physics"}));
            p.setObject(4, "Top.*{1,2}.Astro*", Types.OTHER);
            p.setObject(5, "Science & !Sport", Types.OTHER);
            p.addBatch();
            p.setInt(1, 2);
            p.setObject(2, "Top.Sport.Tennis", Types.OTHER);
            p.setArray(3, c.createArrayOf("ltree", new Object[] {"Top.Sport.Tennis"}));
            p.setObject(4, "*.tenn*@", Types.OTHER);
            p.setObject(5, "Tennis@ & !Golf", Types.OTHER);
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
        }
        assertEquals(1, count(c, "path <@ ?", p -> p.setObject(1, "Top.Science", Types.OTHER)));
        assertEquals(1, count(c, "path ~ ?", p -> p.setObject(1, "Top.*.Astro*", Types.OTHER)));
        assertEquals(1, count(c, "path ?? ?", p -> p.setArray(1, c.createArrayOf("lquery", new Object[] {"Top.Sport.*", "Top.Music.*"}))));
        assertThrows(SQLException.class, () -> count(c, "path ?? ?", p -> p.setArray(1, c.createArrayOf("lquery", new Object[] {"Top.Sport.*", null}))));
        assertEquals(1, count(c, "path @ ?", p -> p.setObject(1, "Astronomy & !Sport", Types.OTHER)));
        assertEquals(1, count(c, "tags @> ?", p -> p.setObject(1, "Top.Science.Physics", Types.OTHER)));

        try (Statement s = c.createStatement()) {
            s.execute("INSERT INTO node (id, path, tags) SELECT g, ('Top.Fill.N' || g)::ltree, ARRAY[('Other.N' || g)::ltree] FROM generate_series(10, 90) g");
        }
        try (PreparedStatement p = c.prepareStatement("EXPLAIN SELECT id FROM node WHERE path <@ ?")) {
            p.setObject(1, "Top.Science", Types.OTHER);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertTrue(r.getString(1).contains("node_path_gist"), r.getString(1));
            }
        }
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery("SELECT path, tags, pat, tq, nlevel(path) FROM node WHERE id <= 2 ORDER BY id")) {
            assertEquals("ltree", r.getMetaData().getColumnTypeName(1));
            assertEquals("_ltree", r.getMetaData().getColumnTypeName(2));
            assertEquals("lquery", r.getMetaData().getColumnTypeName(3));
            assertEquals("ltxtquery", r.getMetaData().getColumnTypeName(4));
            assertEquals(Types.OTHER, r.getMetaData().getColumnType(1));
            assertTrue(r.next());
            assertEquals("Top.Science.Astronomy", r.getString(1));
            assertEquals("Top.Science.Astronomy", r.getObject(1));
            assertArrayEquals(new Object[] {"Top.Science", "Lib.Physics"}, (Object[]) r.getArray(2).getArray());
            assertEquals("Top.*{1,2}.Astro*", r.getString(3));
            assertEquals("Science & !Sport", r.getString(4));
            assertEquals(3, r.getInt(5));
            assertTrue(r.next());
            assertFalse(r.next());
        }
        try (ResultSet r = c.getMetaData().getColumns(null, null, "node", "path")) {
            assertTrue(r.next());
            assertEquals("ltree", r.getString("TYPE_NAME"));
            assertEquals(Types.OTHER, r.getInt("DATA_TYPE"));
        }
        try (Statement s = c.createStatement()) {
            s.execute("CREATE SCHEMA ext; ALTER EXTENSION ltree SET SCHEMA ext");
        }
        assertEquals(1, count(c, "path OPERATOR(ext.<@) ?", p -> p.setObject(1, "Top.Sport", Types.OTHER)));
    }

    private interface Setter {
        void set(PreparedStatement p) throws SQLException;
    }

    private static int count(Connection c, String where, Setter setter) throws SQLException {
        try (PreparedStatement p = c.prepareStatement("SELECT count(*) FROM node WHERE " + where)) {
            setter.set(p);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                return r.getInt(1);
            }
        }
    }
}
