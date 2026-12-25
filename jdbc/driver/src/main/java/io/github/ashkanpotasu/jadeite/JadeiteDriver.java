package io.github.ashkanpotasu.jadeite;

import java.nio.file.Path;
import java.sql.Connection;
import java.sql.Driver;
import java.sql.DriverManager;
import java.sql.DriverPropertyInfo;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLNonTransientConnectionException;
import java.util.LinkedHashMap;
import java.time.Instant;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Properties;
import java.util.logging.Logger;

/**
 * Sterownik JDBC wbudowanej bazy Jadeite.
 *
 * <p>Adres: {@code jdbc:jadeite:<ścieżka>[;klucz=wartość]...}, np.
 * {@code jdbc:jadeite:./data/app.jdt;sync=normal;busyTimeout=5000}. Baza w pamięci: {@code jdbc:jadeite:mem:<nazwa>}
 * (połączenia z tą samą nazwą w tym procesie widzą tę samą bazę; znika z ostatnim połączeniem, chyba że
 * {@code keepAlive=true}) albo {@code jdbc:jadeite:mem:} (prywatna baza jednego połączenia).
 * Klucze (wielkość liter bez znaczenia):
 * <ul>
 *   <li>{@code password} – hasło; nowa baza z hasłem jest szyfrowana,</li>
 *   <li>{@code databasePassword} – to samo; potrzebne tylko, gdy {@code password} jest hasłem roli (niżej),</li>
 *   <li>{@code sync} – {@code full} (domyślnie: fsync przy każdym commicie) albo {@code normal},</li>
 *   <li>{@code busyTimeout} – ile milisekund czekać na zakończenie cudzej transakcji piszącej (domyślnie 10000),</li>
 *   <li>{@code cachePages} – rozmiar cache w stronach po 4 KiB (domyślnie 4096 = 16 MiB),</li>
 *   <li>{@code compression} – kompresja dużych wartości, {@code true} (domyślnie) albo {@code false},</li>
 *   <li>{@code walArchive} – istniejący katalog archiwum WAL do odtwarzania z dokładnością do transakcji ({@link #restore}),</li>
 *   <li>{@code keepAlive} – tylko nazwana baza w pamięci: {@code true} trzyma ją do końca procesu, także bez połączeń
 *       (wcześniej: {@link JadeiteConnection#stopKeepAlive}).</li>
 * </ul>
 * Te same klucze można podać w {@link Properties} (adres ma pierwszeństwo); nieznane klucze z
 * {@code Properties} są pomijane, a nieznane w adresie dają błąd (literówka). {@code user} bez serwera nic nie znaczy: połączenie należy do
 * administratora, a rolę wybiera {@code SET ROLE}. Baza w pamięci
 * nie przyjmuje {@code password} ani {@code walArchive} (błąd 22023).
 *
 * <p>Wszystkie połączenia do jednego pliku w tym procesie dzielą jedną otwartą bazę; ustawienia poza
 * hasłem bierze pierwsze połączenie. Plik zamyka się, gdy zamknie się ostatnie połączenie.
 *
 * <p>Tryb serwerowy: {@code jdbc:jadeite:tcp://host:port/ścieżka} łączy się z {@link JadeiteServer}
 * (domyślny port {@value JadeiteServer#DEFAULT_PORT}); ścieżka jest względem katalogu serwera,
 * {@code mem:} działa jak w trybie wbudowanym, tylko w procesie serwera. Klucze klienta (nie idą do silnika):
 * {@code serverPassword} – hasło serwera, {@code tls} – TLS ({@code true}/{@code false}),
 * {@code sslTrustStore}/{@code sslTrustStorePassword} – magazyn zaufanych certyfikatów (domyślnie: CA Javy);
 * certyfikat musi pasować do adresu (SAN), {@code socketTimeout} – limit odczytu w ms (0 = bez limitu, jak w pgjdbc).
 * W trybie wbudowanym te klucze dają błąd.
 *
 * <p>Kto poda serwerowi {@code user} i {@code password} zamiast {@code serverPassword}, loguje się rolą bazy
 * ({@code CREATE ROLE anna LOGIN PASSWORD '...'}) i ma tylko jej uprawnienia. Nie utworzy bazy ani nie zmieni ustawień wspólnych dla
 * wszystkich połączeń ({@code sync}, {@code cachePages}...).
 */
public final class JadeiteDriver implements Driver {
    static final String PREFIX = "jdbc:jadeite:";
    static final int MAJOR = Version.MAJOR, MINOR = Version.MINOR;

    private static final Map<String, String> KEYS = Map.of(
            "password", "password",
            "databasepassword", "databasePassword",
            "sync", "sync",
            "busytimeout", "busyTimeout",
            "cachepages", "cachePages",
            "compression", "compression",
            "walarchive", "walArchive",
            "concurrentwrites", "concurrentWrites",
            "keepalive", "keepAlive");

    /** Klucze klienta trybu serwerowego – działają po stronie sterownika, nie idą do silnika. */
    private static final Map<String, String> TCP_KEYS = Map.of(
            "serverpassword", "serverPassword",
            "tls", "tls",
            "ssltruststore", "sslTrustStore",
            "ssltruststorepassword", "sslTrustStorePassword",
            "sockettimeout", "socketTimeout",
            "user", "user");

    static {
        try {
            DriverManager.registerDriver(new JadeiteDriver());
        } catch (SQLException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    @Override
    public boolean acceptsURL(String url) {
        return url != null && url.regionMatches(true, 0, PREFIX, 0, PREFIX.length());
    }

    @Override
    public Connection connect(String url, Properties info) throws SQLException {
        if (!acceptsURL(url)) {
            return null; // wymóg JDBC: obcy adres – null, a nie błąd
        }
        String[] parts = url.substring(PREFIX.length()).split(";", -1);
        String path = parts[0].strip();
        if (path.isEmpty()) {
            throw new SQLNonTransientConnectionException("the JDBC URL has no database path (expected jdbc:jadeite:<path>)", "08001");
        }
        Map<String, String> settings = new LinkedHashMap<>();
        Map<String, String> client = new LinkedHashMap<>();
        if (info != null) {
            for (String name : info.stringPropertyNames()) {
                String lower = name.toLowerCase(Locale.ROOT);
                String key = KEYS.get(lower);
                if (key != null) {
                    settings.put(key, info.getProperty(name));
                } else if ((key = TCP_KEYS.get(lower)) != null) {
                    client.put(key, info.getProperty(name));
                }
            }
        }
        for (int i = 1; i < parts.length; i++) {
            String part = parts[i].strip();
            if (part.isEmpty()) {
                continue;
            }
            int eq = part.indexOf('=');
            String name = (eq < 0 ? part : part.substring(0, eq)).strip();
            String lower = name.toLowerCase(Locale.ROOT);
            String key = KEYS.get(lower);
            Map<String, String> into = settings;
            if (key == null) {
                key = TCP_KEYS.get(lower);
                into = client;
            }
            if (key == null || eq < 0) {
                throw new SQLNonTransientConnectionException(
                        (key == null ? "unknown setting " : "missing value for setting ") + name + " in the JDBC URL", "08001");
            }
            into.put(key, part.substring(eq + 1).strip());
        }
        Wire.Writer w = new Wire.Writer().u32(settings.size());
        for (Map.Entry<String, String> e : settings.entrySet()) {
            w.str(e.getKey()).str(e.getValue());
        }
        byte[] encoded = w.toArray();
        if (path.regionMatches(true, 0, "tcp://", 0, 6)) {
            return connectTcp(path, encoded, client);
        }
        client.remove("user"); // bez serwera zawsze administrator
        if (!client.isEmpty()) {
            throw new SQLNonTransientConnectionException(
                    "setting " + client.keySet().iterator().next() + " applies only to tcp:// connections", "08001");
        }
        Engine.Opened handle;
        Engine engine = LocalEngine.INSTANCE;
        try {
            handle = engine.open(path, encoded);
        } catch (IllegalStateException | ExceptionInInitializerError | NoClassDefFoundError | UnsatisfiedLinkError e) {
            throw new SQLNonTransientConnectionException("cannot load the Jadeite native library: " + e, "08001", e);
        }
        return new JadeiteConnection(engine, handle, PREFIX + path);
    }

    /** Adres {@code jdbc:jadeite:tcp://host:port/ścieżka} – połączenie z {@link JadeiteServer}; ścieżka względem katalogu serwera. */
    private static Connection connectTcp(String path, byte[] settings, Map<String, String> client) throws SQLException {
        boolean tls = bool(client.get("tls"), "tls");
        String trustStore = client.get("sslTrustStore");
        String trustStorePassword = client.get("sslTrustStorePassword");
        if (trustStore != null && trustStorePassword == null) {
            throw new SQLNonTransientConnectionException("sslTrustStorePassword is required with sslTrustStore", "08001");
        }
        int socketTimeout = 0;
        String timeout = client.get("socketTimeout");
        if (timeout != null) {
            try {
                socketTimeout = Integer.parseInt(timeout);
            } catch (NumberFormatException e) {
                throw new SQLNonTransientConnectionException("invalid socketTimeout in the JDBC URL: " + timeout, "08001");
            }
            if (socketTimeout < 0) {
                throw new SQLNonTransientConnectionException("socketTimeout must not be negative: " + timeout, "08001");
            }
        }
        String rest = path.substring("tcp://".length());
        int slash = rest.indexOf('/');
        String authority = slash < 0 ? rest : rest.substring(0, slash);
        String dbPath = slash < 0 ? "" : rest.substring(slash + 1);
        if (dbPath.isEmpty()) {
            throw new SQLNonTransientConnectionException(
                    "the JDBC URL has no database path (expected jdbc:jadeite:tcp://host:port/<path>)", "08001");
        }
        String host;
        int port;
        if (authority.startsWith("[")) { // IPv6, np. [::1]:9137
            int close = authority.indexOf(']');
            String after = close < 0 ? null : authority.substring(close + 1);
            if (close < 0 || (!after.isEmpty() && !after.startsWith(":"))) {
                throw new SQLNonTransientConnectionException("invalid server address in the JDBC URL: " + authority, "08001");
            }
            host = authority.substring(1, close);
            port = after.isEmpty() ? JadeiteServer.DEFAULT_PORT : parsePort(after.substring(1));
        } else {
            int colon = authority.lastIndexOf(':');
            host = colon < 0 ? authority : authority.substring(0, colon);
            port = colon < 0 ? JadeiteServer.DEFAULT_PORT : parsePort(authority.substring(colon + 1));
        }
        if (host.isEmpty()) {
            throw new SQLNonTransientConnectionException("the JDBC URL has no server host", "08001");
        }
        RemoteEngine engine = new RemoteEngine(host, port, client.get("serverPassword"), client.get("user"), tls, trustStore, trustStorePassword,
                socketTimeout);
        Engine.Opened handle;
        try {
            handle = engine.open(dbPath, settings);
        } catch (SQLException | RuntimeException e) {
            engine.dispose();
            throw e;
        }
        return new JadeiteConnection(engine, handle, PREFIX + path);
    }

    private static boolean bool(String value, String key) throws SQLException {
        if (value == null || value.equalsIgnoreCase("false")) {
            return false;
        }
        if (value.equalsIgnoreCase("true")) {
            return true;
        }
        throw new SQLNonTransientConnectionException("setting " + key + " must be true or false, got " + value, "08001");
    }

    private static int parsePort(String s) throws SQLException {
        try {
            int port = Integer.parseInt(s);
            if (port < 1 || port > 65535) {
                throw new NumberFormatException();
            }
            return port;
        } catch (RuntimeException e) {
            throw new SQLNonTransientConnectionException("invalid port in the JDBC URL: " + s, "08001");
        }
    }

    /**
     * Odtwarza bazę z kopii zapasowej ({@link JadeiteConnection#backupTo}) i archiwum WAL (klucz {@code walArchive})
     * w nowym pliku {@code target} (istniejący plik = błąd). Cel inny niż {@link RestoreTarget#latest()}, którego
     * archiwum nie obejmuje, i dziura w archiwum to błąd, a nie cichy, niepełny wynik.
     *
     * @param password hasło zaszyfrowanej kopii albo {@code null}; odtworzona baza ma to samo hasło
     */
    public static RestoreResult restore(Path target, Path backup, Path walArchive, RestoreTarget until, String password)
            throws SQLException {
        Wire.Writer w = new Wire.Writer()
                .str(target.toString())
                .str(backup.toString())
                .str(walArchive.toString())
                .optStr(password)
                .u8(Objects.requireNonNull(until, "until").kind);
        switch (until.kind) {
            case 1, 2 -> w.i64(until.number);
            case 3 -> w.str(until.name);
            default -> {}
        }
        Wire.Reader r;
        try {
            r = LocalEngine.INSTANCE.restore(w.toArray());
        } catch (ExceptionInInitializerError | NoClassDefFoundError | UnsatisfiedLinkError e) {
            throw nativeMissing(e);
        }
        long commit = r.readLong();
        Instant time = null;
        if (r.readByte() != 0) {
            long micros = r.readLong();
            time = Instant.ofEpochSecond(Math.floorDiv(micros, 1_000_000L), Math.floorMod(micros, 1_000_000L) * 1000);
        }
        return new RestoreResult(commit, time, r.readLong());
    }

    /**
     * Usuwa z archiwum WAL segmenty starsze niż kopia zapasowa {@code backup} (niepotrzebne do odtwarzania z niej
     * ani z nowszych kopii). Zwraca liczbę usuniętych plików.
     *
     * @param password hasło zaszyfrowanej kopii albo {@code null}
     */
    public static long pruneArchive(Path walArchive, Path backup, String password) throws SQLException {
        byte[] request = new Wire.Writer().str(walArchive.toString()).str(backup.toString()).optStr(password).toArray();
        try {
            return LocalEngine.INSTANCE.pruneArchive(request);
        } catch (ExceptionInInitializerError | NoClassDefFoundError | UnsatisfiedLinkError e) {
            throw nativeMissing(e);
        }
    }

    private static SQLException nativeMissing(Throwable e) {
        return new SQLNonTransientConnectionException("cannot load the Jadeite native library: " + e, "08001", e);
    }

    @Override
    public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
        String[][] all = {
                {"password", "Password; a new database with a password is encrypted"},
                {"sync", "full (fsync on every commit, default) or normal"},
                {"busyTimeout", "Milliseconds to wait for another write transaction (default 10000)"},
                {"cachePages", "Page cache size in 4 KiB pages (default 4096)"},
                {"compression", "Compress large values (default true)"},
                {"walArchive", "Existing directory for archived WAL segments (point-in-time recovery)"},
                {"concurrentWrites", "Let several transactions write at the same time, with row locks (default false)"},
                {"keepAlive", "Keep a named in-memory database (jdbc:jadeite:mem:<name>) until the JVM exits (default false)"},
                {"databasePassword", "Encryption password of the database, when password is the password of a role"},
                {"user", "Role to log in as (tcp:// connections without serverPassword); otherwise ignored"},
                {"serverPassword", "Password of the JadeiteServer (tcp:// connections)"},
                {"tls", "Connect with TLS (tcp:// connections, default false)"},
                {"sslTrustStore", "Truststore (PKCS12/JKS) with the server certificate; default: the JVM's trusted CAs"},
                {"sslTrustStorePassword", "Password of sslTrustStore"},
                {"socketTimeout", "Read timeout in milliseconds for tcp:// connections; 0 (default) means no limit"},
        };
        DriverPropertyInfo[] out = new DriverPropertyInfo[all.length];
        for (int i = 0; i < all.length; i++) {
            out[i] = new DriverPropertyInfo(all[i][0], info == null ? null : info.getProperty(all[i][0]));
            out[i].description = all[i][1];
        }
        return out;
    }

    @Override
    public int getMajorVersion() {
        return MAJOR;
    }

    @Override
    public int getMinorVersion() {
        return MINOR;
    }

    @Override
    public boolean jdbcCompliant() {
        return false; // nie przechodzimy pełnego zestawu testów zgodności JDBC
    }

    @Override
    public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        throw new SQLFeatureNotSupportedException("the Jadeite driver does not use java.util.logging", "0A000");
    }
}
