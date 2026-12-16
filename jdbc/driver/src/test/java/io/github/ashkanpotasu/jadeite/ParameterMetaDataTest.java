package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigDecimal;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ParameterMetaData;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** {@code PreparedStatement.getParameterMetaData} i {@code getMetaData} przed wykonaniem: lokalnie i przez TCP. */
class ParameterMetaDataTest {
    @TempDir
    Path dir;

    private static void schema(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id BIGINT PRIMARY KEY, name VARCHAR(20), price NUMERIC(10, 2), tags TEXT[], u UUID, at TIMESTAMPTZ)");
        }
    }

    private static String types(Connection c, String sql) throws SQLException {
        try (PreparedStatement p = c.prepareStatement(sql)) {
            ParameterMetaData m = p.getParameterMetaData();
            StringBuilder b = new StringBuilder();
            for (int i = 1; i <= m.getParameterCount(); i++) {
                b.append(i == 1 ? "" : " ").append(m.getParameterTypeName(i));
            }
            return b.toString();
        }
    }

    private static void check(Connection c) throws SQLException {
        schema(c);
        try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?, ?, ?, ?, ?)")) {
            ParameterMetaData m = p.getParameterMetaData();
            assertEquals(6, m.getParameterCount());
            assertEquals(Types.BIGINT, m.getParameterType(1));
            assertEquals("java.lang.Long", m.getParameterClassName(1));
            assertTrue(m.isSigned(1));
            assertEquals(Types.VARCHAR, m.getParameterType(2));
            assertEquals(20, m.getPrecision(2));
            assertEquals(Types.NUMERIC, m.getParameterType(3));
            assertEquals(10, m.getPrecision(3));
            assertEquals(2, m.getScale(3));
            assertEquals(Types.ARRAY, m.getParameterType(4));
            assertEquals("_text", m.getParameterTypeName(4));
            assertEquals("java.util.UUID", m.getParameterClassName(5));
            assertEquals(Types.TIMESTAMP_WITH_TIMEZONE, m.getParameterType(6));
            assertEquals(ParameterMetaData.parameterModeIn, m.getParameterMode(1));
            assertEquals(ParameterMetaData.parameterNullableUnknown, m.isNullable(1));
            assertEquals("22023", assertThrows(SQLException.class, () -> m.getParameterType(7)).getSQLState());
            assertEquals("22023", assertThrows(SQLException.class, () -> m.getParameterType(0)).getSQLState());
        }
        assertEquals("", types(c, "SELECT 1"));
        assertEquals("int8 int8", types(c, "SELECT * FROM t WHERE id = ? LIMIT ?"));
        assertEquals("42P01", assertThrows(SQLException.class, () -> types(c, "SELECT * FROM nope WHERE id = ?")).getSQLState());
        // ustawiona wartość podaje swój typ, setNull i brak wartości – nie
        try (PreparedStatement p = c.prepareStatement("SELECT ? + ?, name FROM t WHERE id = ?")) {
            assertEquals("42725", assertThrows(SQLException.class, p::getParameterMetaData).getSQLState());
            p.setDouble(1, 1.5);
            p.setNull(3, Types.INTEGER);
            ParameterMetaData m = p.getParameterMetaData();
            assertEquals("float8 float8 int8", m.getParameterTypeName(1) + " " + m.getParameterTypeName(2) + " " + m.getParameterTypeName(3));
        }
    }

    private static void checkColumns(Connection c) throws SQLException {
        try (PreparedStatement p = c.prepareStatement("SELECT id, name AS title, price * ? AS total FROM t WHERE id = ?")) {
            ResultSetMetaData m = p.getMetaData();
            assertEquals(3, m.getColumnCount());
            assertEquals("title", m.getColumnLabel(2));
            assertEquals(Types.VARCHAR, m.getColumnType(2));
            assertEquals("numeric", m.getColumnTypeName(3));
            p.setBigDecimal(1, BigDecimal.TEN);
            p.setLong(2, 1);
            try (ResultSet rs = p.executeQuery()) {
                assertEquals(m.getColumnCount(), rs.getMetaData().getColumnCount());
                assertEquals(m.getColumnTypeName(3), rs.getMetaData().getColumnTypeName(3));
                assertEquals("id", p.getMetaData().getColumnName(1)); // przy otwartym wyniku
            }
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO t (id) VALUES (?)", Statement.RETURN_GENERATED_KEYS)) {
            assertNull(p.getMetaData()); // klucze generowane to nie wynik instrukcji
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO t (id) VALUES (?) RETURNING id, u")) {
            assertEquals("uuid", p.getMetaData().getColumnTypeName(2));
        }
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT count(*) FROM t")) {
            rs.next();
            assertEquals(0, rs.getInt(1)); // opis niczego nie wstawił
        }
    }

    @Test
    void embedded() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            check(c);
            checkColumns(c);
        }
    }

    @Test
    void overTcp() throws SQLException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/p.jdt")) {
            check(c);
            checkColumns(c);
        } finally {
            server.stop();
        }
    }

    @Test
    void transactions() throws SQLException {
        String url = "jdbc:jadeite:mem:parameters;busyTimeout=200";
        try (Connection a = DriverManager.getConnection(url); Connection b = DriverManager.getConnection(url)) {
            schema(a);
            a.setAutoCommit(false);
            try (Statement s = a.createStatement()) {
                s.execute("ALTER TABLE t ADD COLUMN extra DATE");
            }
            assertEquals("date", types(a, "UPDATE t SET extra = ?")); // własna, niezatwierdzona zmiana schematu
            assertEquals("varchar", types(b, "UPDATE t SET name = ?")); // nie czeka na piszącą transakcję
            assertEquals("42703", assertThrows(SQLException.class, () -> types(a, "UPDATE t SET nope = ?")).getSQLState());
            assertEquals("25P02", assertThrows(SQLException.class, () -> types(a, "SELECT ?")).getSQLState());
            a.rollback();
            assertEquals("text", types(a, "SELECT ?"));
        }
    }
}
