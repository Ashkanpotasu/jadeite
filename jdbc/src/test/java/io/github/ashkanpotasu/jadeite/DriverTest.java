package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.math.BigDecimal;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLSyntaxErrorException;
import java.sql.SQLTransientException;
import java.sql.Statement;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.List;
import java.util.Properties;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class DriverTest {
    @TempDir
    Path dir;

    private String url(String settings) {
        return "jdbc:jadeite:" + dir.resolve("test.jdt") + settings;
    }

    private Connection open() throws SQLException {
        return DriverManager.getConnection(url(""));
    }

    private static List<String> column(ResultSet rs) throws SQLException {
        List<String> out = new ArrayList<>();
        while (rs.next()) {
            out.add(rs.getString(1));
        }
        return out;
    }

    private static List<String> query(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery(sql)) {
            return column(rs);
        }
    }

    private static String one(Connection c, String sql) throws SQLException {
        List<String> rows = query(c, sql);
        assertEquals(1, rows.size(), sql);
        return rows.getFirst();
    }

    private static void exec(Connection c, String... sql) throws SQLException {
        try (Statement s = c.createStatement()) {
            for (String q : sql) {
                s.execute(q);
            }
        }
    }

    @Test
    void driverIsFoundByUrl() throws SQLException {
        assertInstanceOf(JadeiteDriver.class, DriverManager.getDriver("jdbc:jadeite:x.jdt"));
        assertFalse(new JadeiteDriver().acceptsURL("jdbc:postgresql://localhost/db"));
        assertNull(new JadeiteDriver().connect("jdbc:h2:mem:x", new Properties()));
    }

    @Test
    void createInsertSelect() throws SQLException {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO users VALUES (?, ?)")) {
                for (int i = 1; i <= 3; i++) {
                    p.setInt(1, i);
                    p.setString(2, "user " + i);
                    assertEquals(1, p.executeUpdate());
                }
            }
            try (PreparedStatement p = c.prepareStatement("SELECT name, id FROM users WHERE id >= ? ORDER BY id")) {
                p.setInt(1, 2);
                try (ResultSet rs = p.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals("user 2", rs.getString("NAME"));
                    assertEquals(2, rs.getInt(2));
                    assertEquals(2L, rs.getObject("id", Long.class));
                    assertTrue(rs.next());
                    assertFalse(rs.next());
                    assertFalse(rs.next());
                }
            }
            try (Statement s = c.createStatement()) {
                assertEquals(3, s.executeUpdate("UPDATE users SET name = name || '!'"));
                assertFalse(s.execute("DELETE FROM users WHERE id = 3"));
                assertEquals(1, s.getUpdateCount());
                assertTrue(s.execute("SELECT count(*) FROM users"));
                try (ResultSet rs = s.getResultSet()) {
                    assertTrue(rs.next());
                    assertEquals(2, rs.getLong(1));
                }
                SQLException e = assertThrows(SQLException.class, () -> s.executeQuery("DELETE FROM users"));
                assertEquals("02000", e.getSQLState());
                e = assertThrows(SQLException.class, () -> s.executeUpdate("SELECT 1"));
                assertEquals("0100E", e.getSQLState());
            }
        }
    }

    @Test
    void valuesRoundTripAndTextMatchesTheDatabase() throws SQLException {
        try (Connection c = open()) {
            exec(c, """
                    CREATE TABLE v (id INT PRIMARY KEY, b BOOLEAN, s SMALLINT, i INT, l BIGINT, d DOUBLE PRECISION,
                      n NUMERIC(20, 4), t TEXT, vc VARCHAR(10), by BYTEA, da DATE, ti TIME, ts TIMESTAMP, tz TIMESTAMPTZ,
                      u UUID, j JSON, jb JSONB)""");
            UUID uuid = UUID.fromString("0189b0f2-7c8e-7abc-8def-0123456789ab");
            Object[][] rows = {
                    {1, true, (short) -7, Integer.MIN_VALUE, Long.MAX_VALUE, 0.1, new BigDecimal("-12.3400"), "zażółć 'gęślą' ?", "abc",
                            new byte[] {0, 1, (byte) 255}, LocalDate.of(2024, 2, 29), LocalTime.of(23, 59, 1, 500_000_000),
                            LocalDateTime.of(1969, 12, 31, 23, 59, 59, 123_456_000),
                            OffsetDateTime.of(2024, 1, 31, 10, 0, 0, 0, ZoneOffset.ofHours(2)), uuid, "{\"b\": 1,  \"a\": [2]}",
                            "{\"b\": 1, \"a\": [2, 3.50]}"},
                    {2, false, (short) 0, 0, 0L, 1e15, BigDecimal.ZERO, "", "", new byte[0], LocalDate.of(1, 1, 1), LocalTime.MIDNIGHT,
                            LocalDateTime.of(10000, 1, 1, 0, 0), Instant.EPOCH, uuid, "[]", "null"},
                    {3, null, null, null, null, -1.5e-7, null, null, null, null, null, null, null, null, null, null, null},
            };
            try (PreparedStatement p = c.prepareStatement("INSERT INTO v VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?::json, ?::jsonb)")) {
                for (Object[] row : rows) {
                    for (int i = 0; i < row.length; i++) {
                        p.setObject(i + 1, row[i]);
                    }
                    p.executeUpdate();
                }
            }
            try (Statement s = c.createStatement();
                 ResultSet rs = s.executeQuery("SELECT * FROM v ORDER BY id")) {
                ResultSetMetaData md = rs.getMetaData();
                assertEquals(17, md.getColumnCount());
                assertEquals("int4", md.getColumnTypeName(1));
                assertEquals(Types.NUMERIC, md.getColumnType(7));
                assertEquals(20, md.getPrecision(7));
                assertEquals(4, md.getScale(7));
                assertEquals(10, md.getPrecision(9));
                assertEquals("timestamptz", md.getColumnTypeName(14));
                assertTrue(rs.next());
                assertTrue(rs.getBoolean("b"));
                assertEquals(-7, rs.getShort("s"));
                assertEquals(Integer.MIN_VALUE, rs.getInt("i"));
                assertEquals(Long.MAX_VALUE, rs.getLong("l"));
                assertEquals(0.1, rs.getDouble("d"));
                assertEquals(new BigDecimal("-12.3400"), rs.getBigDecimal("n"));
                assertEquals("zażółć 'gęślą' ?", rs.getString("t"));
                assertArrayEquals(new byte[] {0, 1, (byte) 255}, rs.getBytes("by"));
                assertEquals(LocalDate.of(2024, 2, 29), rs.getObject("da", LocalDate.class));
                assertEquals(LocalTime.of(23, 59, 1, 500_000_000), rs.getObject("ti", LocalTime.class));
                assertEquals(LocalDateTime.of(1969, 12, 31, 23, 59, 59, 123_456_000), rs.getObject("ts", LocalDateTime.class));
                assertEquals(Instant.parse("2024-01-31T08:00:00Z"), rs.getObject("tz", Instant.class));
                assertEquals(uuid, rs.getObject("u"));
                assertEquals("{\"b\": 1,  \"a\": [2]}", rs.getString("j"));
                assertEquals("{\"a\": [2, 3.50], \"b\": 1}", rs.getString("jb"));
                assertEquals(Integer.class, rs.getObject("s").getClass());
                assertEquals(Timestamp.valueOf(LocalDateTime.of(1969, 12, 31, 23, 59, 59, 123_456_000)), rs.getTimestamp("ts"));
                assertTrue(rs.next());
                assertEquals(LocalDateTime.of(10000, 1, 1, 0, 0), rs.getObject("ts", LocalDateTime.class));
                assertTrue(rs.next());
                rs.getInt("i");
                assertTrue(rs.wasNull());
                assertNull(rs.getObject("tz", OffsetDateTime.class));
                assertFalse(rs.getBoolean("b"));
                assertFalse(rs.next());
            }
            // getString daje dokładnie ten tekst, co rzutowanie ::text w bazie (poza boolean: t/f jak sterownik PostgreSQL)
            String[] cols = {"s", "i", "l", "d", "n", "t", "vc", "by", "da", "ti", "ts", "tz", "u", "j", "jb"};
            for (String col : cols) {
                try (Statement s = c.createStatement();
                     ResultSet rs = s.executeQuery("SELECT " + col + ", " + col + "::text FROM v ORDER BY id")) {
                    while (rs.next()) {
                        assertEquals(rs.getString(2), rs.getString(1), col);
                    }
                }
            }
            for (double d : new double[] {0.1, 1e15, 1e14, 123456.789, -1.5e-7, 1e-4, 1e-5, 5e-324, Double.MAX_VALUE, -0.0, 1.0 / 3}) {
                try (PreparedStatement p = c.prepareStatement("SELECT ?, ?::text")) {
                    p.setDouble(1, d);
                    p.setDouble(2, d);
                    try (ResultSet rs = p.executeQuery()) {
                        assertTrue(rs.next());
                        assertEquals(rs.getString(2), rs.getString(1), Double.toString(d));
                        assertEquals(d, rs.getDouble(1));
                    }
                }
            }
        }
    }

    /** Losowe liczby (wzorce bitów, deterministycznie): tekst z Javy = tekst z rdzenia. */
    @Test
    void randomDoublesFormatLikeTheDatabase() throws SQLException {
        long x = 0x9E3779B97F4A7C15L;
        try (Connection c = open(); PreparedStatement p = c.prepareStatement("SELECT ?, ?::text")) {
            for (int i = 0; i < 3000; i++) {
                x ^= x << 13;
                x ^= x >>> 7;
                x ^= x << 17;
                // na zmianę: dowolne bity i liczby „ludzkie” (mało cyfr, różne rzędy wielkości)
                double d = i % 2 == 0 ? Double.longBitsToDouble(x) : (x % 100_000) * Math.pow(10, (int) ((x >>> 40) % 40) - 20);
                if (Double.isNaN(d)) {
                    continue;
                }
                p.setDouble(1, d);
                p.setDouble(2, d);
                try (ResultSet rs = p.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals(rs.getString(2), rs.getString(1), Long.toHexString(Double.doubleToRawLongBits(d)));
                }
            }
        }
    }

    @Test
    void conversionsFollowThePostgresDriver() throws SQLException {
        try (Connection c = open(); Statement s = c.createStatement();
             ResultSet rs = s.executeQuery("SELECT 1.9::numeric, 'yes', 40000, 'x', true")) {
            assertTrue(rs.next());
            assertEquals(1, rs.getInt(1)); // ułamek obcięty
            assertTrue(rs.getBoolean(2));
            assertEquals("22003", assertThrows(SQLException.class, () -> rs.getShort(3)).getSQLState());
            assertEquals("22003", assertThrows(SQLException.class, () -> rs.getInt(4)).getSQLState());
            assertEquals("t", rs.getString(5));
            assertEquals("22023", assertThrows(SQLException.class, () -> rs.getString(6)).getSQLState());
            assertEquals("42703", assertThrows(SQLException.class, () -> rs.getString("nope")).getSQLState());
        }
    }

    @Test
    void parametersUseQuestionMarksOutsideStrings() throws SQLException {
        try (Connection c = open(); PreparedStatement p = c.prepareStatement(
                "SELECT '?' || ? || \"x?\".y, '{\"a\": 1}'::jsonb ?? ?, /* ? */ ? -- ?\n FROM (SELECT 'z' AS y) AS \"x?\"")) {
            p.setString(1, "1");
            p.setString(2, "a");
            p.setInt(3, 3);
            try (ResultSet rs = p.executeQuery()) {
                assertTrue(rs.next());
                assertEquals("?1z", rs.getString(1));
                assertTrue(rs.getBoolean(2));
                assertEquals(3, rs.getInt(3));
            }
            p.clearParameters();
            assertEquals("22023", assertThrows(SQLException.class, p::executeQuery).getSQLState());
            assertEquals("22023", assertThrows(SQLException.class, () -> p.setInt(4, 1)).getSQLState());
        }
        assertEquals(new SqlText.Translated("SELECT $1, E'\\'?', $$?$$, $tag$ ? $tag$, $2", 2),
                SqlText.translate("SELECT ?, E'\\'?', $$?$$, $tag$ ? $tag$, ?"));
    }

    @Test
    void errorsCarrySqlStateDetailAndPosition() throws SQLException {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (1)");
            SQLException e = assertThrows(SQLIntegrityConstraintViolationException.class, () -> exec(c, "INSERT INTO t VALUES (1)"));
            assertEquals("23505", e.getSQLState());
            assertTrue(e.getMessage().contains("Detail: Key (id)=(1) already exists."), e.getMessage());
            e = assertThrows(SQLSyntaxErrorException.class, () -> exec(c, "SELECT * FROM nope"));
            assertEquals("42P01", e.getSQLState());
            assertTrue(e.getMessage().contains("Position: 15"), e.getMessage());
        }
    }

    @Test
    void resultsAreStreamedInBatches() throws SQLException {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE big (id INT PRIMARY KEY, v TEXT)",
                    "INSERT INTO big SELECT g, 'row ' || g FROM generate_series(1, 20000) g");
            try (Statement s = c.createStatement()) {
                s.setFetchSize(100);
                try (ResultSet rs = s.executeQuery("SELECT id, v FROM big ORDER BY id")) {
                    long sum = 0;
                    int n = 0;
                    while (rs.next()) {
                        sum += rs.getInt(1);
                        n++;
                        assertEquals(n, rs.getRow());
                    }
                    assertEquals(20000, n);
                    assertEquals(20000L * 20001 / 2, sum);
                }
                s.setMaxRows(5);
                assertEquals(List.of("1", "2", "3", "4", "5"), column(s.executeQuery("SELECT id FROM big ORDER BY id")));
            }
            // wynik czyta swój snapshot: późniejsze zmiany go nie dotyczą
            try (Statement s = c.createStatement(); Connection other = open()) {
                s.setFetchSize(10);
                ResultSet rs = s.executeQuery("SELECT id FROM big WHERE id <= 100 ORDER BY id");
                assertTrue(rs.next());
                exec(other, "DELETE FROM big WHERE id <= 100");
                int n = 1;
                while (rs.next()) {
                    n++;
                }
                assertEquals(100, n);
                rs.close();
                assertTrue(rs.isClosed());
                assertEquals("0", one(c, "SELECT count(*) FROM big WHERE id <= 100"));
            }
        }
    }

    @Test
    void manualTransactionsCommitAndRollBack() throws SQLException {
        try (Connection a = open(); Connection b = open()) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY)");
            a.setAutoCommit(false);
            exec(a, "INSERT INTO t VALUES (1)");
            assertEquals("1", one(a, "SELECT count(*) FROM t"));
            assertEquals("0", one(b, "SELECT count(*) FROM t"));
            a.commit();
            assertEquals("1", one(b, "SELECT count(*) FROM t"));
            exec(a, "INSERT INTO t VALUES (2)");
            a.rollback();
            assertEquals("1", one(b, "SELECT count(*) FROM t"));
            // włączenie autocommit zatwierdza trwającą transakcję
            exec(a, "INSERT INTO t VALUES (3)");
            a.setAutoCommit(true);
            assertEquals("2", one(b, "SELECT count(*) FROM t"));
            assertEquals("25000", assertThrows(SQLException.class, a::commit).getSQLState());
        }
    }

    @Test
    void readsInATransactionDoNotBlockWriters() throws SQLException {
        // ustawienia bazy (tu busyTimeout) bierze pierwsze połączenie do pliku
        try (Connection a = DriverManager.getConnection(url(";busyTimeout=100")); Connection b = open()) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY)");
            a.setAutoCommit(false);
            assertEquals("0", one(a, "SELECT count(*) FROM t"));
            exec(b, "INSERT INTO t VALUES (1)"); // a tylko czyta – nie trzyma pisarza
            assertEquals("1", one(a, "SELECT count(*) FROM t")); // READ COMMITTED: nowy snapshot
            exec(a, "INSERT INTO t VALUES (2)"); // od teraz a jest pisarzem
            SQLException e = assertThrows(SQLTransientException.class, () -> exec(b, "INSERT INTO t VALUES (3)"));
            assertEquals("55P03", e.getSQLState());
            a.commit();
            exec(b, "INSERT INTO t VALUES (3)");
            assertEquals("3", one(a, "SELECT count(*) FROM t"));
        }
    }

    @Test
    void errorAbortsTheTransactionUntilRollback() throws SQLException {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY)");
            c.setAutoCommit(false);
            exec(c, "INSERT INTO t VALUES (1)");
            assertThrows(SQLSyntaxErrorException.class, () -> exec(c, "SELEC 1"));
            assertEquals("25P02", assertThrows(SQLException.class, () -> exec(c, "SELECT 1")).getSQLState());
            assertEquals("25P02", assertThrows(SQLException.class, c::commit).getSQLState());
            assertEquals("0", one(c, "SELECT count(*) FROM t")); // commit po błędzie = wycofanie
            exec(c, "INSERT INTO t VALUES (2)");
            assertThrows(SQLSyntaxErrorException.class, () -> exec(c, "SELECT * FROM nope"));
            c.rollback();
            exec(c, "INSERT INTO t VALUES (3)");
            c.commit();
            assertEquals("1|3", one(c, "SELECT count(*) || '|' || max(id) FROM t"));
        }
    }

    @Test
    void readOnlyAndSerializable() throws SQLException {
        try (Connection a = open(); Connection b = open()) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (1)");
            a.setReadOnly(true);
            SQLException e = assertThrows(SQLException.class, () -> exec(a, "INSERT INTO t VALUES (2)"));
            assertEquals("25006", e.getSQLState());
            assertEquals("cannot execute INSERT in a read-only transaction", e.getMessage());
            // tylko do odczytu + SERIALIZABLE: jeden snapshot na całą transakcję, bez blokowania pisarzy
            a.setAutoCommit(false);
            a.setTransactionIsolation(Connection.TRANSACTION_SERIALIZABLE);
            assertEquals("1", one(a, "SELECT count(*) FROM t"));
            exec(b, "INSERT INTO t VALUES (2)");
            assertEquals("1", one(a, "SELECT count(*) FROM t"));
            assertEquals("25001", assertThrows(SQLException.class, () -> a.setReadOnly(false)).getSQLState());
            a.commit();
            assertEquals("2", one(a, "SELECT count(*) FROM t")); // nowa transakcja, nowy snapshot
            a.commit();
            a.setReadOnly(false);
            assertEquals(Connection.TRANSACTION_SERIALIZABLE, a.getTransactionIsolation());
        }
    }

    @Test
    void generatedKeysAndBatches() throws SQLException {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE t (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name TEXT UNIQUE)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t (name) VALUES (?);", Statement.RETURN_GENERATED_KEYS)) {
                p.setString(1, "a");
                assertEquals(1, p.executeUpdate());
                try (ResultSet keys = p.getGeneratedKeys()) {
                    assertTrue(keys.next());
                    assertEquals(1, keys.getLong("id"));
                    assertEquals("a", keys.getString("name"));
                }
            }
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t (name) VALUES (?)", new String[] {"id"})) {
                p.setString(1, "b");
                p.executeUpdate();
                assertEquals(List.of("2"), column(p.getGeneratedKeys()));
            }
            try (Statement s = c.createStatement()) {
                assertEquals(2, s.executeUpdate("UPDATE t SET name = name || '!'", Statement.RETURN_GENERATED_KEYS));
                assertEquals(List.of("1", "2"), column(s.getGeneratedKeys()));
                assertFalse(s.getGeneratedKeys().next());
            }
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t (name) VALUES (?)")) {
                for (String n : List.of("x", "y", "z")) {
                    p.setString(1, n);
                    p.addBatch();
                }
                assertArrayEquals(new int[] {1, 1, 1}, p.executeBatch());
                p.setString(1, "q");
                p.addBatch();
                p.setString(1, "x");
                p.addBatch();
                BatchUpdateException e = assertThrows(BatchUpdateException.class, p::executeBatch);
                assertEquals("23505", e.getSQLState());
                assertArrayEquals(new int[] {1}, e.getUpdateCounts());
            }
            assertEquals("6", one(c, "SELECT count(*) FROM t"));
        }
    }

    @Test
    void connectionsShareOneDatabaseAndPasswordsMustMatch() throws Exception {
        Path file = dir.resolve("secret.jdt");
        String url = "jdbc:jadeite:" + file;
        Properties props = new Properties();
        props.setProperty("user", "sa"); // pomijane, jak w Spring Boot
        props.setProperty("password", "tajne");
        try (Connection a = DriverManager.getConnection(url, props)) {
            exec(a, "CREATE TABLE t (id INT PRIMARY KEY)", "INSERT INTO t VALUES (1)");
            try (Connection b = DriverManager.getConnection(url + ";PASSWORD=tajne")) {
                assertEquals("1", one(b, "SELECT count(*) FROM t"));
            }
            assertEquals("28P01", assertThrows(SQLException.class, () -> DriverManager.getConnection(url + ";password=zle")).getSQLState());
            JadeiteConnection j = a.unwrap(JadeiteConnection.class);
            j.backupUnencrypted(dir.resolve("plain.jdt"));
            j.changePassword("nowe");
            try (Connection b = DriverManager.getConnection(url + ";password=nowe")) {
                assertEquals("1", one(b, "SELECT count(*) FROM t"));
            }
            j.checkpoint();
        }
        // po zamknięciu ostatniego połączenia plik jest wolny; stare hasło już nie działa
        assertEquals("28P01", assertThrows(SQLException.class, () -> DriverManager.getConnection(url, props)).getSQLState());
        try (Connection c = DriverManager.getConnection(url + ";password=nowe")) {
            assertEquals("1", one(c, "SELECT count(*) FROM t"));
        }
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + dir.resolve("plain.jdt"))) {
            assertEquals("1", one(c, "SELECT count(*) FROM t"));
        }
        assertTrue(Files.size(dir.resolve("plain.jdt")) > 0);
    }

    @Test
    void badUrlsAndClosedObjects() throws SQLException {
        assertEquals("08001", assertThrows(SQLNonTransientConnectionException.class,
                () -> DriverManager.getConnection(url(";cash=1"))).getSQLState());
        assertEquals("08001", assertThrows(SQLException.class, () -> DriverManager.getConnection("jdbc:jadeite:")).getSQLState());
        assertEquals("22023", assertThrows(SQLException.class, () -> DriverManager.getConnection(url(";sync=sometimes"))).getSQLState());
        Connection c = DriverManager.getConnection(url(";Sync=normal; busyTimeout = 50 ;"));
        Statement s = c.createStatement();
        ResultSet rs = s.executeQuery("SELECT 1");
        c.close();
        assertTrue(s.isClosed());
        assertTrue(rs.isClosed());
        assertEquals("08003", assertThrows(SQLException.class, c::createStatement).getSQLState());
        c.close(); // drugi raz bez błędu
    }

    @Test
    void connectionMovesBetweenThreads() throws Exception {
        try (Connection c = open(); ExecutorService pool = Executors.newVirtualThreadPerTaskExecutor()) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY)");
            c.setAutoCommit(false);
            pool.submit(() -> {
                exec(c, "INSERT INTO t VALUES (1)");
                return null;
            }).get();
            pool.submit(() -> {
                c.commit();
                return null;
            }).get();
            assertEquals("1", one(c, "SELECT count(*) FROM t"));
        }
    }

    @Test
    void manyThreadsWriteThroughTheirOwnConnections() throws Exception {
        try (Connection c = open()) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY, thread INT)");
        }
        int threads = 16, each = 50;
        try (ExecutorService pool = Executors.newVirtualThreadPerTaskExecutor()) {
            List<Future<?>> done = new ArrayList<>();
            for (int t = 0; t < threads; t++) {
                int thread = t;
                done.add(pool.submit(() -> {
                    try (Connection c = DriverManager.getConnection(url(";sync=normal"));
                         PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                        c.setAutoCommit(false);
                        for (int i = 0; i < each; i++) {
                            p.setInt(1, thread * each + i);
                            p.setInt(2, thread);
                            p.executeUpdate();
                            if (i % 10 == 9) {
                                c.commit();
                            }
                        }
                        c.commit();
                    }
                    return null;
                }));
            }
            for (Future<?> f : done) {
                f.get();
            }
        }
        try (Connection c = open()) {
            assertEquals(Integer.toString(threads * each), one(c, "SELECT count(*) FROM t"));
            assertEquals(Integer.toString(threads), one(c, "SELECT count(DISTINCT thread) FROM t"));
        }
    }
}
