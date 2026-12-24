package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;

/** Wiersz jako wartość (0.11.0): w JDBC to tekst, jak w sterowniku PostgreSQL. */
class RecordTest {

    @Test
    void rowIsTextOfTypeRecord() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int PRIMARY KEY, name text)");
            s.execute("INSERT INTO t VALUES (1, 'a b'), (2, NULL)");
            try (ResultSet r = s.executeQuery("SELECT t, ARRAY[t] AS list, NULL::record AS none, row_to_json(t) AS json FROM t ORDER BY id")) {
                var meta = r.getMetaData();
                assertEquals("t", meta.getColumnName(1));
                assertEquals("record", meta.getColumnTypeName(1));
                assertEquals(Types.OTHER, meta.getColumnType(1));
                assertEquals("java.lang.String", meta.getColumnClassName(1));
                assertEquals("_record", meta.getColumnTypeName(2));
                assertEquals(Types.ARRAY, meta.getColumnType(2));
                assertTrue(r.next());
                assertEquals("(1,\"a b\")", r.getString(1));
                assertEquals("(1,\"a b\")", r.getObject(1));
                assertEquals("{\"(1,\\\"a b\\\")\"}", r.getString(2));
                assertEquals("record", r.getArray(2).getBaseTypeName());
                assertEquals("(1,\"a b\")", ((Object[]) r.getArray(2).getArray())[0]);
                assertNull(r.getObject(3));
                assertEquals("{\"id\":1,\"name\":\"a b\"}", r.getString(4));
                assertTrue(r.next());
                assertEquals("(2,)", r.getString(1));
                assertFalse(r.next());
            }
            try (ResultSet r = s.executeQuery("UPDATE t SET name = 'x' WHERE id = 2 RETURNING old, new")) {
                assertTrue(r.next());
                assertEquals("(2,) -> (2,x)", r.getString("old") + " -> " + r.getString("new"));
            }
            try (var p = c.prepareStatement("SELECT id FROM t WHERE t = ROW(?, ?::text)")) {
                p.setInt(1, 2);
                p.setString(2, "x");
                assertEquals("record", c.prepareStatement("SELECT t FROM t").getMetaData().getColumnTypeName(1));
                try (ResultSet r = p.executeQuery()) {
                    assertTrue(r.next());
                    assertEquals(2, r.getInt(1));
                }
            }
        }
    }
}
