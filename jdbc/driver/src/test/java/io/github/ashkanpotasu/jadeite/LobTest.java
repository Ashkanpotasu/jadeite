package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.Writer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Blob;
import java.sql.CallableStatement;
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
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.junit.jupiter.api.io.TempDir;

/** {@code Blob} i {@code Clob} nad kolumnami {@code bytea} i {@code text}, w tym strumieniowe BLOB-y (protokół 28). */
class LobTest {
    private static void state(String expected, Executable e) {
        assertEquals(expected, assertThrows(SQLException.class, e).getSQLState());
    }

    private static byte[] pattern(int len, long seed) {
        byte[] data = new byte[len];
        new Random(seed).nextBytes(data);
        return data;
    }

    private static void assertNoBlobTempFiles() throws IOException {
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        long pid = ProcessHandle.current().pid();
        String prefix = "jadeite-blob-" + pid + "-";
        try (Stream<Path> files = Files.list(tmp)) {
            long leftover = files.map(p -> p.getFileName().toString()).filter(n -> n.startsWith(prefix)).count();
            assertEquals(0, leftover, "leftover jadeite-blob temp files for pid " + pid);
        }
    }

    private static void roundTrip(Connection c) throws SQLException, IOException {
        byte[] big = pattern(3_000_000, 7);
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
            b.free();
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
            kept.free();
        }
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT b FROM l WHERE id = 1")) {
            rs.next();
            state("22003", () -> rs.getClob(1));
        }
    }

    private static void streamingScenario(Connection c) throws SQLException, IOException {
        byte[] large = pattern(5 * 1024 * 1024 + 1234, 42); // > 2 MiB: wymusza plik tymczasowy
        byte[] marker = new byte[] {0x0A, 0x7F, (byte) 0xE3, 0x11, 0x55, (byte) 0xC9};
        int markerPos = 3 * 1024 * 1024 - 2; // przekracza granicę bloku i porcji
        System.arraycopy(marker, 0, large, markerPos, marker.length);

        try (Statement s = c.createStatement()) {
            s.execute("CREATE TABLE sb (id INT PRIMARY KEY, data BYTEA)");
        }
        // setBinaryStream bez długości, z długością oraz setBlob(InputStream)
        try (PreparedStatement p = c.prepareStatement("INSERT INTO sb VALUES (?, ?)")) {
            p.setInt(1, 1);
            p.setBinaryStream(2, new ByteArrayInputStream(large));
            assertEquals(2, p.getParameterMetaData().getParameterCount());
            p.executeUpdate();
            // ponowne wykonanie z tym samym parametrem strumieniowym
            p.setInt(1, 2);
            p.executeUpdate();

            p.setInt(1, 3);
            p.setBinaryStream(2, new ByteArrayInputStream(large), 600_000L);
            p.executeUpdate();

            p.setInt(1, 4);
            p.setBlob(2, new ByteArrayInputStream(large), 700_000L);
            p.executeUpdate();

            // batch z wieloma strumieniowymi BLOB-ami
            p.setInt(1, 5);
            p.setBinaryStream(2, new ByteArrayInputStream(large, 0, 400_000));
            p.addBatch();
            p.setInt(1, 6);
            p.setBinaryStream(2, new ByteArrayInputStream(large, 1000, 450_000));
            p.addBatch();
            assertArrayEquals(new int[] {1, 1}, p.executeBatch());
        }

        // weryfikacja odczytu strumieniowego, skip, wycinków, position i copy-on-write
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT id, data FROM sb ORDER BY id")) {
            assertTrue(rs.next());
            assertEquals(1, rs.getInt(1));
            try (InputStream in = rs.getBinaryStream(2)) {
                assertArrayEquals(large, in.readAllBytes());
            }
            try (InputStream in = rs.getObject(2, InputStream.class)) {
                assertEquals(markerPos, in.skip(markerPos));
                assertArrayEquals(marker, in.readNBytes(marker.length));
            }
            Blob b = rs.getBlob(2);
            assertEquals(large.length, b.length());
            assertEquals(markerPos + 1L, b.position(marker, 1));
            assertEquals(-1, b.position(marker, markerPos + 2L));
            try (InputStream sub = b.getBinaryStream(markerPos + 1L, marker.length)) {
                assertArrayEquals(marker, sub.readAllBytes());
            }
            assertArrayEquals(marker, b.getBytes(markerPos + 1L, marker.length));
            assertArrayEquals(large, rs.getBytes(2));
            // modyfikacja Bloba nie zmienia wiersza w ResultSet (copy-on-write)
            b.setBytes(1, new byte[] {0, 1, 2, 3});
            b.truncate(100);
            assertEquals(100, b.length());
            assertEquals(large.length, rs.getBlob(2).length());
            assertArrayEquals(Arrays.copyOfRange(large, 0, 10), rs.getBlob(2).getBytes(1, 10));
            b.free();

            // iteracja po pozostałych wierszach bez wycieku uchwytów
            assertTrue(rs.next());
            assertArrayEquals(large, rs.getObject(2, Blob.class).getBytes(1, large.length));
            assertTrue(rs.next());
            assertArrayEquals(Arrays.copyOfRange(large, 0, 600_000), rs.getBytes(2));
            assertTrue(rs.next());
            assertArrayEquals(Arrays.copyOfRange(large, 0, 700_000), rs.getBytes(2));
            assertTrue(rs.next());
            assertArrayEquals(Arrays.copyOfRange(large, 0, 400_000), rs.getBytes(2));
            assertTrue(rs.next());
            assertArrayEquals(Arrays.copyOfRange(large, 1000, 451_000), rs.getBytes(2));
        }

        // wynik przewijany (TYPE_SCROLL_INSENSITIVE) nad strumieniowymi BLOB-ami
        try (Statement s = c.createStatement(ResultSet.TYPE_SCROLL_INSENSITIVE, ResultSet.CONCUR_READ_ONLY);
                ResultSet rs = s.executeQuery("SELECT id, data FROM sb ORDER BY id")) {
            assertTrue(rs.last());
            assertEquals(6, rs.getInt(1));
            try (InputStream in = rs.getBinaryStream(2)) {
                assertArrayEquals(Arrays.copyOfRange(large, 1000, 451_000), in.readAllBytes());
            }
            assertTrue(rs.first());
            assertEquals(1, rs.getInt(1));
            assertArrayEquals(large, rs.getBlob(2).getBytes(1, large.length));
        }
    }

    @Test
    void embedded() throws SQLException, IOException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            roundTrip(c);
        }
        assertNoBlobTempFiles();
    }

    @Test
    void streamingEmbedded() throws SQLException, IOException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:")) {
            streamingScenario(c);
        }
        assertNoBlobTempFiles();
    }

    @Test
    void streamingEncrypted(@TempDir Path dir) throws SQLException, IOException {
        Path db = dir.resolve("enc.jdt");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + db + ";password=secret")) {
            streamingScenario(c);
        }
        assertNoBlobTempFiles();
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
        assertNoBlobTempFiles();
    }

    @Test
    void streamingOverTcp(@TempDir Path dir) throws SQLException, IOException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/s.jdt")) {
            streamingScenario(c);
        } finally {
            server.stop();
        }
        assertNoBlobTempFiles();
    }

    @Test
    void tcpDisconnectCleansUpBlobs(@TempDir Path dir) throws SQLException, IOException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        byte[] large = pattern(3 * 1024 * 1024, 99);
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/leak.jdt")) {
            Blob b = c.createBlob();
            try (OutputStream out = b.setBinaryStream(1)) {
                out.write(large);
            }
            // celowo bez b.free() – zamknięcie połączenia/serwera musi posprzątać plik tymczasowy
            assertEquals(large.length, b.length());
        } finally {
            server.stop();
        }
        assertNoBlobTempFiles();
    }

    @Test
    void audit28fStreamingBlobEdgeCases(@TempDir Path dir) throws SQLException, IOException {
        Path db = dir.resolve("audit.jdt");
        byte[] big = pattern(300 * 1024, 41);
        byte[] big2 = pattern(300 * 1024, 77);
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + db)) {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE ab (id INT PRIMARY KEY, data BYTEA)");
                s.execute("CREATE FUNCTION echo_blob(b BYTEA) RETURNS BYTEA LANGUAGE sql AS 'SELECT b'");
            }
            // 1. Copy-on-write na współdzielonym zapisywalnym StreamBlob (ps.setBlob + addBatch + getBinaryStream).
            Blob b = c.createBlob();
            b.setBytes(1, big);
            try (InputStream held = b.getBinaryStream();
                 PreparedStatement ps = c.prepareStatement("INSERT INTO ab VALUES (?, ?)")) {
                ps.setInt(1, 1);
                ps.setBlob(2, b);
                ps.addBatch();
                // Modyfikacja po addBatch() i getBinaryStream() nie może zepsuć wcześniejszej kopii.
                b.setBytes(1, big2);
                ps.setInt(1, 2);
                ps.setBlob(2, b);
                ps.addBatch();
                ps.executeBatch();
                assertArrayEquals(big, held.readAllBytes());
            }
            try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT id, data FROM ab ORDER BY id")) {
                assertTrue(rs.next());
                assertArrayEquals(big, rs.getBytes(2));
                assertTrue(rs.next());
                assertArrayEquals(big2, rs.getBytes(2));
            }
            // 2. CallableStatement RETURN ze StreamBlob (>= 256 KiB).
            try (CallableStatement cs = c.prepareCall("{? = call echo_blob(?)}")) {
                cs.registerOutParameter(1, Types.BLOB);
                cs.setBytes(2, big);
                cs.execute();
                Blob out = cs.getBlob(1);
                assertArrayEquals(big, out.getBytes(1, (int) out.length()));
                out.free();
            }
            // 3. Przewijany ResultSet z maxRows obcina resztę i zwalnia ich uchwyty.
            try (Statement s = c.createStatement(ResultSet.TYPE_SCROLL_INSENSITIVE, ResultSet.CONCUR_READ_ONLY)) {
                s.setMaxRows(1);
                try (ResultSet rs = s.executeQuery("SELECT id, data FROM ab ORDER BY id")) {
                    assertTrue(rs.next());
                    assertArrayEquals(big, rs.getBytes(2));
                    assertFalse(rs.next());
                }
            }
            // 4. setBlob / setBinaryStream na zamkniętym PreparedStatement rzuca SQLException bez wycieku.
            PreparedStatement closed = c.prepareStatement("INSERT INTO ab VALUES (?, ?)");
            closed.close();
            state("HY010", () -> closed.setBlob(2, new ByteArrayInputStream(big)));
            b.free();
        }
        assertNoBlobTempFiles();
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

    /** Uchwyty dużych wartości są zwalniane po każdej porcji: wynik ma ich więcej, niż wolno trzymać naraz (4096). */
    @Test
    void handlesOfALongResultAreReleased() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.setFetchSize(100);
            // pierwsza porcja bez dużych wartości, żeby uchwyty pojawiły się dopiero później
            String sql = "SELECT CASE WHEN i > 100 THEN b END, i FROM generate_series(1, 4400) AS g(i), "
                    + "(SELECT convert_to(repeat('x', 262144), 'UTF8') AS b) AS v";
            int n = 0;
            try (ResultSet rs = s.executeQuery(sql)) {
                while (rs.next()) {
                    if (++n % 1000 == 0) {
                        assertEquals(262144, rs.getBytes(1).length);
                    }
                }
            }
            assertEquals(4400, n);
        }
    }
}
