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
 * JDBC driver for the Jadeite database engine.
 *
 * <p>Embedded URL format: {@code jdbc:jadeite:<path>[;key=value]...}, for example
 * {@code jdbc:jadeite:./data/app.jdt;sync=normal;busyTimeout=5000}.
 * Named in-memory database: {@code jdbc:jadeite:mem:<name>} (shared within the process until the last connection closes,
 * unless {@code keepAlive=true}). Anonymous in-memory database: {@code jdbc:jadeite:mem:}.
 *
 * <p>Supported keys (case-insensitive):
 * <ul>
 *   <li>{@code password} – database encryption password (or role password over TCP when {@code user} is set),</li>
 *   <li>{@code databasePassword} – database file encryption password when {@code password} is a role password,</li>
 *   <li>{@code sync} – {@code full} (default: {@code fsync} on every commit) or {@code normal},</li>
 *   <li>{@code busyTimeout} – writer wait timeout in milliseconds (default {@code 10000}),</li>
 *   <li>{@code cachePages} – page cache size in 4 KiB pages (default {@code 4096} = 16 MiB),</li>
 *   <li>{@code compression} – LZ4 compression for large values ({@code true} default, or {@code false}),</li>
 *   <li>{@code walArchive} – existing directory for archived WAL segments ({@link #restore}),</li>
 *   <li>{@code concurrentWrites} – enable concurrent writers with row locks ({@code false} default),</li>
 *   <li>{@code keepAlive} – keep a named in-memory database alive until process exit or {@link JadeiteConnection#stopKeepAlive}.</li>
 * </ul>
 * Unknown keys in {@link Properties} are ignored; unknown keys in the URL fail with SQLSTATE {@code 08001}.
 * URL settings take precedence over {@code Properties}.
 *
 * <p>TCP server URL format: {@code jdbc:jadeite:tcp://host:port/path} (default port {@value JadeiteServer#DEFAULT_PORT}).
 * Client-only keys: {@code serverPassword}, {@code tls}, {@code sslTrustStore}, {@code sslTrustStorePassword},
 * {@code socketTimeout}, and {@code user}. Supplying {@code user} and {@code password} without {@code serverPassword}
 * logs in as a database role.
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
     * Restores a database from a backup ({@link JadeiteConnection#backupTo}) and WAL archive
     * into a new file at {@code target} (fails if {@code target} already exists).
     *
     * @param target     destination database file path
     * @param backup     source backup file path
     * @param walArchive WAL archive directory path
     * @param until      recovery target (non-null)
     * @param password   encryption password for the backup, or {@code null}
     * @return summary of the last applied transaction
     * @throws SQLException if the archive has a gap, the target is unreachable, or restoration fails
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
     * Deletes archived WAL segments that are no longer needed to restore from {@code backup} or newer backups.
     *
     * @param walArchive WAL archive directory path
     * @param backup     backup file path
     * @param password   encryption password for the backup, or {@code null}
     * @return number of deleted segment files
     * @throws SQLException if reading the backup or pruning the archive fails
     */
    public static long pruneArchive(Path walArchive, Path backup, String password) throws SQLException {
        byte[] request = new Wire.Writer().str(walArchive.toString()).str(backup.toString()).optStr(password).toArray();
        try {
            return LocalEngine.INSTANCE.pruneArchive(request);
        } catch (ExceptionInInitializerError | NoClassDefFoundError | UnsatisfiedLinkError e) {
            throw nativeMissing(e);
        }
    }

    /**
     * Recovers surviving data from an unencrypted damaged database file into a new verified file at {@code target}.
     * The source file and its WAL file are never modified. Fails if {@code target} already exists.
     *
     * @param source path to the damaged database file
     * @param target destination path for the recovered database file
     * @return summary of recovered tables, rows, key-value entries, damaged pages, and warnings
     * @throws SQLException if recovery fails or the target already exists
     */
    public static RecoverResult recover(Path source, Path target) throws SQLException {
        return recover(source, target, null);
    }

    /**
     * Recovers surviving data from a damaged database file into a new verified file at {@code target},
     * preserving the source encryption setting. The source file and its WAL file are never modified.
     * Fails if {@code target} already exists.
     *
     * @param source   path to the damaged database file
     * @param target   destination path for the recovered database file
     * @param password encryption password for the source database, or {@code null} for unencrypted files
     * @return summary of recovered tables, rows, key-value entries, damaged pages, and warnings
     * @throws SQLException if recovery fails, the password is wrong, or the target already exists
     */
    public static RecoverResult recover(Path source, Path target, String password) throws SQLException {
        Objects.requireNonNull(source, "source");
        Objects.requireNonNull(target, "target");
        byte[] request = new Wire.Writer()
                .str(source.toString())
                .str(target.toString())
                .optStr(password)
                .u8(0) // Encryption::Same
                .toArray();
        Wire.Reader r;
        try {
            r = LocalEngine.INSTANCE.recover(request);
        } catch (ExceptionInInitializerError | NoClassDefFoundError | UnsatisfiedLinkError e) {
            throw nativeMissing(e);
        }
        long tables = r.readLong();
        long rows = r.readLong();
        long rowsSkipped = r.readLong();
        long kvEntries = r.readLong();
        long kvSkipped = r.readLong();
        long damagedPages = r.readLong();
        int warningCount = r.readInt();
        if (warningCount < 0 || warningCount > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        java.util.List<String> warnings = new java.util.ArrayList<>(warningCount);
        for (int i = 0; i < warningCount; i++) {
            warnings.add(r.readString());
        }
        return new RecoverResult(tables, rows, rowsSkipped, kvEntries, kvSkipped, damagedPages, warnings);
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
