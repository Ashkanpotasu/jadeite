package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayOutputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Testy {@link JadeiteDriver#recover} i narzędzia CLI {@link JadeiteRecover}. */
class RecoverTest {
    @TempDir
    Path dir;

    private static int count(Path dbPath, String password, String table) throws SQLException {
        String url = "jdbc:jadeite:" + dbPath + (password == null ? "" : ";password=" + password);
        try (Connection c = DriverManager.getConnection(url);
             Statement s = c.createStatement();
             ResultSet rs = s.executeQuery("SELECT count(*) FROM " + table)) {
            assertTrue(rs.next());
            return rs.getInt(1);
        }
    }

    @Test
    void recoversPlainAndEncryptedDatabases() throws Exception {
        Path plain = dir.resolve("plain.jdt");
        Path plainOut = dir.resolve("plain-recovered.jdt");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + plain);
             Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY, name TEXT)");
            s.executeUpdate("CREATE INDEX t_name ON t (name)");
            s.executeUpdate("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')");
        }
        RecoverResult r = JadeiteDriver.recover(plain, plainOut);
        assertEquals(1, r.tables());
        assertEquals(3, r.rows());
        assertEquals(0, r.rowsSkipped());
        assertEquals(0, r.damagedPages());
        assertTrue(r.warnings().isEmpty());
        assertEquals(3, count(plainOut, null, "t"));

        Path enc = dir.resolve("enc.jdt");
        Path encOut = dir.resolve("enc-recovered.jdt");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + enc + ";password=secret");
             Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE s (id INT PRIMARY KEY, v TEXT)");
            s.executeUpdate("INSERT INTO s VALUES (1, 'x'), (2, 'y')");
        }
        assertThrows(SQLException.class, () -> JadeiteDriver.recover(enc, encOut, "wrong"));
        assertFalse(Files.exists(encOut));
        RecoverResult er = JadeiteDriver.recover(enc, encOut, "secret");
        assertEquals(2, er.rows());
        assertEquals(2, count(encOut, "secret", "s"));
    }

    @Test
    void recoversAfterDestroyedHeader() throws Exception {
        Path src = dir.resolve("hdr.jdt");
        Path dst = dir.resolve("hdr-recovered.jdt");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + src);
             Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE items (id INT PRIMARY KEY, v TEXT)");
            s.executeUpdate("INSERT INTO items VALUES (1, 'one'), (2, 'two')");
        }
        byte[] bytes = Files.readAllBytes(src);
        for (int i = 0; i < 4096; i++) {
            bytes[i] = 0;
        }
        Files.write(src, bytes);

        RecoverResult r = JadeiteDriver.recover(src, dst);
        assertEquals(1, r.tables());
        assertEquals(2, r.rows());
        assertTrue(r.damagedPages() >= 1);
        assertFalse(r.warnings().isEmpty());
        assertEquals(2, count(dst, null, "items"));
    }

    @Test
    void cliExitCodes() throws Exception {
        ByteArrayOutputStream outBuf = new ByteArrayOutputStream();
        ByteArrayOutputStream errBuf = new ByteArrayOutputStream();
        PrintStream out = new PrintStream(outBuf, true, StandardCharsets.UTF_8);
        PrintStream err = new PrintStream(errBuf, true, StandardCharsets.UTF_8);

        assertEquals(0, JadeiteRecover.run(new String[] {"--help"}, out, err));
        assertEquals(2, JadeiteRecover.run(new String[] {"--unknown", "a", "b"}, out, err));
        assertEquals(2, JadeiteRecover.run(new String[] {"only-one"}, out, err));

        Path src = dir.resolve("cli.jdt");
        Path clean = dir.resolve("cli-clean.jdt");
        Path warn = dir.resolve("cli-warn.jdt");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:" + src);
             Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (1)");
        }
        assertEquals(0, JadeiteRecover.run(new String[] {src.toString(), clean.toString()}, out, err));
        assertEquals(1, JadeiteRecover.run(new String[] {src.toString(), clean.toString()}, out, err)); // już istnieje

        byte[] bytes = Files.readAllBytes(src);
        for (int i = 0; i < 4096; i++) {
            bytes[i] = 0;
        }
        Files.write(src, bytes);
        assertEquals(3, JadeiteRecover.run(new String[] {src.toString(), warn.toString()}, out, err));
        assertEquals(1, count(warn, null, "t"));
    }
}
