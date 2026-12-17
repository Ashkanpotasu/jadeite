package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.OutputStream;
import java.io.Writer;
import java.nio.file.Path;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.NClob;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Arrays;
import java.util.Random;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.junit.jupiter.api.io.TempDir;

/** {@code Blob} i {@code Clob} nad kolumnami {@code bytea} i {@code text}. */
class LobTest {
    private static void state(String expected, Executable e) {
        assertEquals(expected, assertThrows(SQLException.class, e).getSQLState());
    }

    private static void roundTrip(Connection c) throws SQLException, IOException {
        byte[] big = new byte[3_000_000];
        new Random(7).nextBytes(big);
        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE l (id INT PRIMARY KEY, b BYTEA, t TEXT)");
        }
        try (PreparedStatement p = c.prepareStatement("INSERT INTO l VALUES (?, ?, ?)")) {
            Blob b = c.createBlob();
            try (OutputStream out = b.setBinaryStream(1)) {
                for (int i = 0; i < big.length; i += 1000) {
                    out.write(big, i, 1000);
                }
            }
            Clob t = c.createClob();
            try (Writer w = t.setCharacterStream(1)) {
                w.write("zażółć ");
                w.write("gęślą 🦀");
            }
            p.setInt(1, 1);
            p.setBlob(2, b);
            p.setClob(3, t);
            p.executeUpdate();
            p.setInt(1, 2);
            p.setObject(2, b);
            p.setObject(3, t, Types.CLOB);
            p.executeUpdate();
            p.setInt(1, 3);
            p.setBlob(2, (Blob) null);
            p.setClob(3, (Clob) null);
            p.executeUpdate();
        }
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT b, t, id FROM l ORDER BY id")) {
            Blob kept = null;
            for (int i = 1; i <= 2; i++) {
                assertTrue(rs.next());
                Blob b = rs.getBlob(1);
                assertEquals(big.length, b.length());
                assertArrayEquals(big, b.getBinaryStream().readAllBytes());
                assertEquals("zażółć gęślą 🦀", rs.getClob("t").getSubString(1, 100));
                assertEquals(rs.getString(2).length(), rs.getObject(2, NClob.class).length());
                b.setBytes(1, new byte[10]); // kopia: bieżący wiersz się nie zmienia
                assertArrayEquals(big, rs.getObject(1, Blob.class).getBytes(1, big.length));
                kept = b;
            }
            assertTrue(rs.next());
            assertNull(rs.getBlob(1));
            assertTrue(rs.wasNull());
            assertNull(rs.getClob(2));
            assertEquals("3", rs.getClob(3).getSubString(1, 5));
            state("22003", () -> rs.getBlob(3));
            assertEquals(big.length, kept.length()); // działa po przejściu dalej
        }
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT b FROM l WHERE id = 1")) {
            rs.next();
            state("22003", () -> rs.getClob(1));
        }
    }

    @Test
    void embedded() throws SQLException, IOException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            roundTrip(c);
        }
    }

    @Test
    void overTcp(@TempDir Path dir) throws SQLException, IOException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/l.jdt")) {
            roundTrip(c);
        } finally {
            server.stop();
        }
    }

    @Test
    void blobOperations() throws SQLException, IOException {
        Blob b = new JadeiteBlob(new byte[] {1, 2, 3, 4, 5});
        assertArrayEquals(new byte[] {4, 5}, b.getBytes(4, 10));
        assertArrayEquals(new byte[0], b.getBytes(6, 10));
        assertArrayEquals(new byte[] {2, 3}, b.getBinaryStream(2, 2).readAllBytes());
        assertEquals(3, b.position(new byte[] {3, 4}, 1));
        assertEquals(-1, b.position(new byte[] {3, 4}, 4));
        assertEquals(2, b.position(new JadeiteBlob(new byte[] {2}), 1));
        assertEquals(3, b.setBytes(5, new byte[] {0, 7, 8, 9, 0}, 1, 3));
        assertArrayEquals(new byte[] {1, 2, 3, 4, 7, 8, 9}, b.getBytes(1, 10));
        assertEquals(-1, b.position(new byte[] {9, 0}, 1)); // zapas za końcem nie jest treścią
        b.truncate(2);
        assertArrayEquals(new byte[] {1, 2}, b.getBinaryStream().readAllBytes());
        state("22023", () -> b.getBytes(0, 1));
        state("22023", () -> b.getBytes(4, 1));
        state("22023", () -> b.getBytes(1, -1));
        state("22023", () -> b.getBinaryStream(1, 3));
        state("22023", () -> b.setBytes(4, new byte[1]));
        state("22023", () -> b.truncate(3));
        b.free();
        b.free();
        state("55000", b::length);
        state("55000", b::getBinaryStream);
    }

    @Test
    void clobOperations() throws SQLException, IOException {
        Clob t = new JadeiteClob("hello world");
        assertEquals("world", t.getSubString(7, 100));
        assertEquals(7, t.position("world", 1));
        assertEquals(-1, t.position("hello", 2));
        assertEquals(5, t.position(new JadeiteClob("o"), 1));
        assertEquals("lo", new String(t.getAsciiStream().readAllBytes()).substring(3, 5));
        char[] part = new char[3];
        assertEquals(3, t.getCharacterStream(2, 3).read(part));
        assertEquals("[e, l, l]", Arrays.toString(part));
        assertEquals(5, t.setString(7, "there!", 0, 5));
        assertEquals("hello there", t.getSubString(1, 100));
        t.setString(11, "e...");
        try (OutputStream out = t.setAsciiStream(1)) {
            out.write('J');
            out.write("ELL".getBytes());
        }
        assertEquals("JELLo there...", t.getSubString(1, 100));
        t.truncate(4);
        assertEquals(4, t.length());
        state("22023", () -> t.getSubString(0, 1));
        state("22023", () -> t.setString(6, "x"));
        state("22023", () -> t.getCharacterStream(1, 5));
        t.free();
        state("55000", t::length);
    }
}
