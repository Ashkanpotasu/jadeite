package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.Date;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Savepoint;
import java.sql.Statement;
import java.sql.Timestamp;
import java.time.Instant;
import java.time.LocalDateTime;
import java.time.OffsetDateTime;
import java.time.ZonedDateTime;
import java.util.Calendar;
import java.util.TimeZone;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** Strefa sesji ({@code SET TIME ZONE}) widziana przez JDBC – tak samo lokalnie i przez TCP. */
class SessionZoneTest {
    private static final Instant SUMMER = Instant.parse("2024-07-01T12:00:00Z");
    private static final String SHOW = "SHOW TIME ZONE";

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
        return DriverManager.getConnection(tcp ? "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/zone.jdt"
                : "jdbc:jadeite:" + dir.resolve("zone.jdt"));
    }

    private static void exec(Connection c, String... sql) throws SQLException {
        try (Statement s = c.createStatement()) {
            for (String q : sql) {
                s.execute(q);
            }
        }
    }

    private static String one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery(sql)) {
            assertTrue(rs.next(), sql);
            return rs.getString(1);
        }
    }

    /**
     * {@code java.sql.Timestamp} i {@code Date}: w kolumnie {@code timestamptz} ta sama chwila, w {@code timestamp} czas lokalny JVM.
     * Przed 0.7.0 do {@code timestamptz} trafiał czas lokalny, więc poza UTC zapisana chwila była przesunięta.
     */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void timestampsKeepTheInstantInAnyZoneOfTheJvm(boolean tcp) throws SQLException {
        TimeZone before = TimeZone.getDefault();
        TimeZone.setDefault(TimeZone.getTimeZone("Europe/Warsaw"));
        try (Connection c = open(tcp)) {
            exec(c, "CREATE TABLE t (id INT PRIMARY KEY, tz TIMESTAMPTZ, ts TIMESTAMP, d TIMESTAMPTZ)");
            Timestamp summer = Timestamp.from(SUMMER);
            try (PreparedStatement p = c.prepareStatement("INSERT INTO t VALUES (?, ?, ?, ?)")) {
                for (int i = 1; i <= 2; i++) {
                    p.setInt(1, i);
                    if (i == 1) {
                        p.setTimestamp(2, summer);
                        p.setObject(3, summer);
                    } else {
                        p.setTimestamp(2, summer, Calendar.getInstance(TimeZone.getTimeZone("Asia/Tokyo")));
                        p.setTimestamp(3, summer, Calendar.getInstance(TimeZone.getTimeZone("Asia/Tokyo")));
                    }
                    p.setDate(4, Date.valueOf("2024-07-01"));
                    p.addBatch();
                }
                p.executeBatch();
            }
            assertEquals("2024-07-01 12:00:00+00 2024-07-01 14:00:00 2024-06-30 22:00:00+00",
                    one(c, "SELECT concat_ws(' ', tz, ts, d) FROM t WHERE id = 1"));
            assertEquals("2024-07-01 12:00:00+00 2024-07-01 21:00:00",
                    one(c, "SELECT concat_ws(' ', tz, ts) FROM t WHERE id = 2"));
            try (PreparedStatement p = c.prepareStatement(
                    "SELECT tz, ts, date_trunc('day', CAST(? AS TIMESTAMP)), date_trunc('day', ?) FROM t WHERE tz = ? AND ts = ?")) {
                for (int i = 1; i <= 4; i++) {
                    p.setTimestamp(i, i < 3 ? Timestamp.valueOf("2024-07-01 00:30:00") : summer);
                }
                try (ResultSet rs = p.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals(summer, rs.getTimestamp(1));
                    assertEquals(summer, rs.getTimestamp(2));
                    assertEquals("2024-07-01 00:00:00", rs.getString(3));
                    assertEquals("2024-07-01 00:00:00", rs.getString(4)); // dzień JVM, nie dzień w UTC
                }
            }
        } finally {
            TimeZone.setDefault(before);
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void textFollowsTheZoneAndTheInstantDoesNot(boolean tcp) throws SQLException {
        try (Connection c = open(tcp)) {
            assertEquals("UTC", one(c, SHOW)); // nie strefa JVM, inaczej niż w pgjdbc
            for (String zone : new String[] {"UTC", "Europe/Warsaw", "Asia/Kolkata", "America/New_York", "Australia/Lord_Howe"}) {
                exec(c, "SET TIME ZONE '" + zone + "'");
                assertEquals(zone, one(c, SHOW));
                // także czas słoneczny z sekundami (przed strefami) i początek 1 roku, w Ameryce jeszcze przed naszą erą
                for (String at : new String[] {"2024-07-01 12:00Z", "2024-01-01 00:00:00.5Z", "1800-01-01 00:00Z", "0001-01-01 00:00Z"}) {
                    String value = "timestamptz '" + at + "'";
                    try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery(
                            "SELECT " + value + ", (" + value + ")::text, ARRAY[" + value + "], (ARRAY[" + value + "])::text")) {
                        assertTrue(rs.next());
                        assertEquals(rs.getString(2), rs.getString(1), zone + " " + at);
                        assertEquals(rs.getString(4), rs.getString(3), zone + " " + at);
                        assertEquals(rs.getString(4), rs.getArray(3).toString(), zone + " " + at);
                    }
                }
            }
            exec(c, "SET TIME ZONE 'Europe/Warsaw'");
            OffsetDateTime utc = OffsetDateTime.parse("2024-07-01T12:00Z");
            try (PreparedStatement p = c.prepareStatement("SELECT ?::timestamptz, ARRAY[?::timestamptz]")) {
                p.setObject(1, utc);
                p.setObject(2, OffsetDateTime.parse("2024-07-01T17:30+05:30"));
                try (ResultSet rs = p.executeQuery()) {
                    assertTrue(rs.next());
                    assertEquals("2024-07-01 14:00:00+02", rs.getString(1));
                    assertEquals(utc, rs.getObject(1, OffsetDateTime.class)); // przesunięcie zawsze 0, jak w pgjdbc
                    assertEquals(SUMMER, rs.getObject(1, Instant.class));
                    assertEquals(Timestamp.from(SUMMER), rs.getTimestamp(1));
                    assertEquals(Timestamp.from(SUMMER), rs.getObject(1));
                    assertEquals(LocalDateTime.parse("2024-07-01T14:00"), rs.getObject(1, LocalDateTime.class));
                    assertArrayEquals(new OffsetDateTime[] {utc}, rs.getObject(2, OffsetDateTime[].class));
                    assertEquals(SUMMER, rs.getObject(2, ZonedDateTime[].class)[0].toInstant());
                }
            }
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void everyKindOfResultUsesItsOwnZone(boolean tcp) throws SQLException {
        try (Connection c = open(tcp)) {
            exec(c, "SET TIME ZONE 'Asia/Tokyo'", "CREATE TABLE t (id INT PRIMARY KEY, at TIMESTAMPTZ)",
                    "INSERT INTO t SELECT n, '2024-01-01 09:00' FROM generate_series(1, 600) AS g(n)");
            String want = "2024-01-01 09:00:00+09";
            for (int mode = 0; mode < 4; mode++) {
                // autocommit, READ COMMITTED z pisarzem, SERIALIZABLE, SERIALIZABLE tylko do odczytu
                c.setAutoCommit(mode == 0);
                c.setTransactionIsolation(mode < 2 ? Connection.TRANSACTION_READ_COMMITTED : Connection.TRANSACTION_SERIALIZABLE);
                c.setReadOnly(mode == 3);
                if (mode == 1) {
                    exec(c, "UPDATE t SET id = id WHERE id = 1");
                }
                int n = 0;
                try (Statement s = c.createStatement()) {
                    s.setFetchSize(50);
                    try (ResultSet rs = s.executeQuery("SELECT at FROM t")) {
                        while (rs.next()) {
                            if (++n == 10) {
                                exec(c, "SET TIME ZONE 'UTC'"); // otwarty wynik zostaje w swojej strefie
                            }
                            assertEquals(want, rs.getString(1), "mode " + mode + ", row " + n);
                        }
                    }
                }
                assertEquals(600, n);
                assertEquals("2024-01-01 00:00:00+00", one(c, "SELECT at FROM t WHERE id = 1"));
                exec(c, "SET TIME ZONE 'Asia/Tokyo'");
                if (mode > 0) {
                    c.commit();
                }
                c.setReadOnly(false);
            }
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void settingBelongsToTheConnectionAndItsTransaction(boolean tcp) throws SQLException {
        try (Connection a = open(tcp); Connection b = open(tcp)) {
            exec(a, "SET TIME ZONE 'Europe/Warsaw'");
            assertEquals("UTC", one(b, SHOW));
            a.setAutoCommit(false);
            exec(a, "SET LOCAL TIME ZONE 'Asia/Tokyo'");
            assertEquals("Asia/Tokyo", one(a, SHOW));
            a.commit();
            assertEquals("Europe/Warsaw", one(a, SHOW));
            exec(a, "SET TIME ZONE 'Asia/Tokyo'");
            Savepoint sp = a.setSavepoint();
            exec(a, "SET TIME ZONE 'Asia/Kolkata'");
            a.rollback(sp);
            assertEquals("Asia/Tokyo", one(a, SHOW));
            a.rollback();
            assertEquals("Europe/Warsaw", one(a, SHOW));
            a.rollback();
            a.setAutoCommit(true);
            assertEquals("22023", assertThrows(SQLException.class, () -> exec(a, "SET TIME ZONE 'Mars/Base'")).getSQLState());
            exec(a, "RESET TIME ZONE");
            assertEquals("UTC", one(a, SHOW));
        }
    }
}
