package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;

/** Ograniczenie {@code EXCLUDE} (0.12.0, 24d) widziane przez JDBC: rodzaj wyjątku, wsad i metadane indeksu. */
class ExclusionTest {

    private static final String TABLE = "CREATE TABLE booking (id int PRIMARY KEY, room int, during daterange,"
            + " CONSTRAINT no_overlap EXCLUDE USING gist (room WITH =, during WITH &&))";

    @Test
    void conflictIsAnIntegrityViolation() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute(TABLE);
            try (var p = c.prepareStatement("INSERT INTO booking VALUES (?, ?, ?::daterange)")) {
                for (int i = 1; i <= 3; i++) {
                    p.setInt(1, i);
                    p.setInt(2, i % 2);
                    p.setString(3, "[2026-01-0" + i + ",2026-01-0" + (i + 2) + ")");
                    p.addBatch();
                }
                assertEquals(3, p.executeBatch().length);
                p.setInt(1, 4);
                p.setInt(2, 1);
                p.setString(3, "[2026-01-04,2026-01-09)");
                var e = assertThrows(SQLIntegrityConstraintViolationException.class, p::executeUpdate);
                assertEquals("23P01", e.getSQLState());
                assertTrue(e.getMessage().contains("exclusion constraint \"no_overlap\""), e.getMessage());
            }
            try (var r = c.getMetaData().getIndexInfo(null, "public", "booking", false, false)) {
                boolean found = false;
                while (r.next()) {
                    if (r.getString("INDEX_NAME").equals("no_overlap")) {
                        found = true;
                        assertTrue(r.getBoolean("NON_UNIQUE"));
                    }
                }
                assertTrue(found);
            }
            try (var r = c.getMetaData().getIndexInfo(null, "public", "booking", true, false)) {
                assertTrue(r.next());
                assertEquals("booking_pkey", r.getString("INDEX_NAME"));
                assertFalse(r.next());
            }
        }
    }

    @Test
    void deferredConflictIsReportedByCommit() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute(TABLE.replace("&&))", "&&) DEFERRABLE INITIALLY DEFERRED)"));
            s.execute("INSERT INTO booking VALUES (1, 1, '[2026-01-01,2026-01-05)')");
            c.setAutoCommit(false);
            s.execute("INSERT INTO booking VALUES (2, 1, '[2026-01-02,2026-01-03)')");
            assertEquals("23P01", assertThrows(SQLException.class, c::commit).getSQLState());
            c.rollback();
            s.execute("INSERT INTO booking VALUES (2, 1, '[2026-01-02,2026-01-03)')");
            s.execute("DELETE FROM booking WHERE id = 1");
            c.commit();
        }
    }
}
