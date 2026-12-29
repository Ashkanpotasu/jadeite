package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class DataSourceTest {
    @TempDir
    Path dir;

    @Test
    void embeddedUrlAndPathAndPropertiesWork() throws SQLException {
        JadeiteDataSource empty = new JadeiteDataSource();
        assertEquals("08001", assertThrows(SQLException.class, empty::getConnection).getSQLState());

        JadeiteDataSource ds = new JadeiteDataSource();
        ds.setPath(dir.resolve("ds.jdt").toString());
        ds.setSync("normal");
        ds.setBusyTimeout(2000);
        ds.setCachePages(128);
        ds.setCompression(false);
        ds.setConcurrentWrites(true);

        try (Connection c = ds.getConnection(); Statement s = c.createStatement()) {
            s.execute("CREATE TABLE items (id INT PRIMARY KEY, name TEXT)");
            s.execute("INSERT INTO items VALUES (1, 'alpha')");
            try (ResultSet rs = s.executeQuery("SELECT name FROM items WHERE id = 1")) {
                assertTrue(rs.next());
                assertEquals("alpha", rs.getString(1));
            }
        }
        assertTrue(ds.isWrapperFor(JadeiteDataSource.class));
        assertSame(ds, ds.unwrap(JadeiteDataSource.class));
        assertFalse(ds.isWrapperFor(null));
        assertThrows(SQLException.class, () -> ds.unwrap(null));
        assertThrows(SQLFeatureNotSupportedException.class, ds::getParentLogger);
        ds.setLoginTimeout(5);
        assertEquals(5, ds.getLoginTimeout());
    }

    @Test
    void tcpServerAndRoleLoginWork() throws SQLException {
        try (JadeiteServer server = JadeiteServer.builder(0, dir).password("adminpass").start()) {
            JadeiteDataSource admin = new JadeiteDataSource("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/roles.jdt");
            admin.setServerPassword("adminpass");
            try (Connection c = admin.getConnection(); Statement s = c.createStatement()) {
                s.execute("CREATE ROLE anna LOGIN PASSWORD 'annapass'");
            }

            JadeiteDataSource role = new JadeiteDataSource("jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/roles.jdt");
            try (Connection c = role.getConnection("anna", "annapass");
                    Statement s = c.createStatement();
                    ResultSet rs = s.executeQuery("SELECT current_user")) {
                assertTrue(rs.next());
                assertEquals("anna", rs.getString(1));
            }
        }
    }
}
