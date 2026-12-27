package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** {@code pg_catalog} i typ {@code oid} (0.13.0, 25c). */
class CatalogTest {

    @Test
    void local() throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            catalog(c);
            textSearch(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/n.jdt")) {
                catalog(c);
                textSearch(c);
            }
        }
    }

    /** Kolumna z nazwą konfiguracji pełnego tekstu (0.14.0, 26g): w Javie tekst, jak {@code regclass}. */
    private static void textSearch(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TEXT SEARCH CONFIGURATION mine (COPY = simple)");
            s.execute("CREATE TABLE note (id int PRIMARY KEY, lang regconfig, langs regconfig[], body text)");
            try (var p = c.prepareStatement("INSERT INTO note VALUES (?, ?::regconfig, ?, ?)")) {
                p.setInt(1, 1);
                p.setString(2, "mine");
                p.setArray(3, c.createArrayOf("regconfig", new Object[] {"english", null, "mine"}));
                p.setString(4, "the cats");
                p.executeUpdate();
            }
            try (var p = c.prepareStatement("INSERT INTO note (id, lang, body) VALUES (?, ?, ?)")) {
                p.setInt(1, 2);
                p.setObject(2, "english", Types.OTHER);
                p.setString(3, "the cats");
                p.executeUpdate();
            }
            try (ResultSet r = s.executeQuery("SELECT lang, langs, to_tsvector(lang, body) FROM note ORDER BY id")) {
                assertEquals("regconfig", r.getMetaData().getColumnTypeName(1));
                assertTrue(r.next());
                assertEquals("mine", r.getObject(1));
                assertArrayEquals(new Object[] {"english", null, "mine"}, (Object[]) r.getArray(2).getArray());
                assertEquals("'cats':2 'the':1", r.getString(3));
                assertTrue(r.next());
                assertEquals("english", r.getString(1));
                assertEquals("'cat':2", r.getString(3));
            }
            try (ResultSet r = c.getMetaData().getColumns(null, null, "note", "lang%")) {
                assertTrue(r.next());
                assertEquals("regconfig", r.getString("TYPE_NAME"));
                assertTrue(r.next());
                assertEquals("_regconfig", r.getString("TYPE_NAME"));
            }
        }
    }

    private static void catalog(Connection c) throws Exception {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE item (id oid PRIMARY KEY, refs oid[], label text)");
            try (var p = c.prepareStatement("INSERT INTO item VALUES (?, ?, ?)")) {
                p.setLong(1, 4_294_967_295L);
                p.setArray(2, c.createArrayOf("oid", new Object[] {7L, null, 4_000_000_000L}));
                p.setString(3, "max");
                p.executeUpdate();
                p.setInt(1, 5);
                p.setNull(2, Types.ARRAY);
                p.executeUpdate();
            }
            try (ResultSet r = s.executeQuery("SELECT id, refs, 'item'::regclass, 'int4'::regtype, tableoid = 'item'::regclass FROM item ORDER BY id DESC")) {
                assertEquals(Types.BIGINT, r.getMetaData().getColumnType(1));
                assertEquals("oid", r.getMetaData().getColumnTypeName(1));
                assertEquals("regclass", r.getMetaData().getColumnTypeName(3));
                assertTrue(r.next());
                assertEquals(4_294_967_295L, r.getObject(1));
                assertEquals(4_294_967_295L, r.getLong(1));
                assertEquals("4294967295", r.getString(1));
                assertArrayEquals(new Object[] {7L, null, 4_000_000_000L}, (Object[]) r.getArray(2).getArray());
                assertEquals("item", r.getString(3));
                assertEquals("integer", r.getObject(4));
                assertTrue(r.getBoolean(5));
                assertTrue(r.next());
                assertEquals(5, r.getInt(1));
            }
            // tak pytają narzędzia: numer z jednego zapytania jest parametrem następnego
            long table;
            try (ResultSet r = s.executeQuery("SELECT c.oid FROM pg_catalog.pg_class c WHERE c.relname = 'item'")) {
                assertTrue(r.next());
                table = r.getLong(1);
            }
            try (var p = c.prepareStatement("SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_catalog.pg_attribute WHERE attrelid = ? AND attnum > 0")) {
                assertEquals("oid", p.getParameterMetaData().getParameterTypeName(1));
                for (int i = 0; i < 3; i++) {
                    p.setLong(1, table);
                    try (ResultSet r = p.executeQuery()) {
                        assertTrue(r.next());
                        assertEquals("id,refs,label", r.getString(1));
                    }
                }
            }
            try (var p = c.prepareStatement("SELECT to_regclass(?)::oid")) {
                p.setString(1, "public.item");
                try (ResultSet r = p.executeQuery()) {
                    assertTrue(r.next());
                    assertEquals(table, r.getLong(1));
                }
            }
        }
        try (ResultSet r = c.getMetaData().getColumns(null, "public", "item", "id")) {
            assertTrue(r.next());
            assertEquals("oid", r.getString("TYPE_NAME"));
            assertEquals(Types.BIGINT, r.getInt("DATA_TYPE"));
        }
        // własne tabele jak dotąd, bez katalogu systemowego
        try (ResultSet r = c.getMetaData().getTables(null, null, "%", new String[] {"TABLE", "VIEW"})) {
            assertTrue(r.next());
            assertEquals("item", r.getString("TABLE_NAME"));
        }
    }
}
