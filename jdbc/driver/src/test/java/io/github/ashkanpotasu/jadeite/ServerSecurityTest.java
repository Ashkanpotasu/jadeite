package io.github.ashkanpotasu.jadeite;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLInvalidAuthorizationSpecException;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** Bezpieczeństwo trybu serwerowego: hasło, TLS i reguły nasłuchu poza pętlą zwrotną. */
class ServerSecurityTest {
    private static final String STORE_PASSWORD = "changeit";

    @TempDir
    static Path shared;
    private static Path keystore;
    private static Path truststore;
    private static Path keystoreNoSan;
    private static Path truststoreNoSan;

    @TempDir
    Path dir;
    private JadeiteServer server;

    /** Self-signed certyfikat z SAN dla localhost i 127.0.0.1 (keytool z JDK, którym działają testy). */
    @BeforeAll
    static void certificates() throws Exception {
        Path keytool = Path.of(System.getProperty("java.home"), "bin", "keytool");
        keystore = shared.resolve("server.p12");
        truststore = shared.resolve("trust.p12");
        Path cert = shared.resolve("server.cer");
        run(keytool, "-genkeypair", "-alias", "jadeite", "-keyalg", "RSA", "-keysize", "2048", "-validity", "1",
                "-dname", "CN=localhost", "-ext", "SAN=dns:localhost,ip:127.0.0.1",
                "-keystore", keystore.toString(), "-storetype", "PKCS12", "-storepass", STORE_PASSWORD);
        run(keytool, "-exportcert", "-alias", "jadeite", "-keystore", keystore.toString(),
                "-storepass", STORE_PASSWORD, "-file", cert.toString());
        run(keytool, "-importcert", "-alias", "jadeite", "-file", cert.toString(),
                "-keystore", truststore.toString(), "-storetype", "PKCS12", "-storepass", STORE_PASSWORD, "-noprompt");
        // drugi certyfikat: zaufany, ale bez SAN – weryfikacja nazwy hosta musi go odrzucić dla 127.0.0.1
        keystoreNoSan = shared.resolve("nosan.p12");
        truststoreNoSan = shared.resolve("nosan-trust.p12");
        Path certNoSan = shared.resolve("nosan.cer");
        run(keytool, "-genkeypair", "-alias", "jadeite", "-keyalg", "RSA", "-keysize", "2048", "-validity", "1",
                "-dname", "CN=localhost", "-keystore", keystoreNoSan.toString(), "-storetype", "PKCS12", "-storepass", STORE_PASSWORD);
        run(keytool, "-exportcert", "-alias", "jadeite", "-keystore", keystoreNoSan.toString(),
                "-storepass", STORE_PASSWORD, "-file", certNoSan.toString());
        run(keytool, "-importcert", "-alias", "jadeite", "-file", certNoSan.toString(),
                "-keystore", truststoreNoSan.toString(), "-storetype", "PKCS12", "-storepass", STORE_PASSWORD, "-noprompt");
    }

    private static void run(Path keytool, String... args) throws Exception {
        List<String> command = new ArrayList<>();
        command.add(keytool.toString());
        command.addAll(Arrays.asList(args));
        Process p = new ProcessBuilder(command).redirectErrorStream(true).start();
        String out = new String(p.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        assertEquals(0, p.waitFor(), "keytool failed: " + out);
    }

    @AfterEach
    void stopServer() throws SQLException {
        if (server != null) {
            server.stop();
        }
    }

    private String url(String settings) {
        return "jdbc:jadeite:tcp://127.0.0.1:" + server.port() + "/test.jdt" + settings;
    }

    private String tlsSettings(String password) {
        return ";serverPassword=" + password + ";tls=true;sslTrustStore=" + truststore
                + ";sslTrustStorePassword=" + STORE_PASSWORD;
    }

    private static void smoke(Connection c) throws SQLException {
        try (Statement s = c.createStatement()) {
            s.executeUpdate("CREATE TABLE t (id INT PRIMARY KEY)");
            s.executeUpdate("INSERT INTO t VALUES (1)");
            try (ResultSet rs = s.executeQuery("SELECT id FROM t")) {
                assertTrue(rs.next());
                assertEquals(1, rs.getInt(1));
            }
        }
    }

    @Test
    void tlsAndPasswordWork() throws SQLException {
        server = JadeiteServer.builder(0, dir).password("secret").tls(keystore, STORE_PASSWORD).start();
        try (Connection c = DriverManager.getConnection(url(tlsSettings("secret")))) {
            smoke(c);
        }
    }

    /** Anulowanie idzie osobnym połączeniem, więc też musi przejść przez TLS (bez hasła – zastępuje je klucz). */
    @Test
    void cancelWorksOverTls() throws Exception {
        server = JadeiteServer.builder(0, dir).password("secret").tls(keystore, STORE_PASSWORD).start();
        try (Connection c = DriverManager.getConnection(url(tlsSettings("secret"))); Statement s = c.createStatement()) {
            Thread other = new Thread(() -> {
                try {
                    Thread.sleep(200);
                    s.cancel();
                } catch (InterruptedException | SQLException e) {
                    throw new IllegalStateException(e);
                }
            });
            other.start();
            s.setQueryTimeout(30); // gdyby anulowanie nie doszło
            SQLException e = assertThrows(SQLException.class, () -> s.executeQuery("SELECT count(*) FROM generate_series(1, 4000000000) g"));
            assertEquals("canceling statement due to user request", e.getMessage());
            other.join();
        }
    }

    @Test
    void passwordWithoutTlsWorksOnLoopback() throws SQLException {
        server = JadeiteServer.builder(0, dir).password("secret").start();
        try (Connection c = DriverManager.getConnection(url(";serverPassword=secret"))) {
            smoke(c);
        }
    }

    @Test
    void wrongPasswordRejected() throws SQLException {
        server = JadeiteServer.builder(0, dir).password("secret").tls(keystore, STORE_PASSWORD).start();
        SQLInvalidAuthorizationSpecException e = assertThrows(SQLInvalidAuthorizationSpecException.class,
                () -> DriverManager.getConnection(url(tlsSettings("wrong"))));
        assertEquals("28000", e.getSQLState());
    }

    @Test
    void missingPasswordRejected() throws SQLException {
        server = JadeiteServer.builder(0, dir).password("secret").start();
        SQLInvalidAuthorizationSpecException e = assertThrows(SQLInvalidAuthorizationSpecException.class,
                () -> DriverManager.getConnection(url("")));
        assertEquals("28000", e.getSQLState());
    }

    @Test
    void repeatedAuthFailuresAreDelayed() throws SQLException {
        server = JadeiteServer.builder(0, dir).password("secret").start();
        assertThrows(SQLInvalidAuthorizationSpecException.class,
                () -> DriverManager.getConnection(url(";serverPassword=wrong")));
        long start = System.nanoTime();
        assertThrows(SQLInvalidAuthorizationSpecException.class,
                () -> DriverManager.getConnection(url(";serverPassword=wrong")));
        long ms = (System.nanoTime() - start) / 1_000_000;
        assertTrue(ms >= 200, "expected an auth backoff delay, got " + ms + " ms");
        // poprawne hasło działa i czyści licznik prób
        try (Connection c = DriverManager.getConnection(url(";serverPassword=secret"))) {
            smoke(c);
        }
    }

    @Test
    void tlsClientAgainstPlaintextServerFails() throws SQLException {
        server = new JadeiteServer(0, dir);
        server.start();
        SQLException e = assertThrows(SQLException.class, () -> DriverManager.getConnection(url(tlsSettings(""))));
        assertEquals("08001", e.getSQLState());
    }

    @Test
    void plaintextClientAgainstTlsServerFails() throws SQLException {
        server = JadeiteServer.builder(0, dir).tls(keystore, STORE_PASSWORD).start();
        SQLException e = assertThrows(SQLException.class, () -> DriverManager.getConnection(url("")));
        assertTrue(e.getSQLState().startsWith("08"), "expected a connection error, got " + e.getSQLState());
    }

    @Test
    void untrustedCertificateRejected() throws SQLException {
        server = JadeiteServer.builder(0, dir).tls(keystore, STORE_PASSWORD).start();
        // bez sslTrustStore klient ufa tylko CA Javy – self-signed certyfikat nie przejdzie
        SQLException e = assertThrows(SQLException.class, () -> DriverManager.getConnection(url(";tls=true")));
        assertEquals("08001", e.getSQLState());
    }

    @Test
    void hostnameMismatchRejected() throws SQLException {
        server = JadeiteServer.builder(0, dir).tls(keystoreNoSan, STORE_PASSWORD).start();
        // certyfikat jest w truststore, ale nie ma SAN dla 127.0.0.1 – weryfikacja nazwy hosta odrzuca
        SQLException e = assertThrows(SQLException.class, () -> DriverManager.getConnection(
                url(";tls=true;sslTrustStore=" + truststoreNoSan + ";sslTrustStorePassword=" + STORE_PASSWORD)));
        assertEquals("08001", e.getSQLState());
    }

    @Test
    void wrongTruststorePasswordRejected() throws SQLException {
        server = JadeiteServer.builder(0, dir).tls(keystore, STORE_PASSWORD).start();
        SQLException e = assertThrows(SQLException.class,
                () -> DriverManager.getConnection(url(";tls=true;sslTrustStore=" + truststore + ";sslTrustStorePassword=wrong")));
        assertEquals("08001", e.getSQLState());
    }

    @Test
    void nonLoopbackRequiresTls() {
        server = JadeiteServer.builder(0, dir).password("secret").bind("0.0.0.0").build();
        SQLException e = assertThrows(SQLException.class, server::start);
        assertTrue(e.getMessage().contains("TLS"));
    }

    @Test
    void nonLoopbackRequiresPassword() {
        server = JadeiteServer.builder(0, dir).bind("0.0.0.0").tls(keystore, STORE_PASSWORD).build();
        SQLException e = assertThrows(SQLException.class, server::start);
        assertTrue(e.getMessage().contains("password"));
    }

    @Test
    void nonLoopbackRejectsEmptyPasswordAndInvalidPort() {
        server = JadeiteServer.builder(0, dir).password("").bind("0.0.0.0").tls(keystore, STORE_PASSWORD).build();
        SQLException e = assertThrows(SQLException.class, server::start);
        assertTrue(e.getMessage().contains("password"));
        assertThrows(IllegalArgumentException.class, () -> new JadeiteServer(-1, dir));
        assertThrows(IllegalArgumentException.class, () -> JadeiteServer.builder(65_536, dir));
        assertEquals(JadeiteServer.DEFAULT_MAX_CONNECTIONS, server.maxConnections());
        assertFalse(server.isRunning());
    }

    @Test
    void clientKeysRejectedOnEmbeddedUrl() {
        SQLException e = assertThrows(SQLException.class,
                () -> DriverManager.getConnection("jdbc:jadeite:mem:clientkeys;tls=true"));
        assertEquals("08001", e.getSQLState());
        assertTrue(e.getMessage().contains("tcp://"));
    }
}