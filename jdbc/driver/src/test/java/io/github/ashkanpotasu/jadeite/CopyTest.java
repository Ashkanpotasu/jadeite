package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.StringReader;
import java.io.StringWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** {@code COPY} w JDBC (0.11.0): {@code copyIn}, {@code copyOut} i pliki, w procesie i przez serwer. */
class CopyTest {
    @TempDir
    Path dir;

    private interface Body {
        void run(JadeiteConnection c) throws Exception;
    }

    private void both(Body body) throws Exception {
        try (JadeiteConnection c = (JadeiteConnection) DriverManager.getConnection("jdbc:jadeite:mem:")) {
            body.run(c);
        }
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try (JadeiteConnection c = (JadeiteConnection) DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/copy.jdt")) {
            body.run(c);
        } finally {
            server.stop();
        }
    }

    private static InputStream bytes(String text) {
        return new ByteArrayInputStream(text.getBytes(StandardCharsets.UTF_8));
    }

    private static long one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getLong(1);
        }
    }

    @Test
    void loadsAndUnloadsStreams() throws Exception {
        both(c -> {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE t (id int PRIMARY KEY, name text)");
            }
            assertEquals(2, c.copyIn("COPY t FROM STDIN (FORMAT csv, HEADER)", bytes("id,name\n1,Żółw\n2,\n")));
            assertEquals(1, c.copyIn("copy t from stdin", new StringReader("3\tą\\nb\n")));
            StringWriter text = new StringWriter();
            assertEquals(3, c.copyOut("COPY t TO STDOUT", text));
            assertEquals("1\tŻółw\n2\t\\N\n3\tą\\nb\n", text.toString());
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            assertEquals(2, c.copyOut("COPY (SELECT id, 'a?b' AS q FROM t WHERE id < 3) TO STDOUT CSV", out));
            assertEquals("1,a?b\n2,a?b\n", out.toString(StandardCharsets.UTF_8));

            // wynik większy niż jedna porcja
            StringBuilder big = new StringBuilder();
            for (int i = 10; i < 60_010; i++) {
                big.append(i).append("\twiersz ").append(i).append(" zażółć gęślą jaźń\n");
            }
            assertEquals(60_000, c.copyIn("COPY t FROM STDIN", new StringReader(big.toString())));
            StringWriter back = new StringWriter();
            assertEquals(60_000, c.copyOut("COPY (SELECT * FROM t WHERE id >= 10) TO STDOUT", back));
            assertEquals(big.toString(), back.toString());
        });
    }

    @Test
    void failuresAndTransactions() throws Exception {
        both(c -> {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE t (id int PRIMARY KEY)");
                SQLException e = assertThrows(SQLException.class, () -> c.copyIn("COPY t FROM STDIN", bytes("1\nx\n")));
                assertEquals("22P02", e.getSQLState());
                assertTrue(e.getMessage().contains("COPY t, line 2, column id: \"x\""), e.getMessage());
                assertEquals(0, one(c, "SELECT count(*) FROM t"));
                c.setAutoCommit(false);
                assertEquals(2, c.copyIn("COPY t FROM STDIN", bytes("1\n2\n")));
                assertEquals(2, c.copyOut("COPY t TO STDOUT", new StringWriter()));
                c.rollback();
                c.setAutoCommit(true);
                assertEquals(0, one(c, "SELECT count(*) FROM t"));
                // ostrzeżenia trafiają do połączenia
                assertNull(c.getWarnings());
                assertEquals(1, c.copyIn("COPY t FROM STDIN (ON_ERROR ignore)", bytes("x\n5\n")));
                assertEquals("1 row was skipped due to data type incompatibility", c.getWarnings().getMessage());
                c.clearWarnings();
                for (String sql : List.of("INSERT INTO t VALUES ($1)", "COPY t TO STDOUT", "COPY t FROM 'x'", "")) {
                    assertEquals("42809", assertThrows(SQLException.class, () -> c.copyIn(sql, bytes("1\n"))).getSQLState());
                }
                assertEquals("42809", assertThrows(SQLException.class, () -> c.copyOut("COPY t FROM STDIN", new StringWriter())).getSQLState());
                assertEquals("0A000", assertThrows(SQLException.class, () -> s.execute("COPY t FROM STDIN")).getSQLState());
                // zwykła instrukcja oddaje dane jako wynik
                try (ResultSet r = s.executeQuery("COPY t TO STDOUT")) {
                    assertTrue(r.next());
                    assertEquals("5\n", new String(r.getBytes("data"), StandardCharsets.UTF_8));
                    assertEquals(1, r.getLong("rows"));
                    assertFalse(r.next());
                }
                c.setReadOnly(true);
                assertEquals("25006", assertThrows(SQLException.class, () -> c.copyIn("COPY t FROM STDIN", bytes("6\n"))).getSQLState());
                assertEquals(1, c.copyOut("COPY t TO STDOUT", new StringWriter()));
            }
        });
    }

    @Test
    void filesInProcess() throws Exception {
        Path file = dir.resolve("t.csv");
        String to = "COPY t TO '" + file + "' (FORMAT csv, HEADER)";
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (id int)");
            s.execute("INSERT INTO t VALUES (1), (2)");
            assertEquals(2, s.executeUpdate(to));
            // w transakcji tylko do odczytu, na jej snapshocie
            c.setReadOnly(true);
            c.setTransactionIsolation(Connection.TRANSACTION_SERIALIZABLE);
            c.setAutoCommit(false);
            assertEquals(2, s.executeUpdate(to));
            assertEquals(2, s.executeUpdate(to));
            c.rollback();
            assertEquals("id\n1\n2\n", Files.readString(file));
            c.setAutoCommit(true);
            c.setReadOnly(false);
            assertEquals(2, s.executeUpdate("COPY t FROM '" + file + "' (FORMAT csv, HEADER)"));
            assertEquals(4, one(c, "SELECT count(*) FROM t"));
        }
    }

    @Test
    void serverKeepsFilesInItsDirectory() throws Exception {
        Path inside = Files.createDirectory(dir.resolve("data"));
        Path secret = Files.writeString(dir.resolve("secret.txt"), "1\n");
        JadeiteServer server = new JadeiteServer(0, inside);
        server.start();
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/a.jdt"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE t (l text)");
            s.execute("INSERT INTO t VALUES ('x')");
            assertEquals(1, s.executeUpdate("COPY t TO 'out.txt'"));
            assertEquals("x\n", Files.readString(inside.resolve("out.txt")));
            assertEquals(1, s.executeUpdate("COPY t FROM 'out.txt'"));
            assertEquals("58P02", assertThrows(SQLException.class, () -> s.execute("COPY t TO 'out.txt'")).getSQLState());
            for (String path : List.of(secret.toString(), "../secret.txt", "x/../../secret.txt")) {
                for (String way : List.of("FROM", "TO")) {
                    assertEquals("42501", assertThrows(SQLException.class, () -> s.execute("COPY t " + way + " '" + path + "'")).getSQLState());
                }
            }
            assertEquals("42809", assertThrows(SQLException.class, () -> s.execute("COPY t FROM 'a.jdt'")).getSQLState());
            assertEquals("1\n", Files.readString(secret));
        } finally {
            server.stop();
        }
    }
}
