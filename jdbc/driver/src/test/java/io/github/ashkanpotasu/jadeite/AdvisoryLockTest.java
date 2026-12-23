package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Savepoint;
import org.junit.jupiter.api.Test;

/** Blokady doradcze przez JDBC (0.11.0, 23b): należą do połączenia, a odmiany {@code _xact_} do jego transakcji. */
class AdvisoryLockTest {

    private static final String URL = "jdbc:jadeite:mem:advisory";

    private static String one(Connection c, String sql) throws SQLException {
        try (var s = c.createStatement(); ResultSet r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    /** Czy połączenie {@code c} może teraz wziąć blokadę? Od razu ją oddaje. */
    private static boolean free(Connection c, int key) throws SQLException {
        return one(c, "SELECT pg_try_advisory_xact_lock(" + key + ")").equals("t");
    }

    @Test
    void sessionLockLastsUntilTheConnectionCloses() throws SQLException {
        try (Connection b = DriverManager.getConnection(URL)) {
            try (Connection a = DriverManager.getConnection(URL)) {
                assertEquals("", one(a, "SELECT pg_advisory_lock(1)"));
                assertFalse(free(b, 1));
                assertTrue(free(b, 2));
            }
            assertTrue(free(b, 1));
        }
    }

    @Test
    void transactionLockFollowsTheTransaction() throws SQLException {
        try (Connection a = DriverManager.getConnection(URL); Connection b = DriverManager.getConnection(URL)) {
            one(a, "SELECT pg_advisory_xact_lock(1)");
            assertTrue(free(b, 1), "autocommit");
            a.setAutoCommit(false);
            one(a, "SELECT pg_advisory_xact_lock(1)");
            Savepoint point = a.setSavepoint();
            one(a, "SELECT pg_advisory_xact_lock(2)");
            assertFalse(free(b, 1));
            assertFalse(free(b, 2));
            a.rollback(point);
            assertFalse(free(b, 1));
            assertTrue(free(b, 2));
            a.commit();
            assertTrue(free(b, 1));
            one(a, "SELECT pg_advisory_xact_lock(1)");
            a.rollback();
            assertTrue(free(b, 1));
        }
    }

    @Test
    void foreignUnlockIsAWarning() throws SQLException {
        try (Connection a = DriverManager.getConnection(URL); var s = a.createStatement()) {
            try (ResultSet r = s.executeQuery("SELECT pg_advisory_unlock(5)")) {
                assertTrue(r.next());
                assertFalse(r.getBoolean(1));
            }
            assertEquals("you don't own a lock of type ExclusiveLock", s.getWarnings().getMessage());
        }
    }
}
