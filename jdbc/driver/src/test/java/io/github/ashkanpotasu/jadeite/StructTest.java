package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigDecimal;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Struct;
import java.sql.Types;
import java.time.LocalDate;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Typy złożone (0.12.0, 24b): tekst jak w sterowniku PostgreSQL, a na życzenie {@code java.sql.Struct}. */
class StructTest {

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
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/s.jdt")) {
                all(c);
            }
        }
    }

    private static void all(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TYPE mood AS ENUM ('sad', 'ok')");
            s.execute("CREATE TYPE money2 AS (amount numeric(10,2), currency char(3))");
            s.execute("CREATE TYPE item AS (name text, price money2, tags text[], day date, m mood, data bytea)");
            s.execute("CREATE TABLE t (id int PRIMARY KEY, i item, prices money2[])");
        }
        Struct price = c.createStruct("money2", new Object[] {new BigDecimal("12.5"), "PLN"});
        assertEquals("money2", price.getSQLTypeName());
        assertEquals("(12.5,PLN)", price.toString());
        Object[] attributes = {"a \"b\", c\\", price, c.createArrayOf("text", new Object[] {"x", null, "y z"}), LocalDate.of(2026, 12, 25), "ok", new byte[] {1, (byte) 0xFF}};
        try (var p = c.prepareStatement("INSERT INTO t VALUES (?, ?, ?)")) {
            p.setInt(1, 1);
            p.setObject(2, c.createStruct("item", attributes));
            p.setArray(3, c.createArrayOf("money2", new Object[] {price, null, "(3,EUR)"}));
            p.executeUpdate();
            p.setInt(1, 2);
            p.setObject(2, null);
            p.setNull(3, Types.ARRAY);
            p.addBatch();
            p.setInt(1, 3);
            p.setObject(2, "(,,,,,)", Types.OTHER);
            p.setObject(3, null);
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
        }
        try (var p = c.prepareStatement("SELECT id, i, prices, (i).price, (i).price.amount FROM t ORDER BY id"); ResultSet r = p.executeQuery()) {
            var meta = r.getMetaData();
            assertEquals("item", meta.getColumnTypeName(2));
            assertEquals(Types.STRUCT, meta.getColumnType(2));
            assertEquals("java.lang.String", meta.getColumnClassName(2));
            assertEquals("_money2", meta.getColumnTypeName(3));
            assertTrue(r.next());
            assertEquals("(\"a \"\"b\"\", c\\\\\",\"(12.50,PLN)\",\"{x,NULL,\"\"y z\"\"}\",2026-12-25,ok,\"\\\\x01ff\")", r.getString(2));
            assertEquals(r.getString(2), r.getObject(2));
            Struct item = r.getObject(2, Struct.class);
            assertEquals("item", item.getSQLTypeName());
            Object[] got = item.getAttributes();
            assertEquals("a \"b\", c\\", got[0]);
            assertEquals(List.of(new BigDecimal("12.50"), "PLN"), List.of(((Struct) got[1]).getAttributes()));
            assertArrayEquals(new Object[] {"x", null, "y z"}, (Object[]) ((java.sql.Array) got[2]).getArray());
            assertEquals(java.sql.Date.valueOf("2026-12-25"), got[3]);
            assertEquals("ok", got[4]);
            assertArrayEquals(new byte[] {1, (byte) 0xFF}, (byte[]) got[5]);
            assertArrayEquals(new Object[] {"(12.50,PLN)", null, "(3.00,EUR)"}, (Object[]) r.getArray(3).getArray());
            assertEquals("money2", r.getArray(3).getBaseTypeName());
            assertEquals("(12.50,PLN)", r.getString("price"));
            assertEquals(new BigDecimal("12.50"), r.getBigDecimal(5));
            // odczytana wartość wraca do bazy bez zmian
            try (var u = c.prepareStatement("SELECT id FROM t WHERE i = ? AND (i).price = ?")) {
                u.setObject(1, item);
                u.setObject(2, got[1], Types.STRUCT);
                try (ResultSet found = u.executeQuery()) {
                    assertTrue(found.next());
                }
            }
            assertTrue(r.next());
            assertNull(r.getObject(2));
            assertNull(r.getObject(2, Struct.class));
            assertTrue(r.next());
            assertArrayEquals(new Object[6], r.getObject(2, Struct.class).getAttributes());
            assertThrows(SQLException.class, () -> r.getObject(1, Struct.class));
            assertFalse(r.next());
        }
        try (var p = c.prepareStatement("UPDATE t SET i.price = ?, i.name = ? WHERE id = 2 RETURNING i")) {
            p.setObject(1, price);
            p.setString(2, "n");
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals("(n,\"(12.50,PLN)\",,,,)", r.getString(1));
            }
        }
        metadata(c);
    }

    private static void metadata(Connection c) throws SQLException {
        var meta = c.getMetaData();
        try (ResultSet r = meta.getColumns(null, null, "t", "i")) {
            assertTrue(r.next());
            assertEquals("item", r.getString("TYPE_NAME"));
            assertEquals(Types.STRUCT, r.getInt("DATA_TYPE"));
        }
        try (ResultSet r = meta.getUDTs(null, "public", "%", new int[] {Types.STRUCT})) {
            assertTrue(r.next());
            assertEquals("item", r.getString("TYPE_NAME"));
            assertEquals(Types.STRUCT, r.getInt("DATA_TYPE"));
            assertTrue(r.next());
            assertEquals("money2", r.getString("TYPE_NAME"));
            assertFalse(r.next());
        }
        try (ResultSet r = meta.getAttributes(null, null, "money2", "%")) {
            assertTrue(r.next());
            assertEquals("amount numeric 1", r.getString("ATTR_NAME") + " " + r.getString("ATTR_TYPE_NAME") + " " + r.getInt("ORDINAL_POSITION"));
            assertEquals(Types.NUMERIC, r.getInt("DATA_TYPE"));
            assertEquals(10, r.getInt("ATTR_SIZE"));
            assertEquals(2, r.getInt("DECIMAL_DIGITS"));
            assertTrue(r.next());
            assertEquals("currency", r.getString("ATTR_NAME"));
            assertFalse(r.next());
        }
    }
}
