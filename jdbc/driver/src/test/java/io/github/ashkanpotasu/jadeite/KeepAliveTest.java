package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** {@link JadeiteConnection#stopKeepAlive}: koniec bazy w pamięci otwartej z {@code keepAlive=true}. */
class KeepAliveTest {
    private static void exec(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.execute(sql);
        }
    }

    private static int count(Connection c) throws SQLException {
        try (Statement s = c.createStatement(); ResultSet rs = s.executeQuery("SELECT count(*) FROM t")) {
            assertTrue(rs.next());
            return rs.getInt(1);
        }
    }

    private static void stop(Connection c) throws SQLException {
        c.unwrap(JadeiteConnection.class).stopKeepAlive();
    }

    /** Otwiera bazę od nowa i sprawdza, że jest pusta. */
    private static void assertGone(String url) throws SQLException {
        try (Connection c = DriverManager.getConnection(url)) {
            assertEquals("42P01", assertThrows(SQLException.class, () -> count(c)).getSQLState());
        }
    }

    private static void scenario(String url) throws SQLException {
        String keep = url + ";keepAlive=true";
        try (Connection a = DriverManager.getConnection(keep)) {
            exec(a, "CREATE TABLE t (id INT)");
            exec(a, "INSERT INTO t VALUES (1)");
        }
        try (Connection a = DriverManager.getConnection(url)) {
            try (Connection b = DriverManager.getConnection(url)) {
                b.setAutoCommit(false);
                exec(b, "INSERT INTO t VALUES (2)");
                stop(b); // nie rusza trwającej transakcji
                stop(b);
                b.commit();
            }
            assertEquals(2, count(a)); // otwarte połączenie trzyma bazę
            try (Connection c = DriverManager.getConnection(url)) {
                assertEquals(2, count(c)); // i wpuszcza nowe
            }
        }
        assertGone(url);

        // nowe połączenie z keepAlive=true włącza je z powrotem
        try (Connection a = DriverManager.getConnection(keep)) {
            exec(a, "CREATE TABLE t (id INT)");
            stop(a);
            DriverManager.getConnection(keep).close();
        }
        try (Connection a = DriverManager.getConnection(url)) {
            assertEquals(0, count(a));
            stop(a);
        }
        assertGone(url);
    }

    @Test
    void embedded(@TempDir Path dir) throws SQLException {
        scenario("jdbc:jadeite:mem:keep-alive-test");
        for (String url : new String[] {"jdbc:jadeite:mem:", "jdbc:jadeite:" + dir.resolve("f.jdt")}) {
            try (Connection c = DriverManager.getConnection(url)) {
                assertEquals("22023", assertThrows(SQLException.class, () -> stop(c)).getSQLState(), url);
            }
        }
        Connection closed = DriverManager.getConnection("jdbc:jadeite:mem:");
        JadeiteConnection j = closed.unwrap(JadeiteConnection.class);
        closed.close();
        assertEquals("08003", assertThrows(SQLException.class, j::stopKeepAlive).getSQLState());
    }

    @Test
    void overTcp(@TempDir Path dir) throws SQLException, java.io.IOException {
        JadeiteServer server = new JadeiteServer(0, dir);
        server.start();
        try {
            scenario("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/mem:keep-alive-tcp");
        } finally {
            server.stop();
        }
    }
}
