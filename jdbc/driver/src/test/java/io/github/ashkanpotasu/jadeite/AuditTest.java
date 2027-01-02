package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Proxy;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.file.Path;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.Duration;
import java.time.LocalDateTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Błędy sterownika i serwera znalezione w audycie całego programu przed 0.10.0 (grudzień 2026). */
class AuditTest {
    @TempDir
    Path dir;

    private static Connection memory() throws SQLException {
        return DriverManager.getConnection("jdbc:jadeite:mem:");
    }

    @Test
    void indexesOfTablesWithUserTypes() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TYPE mood AS ENUM ('sad', 'ok')");
            s.execute("CREATE TABLE t (id int PRIMARY KEY, m mood DEFAULT 'ok')");
            s.execute("CREATE INDEX happy ON t (id) WHERE m = 'ok'::mood");
            List<String> names = new ArrayList<>();
            try (ResultSet rs = c.getMetaData().getIndexInfo(null, null, "t", false, false)) {
                while (rs.next()) {
                    names.add(rs.getString("INDEX_NAME"));
                }
            }
            assertEquals(List.of("t_pkey", "happy"), names.stream().sorted((a, b) -> b.compareTo(a)).toList());
        }
    }

    @Test
    void columnsThatDifferOnlyInCase() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT 1 AS a, 2 AS \"A\"")) {
            assertTrue(rs.next());
            assertEquals(1, rs.getInt("a"));
            assertEquals(2, rs.getInt("A"));
        }
    }

    @Test
    void generatedKeysFromColumnsThatNeedQuotes() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id serial, \"userId\" int DEFAULT 5, \"user\" text DEFAULT 'x')");
            for (String[] columns : new String[][] {{"id", "userId", "user"}, {"ID", "\"userId\"", "USER"}}) {
                try (PreparedStatement p = c.prepareStatement("INSERT INTO t (id) VALUES (?)", columns)) {
                    p.setInt(1, 7);
                    assertEquals(1, p.executeUpdate());
                    try (ResultSet rs = p.getGeneratedKeys()) {
                        assertTrue(rs.next());
                        assertEquals("7|5|x", rs.getInt(1) + "|" + rs.getInt("userId") + "|" + rs.getString("user"));
                    }
                }
            }
        }
    }

    @Test
    void numbersOutOfRange() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            try (ResultSet rs = s.executeQuery("SELECT 18446744073709551617::numeric, '1e999999999', 9223372036854775807, 1.0::numeric, 0.5, -32769")) {
                assertTrue(rs.next());
                assertThrows(SQLException.class, () -> rs.getBoolean(1)); // 2^64 + 1 obcięte do long to 1
                assertEquals("22003", assertThrows(SQLException.class, () -> rs.getInt(2)).getSQLState());
                assertEquals(Long.MAX_VALUE, rs.getLong(3));
                assertEquals("22003", assertThrows(SQLException.class, () -> rs.getInt(3)).getSQLState());
                assertTrue(rs.getBoolean(4));
                assertThrows(SQLException.class, () -> rs.getBoolean(5));
                assertEquals("22003", assertThrows(SQLException.class, () -> rs.getShort(6)).getSQLState());
            }
            try (PreparedStatement p = c.prepareStatement("SELECT ?::float8, ?::float8, ?::real")) {
                p.setObject(1, Double.NaN, Types.DOUBLE);
                p.setObject(2, "-Infinity", Types.DOUBLE);
                p.setObject(3, Float.POSITIVE_INFINITY, Types.REAL);
                try (ResultSet rs = p.executeQuery()) {
                    assertTrue(rs.next());
                    assertTrue(Double.isNaN(rs.getDouble(1)));
                    assertEquals(Double.NEGATIVE_INFINITY, rs.getDouble(2));
                    assertEquals(Float.POSITIVE_INFINITY, rs.getFloat(3));
                }
            }
        }
    }

    /** Pula połączeń pyta {@code isValid(5)}: zawieszony serwer nie może zawiesić także jej. */
    @Test
    void validationOfASilentServerGivesUp() throws Exception {
        try (ServerSocket fake = new ServerSocket(0, 1, java.net.InetAddress.getLoopbackAddress())) {
            Thread server = new Thread(() -> {
                try (Socket s = fake.accept()) {
                    // odpowiada na powitanie i otwarcie, a potem milczy
                    for (byte[] reply : new byte[][] {new byte[17], new byte[] {0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0}}) {
                        int length = Integer.reverseBytes(new java.io.DataInputStream(s.getInputStream()).readInt());
                        s.getInputStream().readNBytes(length);
                        s.getOutputStream().write(new byte[] {(byte) reply.length, 0, 0, 0});
                        s.getOutputStream().write(reply);
                    }
                    s.getInputStream().readAllBytes();
                } catch (java.io.IOException e) {
                    // koniec testu
                }
            });
            server.start();
            Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + fake.getLocalPort() + "/x");
            long start = System.nanoTime();
            assertFalse(c.isValid(1));
            assertTrue(System.nanoTime() - start < 5_000_000_000L);
            c.close();
            server.join();
        }
    }

    @Test
    void networkTimeoutReachesTheSocket() throws Exception {
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/a.jdt"); Statement s = c.createStatement()) {
                assertEquals(0, c.getNetworkTimeout());
                assertTrue(c.isValid(3));
                assertEquals(0, c.getNetworkTimeout()); // sprawdzenie nie zostawia swojego limitu
                c.setNetworkTimeout(Runnable::run, 300);
                assertEquals(300, c.getNetworkTimeout());
                assertThrows(SQLException.class, () -> c.setNetworkTimeout(Runnable::run, -1));
                SQLException e = assertThrows(SQLException.class, () -> s.executeQuery("SELECT count(*) FROM generate_series(1, 2000000000)"));
                assertEquals("08006", e.getSQLState());
                assertFalse(c.isValid(1));
            }
        }
    }

    @Test
    void intervalsInArraysLookLikeInPostgres() throws SQLException {
        try (Connection c = memory(); PreparedStatement p = c.prepareStatement("SELECT unnest(?::interval[])::text")) {
            Object[] values = {java.time.Period.of(-1, 2, 3), java.time.Period.of(0, -1, 5), java.time.Period.ofDays(-1), java.time.Duration.ofMillis(-1500)};
            java.sql.Array array = c.createArrayOf("interval", values);
            p.setArray(1, array);
            List<String> fromServer = new ArrayList<>();
            try (ResultSet rs = p.executeQuery()) {
                while (rs.next()) {
                    fromServer.add(rs.getString(1));
                }
            }
            assertEquals(List.of("-10 mons +3 days", "-1 mons +5 days", "-1 days", "-00:00:01.5"), fromServer);
            assertEquals(fromServer, List.of((Object[]) array.getArray()).stream().map(String::valueOf).toList());
        }
    }

    @Test
    void preparedBatchOfSeveralStatements() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE a (x int); CREATE TABLE b (y text)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO a VALUES (?); INSERT INTO b VALUES (?)")) {
                for (int i = 0; i < 3; i++) {
                    p.setInt(1, i);
                    p.setString(2, "v" + i);
                    p.addBatch();
                }
                p.executeBatch();
            }
            try (ResultSet rs = s.executeQuery("SELECT (SELECT sum(x) FROM a), (SELECT string_agg(y, ',' ORDER BY y) FROM b)")) {
                assertTrue(rs.next());
                assertEquals("3|v0,v1,v2", rs.getInt(1) + "|" + rs.getString(2));
            }
        }
    }

    private static List<String> rows(ResultSet rs, String... columns) throws SQLException {
        List<String> rows = new ArrayList<>();
        try (rs) {
            while (rs.next()) {
                List<String> row = new ArrayList<>();
                for (String c : columns) {
                    row.add(rs.getString(c));
                }
                rows.add(String.join("|", row));
            }
        }
        return rows;
    }

    /** Nazwa klucza obcego może się powtórzyć w innej tabeli (jak w PostgreSQL). */
    @Test
    void foreignKeysWithTheSameName() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE p1 (id int PRIMARY KEY)");
            s.execute("CREATE TABLE p2 (id int PRIMARY KEY)");
            s.execute("CREATE TABLE a (x int CONSTRAINT fk_parent REFERENCES p1 ON DELETE CASCADE)");
            s.execute("CREATE TABLE b (y int CONSTRAINT fk_parent REFERENCES p2 ON DELETE SET NULL)");
            DatabaseMetaData meta = c.getMetaData();
            String[] shown = {"PKTABLE_NAME", "FKTABLE_NAME", "FKCOLUMN_NAME", "DELETE_RULE"};
            assertEquals(List.of("p1|a|x|" + DatabaseMetaData.importedKeyCascade), rows(meta.getImportedKeys(null, null, "a"), shown));
            assertEquals(List.of("p2|b|y|" + DatabaseMetaData.importedKeySetNull), rows(meta.getImportedKeys(null, "", "b"), shown));
            assertEquals(List.of("p2|b|y|" + DatabaseMetaData.importedKeySetNull), rows(meta.getExportedKeys(null, "public", "p2"), shown));
            // dodatkowa kolumna jest tylko dla sterownika
            assertThrows(SQLException.class, () -> s.executeQuery("SELECT table_name FROM information_schema.referential_constraints"));
        }
    }

    @Test
    void metadataMatchesWhatTheDatabaseCanDo() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (b numeric(5, 2), a varchar(7), c int, PRIMARY KEY (a, b))");
            s.execute("CREATE TABLE other (id int PRIMARY KEY, c int UNIQUE)");
            DatabaseMetaData meta = c.getMetaData();
            assertEquals(List.of("a|12|varchar|7", "b|2|numeric|5"),
                    rows(meta.getBestRowIdentifier(null, null, "t", 2, true), "COLUMN_NAME", "DATA_TYPE", "TYPE_NAME", "COLUMN_SIZE"));
            assertEquals(List.of("t|t_pkey|a", "t|t_pkey|b"),
                    rows(meta.getIndexInfo(null, "", "t", false, true), "TABLE_NAME", "INDEX_NAME", "COLUMN_NAME"));
            assertEquals(List.of(), rows(meta.getIndexInfo(null, "x", "t", false, true), "TABLE_NAME"));
            assertEquals(4, rows(meta.getIndexInfo(null, null, null, false, true), "TABLE_NAME").size());
            assertTrue(meta.supportsSelectForUpdate());
            assertTrue(meta.supportsStoredProcedures());
            assertTrue(meta.supportsStoredFunctionsUsingCallSyntax());
            assertTrue(meta.supportsSubqueriesInQuantifieds());
            assertTrue(meta.supportsMultipleResultSets());
        }
    }

    /** Tablica z własnym dolnym indeksem odczytana i zapisana z powrotem zostaje taka sama, także przy typie użytkownika. */
    @Test
    void enumArrayKeepsItsLowerBounds() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TYPE mood AS ENUM ('sad', 'ok')");
            s.execute("CREATE TABLE t (id int PRIMARY KEY, m mood[], n int[])");
            s.execute("INSERT INTO t VALUES (1, '[0:1]={sad,ok}', '[5:6]={1,2}')");
            try (ResultSet rs = s.executeQuery("SELECT m, n FROM t");
                    PreparedStatement ps = c.prepareStatement("INSERT INTO t VALUES (2, ?, ?)")) {
                assertTrue(rs.next());
                ps.setArray(1, rs.getArray(1));
                ps.setArray(2, rs.getArray(2));
                assertEquals(1, ps.executeUpdate());
            }
            assertEquals(List.of("[0:1]={sad,ok}|[5:6]={1,2}"), rows(s.executeQuery("SELECT m, n FROM t WHERE id = 2"), "m", "n"));
        }
    }

    // ---- drobiazgi z audytu poprawione w 0.11.0 (23h) ----

    @Test
    void prepareCallWithSeveralStatements() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int PRIMARY KEY, v text)");
            s.execute("CREATE PROCEDURE twice(INOUT n int) LANGUAGE plpgsql AS 'BEGIN n := n * 2; END'");
            try (CallableStatement cs = c.prepareCall("INSERT INTO t VALUES (?, ?); /* ; */ SELECT v || ';' || ? FROM t; CALL twice(?);")) {
                cs.setInt(1, 1);
                cs.setString(2, "a;b");
                cs.setString(3, "x");
                cs.setInt(4, 21);
                assertFalse(cs.execute());
                assertEquals(1, cs.getUpdateCount());
                assertTrue(cs.getMoreResults());
                try (ResultSet rs = cs.getResultSet()) {
                    assertTrue(rs.next());
                    assertEquals("a;b;x", rs.getString(1));
                }
                assertTrue(cs.getMoreResults());
                try (ResultSet rs = cs.getResultSet()) {
                    assertTrue(rs.next());
                    assertEquals(42, rs.getInt(1));
                }
                assertFalse(cs.getMoreResults());
                assertEquals(-1, cs.getUpdateCount());
                assertEquals("0A000", assertThrows(SQLException.class, () -> cs.registerOutParameter(4, Types.INTEGER)).getSQLState());
                cs.setInt(1, 2);
                cs.execute(); // instrukcji można użyć ponownie
            }
            // błąd w drugiej instrukcji cofa pierwszą
            try (CallableStatement cs = c.prepareCall("INSERT INTO t VALUES (3, 'c'); INSERT INTO t VALUES (?, 'd')")) {
                cs.setInt(1, 1);
                assertEquals("23505", assertThrows(SQLException.class, cs::execute).getSQLState());
                cs.setInt(1, 4);
                cs.addBatch();
                assertEquals(1, cs.executeBatch().length);
            }
            try (ResultSet rs = s.executeQuery("SELECT string_agg(id::text, ',' ORDER BY id) FROM t")) {
                assertTrue(rs.next());
                assertEquals("1,2,3,4", rs.getString(1));
            }
        }
    }

    /** Silnik, w którym wycofanie się nie udaje, tak jak przy zerwanym połączeniu. */
    private static Engine withoutRollback(Engine engine) {
        return (Engine) Proxy.newProxyInstance(Engine.class.getClassLoader(), new Class<?>[] {Engine.class}, (proxy, method, args) -> {
            if (method.getName().equals("rollback")) {
                throw new SQLException("the rollback failed", "08006");
            }
            try {
                return method.invoke(engine, args);
            } catch (InvocationTargetException e) {
                throw e.getCause();
            }
        });
    }

    @Test
    void failedCleanUpDoesNotHideTheError() throws SQLException {
        JadeiteConnection real = memory().unwrap(JadeiteConnection.class);
        JadeiteConnection c = new JadeiteConnection(withoutRollback(real.engine()), new Engine.Opened(real.handle(), "jadeite"), "jdbc:jadeite:mem:");
        try (real; Statement s = c.createStatement()) {
            SQLException e = assertThrows(SQLException.class, () -> s.execute("SELECT 1; SELECT 1 / 0"));
            assertEquals("22012", e.getSQLState());
            assertEquals("the rollback failed", e.getSuppressed()[0].getMessage());
        }
    }

    @Test
    void localTimesInTimestamptzArraysUseTheSessionZone() throws SQLException {
        LocalDateTime noon = LocalDateTime.of(2024, 7, 1, 12, 0);
        OffsetDateTime exact = OffsetDateTime.parse("2024-01-01T00:00:00.5Z");
        Object[] elements = {noon, exact, null, noon.toLocalDate(), "2024-01-01 12:00", "2024-01-01 12:00+00", noon.withYear(20240)};
        try (JadeiteServer server = new JadeiteServer(0, dir)) {
            server.start();
            for (String url : List.of("jdbc:jadeite:mem:", "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/a.jdt")) {
                try (Connection c = DriverManager.getConnection(url); Statement s = c.createStatement()) {
                    s.execute("CREATE TABLE t (id int, a timestamptz[])");
                    s.execute("SET TIME ZONE 'Europe/Warsaw'");
                    try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?)")) {
                        for (int batch = 0; batch < 2; batch++) {
                            p.setInt(1, batch);
                            p.setArray(2, c.createArrayOf("timestamptz", elements));
                            p.addBatch();
                        }
                        p.executeBatch();
                    }
                    s.execute("SET TIME ZONE 'UTC'");
                    String expected = "{\"2024-07-01 10:00:00+00\",\"2024-01-01 00:00:00.5+00\",NULL,\"2024-06-30 22:00:00+00\",\"2024-01-01 11:00:00+00\","
                            + "\"2024-01-01 12:00:00+00\",\"20240-07-01 10:00:00+00\"}";
                    try (ResultSet rs = s.executeQuery("SELECT a::text FROM t")) {
                        for (int row = 0; row < 2; row++) {
                            assertTrue(rs.next());
                            assertEquals(expected, rs.getString(1));
                        }
                    }
                    // bez kolumny, z której wynikałby typ, i w kilku wymiarach
                    s.execute("SET TIME ZONE 'Europe/Warsaw'");
                    try (PreparedStatement p = c.prepareStatement("SELECT pg_typeof(?)::text, ?::text, timestamptz '2024-07-01 10:00+00' = ANY (?)")) {
                        p.setArray(1, c.createArrayOf("timestamptz", new Object[] {noon}));
                        p.setArray(2, c.createArrayOf("timestamptz", new Object[][] {{noon}, {exact}}));
                        p.setArray(3, c.createArrayOf("timestamptz", new Object[] {noon}));
                        try (ResultSet rs = p.executeQuery()) {
                            assertTrue(rs.next());
                            assertEquals("timestamp with time zone[]", rs.getString(1));
                            assertEquals("{{\"2024-07-01 12:00:00+02\"},{\"2024-01-01 01:00:00.5+01\"}}", rs.getString(2));
                            assertTrue(rs.getBoolean(3));
                        }
                    }
                    assertEquals("22P02", assertThrows(SQLException.class, () -> c.createArrayOf("timestamptz", new Object[] {"noon"})).getSQLState());
                }
            }
        }
    }

    @Test
    void serverPasswordFromTheEnvironment() throws SQLException {
        String[] args = {"--port", "0", "--dir", dir.toString()};
        try (JadeiteServer server = JadeiteServer.configured(args, Map.of("JADEITE_SERVER_PASSWORD", "secret"))) {
            server.start();
            String url = "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/p.jdt";
            assertEquals("28000", assertThrows(SQLException.class, () -> DriverManager.getConnection(url)).getSQLState());
            DriverManager.getConnection(url + ";serverPassword=secret").close();
        }
        // argument jest ważniejszy, a pusta zmienna znaczy tyle co jej brak
        String[] given = {"--port", "0", "--dir", dir.toString(), "--password", "other"};
        try (JadeiteServer server = JadeiteServer.configured(given, Map.of("JADEITE_SERVER_PASSWORD", "secret"))) {
            server.start();
            DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/p.jdt;serverPassword=other").close();
        }
        try (JadeiteServer server = JadeiteServer.configured(args, Map.of("JADEITE_SERVER_PASSWORD", ""))) {
            server.start();
            DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/p.jdt").close();
        }
        assertThrows(RuntimeException.class, () -> JadeiteServer.configured(new String[] {"--password"}, Map.of()));
    }

    /** Nanosekundy są zaokrąglane do mikrosekund połówkami w górę, jak w pgjdbc (do 0.17.2 były obcinane). */
    @Test
    void nanosecondsAreRounded() throws SQLException {
        try (Connection c = memory(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (a timestamp, b timestamptz, c time, d timetz, e interval)");
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?, ?, ?, ?)")) {
                for (int nano : new int[] {999_999_499, 999_999_500}) {
                    LocalDateTime at = LocalDateTime.of(2026, 12, 31, 23, 59, 59, nano);
                    p.setObject(1, at);
                    p.setObject(2, at.atOffset(ZoneOffset.UTC));
                    p.setObject(3, at.toLocalTime());
                    p.setObject(4, at.toLocalTime().atOffset(ZoneOffset.UTC));
                    p.setObject(5, Duration.ofSeconds(1, nano));
                    p.addBatch();
                    Timestamp old = Timestamp.valueOf(at);
                    p.setTimestamp(1, old);
                    p.setObject(2, at.toInstant(ZoneOffset.UTC).atZone(ZoneOffset.UTC));
                    p.addBatch();
                }
                p.executeBatch();
            }
            String down = "2026-12-31 23:59:59.999999|2026-12-31 23:59:59.999999+00|23:59:59.999999|23:59:59.999999+00|00:00:01.999999";
            String up = "2027-01-01 00:00:00|2027-01-01 00:00:00+00|24:00:00|24:00:00+00|00:00:02";
            List<String> rows = new ArrayList<>();
            try (ResultSet rs = s.executeQuery("SELECT concat_ws('|', a, b, c, d, e) FROM t")) {
                while (rs.next()) {
                    rows.add(rs.getString(1));
                }
            }
            assertEquals(List.of(down, down, up, up), rows);
        }
    }
}
