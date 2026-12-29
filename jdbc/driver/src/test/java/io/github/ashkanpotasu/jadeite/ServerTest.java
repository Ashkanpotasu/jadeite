package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLSyntaxErrorException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Tryb serwerowy: sterownik przez TCP przeciwko {@link JadeiteServer} w tym samym procesie. */
class ServerTest {
    @TempDir
    Path dir;

    private JadeiteServer server;

    @BeforeEach
    void startServer() throws SQLException {
        server = new JadeiteServer(0, dir); // port 0 = przydzielony przez system
        server.start();
    }

    @AfterEach
    void stopServer() throws SQLException {
        server.stop();
    }

    private String url(String db, String settings) {
        return "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/" + db + settings;
    }

    private Connection open(String db) throws SQLException {
        return DriverManager.getConnection(url(db, ""));
    }

    private Connection open(String db, String settings) throws SQLException {
        return DriverManager.getConnection(url(db, settings));
    }

    private static int count(Connection c, String table) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT count(*) FROM " + table)) {
            rs.next();
            return rs.getInt(1);
        }
    }

    @Test
    void crudAndTransactions() throws SQLException {
        try (Connection c = open("test.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, name TEXT)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                p.setInt(1, 1);
                p.setString(2, "Ala");
                assertEquals(1, p.executeUpdate());
            }
            c.setAutoCommit(false);
            s.executeUpdate("INSERT INTO t VALUES (2, 'Ola')");
            assertEquals(2, count(c, "t"));
            c.rollback();
            assertEquals(1, count(c, "t"));
            s.executeUpdate("UPDATE t SET name = 'Ala2' WHERE id = 1");
            c.commit();
            try (ResultSet rs = s.executeQuery("SELECT name FROM t WHERE id = 1")) {
                assertTrue(rs.next());
                assertEquals("Ala2", rs.getString(1));
            }
            // savepointy jak w PostgreSQL
            c.setAutoCommit(false);
            s.executeUpdate("INSERT INTO t VALUES (3, 'Ela')");
            java.sql.Savepoint sp = c.setSavepoint("sp");
            s.executeUpdate("DELETE FROM t WHERE id = 1");
            c.rollback(sp);
            c.commit();
            assertEquals(2, count(c, "t"));
        }
    }

    @Test
    void streamingWithSmallFetch() throws SQLException {
        try (Connection c = open("stream.jdt")) {
            try (Statement s = c.createStatement()) {
                s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)");
                c.setAutoCommit(false);
                try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                    for (int i = 1; i <= 2000; i++) {
                        p.setInt(1, i);
                        p.setString(2, "v" + i);
                        p.addBatch();
                    }
                    p.executeBatch();
                }
                c.commit();
                s.setFetchSize(13);
                try (ResultSet rs = s.executeQuery("SELECT id FROM t ORDER BY id")) {
                    int n = 0;
                    while (rs.next()) {
                        assertEquals(++n, rs.getInt(1));
                    }
                    assertEquals(2000, n);
                }
            }
        }
    }

    @Test
    void sqlErrorsPreserved() throws SQLException {
        try (Connection c = open("errors.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, name TEXT UNIQUE)");
            s.executeUpdate("INSERT INTO t VALUES (1, 'a')");
            SQLIntegrityConstraintViolationException dup = assertThrows(SQLIntegrityConstraintViolationException.class,
                    () -> s.executeUpdate("INSERT INTO t VALUES (2, 'a')"));
            assertEquals("23505", dup.getSQLState());
            assertTrue(dup.getMessage().contains("duplicate key"));
            SQLSyntaxErrorException syntax = assertThrows(SQLSyntaxErrorException.class, () -> s.executeQuery("SELECT FROM"));
            assertEquals("42601", syntax.getSQLState());
            c.setAutoCommit(false);
            assertThrows(SQLException.class, () -> s.executeUpdate("INSERT INTO t VALUES (1, 'x')"));
            SQLException aborted = assertThrows(SQLException.class, () -> s.executeUpdate("INSERT INTO t VALUES (9, 'y')"));
            assertEquals("25P02", aborted.getSQLState());
            c.rollback();
        }
    }

    @Test
    void mvccBetweenClients() throws SQLException {
        try (Connection a = open("mvcc.jdt"); Connection b = open("mvcc.jdt")) {
            a.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            a.createStatement().executeUpdate("INSERT INTO t VALUES (1)");
            b.setAutoCommit(false);
            assertEquals(1, count(b, "t"));
            a.createStatement().executeUpdate("INSERT INTO t VALUES (2)");
            assertEquals(2, count(b, "t")); // READ COMMITTED: świeży snapshot przy każdej instrukcji
            b.commit();
        }
    }

    @Test
    void secondWriterWaits() throws SQLException {
        try (Connection a = open("lock.jdt"); Connection b = open("lock.jdt", ";busyTimeout=300")) {
            a.setAutoCommit(false);
            a.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            a.createStatement().executeUpdate("INSERT INTO t VALUES (1)");
            b.setAutoCommit(false);
            SQLException busy = assertThrows(SQLException.class,
                    () -> b.createStatement().executeUpdate("INSERT INTO t VALUES (2)"));
            assertEquals("55P03", busy.getSQLState());
            a.rollback();
            b.rollback();
        }
    }

    @Test
    void sharedAndPrivateMemory() throws SQLException {
        try (Connection a = open("mem:shared"); Connection b = open("mem:shared")) {
            a.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            a.createStatement().executeUpdate("INSERT INTO t VALUES (1)");
            assertEquals(1, count(b, "t"));
        }
        try (Connection a = open("mem:"); Connection b = open("mem:")) {
            a.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            try (Statement s = b.createStatement();
                 ResultSet rs = s.executeQuery("SELECT count(*) FROM information_schema.tables WHERE table_name = 't'")) {
                rs.next();
                assertEquals(0, rs.getInt(1));
            }
        }
    }

    @Test
    void disconnectRollsBackAndServerSurvives() throws Exception {
        Connection a = open("disc.jdt");
        a.setAutoCommit(false);
        try (Statement s = a.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (1)");
        }
        ((RemoteEngine) ((JadeiteConnection) a).engine()).dispose(); // socket znika bez CLOSE – serwer widzi EOF
        // serwer sprząta asynchronicznie: ponawiamy, aż pisarz będzie wolny, a tabela wycofana
        SQLException last = null;
        long deadline = System.currentTimeMillis() + 5_000;
        while (System.currentTimeMillis() < deadline) {
            try (Connection b = open("disc.jdt", ";busyTimeout=100"); Statement s = b.createStatement()) {
                s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
                s.executeUpdate("INSERT INTO t VALUES (5)");
                last = null;
                break;
            } catch (SQLException e) {
                last = e;
                Thread.sleep(50);
            }
        }
        assertNull(last, "server did not roll back the disconnected transaction: " + last);
        try (Connection b = open("disc.jdt")) {
            assertEquals(1, count(b, "t"));
        }
    }

    @Test
    void pathCannotEscapeServerDirectory() throws SQLException {
        SQLException relative = assertThrows(SQLException.class, () -> open("../evil.jdt"));
        assertEquals("08001", relative.getSQLState());
        assertFalse(Files.exists(dir.getParent().resolve("evil.jdt")));
        SQLException absolute = assertThrows(SQLException.class, () -> open(dir.getParent().resolve("evil.jdt").toString()));
        assertEquals("08001", absolute.getSQLState());
    }

    @Test
    void protocolMismatchRejected() throws Exception {
        try (Socket s = new Socket()) {
            s.connect(new InetSocketAddress("127.0.0.1", server.port()));
            OutputStream out = s.getOutputStream();
            byte[] payload = {Engine.HANDSHAKE, 99, 0, 0, 0}; // wersja protokołu 99
            out.write(new byte[] {(byte) payload.length, 0, 0, 0});
            out.write(payload);
            out.flush();
            InputStream in = s.getInputStream();
            byte[] head = in.readNBytes(4);
            assertEquals(4, head.length);
            int len = (head[0] & 0xff) | (head[1] & 0xff) << 8 | (head[2] & 0xff) << 16 | (head[3] & 0xff) << 24;
            byte[] reply = in.readNBytes(len);
            assertEquals(1, reply[0]); // status błędu
            assertEquals("08001", new String(reply, 1, 5, StandardCharsets.US_ASCII));
        }
    }

    @Test
    void metadataAndIndexes() throws SQLException {
        try (Connection c = open("meta.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, email TEXT)");
            s.executeUpdate("CREATE UNIQUE INDEX t_email ON t (email)");
            DatabaseMetaData md = c.getMetaData();
            boolean found = false;
            try (ResultSet rs = md.getIndexInfo(null, null, "t", false, false)) {
                while (rs.next()) {
                    if ("t_email".equals(rs.getString("INDEX_NAME"))) {
                        found = true;
                    }
                }
            }
            assertTrue(found, "getIndexInfo did not report t_email");
            try (ResultSet rs = md.getTables(null, null, "t", null)) {
                assertTrue(rs.next());
            }
        }
    }

    @Test
    void backupCheckpointLastCommit() throws SQLException {
        try (JadeiteConnection c = (JadeiteConnection) open("app.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (1)");
            assertTrue(c.lastCommit() > 0);
            c.checkpoint();
            c.backupTo(dir.resolve("copy.jdt"));
        }
        try (Connection copy = open("copy.jdt")) {
            assertEquals(1, count(copy, "t"));
        }
    }

    @Test
    void dataSurvivesServerRestart() throws SQLException {
        try (Connection c = open("persist.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (7)");
        }
        server.stop();
        server = new JadeiteServer(0, dir);
        server.start();
        try (Connection c = open("persist.jdt")) {
            assertEquals(1, count(c, "t"));
            try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT id FROM t")) {
                assertTrue(rs.next());
                assertEquals(7, rs.getInt(1));
            }
        }
    }

    @Test
    void isValidReflectsConnection() throws SQLException {
        try (JadeiteConnection c = (JadeiteConnection) open("valid.jdt")) {
            assertTrue(c.isValid(1));
            ((RemoteEngine) c.engine()).dispose();
            assertFalse(c.isValid(1));
        }
    }

    @Test
    void arraysRoundTrip() throws SQLException {
        try (Connection c = open("arrays.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, tags TEXT[], nums INT[])");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?, ?)")) {
                p.setInt(1, 1);
                p.setArray(2, c.createArrayOf("text", new String[] {"a", "b"}));
                p.setArray(3, c.createArrayOf("integer", new Integer[] {1, 2, 3}));
                p.executeUpdate();
            }
            try (ResultSet rs = s.executeQuery("SELECT tags, nums FROM t WHERE id = 1")) {
                assertTrue(rs.next());
                assertArrayEquals(new String[] {"a", "b"}, (String[]) rs.getArray(1).getArray());
                assertArrayEquals(new Integer[] {1, 2, 3}, (Integer[]) rs.getArray(2).getArray());
            }
        }
    }

    @Test
    void backupCannotEscapeServerDirectory() throws SQLException {
        try (JadeiteConnection c = (JadeiteConnection) open("app.jdt")) {
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            SQLException e = assertThrows(SQLException.class, () -> c.backupTo(dir.getParent().resolve("evil.jdt")));
            assertEquals("08001", e.getSQLState());
            assertFalse(Files.exists(dir.getParent().resolve("evil.jdt")));
            c.backupTo(Path.of("relative.jdt")); // ścieżka względna = względem katalogu serwera
            assertTrue(Files.exists(dir.resolve("relative.jdt")));
        }
    }

    /** Ścieżka z SQL podlega temu samemu ograniczeniu co {@code backupTo}, choć serwer jej nie czyta. */
    @Test
    void backupToInSqlCannotEscapeServerDirectory() throws SQLException {
        Path evil = dir.resolveSibling("evil-sql.jdt");
        try (JadeiteConnection c = (JadeiteConnection) open("app.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.execute("BACKUP TO 'sql-relative.jdt'");
            s.execute("BACKUP TO '" + dir.resolve("sql-absolute.jdt") + "'");
            assertTrue(Files.exists(dir.resolve("sql-relative.jdt")) && Files.exists(dir.resolve("sql-absolute.jdt")));
            for (String path : new String[] {evil.toString(), "../evil-sql.jdt", "x/../../evil-sql.jdt"}) {
                assertEquals("42501", assertThrows(SQLException.class, () -> s.execute("BACKUP TO '" + path + "'")).getSQLState());
                try (PreparedStatement p = c.prepareStatement("/* x */ backup to ?")) {
                    p.setString(1, path);
                    assertEquals("42501", assertThrows(SQLException.class, p::execute).getSQLState());
                    p.addBatch();
                    assertEquals("42501", assertThrows(SQLException.class, p::executeBatch).getSQLState());
                }
            }
            assertFalse(Files.exists(evil));
        }
    }

    /** Klient z własną implementacją protokołu nie poda serwerowi innego katalogu dla {@code BACKUP TO}. */
    @Test
    void clientCannotChooseServerDirectory() throws Exception {
        try (Socket raw = new Socket()) {
            raw.connect(new InetSocketAddress("127.0.0.1", server.port()));
            raw.setSoTimeout(5_000);
            OutputStream out = raw.getOutputStream();
            InputStream in = raw.getInputStream();
            sendRawFrame(out, new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("").toArray());
            assertEquals(0, new Wire.Reader(readRawFrame(in)).readByte());
            byte[] forged = new Wire.Writer().u32(1).str("serverDir").str(dir.getParent().toString()).toArray();
            sendRawFrame(out, new Wire.Writer().u8(Engine.OPEN).str("app.jdt").bytes(forged).toArray());
            assertEquals("22023", readErrorState(in));
        }
    }

    @Test
    void walArchiveConfinedToServerDirectory() throws SQLException {
        try (Connection c = open("arch.jdt", ";walArchive=arch")) {
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            c.createStatement().executeUpdate("INSERT INTO t VALUES (1)");
            ((JadeiteConnection) c).checkpoint();
        }
        assertTrue(Files.isDirectory(dir.resolve("arch")));
        SQLException e = assertThrows(SQLException.class, () -> open("arch2.jdt", ";walArchive=../evil-arch"));
        assertEquals("08001", e.getSQLState());
        assertFalse(Files.exists(dir.getParent().resolve("evil-arch")));
    }

    @Test
    void changePasswordOverTcp() throws SQLException {
        try (Connection c = open("enc.jdt", ";password=stare")) {
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            c.createStatement().executeUpdate("INSERT INTO t VALUES (1)");
            ((JadeiteConnection) c).changePassword("nowe");
        }
        assertEquals("28P01", assertThrows(SQLException.class, () -> open("enc.jdt", ";password=stare")).getSQLState());
        try (Connection c = open("enc.jdt", ";password=nowe")) {
            assertEquals(1, count(c, "t"));
        }
    }

    @Test
    void restoreUnsupportedOverTcp() throws SQLException {
        try (JadeiteConnection c = (JadeiteConnection) open("rest.jdt")) {
            RemoteEngine engine = (RemoteEngine) c.engine();
            SQLFeatureNotSupportedException e = assertThrows(SQLFeatureNotSupportedException.class,
                    () -> engine.restore(new byte[0]));
            assertEquals("0A000", e.getSQLState());
            assertThrows(SQLFeatureNotSupportedException.class, () -> engine.pruneArchive(new byte[0]));
        }
    }

    @Test
    void largeValuesAndBatchesOverTcp() throws SQLException {
        try (Connection c = open("large.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)");
            String big = "x".repeat(2 * 1024 * 1024); // 2 MiB – ramka większa niż porcja natywy (1 MiB)
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                p.setInt(1, 1);
                p.setString(2, big);
                p.executeUpdate();
            }
            try (ResultSet rs = s.executeQuery("SELECT v FROM t WHERE id = 1")) {
                assertTrue(rs.next());
                assertEquals(big, rs.getString(1));
            }
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                String kb = "y".repeat(1024);
                for (int i = 2; i <= 3001; i++) {
                    p.setInt(1, i);
                    p.setString(2, kb);
                    p.addBatch();
                }
                p.executeBatch();
            }
            c.commit();
            s.setFetchSize(512); // wynik ~3 MiB idzie w wielu porcjach, część > 1 MiB
            try (ResultSet rs = s.executeQuery("SELECT v FROM t ORDER BY id")) {
                int n = 0;
                while (rs.next()) {
                    n++;
                    assertEquals(n == 1 ? big.length() : 1024, rs.getString(1).length());
                }
                assertEquals(3001, n);
            }
        }
    }

    @Test
    void completedCursorsAreNotTracked() throws SQLException {
        try (Connection c = open("cursors.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?)")) {
                for (int i = 1; i <= 100; i++) {
                    p.setInt(1, i);
                    p.addBatch();
                }
                p.executeBatch();
            }
            c.commit();
            s.setFetchSize(10);
            for (int i = 0; i < 50; i++) {
                try (ResultSet rs = s.executeQuery("SELECT id FROM t ORDER BY id")) {
                    while (rs.next()) {
                        rs.getInt(1);
                    }
                }
            }
            assertEquals(0, server.trackedCursors()); // skończone wyniki nie zostają w śledzeniu
            ResultSet open = s.executeQuery("SELECT id FROM t ORDER BY id");
            assertTrue(open.next());
            assertEquals(1, server.trackedCursors()); // otwarty wynik jest śledzony do sprzątania
            open.close();
            assertEquals(0, server.trackedCursors());
        }
    }

    @Test
    void connectionLimitRejected() throws Exception {
        server.setMaxConnections(1);
        try (Connection first = open("limit.jdt")) {
            assertFalse(first.isClosed());
            SQLException e = assertThrows(SQLException.class, () -> open("limit.jdt"));
            assertEquals("53300", e.getSQLState());
        }
        // zwolnienie miejsca jest asynchroniczne (sprzątanie po EOF) – ponawiamy
        SQLException last = null;
        long deadline = System.currentTimeMillis() + 5_000;
        while (System.currentTimeMillis() < deadline) {
            try (Connection c = open("limit.jdt")) {
                assertFalse(c.isClosed());
                last = null;
                break;
            } catch (SQLException e) {
                last = e;
                Thread.sleep(50);
            }
        }
        assertNull(last, "the server did not free the connection slot: " + last);
    }

    @Test
    void hugeDeclaredFrameDoesNotPreallocate() throws Exception {
        for (boolean loggedIn : new boolean[] {false, true}) {
            try (Socket s = new Socket()) {
                s.connect(new InetSocketAddress("127.0.0.1", server.port()));
                s.setSoTimeout(10_000);
                OutputStream out = s.getOutputStream();
                if (loggedIn) { // przed powitaniem obowiązuje dużo mniejszy limit ramki
                    sendRawFrame(out, new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("").toArray());
                    assertEquals(0, new Wire.Reader(readRawFrame(s.getInputStream())).readByte());
                }
                sendTruncatedHugeFrame(s, out);
            }
        }
        try (Connection c = open("alive.jdt")) { // serwer żyje
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
        }
    }

    /** Serwer ma zamknąć połączenie po uciętej ramce, bez alokacji 2 GiB. */
    private static void sendTruncatedHugeFrame(Socket s, OutputStream out) throws IOException {
        int read;
        try {
            out.write(new byte[] {(byte) 0xf8, (byte) 0xff, (byte) 0xff, (byte) 0x7f}); // len = Integer.MAX_VALUE - 8
            out.write(new byte[10]); // tylko 10 bajtów z zadeklarowanych ~2 GiB
            out.flush();
            s.shutdownOutput();
            read = s.getInputStream().read();
        } catch (SocketException e) {
            read = -1; // zamknięcie z nieprzeczytanymi bajtami klient widzi jako „Connection reset”, zależnie od systemu i chwili
        }
        assertEquals(-1, read);
    }

    @Test
    void socketTimeoutTimesOutSilentServer() throws Exception {
        try (ServerSocket fake = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
            Thread t = new Thread(() -> {
                try (Socket s = fake.accept()) {
                    s.setSoTimeout(5_000);
                    InputStream in = s.getInputStream();
                    byte[] head = in.readNBytes(4);
                    int len = (head[0] & 0xff) | (head[1] & 0xff) << 8 | (head[2] & 0xff) << 16 | (head[3] & 0xff) << 24;
                    in.readNBytes(len); // handshake
                    OutputStream out = s.getOutputStream();
                    out.write(new byte[] {1, 0, 0, 0, 0}); // ramka [len=1][status 0]
                    out.flush();
                    Thread.sleep(1_500); // na OPEN nie odpowiada
                } catch (Exception ignored) {
                    // fałszywy serwer nie ma komu zgłosić błędu
                }
            });
            t.setDaemon(true);
            t.start();
            SQLException e = assertThrows(SQLException.class, () -> DriverManager.getConnection(
                    "jdbc:jadeite:tcp://127.0.0.1:" + fake.getLocalPort() + "/x.jdt;socketTimeout=300"));
            assertEquals("08006", e.getSQLState());
        }
    }

    @Test
    void invalidSocketTimeoutRejected() {
        assertEquals("08001", assertThrows(SQLException.class,
                () -> DriverManager.getConnection(url("x.jdt", ";socketTimeout=-5"))).getSQLState());
        assertEquals("08001", assertThrows(SQLException.class,
                () -> DriverManager.getConnection(url("x.jdt", ";socketTimeout=abc"))).getSQLState());
    }

    @Test
    void symlinkCannotEscapeServerDirectory() throws Exception {
        Path outside = Files.createTempDirectory("jadeite-outside");
        Path link = dir.resolve("link");
        try {
            Files.createSymbolicLink(link, outside);
        } catch (IOException | UnsupportedOperationException e) {
            Assumptions.abort("symbolic links not supported here: " + e); // np. Windows bez uprawnień
        }
        try {
            assertEquals("08001", assertThrows(SQLException.class, () -> open("link/evil.jdt")).getSQLState());
            try (JadeiteConnection c = (JadeiteConnection) open("app.jdt")) {
                c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
                assertEquals("08001", assertThrows(SQLException.class,
                        () -> c.backupTo(Path.of("link/evil.jdt"))).getSQLState());
                assertEquals("42501", assertThrows(SQLException.class,
                        () -> c.createStatement().execute("BACKUP TO 'link/evil.jdt'")).getSQLState());
            }
            assertEquals("08001", assertThrows(SQLException.class,
                    () -> open("arch3.jdt", ";walArchive=link/evil-arch")).getSQLState());
            assertFalse(Files.exists(outside.resolve("evil.jdt")));

            // symlink na pliku pomocniczym -wal również nie może wskazywać poza katalog serwera
            Path walLink = dir.resolve("wal-escape.jdt-wal");
            Files.createSymbolicLink(walLink, outside.resolve("escaped-wal"));
            try {
                assertEquals("08001", assertThrows(SQLException.class, () -> open("wal-escape.jdt")).getSQLState());
            } finally {
                Files.deleteIfExists(walLink);
            }
        } finally {
            Files.deleteIfExists(link);
            Files.deleteIfExists(outside);
        }
    }

    @Test
    void emptyWalArchiveDoesNotArchiveIntoServerDir() throws SQLException {
        try (Connection c = open("empty-arch.jdt", ";walArchive=")) {
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            ((JadeiteConnection) c).checkpoint();
        }
        try (var stream = Files.list(dir)) {
            assertTrue(stream.noneMatch(p -> p.getFileName().toString().endsWith(".wal")),
                    "empty walArchive must not write archive segments into the server baseDir");
        } catch (IOException e) {
            throw new RuntimeException(e);
        }
    }

    @Test
    void crossConnectionHandleHijackRejected() throws Exception {
        // otwieramy legalne połączenie + otwarty kursor, po czym surowy klient próbuje użyć ich uchwytów
        try (Connection victim = open("hijack.jdt"); Statement s = victim.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (1), (2), (3)");
            s.setFetchSize(1);
            try (ResultSet rs = s.executeQuery("SELECT id FROM t ORDER BY id")) {
                assertTrue(rs.next());
                // surowy klient przechodzi handshake, otwiera własne połączenie (albo nawet bez otwarcia)
                // i próbuje wykonać PING/CLOSE/FETCH na obcych uchwytach (z 1..16 lub uchwytem ofiary)
                long victimHandle = ((JadeiteConnection) victim).handle();
                try (Socket raw = new Socket()) {
                    raw.connect(new InetSocketAddress("127.0.0.1", server.port()));
                    raw.setSoTimeout(5_000);
                    OutputStream out = raw.getOutputStream();
                    InputStream in = raw.getInputStream();
                    // handshake: [type=HANDSHAKE][protocol][password=""]
                    sendRawFrame(out, new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("").toArray());
                    Wire.Reader ok = new Wire.Reader(readRawFrame(in));
                    assertEquals(0, ok.readByte());
                    // CLOSE na uchwycie ofiary (bez własnego OPEN) → 08003
                    sendRawFrame(out, new Wire.Writer().u8(Engine.CLOSE).u64(victimHandle).toArray());
                    assertEquals("08003", readErrorState(in));
                    // FETCH na nieposiadanym uchwycie kursora → 24000
                    sendRawFrame(out, new Wire.Writer().u8(Engine.FETCH).u64(1L).u32(1).toArray());
                    assertEquals("24000", readErrorState(in));
                }
                // połączenie i kursor ofiary nadal działają bez przeszkód
                assertTrue(rs.next());
                assertEquals(2, rs.getInt(1));
            }
        }
    }

    @Test
    void stalledExcessConnectionDoesNotBlockAcceptLoop() throws Exception {
        server.setMaxConnections(1);
        Connection first = open("stall.jdt");
        try (Socket silent = new Socket()) {
            // nadmiarowe połączenie nie wysyła ani bajtu – serwer obsługuje odmowę poza acceptThread
            silent.connect(new InetSocketAddress("127.0.0.1", server.port()));
            // połączenia są przyjmowane po kolei, więc odmowa dla następnego znaczy, że silent też już ją dostał
            // (zwykłe czekanie nie wystarczało: na zajętej maszynie silent zajmował miejsce zwolnione przez first)
            SQLException refused = assertThrows(SQLException.class, () -> open("stall.jdt").close());
            assertEquals("53300", refused.getSQLState());
            first.close();
            // kolejny klient powinien się połączyć szybko, mimo że silent jeszcze wisi w RejectTask (2 s timeout)
            long start = System.nanoTime();
            SQLException last = null;
            long deadline = System.currentTimeMillis() + 1_500;
            while (System.currentTimeMillis() < deadline) {
                try (Connection c = open("stall.jdt")) {
                    assertFalse(c.isClosed());
                    last = null;
                    break;
                } catch (SQLException e) {
                    last = e;
                    Thread.sleep(30);
                }
            }
            long ms = (System.nanoTime() - start) / 1_000_000;
            assertNull(last, "acceptLoop was blocked by stalled excess connection: " + last);
            assertTrue(ms < 1_500, "took too long to accept after freeing slot: " + ms + " ms");
        }
    }

    @Test
    void malformedHugeLengthInFrameRejectedWithoutOom() throws Exception {
        try (Socket raw = new Socket()) {
            raw.connect(new InetSocketAddress("127.0.0.1", server.port()));
            raw.setSoTimeout(5_000);
            OutputStream out = raw.getOutputStream();
            InputStream in = raw.getInputStream();
            sendRawFrame(out, new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("").toArray());
            assertEquals(0, new Wire.Reader(readRawFrame(in)).readByte());
            // 9-bajtowa ramka OPEN z zadeklarowaną długością stringa = Integer.MAX_VALUE
            sendRawFrame(out, new Wire.Writer().u8(Engine.OPEN).u32(Integer.MAX_VALUE).u32(0).toArray());
            assertEquals("08P01", readErrorState(in));
        }
        // serwer nadal działa
        try (Connection c = open("after-bad-len.jdt")) {
            c.createStatement().executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
        }
    }

    @Test
    void warningsAndContextOverTcp() throws Exception {
        try (Connection c = open("warnings.jdt"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE p (id INT PRIMARY KEY)");
            s.execute("CREATE FUNCTION emit(x int) RETURNS int LANGUAGE plpgsql AS $$\n"
                    + "BEGIN\n"
                    + "  RAISE NOTICE 'n %', x;\n"
                    + "  RETURN x;\n"
                    + "END $$");
            s.execute("CREATE FUNCTION def_w() RETURNS trigger LANGUAGE plpgsql AS $$\n"
                    + "BEGIN RAISE WARNING 'def %', NEW.id; RETURN NULL; END $$");
            s.execute("CREATE CONSTRAINT TRIGGER p_dw AFTER INSERT ON p DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION def_w()");
            s.execute("CREATE FUNCTION err_fn() RETURNS int LANGUAGE plpgsql AS $$\n"
                    + "BEGIN\n"
                    + "  PERFORM 1 / 0;\n"
                    + "  RETURN 0;\n"
                    + "END $$");

            s.setFetchSize(2);
            try (ResultSet rs = s.executeQuery("SELECT emit(g) FROM generate_series(1, 5) g")) {
                while (rs.next()) {
                    // czytaj wszystkie porcje
                }
                List<String> msgs = new java.util.ArrayList<>();
                for (java.sql.SQLWarning w = rs.getWarnings(); w != null; w = w.getNextWarning()) {
                    msgs.add(w.getMessage());
                }
                assertEquals(List.of("n 1", "n 2", "n 3", "n 4", "n 5"), msgs);
            }

            c.setAutoCommit(false);
            s.executeUpdate("INSERT INTO p VALUES (7)");
            c.commit();
            assertNotNull(c.getWarnings());
            assertEquals("def 7", c.getWarnings().getMessage());
            assertEquals("01000", c.getWarnings().getSQLState());
            c.setAutoCommit(true);

            SQLException e = assertThrows(SQLException.class, () -> s.executeQuery("SELECT err_fn()"));
            assertEquals("22012", e.getSQLState());
            assertTrue(e.getMessage().contains("\n  Where: PL/pgSQL function err_fn() line 3"), e.getMessage());
        }
    }

    @Test
    void callableStatementOverTcp() throws SQLException {
        try (Connection c = open("calls.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE PROCEDURE scale(IN x INT, INOUT tag TEXT, OUT doubled INT) LANGUAGE plpgsql AS $$ "
                    + "BEGIN doubled := x * 2; tag := tag || '=' || doubled; END $$");
            s.executeUpdate("CREATE FUNCTION triple(n INT) RETURNS INT LANGUAGE sql AS $$ SELECT n * 3 $$");
            try (java.sql.CallableStatement cs = c.prepareCall("{call scale(?, ?, ?)}")) {
                cs.setInt(1, 11);
                cs.setString(2, "res");
                cs.registerOutParameter(2, java.sql.Types.VARCHAR);
                cs.registerOutParameter(3, java.sql.Types.INTEGER);
                assertFalse(cs.execute());
                assertEquals("res=22", cs.getString(2));
                assertEquals(22, cs.getInt(3));
                assertEquals("res=22", cs.getString("tag"));
                assertEquals(22, cs.getInt("doubled"));
            }
            try (java.sql.CallableStatement cs = c.prepareCall("{call scale(?, ?, ?)}")) {
                cs.registerOutParameter("doubled", java.sql.Types.INTEGER);
                cs.registerOutParameter("tag", java.sql.Types.VARCHAR);
                cs.setString("tag", "n");
                cs.setInt("x", 4);
                cs.execute();
                assertEquals("n=8", cs.getString("tag"));
            }
            try (Statement scroll = c.createStatement(ResultSet.TYPE_SCROLL_INSENSITIVE, ResultSet.CONCUR_READ_ONLY)) {
                scroll.setFetchSize(3);
                ResultSet rs = scroll.executeQuery("SELECT generate_series(1, 100)");
                assertTrue(rs.last());
                assertEquals(100, rs.getInt(1));
                assertTrue(rs.absolute(50));
                assertEquals(50, rs.getInt(1));
            }
            try (java.sql.CallableStatement cs = c.prepareCall("{? = call triple(?)}")) {
                cs.registerOutParameter(1, java.sql.Types.INTEGER);
                cs.setInt(2, 9);
                assertFalse(cs.execute());
                assertEquals(27, cs.getInt(1));
            }
        }
    }

    private static void sendRawFrame(OutputStream out, byte[] body) throws IOException {
        int len = body.length;
        out.write(new byte[] {(byte) len, (byte) (len >>> 8), (byte) (len >>> 16), (byte) (len >>> 24)});
        out.write(body);
        out.flush();
    }

    private static byte[] readRawFrame(InputStream in) throws IOException {
        byte[] head = in.readNBytes(4);
        assertEquals(4, head.length);
        int len = (head[0] & 0xff) | (head[1] & 0xff) << 8 | (head[2] & 0xff) << 16 | (head[3] & 0xff) << 24;
        byte[] body = in.readNBytes(len);
        assertEquals(len, body.length);
        return body;
    }

    private static String readErrorState(InputStream in) throws IOException {
        byte[] body = readRawFrame(in);
        assertEquals(1, body[0] & 0xff);
        return new String(body, 1, 5, java.nio.charset.StandardCharsets.US_ASCII);
    }

    @Test
    void audit090BackupConfinementRejectsTrailingDot() throws Exception {
        Path outside = Files.createTempFile("jadeite-outside", ".tmp");
        try {
            Path symlink = dir.resolve("esc.jdt-partial");
            Files.createSymbolicLink(symlink, outside);
            try (Connection c = open("base.jdt")) {
                assertEquals("08001", assertThrows(SQLException.class,
                        () -> ((JadeiteConnection) c).backupTo(Path.of("esc.jdt/."))).getSQLState());
            }
            assertEquals(0L, Files.size(outside));
        } finally {
            Files.deleteIfExists(outside);
        }
    }

    @Test
    void multipleSchemasOverTcp() throws SQLException {
        try (Connection c = open("schemas.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE SCHEMA s1");
            s.executeUpdate("CREATE SCHEMA s2");
            s.executeUpdate("CREATE TABLE s1.t (id INT PRIMARY KEY, v TEXT)");
            s.executeUpdate("CREATE INDEX s1_t_v ON s1.t (v)");
            s.executeUpdate("CREATE TABLE s2.t (id INT PRIMARY KEY, v TEXT)");
            s.executeUpdate("INSERT INTO s1.t VALUES (1, 'from_s1')");
            s.executeUpdate("INSERT INTO s2.t VALUES (1, 'from_s2')");

            c.setSchema("s1");
            assertEquals("s1", c.getSchema());
            try (ResultSet rs = s.executeQuery("SELECT v FROM t")) {
                assertTrue(rs.next());
                assertEquals("from_s1", rs.getString(1));
            }
            c.setSchema("s2");
            assertEquals("s2", c.getSchema());
            try (ResultSet rs = s.executeQuery("SELECT v FROM t")) {
                assertTrue(rs.next());
                assertEquals("from_s2", rs.getString(1));
            }
            List<String> idx = new ArrayList<>();
            try (ResultSet rs = c.getMetaData().getIndexInfo(null, "s1", "t", false, false)) {
                while (rs.next()) {
                    idx.add(rs.getString("TABLE_SCHEM") + "." + rs.getString("INDEX_NAME"));
                }
            }
            assertEquals(List.of("s1.t_pkey", "s1.s1_t_v"), idx);
        }
    }

    @Test
    void enumsOverTcp() throws SQLException {
        try (Connection c = open("enums.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TYPE status AS ENUM ('new', 'done')");
            s.executeUpdate("CREATE TABLE task (id INT PRIMARY KEY, st status, history status[])");
            try (PreparedStatement ps = c.prepareStatement("INSERT INTO task VALUES (1, ?, ?)")) {
                ps.setObject(1, "new", java.sql.Types.OTHER);
                ps.setArray(2, c.createArrayOf("status", new Object[] {"new", "done"}));
                ps.executeUpdate();
            }
            try (ResultSet rs = s.executeQuery("SELECT st, history FROM task")) {
                assertEquals("status", rs.getMetaData().getColumnTypeName(1));
                assertEquals("_status", rs.getMetaData().getColumnTypeName(2));
                assertTrue(rs.next());
                assertEquals("new", rs.getString(1));
                assertArrayEquals(new String[] {"new", "done"}, (String[]) rs.getArray(2).getArray());
            }
        }
    }

    @Test
    void domainsOverTcp() throws SQLException {
        try (Connection c = open("domains.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE DOMAIN posint AS INT CHECK (VALUE > 0)");
            s.executeUpdate("CREATE TABLE score_row (id INT PRIMARY KEY, v posint, arr posint[])");
            try (PreparedStatement ps = c.prepareStatement("INSERT INTO score_row VALUES (1, ?, ?)")) {
                ps.setInt(1, 7);
                ps.setArray(2, c.createArrayOf("posint", new Object[] {3, 4}));
                ps.executeUpdate();
            }
            assertEquals("23514", assertThrows(SQLException.class,
                    () -> s.executeUpdate("INSERT INTO score_row VALUES (2, -1, NULL)")).getSQLState());
            try (ResultSet rs = s.executeQuery("SELECT v, arr FROM score_row")) {
                assertTrue(rs.next());
                assertEquals(7, rs.getInt(1));
                assertArrayEquals(new Integer[] {3, 4}, (Integer[]) rs.getArray(2).getArray());
            }
        }
    }

    @Test
    void fuzzRandomMalformedTcpFramesServerSurvives() throws Exception {
        int rounds = Integer.getInteger("jadeite.tcp.fuzz.rounds", 150);
        java.util.Random rng = new java.util.Random(2901L);
        for (int round = 0; round < rounds; round++) {
            try (Socket raw = new Socket()) {
                raw.connect(new InetSocketAddress("127.0.0.1", server.port()), 2_000);
                raw.setSoTimeout(2_000);
                OutputStream out = raw.getOutputStream();
                InputStream in = raw.getInputStream();
                try {
                    if (rng.nextInt(4) == 0) {
                        // Śmieci / obcięte albo ujemne / ogromne długości przed handshake.
                        switch (rng.nextInt(4)) {
                            case 0 -> {
                                int n = rng.nextInt(32);
                                byte[] junk = new byte[n];
                                rng.nextBytes(junk);
                                out.write(junk);
                            }
                            case 1 -> {
                                int badLen = rng.nextBoolean() ? -1 : Integer.MAX_VALUE;
                                out.write(new byte[] {
                                    (byte) badLen, (byte) (badLen >>> 8),
                                    (byte) (badLen >>> 16), (byte) (badLen >>> 24)
                                });
                            }
                            case 2 -> {
                                // Deklaruje 100 bajtów, wysyła 3 i zamyka.
                                out.write(new byte[] {100, 0, 0, 0, 1, 2, 3});
                            }
                            default -> {
                                byte[] body = new byte[1 + rng.nextInt(40)];
                                rng.nextBytes(body);
                                sendRawFrame(out, body);
                            }
                        }
                        out.flush();
                    } else {
                        // Poprawny handshake, potem 1–3 losowe / uszkodzone ramki.
                        sendRawFrame(out, new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("").toArray());
                        byte[] hs = readRawFrame(in);
                        assertEquals(0, hs[0] & 0xff);
                        int frames = 1 + rng.nextInt(3);
                        for (int f = 0; f < frames; f++) {
                            int mode = rng.nextInt(5);
                            if (mode == 0) {
                                int bogusLen = switch (rng.nextInt(3)) {
                                    case 0 -> -1;
                                    case 1 -> Integer.MAX_VALUE;
                                    default -> 1000;
                                };
                                out.write(new byte[] {
                                    (byte) bogusLen, (byte) (bogusLen >>> 8),
                                    (byte) (bogusLen >>> 16), (byte) (bogusLen >>> 24),
                                    (byte) rng.nextInt(256)
                                });
                                out.flush();
                                break;
                            } else if (mode == 1) {
                                // OPEN z ogromną długością stringa.
                                sendRawFrame(out, new Wire.Writer().u8(Engine.OPEN).u32(Integer.MAX_VALUE).u32(0).toArray());
                            } else {
                                int len = rng.nextInt(64);
                                byte[] body = new byte[len];
                                rng.nextBytes(body);
                                if (len > 0 && rng.nextBoolean()) {
                                    body[0] = (byte) rng.nextInt(32);
                                }
                                sendRawFrame(out, body);
                            }
                        }
                    }
                    // Półzamknięcie po stronie zapisu przyspiesza obsługę obciętych ramek (serwer nadal może wysłać odpowiedź).
                    raw.shutdownOutput();
                    byte[] drain = new byte[256];
                    in.read(drain);
                } catch (IOException ignored) {
                    // Odrzucone lub zerwane połączenie jest oczekiwanym wynikiem dla błędnych ramek.
                }
            }
        }
        try (Connection c = open("after-fuzz.jdt"); Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE ok (id INT PRIMARY KEY, v TEXT)");
            s.executeUpdate("INSERT INTO ok VALUES (1, 'alive')");
            try (ResultSet rs = s.executeQuery("SELECT v FROM ok WHERE id = 1")) {
                assertTrue(rs.next());
                assertEquals("alive", rs.getString(1));
            }
        }
    }
}