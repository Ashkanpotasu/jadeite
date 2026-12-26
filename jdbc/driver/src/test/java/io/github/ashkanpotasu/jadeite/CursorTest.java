package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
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

/** Kursory SQL i kolumny {@code refcursor} przez JDBC, lokalnie i po TCP. */
class CursorTest {

    @TempDir
    Path dir;

    @Test
    void locally() throws Exception {
        scenario("jdbc:jadeite:" + dir.resolve("cursors.jdt"));
    }

    @Test
    void withSeveralWriters() throws Exception {
        scenario("jdbc:jadeite:" + dir.resolve("writers.jdt") + ";concurrentWrites=true");
    }

    @Test
    void overTcp() throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            scenario("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/cursors.jdt");
        }
    }

    private static void scenario(String url) throws SQLException {
        try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int PRIMARY KEY, name text)");
            s.execute("INSERT INTO t SELECT g, 'n' || g FROM generate_series(1, 1000) g");
            s.execute("""
                    CREATE FUNCTION rows_from(first int) RETURNS refcursor LANGUAGE plpgsql AS $$
                    DECLARE c refcursor; BEGIN OPEN c FOR SELECT * FROM t WHERE id >= first ORDER BY id; RETURN c; END $$""");
            s.execute("""
                    CREATE PROCEDURE two(n int, INOUT a refcursor, INOUT b refcursor) LANGUAGE plpgsql AS $$
                    BEGIN OPEN a FOR SELECT n; OPEN b FOR SELECT name FROM t WHERE id = n; END $$""");
            assertTrue(c.getMetaData().supportsRefCursors());
            assertEquals("25P01", assertThrows(SQLException.class, () -> s.execute("DECLARE c CURSOR FOR SELECT 1")).getSQLState());
            for (int level : new int[] {Connection.TRANSACTION_READ_COMMITTED, Connection.TRANSACTION_SERIALIZABLE}) {
                c.setTransactionIsolation(level);
                statements(c, s);
                refcursor(c, s);
                calls(c);
            }
            c.setTransactionIsolation(Connection.TRANSACTION_READ_COMMITTED);
            locks(url, c, s);
        }
    }

    private static void statements(Connection c, Statement s) throws SQLException {
        c.setAutoCommit(false);
        assertFalse(s.execute("DECLARE c SCROLL CURSOR FOR SELECT * FROM t ORDER BY id"));
        assertEquals(0, s.getUpdateCount());
        assertEquals("1 2", list(s, "FETCH 2 FROM c"));
        assertEquals(100, s.executeUpdate("MOVE 100 FROM c"));
        assertEquals("103", list(s, "FETCH c"));
        try (ResultSet r = s.executeQuery("FETCH ALL FROM c")) {
            assertEquals("name", r.getMetaData().getColumnName(2));
            int n = 0;
            while (r.next()) {
                n++;
            }
            assertEquals(897, n);
        }
        assertEquals("1000 999", list(s, "FETCH BACKWARD 2 FROM c"));
        assertEquals(1, s.executeUpdate("UPDATE t SET name = 'last' WHERE CURRENT OF c"));
        assertEquals("999", list(s, "SELECT id FROM t WHERE name = 'last'"));
        try (var p = c.prepareStatement("DECLARE p CURSOR FOR SELECT id FROM t WHERE id BETWEEN ? AND ? ORDER BY id")) {
            assertEquals(Types.INTEGER, p.getParameterMetaData().getParameterType(1));
            p.setInt(1, 5);
            p.setInt(2, 7);
            assertEquals(0, p.executeUpdate());
        }
        try (var p = c.prepareStatement("FETCH ALL IN p")) {
            assertEquals("id", p.getMetaData().getColumnName(1));
            assertEquals("5 6 7", list(p.executeQuery()));
        }
        // savepoint: kursor otwarty później znika
        var point = c.setSavepoint();
        s.execute("DECLARE x CURSOR FOR SELECT 1");
        c.rollback(point);
        assertEquals("34000", assertThrows(SQLException.class, () -> s.executeQuery("FETCH x")).getSQLState());
        c.rollback();
        s.execute("DECLARE h CURSOR WITH HOLD FOR SELECT id FROM t ORDER BY id");
        s.execute("DECLARE n CURSOR FOR SELECT 1");
        c.commit();
        c.setAutoCommit(true);
        assertEquals("1 2", list(s, "FETCH 2 FROM h"));
        assertEquals("34000", assertThrows(SQLException.class, () -> s.executeQuery("FETCH n")).getSQLState());
        s.execute("CLOSE h");
    }

    private static void refcursor(Connection c, Statement s) throws SQLException {
        c.setAutoCommit(false);
        try (ResultSet r = s.executeQuery("SELECT rows_from(999), NULL::refcursor, rows_from(1000)")) {
            assertEquals(Types.REF_CURSOR, r.getMetaData().getColumnType(1));
            assertEquals("refcursor", r.getMetaData().getColumnTypeName(1));
            assertEquals("java.sql.ResultSet", r.getMetaData().getColumnClassName(1));
            assertTrue(r.next());
            assertTrue(r.getString(1).startsWith("<unnamed portal "));
            Statement inner;
            try (ResultSet rows = assertInstanceOf(ResultSet.class, r.getObject(1))) {
                assertTrue(rows.next());
                assertEquals("n999", rows.getString("name"));
                assertTrue(rows.next());
                assertFalse(rows.next());
                inner = rows.getStatement();
            }
            assertTrue(inner.isClosed());
            assertNull(r.getObject(2));
            assertEquals("1000", list(r.getObject(3, ResultSet.class)));
        }
        try (ResultSet r = s.executeQuery("SELECT ARRAY['a', 'b']::refcursor[]")) {
            r.next();
            assertEquals("[a, b]", java.util.Arrays.toString((Object[]) r.getArray(1).getArray()));
        }
        c.commit();
        c.setAutoCommit(true);
        // w autocommit kursor znika razem z instrukcją, jak w PostgreSQL
        try (ResultSet r = s.executeQuery("SELECT rows_from(999)")) {
            r.next();
            assertEquals("34000", assertThrows(SQLException.class, () -> r.getObject(1)).getSQLState());
        }
    }

    private static void calls(Connection c) throws SQLException {
        c.setAutoCommit(false);
        try (var call = c.prepareCall("{? = call rows_from(?)}")) {
            call.registerOutParameter(1, Types.REF_CURSOR);
            call.setInt(2, 998);
            call.execute();
            assertEquals("998 999 1000", list((ResultSet) call.getObject(1)));
        }
        try (var call = c.prepareCall("{call two(?, ?, ?)}")) {
            call.setInt(1, 7);
            call.setNull(2, Types.OTHER);
            call.setObject(3, "named", Types.OTHER);
            call.registerOutParameter(2, Types.REF_CURSOR);
            call.registerOutParameter(3, Types.REF_CURSOR);
            call.execute();
            assertEquals("named", call.getString(3));
            assertEquals("7", list((ResultSet) call.getObject("a")));
            assertEquals("n7", list(call.getObject(3, ResultSet.class)));
        }
        c.commit();
        c.setAutoCommit(true);
    }

    /** {@code FOR UPDATE} w kursorze blokuje wiersze od razu. */
    private static void locks(String url, Connection c, Statement s) throws SQLException {
        c.setAutoCommit(false);
        assertEquals(0, s.executeUpdate("DECLARE c CURSOR FOR SELECT * FROM t WHERE id < 3 ORDER BY id FOR UPDATE"));
        try (Connection other = DriverManager.getConnection(url); Statement o = other.createStatement()) {
            other.setAutoCommit(false);
            var e = assertThrows(SQLException.class, () -> o.executeQuery("SELECT * FROM t WHERE id = 1 FOR UPDATE NOWAIT"));
            assertEquals("55P03", e.getSQLState());
            other.rollback();
        }
        assertEquals("1 2", list(s, "FETCH ALL FROM c"));
        c.rollback();
        c.setAutoCommit(true);
    }

    private static String list(Statement s, String sql) throws SQLException {
        return list(s.executeQuery(sql));
    }

    /** Pierwsza kolumna. */
    private static String list(ResultSet rows) throws SQLException {
        try (rows) {
            var out = new java.util.StringJoiner(" ");
            while (rows.next()) {
                out.add(rows.getString(1));
            }
            return out.toString();
        }
    }
}
