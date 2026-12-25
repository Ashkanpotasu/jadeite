package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.DataInputStream;
import java.io.OutputStream;
import java.net.Socket;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Properties;
import org.flywaydb.core.Flyway;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.junit.jupiter.api.io.TempDir;

/** Logowanie rolą bazy przez TCP (0.13.0, 25a5): {@code user} i {@code password} zamiast hasła serwera. */
class RoleLoginTest {
    @TempDir
    Path dir;
    private JadeiteServer server;

    private String start(String password) throws SQLException {
        server = new JadeiteServer(0, dir, password, null, null, null);
        server.start();
        return "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/";
    }

    @AfterEach
    void stop() throws SQLException {
        if (server != null) {
            server.stop();
        }
    }

    private static String one(Connection c, String sql) throws SQLException {
        try (Statement s = c.createStatement(); var r = s.executeQuery(sql)) {
            assertTrue(r.next());
            return r.getString(1);
        }
    }

    private static void run(Connection c, String... statements) throws SQLException {
        try (Statement s = c.createStatement()) {
            for (String sql : statements) {
                s.execute(sql);
            }
        }
    }

    private static void fails(String state, Executable what) {
        SQLException e = assertThrows(SQLException.class, what);
        assertEquals(state, e.getSQLState(), e.getMessage());
    }

    @Test
    void roleHasOnlyItsRights() throws Exception {
        String url = start("server secret");
        try (Connection admin = DriverManager.getConnection(url + "app.jdt;serverPassword=server secret", "sa", "")) {
            assertEquals("jadeite", one(admin, "SELECT current_user")); // z hasłem serwera `user` nic nie znaczy
            run(admin, "CREATE ROLE anna LOGIN PASSWORD 'pw' CONNECTION LIMIT 1", "CREATE TABLE note (id int PRIMARY KEY, txt text)",
                    "INSERT INTO note VALUES (1, 'a')", "GRANT SELECT ON note TO anna");
            try (Connection c = DriverManager.getConnection(url + "app.jdt", "anna", "pw")) {
                assertEquals("anna", c.getMetaData().getUserName());
                assertEquals("a", one(c, "SELECT txt FROM note"));
                fails("42501", () -> run(c, "DELETE FROM note"));
                fails("42501", () -> run(c, "SET ROLE jadeite"));
                fails("42501", () -> run(c, "SET SESSION AUTHORIZATION jadeite"));
                fails("42501", () -> run(c, "BACKUP TO 'copy.jdt'"));
                JadeiteConnection own = c.unwrap(JadeiteConnection.class);
                fails("42501", () -> own.backupTo(Path.of("copy.jdt")));
                fails("42501", () -> own.changePassword("x"));
                fails("42501", own::checkpoint);
                fails("42501", own::stopKeepAlive);
                fails("42501", () -> own.importDump(Files.writeString(dir.resolve("s.sql"), "DELETE FROM note;")));
                fails("53300", () -> DriverManager.getConnection(url + "app.jdt;user=anna;password=pw"));
            }
            // miejsce w limicie wraca po rozłączeniu, a złe hasło go nie zajmuje
            fails("28P01", () -> DriverManager.getConnection(url + "app.jdt", "anna", "PW"));
            for (int i = 0; ; i++) {
                try (Connection c = DriverManager.getConnection(url + "app.jdt;USER=anna;password=pw")) {
                    assertEquals("1", one(c, "SELECT count(*) FROM note"));
                    break;
                } catch (SQLException e) {
                    assertTrue("53300".equals(e.getSQLState()) && i < 50, e.getMessage()); // serwer jeszcze sprząta
                    Thread.sleep(20);
                }
            }
            // to, co wspólne dla całej bazy, ustawia tylko administrator, a logowanie nie tworzy baz
            fails("42501", () -> DriverManager.getConnection(url + "app.jdt;sync=normal", "anna", "pw"));
            fails("28P01", () -> DriverManager.getConnection(url + "other.jdt", "anna", "pw"));
            fails("28P01", () -> DriverManager.getConnection(url + "mem:x", "anna", "pw"));
            assertFalse(Files.exists(dir.resolve("other.jdt")));
            fails("08001", () -> DriverManager.getConnection(url + "../app.jdt", "anna", "pw"));
            // złe hasło serwera nie zamienia się po cichu w logowanie rolą
            fails("28000", () -> DriverManager.getConnection(url + "app.jdt;serverPassword=pw", "anna", "pw"));
            fails("28000", () -> DriverManager.getConnection(url + "app.jdt"));
        }
    }

    @Test
    void encryptedDatabaseHasItsOwnPassword() throws Exception {
        String url = start("s");
        try (Connection admin = DriverManager.getConnection(url + "e.jdt;serverPassword=s;password=disk")) {
            run(admin, "CREATE ROLE anna LOGIN PASSWORD 'pw'");
        }
        try (Connection c = DriverManager.getConnection(url + "e.jdt;databasePassword=disk", "anna", "pw")) {
            assertEquals("anna", one(c, "SELECT session_user"));
        }
        fails("28P01", () -> DriverManager.getConnection(url + "e.jdt", "anna", "pw"));
        try (Connection c = DriverManager.getConnection(url + "e.jdt;databasePassword=disk;serverPassword=s")) {
            assertEquals("jadeite", one(c, "SELECT session_user"));
        }
    }

    /** Bez hasła serwera każdy jest administratorem, ale nie pod nazwą istniejącej roli. */
    @Test
    void serverWithoutPassword() throws Exception {
        String url = start(null);
        try (Connection c = DriverManager.getConnection(url + "e.jdt", "sa", "disk")) { // jak w Springu: `password` szyfruje nową bazę
            assertEquals("jadeite", one(c, "SELECT current_user"));
            run(c, "CREATE ROLE anna LOGIN PASSWORD 'pw'");
            try (Connection a = DriverManager.getConnection(url + "e.jdt;databasePassword=disk", "anna", "pw")) {
                assertEquals("anna", one(a, "SELECT current_user"));
            }
            fails("28P01", () -> DriverManager.getConnection(url + "e.jdt", "sa", "wrong"));
        }
        try (Connection c = DriverManager.getConnection(url + "mem:m")) {
            run(c, "CREATE ROLE anna LOGIN PASSWORD 'pw'");
            try (Connection a = DriverManager.getConnection(url + "mem:m", "anna", "pw")) {
                assertEquals("anna", one(a, "SELECT current_user"));
            }
            fails("28P01", () -> DriverManager.getConnection(url + "mem:m", "anna", "x"));
            fails("22023", () -> DriverManager.getConnection(url + "mem:m", "sa", "x"));
        }
    }

    @Test
    void embeddedUserIsIgnored() throws SQLException {
        Properties p = new Properties();
        p.setProperty("user", "anna");
        try (Connection c = DriverManager.getConnection("jdbc:jadeite:mem:", p); Connection d = DriverManager.getConnection("jdbc:jadeite:mem:;user=anna")) {
            assertEquals("jadeite", c.getMetaData().getUserName());
            assertEquals("jadeite", one(d, "SELECT session_user"));
            assertNull(one(d, "SELECT system_user"));
        }
    }

    /** Podrobiony klient: przed zalogowaniem wolno tylko otworzyć bazę, i to raz, a ustawień serwera nie da się podać samemu. */
    @Test
    void nothingWorksBeforeLogin() throws Exception {
        start("s");
        byte[] settings = new Wire.Writer().u32(1).str("password").str("x").toArray();
        byte[][] first = {
            new Wire.Writer().u8(Engine.PING).u64(0).toArray(),
            new Wire.Writer().u8(Engine.EXECUTE).u64(1).str("SELECT 1").toArray(),
            new Wire.Writer().u8(Engine.OPEN).str("a.jdt").bytes(settings).toArray(),
            new Wire.Writer().u8(Engine.OPEN).str("a.jdt").bytes(new Wire.Writer().u32(1).str("loginOptional").str("true").toArray()).toArray(),
            {Engine.OPEN},
        };
        for (byte[] frame : first) {
            try (Socket s = new Socket("127.0.0.1", server.port())) {
                s.setSoTimeout(20_000);
                DataInputStream in = new DataInputStream(s.getInputStream());
                send(s.getOutputStream(), new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("anna").toArray());
                assertEquals(0, read(in)[0]);
                send(s.getOutputStream(), frame);
                assertEquals(1, read(in)[0]);
                assertEquals(-1, in.read()); // koniec połączenia
            }
        }
        try (Socket s = new Socket("127.0.0.1", server.port())) { // za duża ramka
            s.setSoTimeout(20_000);
            DataInputStream in = new DataInputStream(s.getInputStream());
            send(s.getOutputStream(), new Wire.Writer().u8(Engine.HANDSHAKE).u32(Engine.PROTOCOL).str("").str("anna").toArray());
            read(in);
            s.getOutputStream().write(new byte[] {0, 0, 0, 0x10});
            assertEquals(-1, in.read());
        }
    }

    private static void send(OutputStream out, byte[] body) throws Exception {
        out.write(new byte[] {(byte) body.length, (byte) (body.length >>> 8), 0, 0});
        out.write(body);
        out.flush();
    }

    private static byte[] read(DataInputStream in) throws Exception {
        return in.readNBytes(Integer.reverseBytes(in.readInt()));
    }

    /** Flyway i aplikacja na osobnych rolach: migracje robi właściciel schematu, a aplikacja ma tylko dane. */
    @Test
    void flywayMigratesAsAnOrdinaryRole() throws Exception {
        String url = start("s") + "app.jdt";
        try (Connection admin = DriverManager.getConnection(url + ";serverPassword=s")) {
            run(admin, "CREATE ROLE owner LOGIN PASSWORD 'o'", "CREATE ROLE app LOGIN PASSWORD 'a'", "GRANT CREATE ON SCHEMA public TO owner");
            Path migrations = Files.createDirectory(dir.resolve("migrations"));
            Files.writeString(migrations.resolve("V1__init.sql"), """
                    ALTER DEFAULT PRIVILEGES GRANT SELECT, INSERT ON TABLES TO app;
                    CREATE TABLE doc (id int PRIMARY KEY, who text DEFAULT current_user);
                    ALTER TABLE doc ENABLE ROW LEVEL SECURITY;
                    CREATE POLICY own ON doc USING (who = current_user);
                    INSERT INTO doc VALUES (1);
                    """);
            Flyway flyway = Flyway.configure().dataSource(url, "owner", "o").locations("filesystem:" + migrations).cleanDisabled(false).load();
            assertEquals(1, flyway.migrate().migrationsExecuted);
            assertEquals("owner", one(admin, "SELECT installed_by FROM flyway_schema_history WHERE version = '1'"));
            try (Connection app = DriverManager.getConnection(url, "app", "a")) {
                run(app, "INSERT INTO doc VALUES (2)");
                assertEquals("2", one(app, "SELECT string_agg(id::text, ',') FROM doc"));
                fails("42501", () -> run(app, "DROP TABLE doc"));
            }
            flyway.clean();
            assertEquals("0", one(admin, "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'"));
        }
    }
}
