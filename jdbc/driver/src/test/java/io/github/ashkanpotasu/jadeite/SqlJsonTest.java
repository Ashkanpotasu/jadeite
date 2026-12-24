package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;

/** SQL/JSON ze standardu (0.11.0) przez JDBC: typy kolumn, parametry i kody błędów. */
class SqlJsonTest {

    @Test
    void jsonTableWithParameters() throws SQLException {
        String sql = "SELECT x.* FROM JSON_TABLE(?::jsonb, '$[*] ? (@.id > $min)' PASSING ? AS min "
                + "COLUMNS (n FOR ORDINALITY, id int, name varchar(10), tags jsonb, ok boolean EXISTS PATH '$.tags')) x";
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); var p = c.prepareStatement(sql)) {
            var meta = p.getMetaData();
            assertEquals(5, meta.getColumnCount());
            assertEquals(Types.INTEGER, meta.getColumnType(2));
            assertEquals("name", meta.getColumnLabel(3));
            assertEquals(10, meta.getPrecision(3));
            assertEquals("jsonb", meta.getColumnTypeName(4));
            p.setString(1, "[{\"id\": 1}, {\"id\": 2, \"name\": \"Ala\", \"tags\": [1, 2]}, {\"id\": 3}]");
            p.setInt(2, 1);
            try (ResultSet r = p.executeQuery()) {
                assertTrue(r.next());
                assertEquals("1 2 Ala [1, 2] true", r.getInt(1) + " " + r.getInt(2) + " " + r.getString(3) + " " + r.getString(4) + " " + r.getBoolean(5));
                assertTrue(r.next());
                assertEquals("2 3 null null false", r.getInt(1) + " " + r.getInt(2) + " " + r.getString(3) + " " + r.getString(4) + " " + r.getBoolean(5));
                assertFalse(r.next());
            }
        }
    }

    @Test
    void valuesAndRows() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int PRIMARY KEY, name text)");
            try (var p = c.prepareStatement("INSERT INTO t SELECT * FROM jsonb_populate_recordset(NULL::t, ?::jsonb)")) {
                p.setString(1, "[{\"id\": 1, \"name\": \"a\"}, {\"id\": 2}]");
                assertEquals(2, p.executeUpdate());
            }
            try (var p = c.prepareStatement("SELECT JSON_VALUE(?, '$.a' RETURNING int), JSON_OBJECT('id': id, 'name': ?::text) FROM t WHERE id = 1")) {
                p.setString(1, "{\"a\": 7}");
                p.setString(2, "x");
                try (ResultSet r = p.executeQuery()) {
                    assertTrue(r.next());
                    assertEquals(7, r.getObject(1));
                    assertEquals("{\"id\" : 1, \"name\" : \"x\"}", r.getString(2));
                }
            }
            var e = assertThrows(SQLException.class, () -> s.executeQuery("SELECT JSON_VALUE('{}', '$.a' ERROR ON EMPTY)"));
            assertEquals("22035", e.getSQLState());
        }
    }
}
