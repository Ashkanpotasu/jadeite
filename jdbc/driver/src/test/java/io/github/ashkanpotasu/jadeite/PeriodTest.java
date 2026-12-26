package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.Test;

/** Klucze z okresem ważności (0.14.0, 26e) widziane przez JDBC: metadane jak przy zwykłych kluczach i rodzaj wyjątku. */
class PeriodTest {

    @Test
    void keysWithPeriod() throws SQLException {
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:"); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE price (item int, valid daterange, PRIMARY KEY (item, valid WITHOUT OVERLAPS))");
            s.execute("CREATE TABLE sale (id int PRIMARY KEY, item int, during daterange,"
                    + " CONSTRAINT priced FOREIGN KEY (item, PERIOD during) REFERENCES price (item, PERIOD valid))");
            s.execute("INSERT INTO price VALUES (1, '[2026-01-01,2026-02-01)')");
            s.execute("INSERT INTO sale VALUES (1, 1, '[2026-01-05,2026-01-10)')");
            for (String[] wrong : new String[][] {{"INSERT INTO price VALUES (1, '[2026-01-31,2026-03-01)')", "23P01"}, {"DELETE FROM price", "23503"}}) {
                assertEquals(wrong[1], assertThrows(SQLIntegrityConstraintViolationException.class, () -> s.execute(wrong[0])).getSQLState());
            }
            var meta = c.getMetaData();
            assertEquals(List.of("item 1 price_pkey", "valid 2 price_pkey"),
                    rows(meta.getPrimaryKeys(null, "public", "price"), "COLUMN_NAME", "KEY_SEQ", "PK_NAME"));
            assertEquals(List.of("item item 1 priced price_pkey", "valid during 2 priced price_pkey"),
                    rows(meta.getImportedKeys(null, "public", "sale"), "PKCOLUMN_NAME", "FKCOLUMN_NAME", "KEY_SEQ", "FK_NAME", "PK_NAME"));
            assertEquals(List.of("price_pkey f item", "price_pkey f valid"),
                    rows(meta.getIndexInfo(null, "public", "price", true, false), "INDEX_NAME", "NON_UNIQUE", "COLUMN_NAME"));
        }
    }

    private static List<String> rows(ResultSet r, String... columns) throws SQLException {
        try (r) {
            List<String> out = new ArrayList<>();
            while (r.next()) {
                List<String> row = new ArrayList<>();
                for (String column : columns) {
                    row.add(r.getString(column));
                }
                out.add(String.join(" ", row));
            }
            return out;
        }
    }
}
