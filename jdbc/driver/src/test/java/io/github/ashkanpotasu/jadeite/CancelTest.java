package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.net.Socket;
import java.nio.file.Path;
import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLTimeoutException;
import java.sql.Statement;
import java.time.Duration;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** {@code Statement.cancel()} i {@code setQueryTimeout} – tak samo lokalnie i przez TCP. */
@Timeout(60)
class CancelTest {
    /** Trwałoby wiele minut. */
    private static final String FOREVER = "SELECT count(*) FROM generate_series(1, 4000000000) g";

    @TempDir
    Path dir;

    private JadeiteServer server;

    @BeforeEach
    void startServer() throws SQLException {
        server = new JadeiteServer(0, dir);
        server.start();
    }

    @AfterEach
    void stopServer() throws SQLException {
        server.stop();
    }

    private Connection open(boolean tcp) throws SQLException {
        return DriverManager.getConnection(tcp ? "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/cancel.jdt"
                : "jdbc:jadeite:" + dir.resolve("cancel.jdt"));
    }

    private static void exec(Connection c, String... sql) throws SQLException {
        try (Statement s = c.createStatement()) {
            for (String q : sql) {
                s.execute(q);
            }
        }
    }

    private static long count(Connection c, String table) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT count(*) FROM " + table)) {
            assertTrue(rs.next());
            return rs.getLong(1);
        }
    }

    private interface Action {
        void run() throws SQLException;
    }

    /** Uruchamia {@code action} w innym wątku i anuluje {@code s}, aż się przerwie; zwraca błąd, który dostała. */
    private static SQLException cancelled(Statement s, Action action) throws Exception {
        CompletableFuture<Void> done = CompletableFuture.runAsync(() -> {
            try {
                action.run();
            } catch (SQLException e) {
                throw new CompletionException(e);
            }
        });
        Thread.sleep(100);
        assertFalse(done.isDone());
        while (!done.isDone()) {
            s.cancel(); // pierwsze mogło trafić, zanim instrukcja dotarła do silnika
            Thread.sleep(10);
        }
        return (SQLException) assertThrows(java.util.concurrent.ExecutionException.class, () -> done.get(1, TimeUnit.SECONDS)).getCause();
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void cancelStopsTheRunningStatement(boolean tcp) throws Exception {
        try (Connection c = open(tcp); Statement s = c.createStatement(); Statement other = c.createStatement()) {
            s.cancel(); // nic nie trwa
            SQLException e = cancelled(s, () -> s.executeQuery(FOREVER));
            assertEquals("57014", e.getSQLState());
            assertEquals("canceling statement due to user request", e.getMessage());
            assertFalse(e instanceof SQLTimeoutException);
            // połączenie i instrukcja działają dalej, a anulowanie innej instrukcji nic nie robi
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t SELECT g FROM generate_series(1, 5000) g");
            try (ResultSet rs = s.executeQuery("SELECT id FROM t")) {
                other.cancel();
                int n = 0;
                while (rs.next()) {
                    n++;
                }
                assertEquals(5000, n);
            }
            // niedoczytany wynik
            ResultSet rs = s.executeQuery("SELECT id FROM t");
            assertTrue(rs.next());
            s.cancel();
            assertEquals("57014", assertThrows(SQLException.class, () -> {
                while (rs.next()) {
                    rs.getInt(1);
                }
            }).getSQLState());
            Statement closed = c.createStatement();
            closed.closeOnCompletion();
            closed.executeQuery("SELECT 1").close(); // zamyka też instrukcję
            assertEquals("HY010", assertThrows(SQLException.class, closed::cancel).getSQLState());
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void timeoutStopsTheStatement(boolean tcp) throws SQLException {
        try (Connection c = open(tcp); Connection second = open(tcp); Statement s = c.createStatement()) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY)");
            s.setQueryTimeout(1);
            assertEquals(1, s.getQueryTimeout());
            SQLTimeoutException e = assertThrows(SQLTimeoutException.class, () -> s.executeQuery(FOREVER));
            assertEquals("57014", e.getSQLState());
            assertEquals("canceling statement due to statement timeout", e.getMessage());
            s.executeUpdate("INSERT INTO t VALUES (1)"); // limit jest na instrukcję, nie na obiekt

            // także czekanie na innego piszącego, choć busyTimeout to 10 s
            second.setAutoCommit(false);
            exec(second, "INSERT INTO t VALUES (2)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?)")) {
                p.setQueryTimeout(1);
                p.setInt(1, 3);
                assertThrows(SQLTimeoutException.class, p::executeUpdate);
                second.commit();
                assertEquals(1, p.executeUpdate());
            }
            assertEquals(3, count(c, "t"));

            s.setQueryTimeout(0);
            assertEquals("HY024", assertThrows(SQLException.class, () -> s.setQueryTimeout(-1)).getSQLState());
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void transactionNeedsARollbackAfterCancel(boolean tcp) throws SQLException {
        try (Connection c = open(tcp); Statement s = c.createStatement()) {
            exec(c, "CREATE TABLE t (id INT)");
            c.setAutoCommit(false);
            s.executeUpdate("INSERT INTO t VALUES (1)");
            s.setQueryTimeout(1);
            assertThrows(SQLTimeoutException.class, () -> s.executeUpdate("INSERT INTO t SELECT g FROM generate_series(1, 4000000000) g WHERE g < 0"));
            s.setQueryTimeout(0);
            assertEquals("25P02", assertThrows(SQLException.class, () -> s.executeUpdate("INSERT INTO t VALUES (2)")).getSQLState());
            c.rollback();
            s.executeUpdate("INSERT INTO t VALUES (3)");
            c.commit();
            assertEquals(1, count(c, "t"));
        }
    }

    /** Wsad drobnych instrukcji: {@code cancel()} zwykle trafia między nimi, a i tak musi zatrzymać całość. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void cancelStopsABatch(boolean tcp) throws Exception {
        try (Connection c = open(tcp); Connection reader = open(tcp)) {
            exec(c, "CREATE TABLE t (id INT)");
            c.setAutoCommit(false);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?)")) {
                int size = 1_000_000;
                for (int i = 0; i < size; i++) {
                    p.setInt(1, i);
                    p.addBatch();
                }
                CompletableFuture<Object> result = CompletableFuture.supplyAsync(() -> {
                    try {
                        return p.executeBatch();
                    } catch (SQLException e) {
                        return e;
                    }
                });
                // cancel() przed startem wsadu nic nie robi, a wolna maszyna potrafi go opóźnić
                while (!((JadeiteStatement) p).inBatch && !result.isDone()) {
                    Thread.sleep(1);
                }
                Thread.sleep(100);
                p.cancel(); // raz
                BatchUpdateException e = (BatchUpdateException) result.get(30, TimeUnit.SECONDS);
                assertEquals("57014", e.getSQLState());
                assertTrue(e.getUpdateCounts().length < size);
                c.rollback();
                // znak anulowania nie przechodzi na następne instrukcje
                p.setInt(1, 1);
                p.addBatch();
                assertEquals(1, p.executeBatch().length);
                p.setInt(1, 2);
                assertEquals(1, p.executeUpdate());
                c.commit();
            }
            assertEquals(2, count(reader, "t"));
        }
    }

    /** {@code cancel()} trafia w chwilę między początkiem wsadu a wejściem do biblioteki natywnej; zgubiony = test czeka do limitu czasu. */
    @Test
    void cancelRightAtTheStartOfABatchIsNotLost() throws Exception {
        try (Connection c = open(false)) {
            exec(c, "CREATE TABLE t (id BIGINT)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t SELECT g FROM generate_series(1, 4000000000) g WHERE g < ?")) {
                for (int i = 0; i < 300; i++) {
                    p.setInt(1, 0);
                    p.addBatch();
                    CompletableFuture<SQLException> result = CompletableFuture.supplyAsync(() -> assertThrows(SQLException.class, p::executeBatch));
                    while (!((JadeiteStatement) p).inBatch) {
                        Thread.onSpinWait();
                    }
                    p.cancel(); // raz
                    assertEquals("57014", result.get(30, TimeUnit.SECONDS).getSQLState());
                }
            }
            assertEquals(0, count(c, "t"));
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void abortDoesNotWaitForTheStatement(boolean tcp) throws Exception {
        Connection c = open(tcp);
        Statement s = c.createStatement();
        CompletableFuture<SQLException> result = CompletableFuture.supplyAsync(
                () -> assertThrows(SQLException.class, () -> s.executeQuery(FOREVER)));
        Thread.sleep(200);
        assertTimeoutPreemptively(Duration.ofSeconds(10), () -> c.abort(Runnable::run));
        assertTrue(c.isClosed());
        result.get(10, TimeUnit.SECONDS);
        c.abort(Runnable::run); // drugi raz bez skutku
    }

    /** W autocommit zmiana jest zatwierdzona, zanim aplikacja przeczyta jej wynik – „anulowano” byłoby nieprawdą. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void committedChangeCannotBeCancelled(boolean tcp) throws Exception {
        try (Connection c = open(tcp); Statement s = c.createStatement()) {
            exec(c, "CREATE TABLE committed (id int PRIMARY KEY)");
            s.setFetchSize(10);
            int rows = 0;
            try (ResultSet rs = s.executeQuery("INSERT INTO committed SELECT g FROM generate_series(1, 1000) g RETURNING id")) {
                while (rs.next()) {
                    if (rows++ == 0) {
                        s.cancel();
                    }
                }
            }
            assertEquals(1000, rows);
            assertEquals(1000, count(c, "committed"));
        }
    }

    @Test
    void cancelWorksAtTheConnectionLimit() throws Exception {
        server.setMaxConnections(1);
        try (Connection c = open(true); Statement s = c.createStatement()) {
            assertEquals("53300", assertThrows(SQLException.class, () -> open(true)).getSQLState());
            assertEquals("57014", cancelled(s, () -> s.executeQuery(FOREVER)).getSQLState());
        }
    }

    /** Anulować może tylko ten, kto zna klucz; zły klucz i ucięta ramka niczego nie psują. */
    @Test
    void foreignCancelRequestsAreIgnored() throws Exception {
        try (Connection c = open(true); Statement s = c.createStatement()) {
            s.setQueryTimeout(2);
            CompletableFuture<SQLException> result = CompletableFuture.supplyAsync(
                    () -> assertThrows(SQLException.class, () -> s.executeQuery(FOREVER)));
            Thread.sleep(200);
            for (byte[] key : new byte[][] {new byte[Engine.CANCEL_KEY], {}}) {
                byte[] body = new Wire.Writer().u8(Engine.CANCEL).bytes(key).u64(0).toArray();
                assertEquals(0, send(body)); // odpowiedź nie mówi, że klucz był zły
            }
            assertEquals(-1, send(new byte[] {Engine.CANCEL, 1, 2}));
            assertTrue(result.get(10, TimeUnit.SECONDS) instanceof SQLTimeoutException); // skończył ją dopiero limit czasu
        }
    }

    /** Wysyła ramkę osobnym połączeniem; zwraca status z odpowiedzi albo -1, gdy serwer zamknął połączenie bez niej. */
    private int send(byte[] body) throws Exception {
        try (Socket socket = new Socket("127.0.0.1", server.port())) {
            socket.setSoTimeout(5_000);
            int n = body.length;
            socket.getOutputStream().write(new byte[] {(byte) n, (byte) (n >>> 8), (byte) (n >>> 16), (byte) (n >>> 24)});
            socket.getOutputStream().write(body);
            byte[] reply = socket.getInputStream().readNBytes(5);
            return reply.length == 0 ? -1 : reply[4];
        }
    }

    @Test
    void stoppingTheServerStopsItsStatements() throws Exception {
        Connection c = open(true);
        Statement s = c.createStatement();
        CompletableFuture<SQLException> result = CompletableFuture.supplyAsync(
                () -> assertThrows(SQLException.class, () -> s.executeQuery(FOREVER)));
        Thread.sleep(200);
        server.stop();
        result.get(10, TimeUnit.SECONDS);
        try (Connection local = open(false)) { // serwer zwolnił plik bazy
            exec(local, "CREATE TABLE t (id INT)");
        }
    }
}
