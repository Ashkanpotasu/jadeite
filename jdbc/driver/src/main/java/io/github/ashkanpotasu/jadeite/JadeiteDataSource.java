package io.github.ashkanpotasu.jadeite;

import java.io.PrintWriter;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLNonTransientConnectionException;
import java.util.Properties;
import java.util.logging.Logger;
import javax.sql.DataSource;

/**
 * {@link DataSource} implementation backed by {@link JadeiteDriver} for both embedded
 * and TCP server connections.
 *
 * <p>Configure either {@link #setUrl(String)} (for example {@code jdbc:jadeite:./app.jdt} or
 * {@code jdbc:jadeite:tcp://localhost:9137/app.jdt}) or {@link #setPath(String)} (for example
 * {@code ./app.jdt} or {@code mem:app}). All 15 {@link JadeiteDriver} URL/TCP settings are exposed
 * as JavaBean properties. Settings encoded directly in {@code url} take precedence over bean properties.
 */
public class JadeiteDataSource implements DataSource {
    private static final JadeiteDriver DRIVER = new JadeiteDriver();

    private String url;
    private String path;
    private String user;
    private String password;
    private String databasePassword;
    private String sync;
    private Integer busyTimeout;
    private Integer cachePages;
    private Boolean compression;
    private String walArchive;
    private Boolean concurrentWrites;
    private Boolean keepAlive;
    private String serverPassword;
    private Boolean tls;
    private String sslTrustStore;
    private String sslTrustStorePassword;
    private Integer socketTimeout;
    private PrintWriter logWriter;
    private int loginTimeout;

    /** Creates an unconfigured {@code JadeiteDataSource}. */
    public JadeiteDataSource() {}

    /**
     * Creates a {@code JadeiteDataSource} configured with the given JDBC URL.
     *
     * @param url a {@code jdbc:jadeite:...} URL
     */
    public JadeiteDataSource(String url) {
        this.url = url;
    }

    /**
     * Returns the configured JDBC URL, or {@code null} if unset.
     *
     * @return JDBC URL
     */
    public String getUrl() {
        return url;
    }

    /**
     * Sets the JDBC URL (for example {@code jdbc:jadeite:./app.jdt} or {@code jdbc:jadeite:tcp://localhost:9137/app.jdt}).
     *
     * @param url JDBC URL
     */
    public void setUrl(String url) {
        this.url = url;
    }

    /**
     * Returns the configured database path shorthand, or {@code null} if unset.
     *
     * @return database path
     */
    public String getPath() {
        return path;
    }

    /**
     * Sets the database path shorthand used when {@link #getUrl()} is {@code null} (for example {@code ./app.jdt} or {@code mem:app}).
     *
     * @param path database path
     */
    public void setPath(String path) {
        this.path = path;
    }

    /**
     * Returns the role name for TCP role login.
     *
     * @return user name, or {@code null}
     */
    public String getUser() {
        return user;
    }

    /**
     * Sets the role name for TCP role login.
     *
     * @param user role name
     */
    public void setUser(String user) {
        this.user = user;
    }

    /**
     * Returns the password (database password, or role password when {@code user} is used over TCP).
     *
     * @return password, or {@code null}
     */
    public String getPassword() {
        return password;
    }

    /**
     * Sets the password (database password, or role password when {@code user} is used over TCP).
     *
     * @param password password
     */
    public void setPassword(String password) {
        this.password = password;
    }

    /**
     * Returns the database file encryption password used separately from a role login password.
     *
     * @return database password, or {@code null}
     */
    public String getDatabasePassword() {
        return databasePassword;
    }

    /**
     * Sets the database file encryption password when {@link #setPassword(String)} holds a role password.
     *
     * @param databasePassword database encryption password
     */
    public void setDatabasePassword(String databasePassword) {
        this.databasePassword = databasePassword;
    }

    /**
     * Returns the durability mode ({@code "full"} or {@code "normal"}).
     *
     * @return sync mode, or {@code null}
     */
    public String getSync() {
        return sync;
    }

    /**
     * Sets the durability mode ({@code "full"} or {@code "normal"}).
     *
     * @param sync sync mode
     */
    public void setSync(String sync) {
        this.sync = sync;
    }

    /**
     * Returns the writer busy timeout in milliseconds.
     *
     * @return busy timeout in ms, or {@code null}
     */
    public Integer getBusyTimeout() {
        return busyTimeout;
    }

    /**
     * Sets the writer busy timeout in milliseconds.
     *
     * @param busyTimeout timeout in milliseconds
     */
    public void setBusyTimeout(Integer busyTimeout) {
        this.busyTimeout = busyTimeout;
    }

    /**
     * Returns the page cache size in 4 KiB pages.
     *
     * @return cache size in pages, or {@code null}
     */
    public Integer getCachePages() {
        return cachePages;
    }

    /**
     * Sets the page cache size in 4 KiB pages.
     *
     * @param cachePages cache size in pages
     */
    public void setCachePages(Integer cachePages) {
        this.cachePages = cachePages;
    }

    /**
     * Returns whether LZ4 compression is enabled for large values.
     *
     * @return compression flag, or {@code null}
     */
    public Boolean getCompression() {
        return compression;
    }

    /**
     * Enables or disables LZ4 compression for large values.
     *
     * @param compression compression flag
     */
    public void setCompression(Boolean compression) {
        this.compression = compression;
    }

    /**
     * Returns the WAL archive directory path for point-in-time recovery.
     *
     * @return archive directory path, or {@code null}
     */
    public String getWalArchive() {
        return walArchive;
    }

    /**
     * Sets the WAL archive directory path for point-in-time recovery.
     *
     * @param walArchive existing archive directory path
     */
    public void setWalArchive(String walArchive) {
        this.walArchive = walArchive;
    }

    /**
     * Returns whether concurrent writes are enabled.
     *
     * @return concurrent writes flag, or {@code null}
     */
    public Boolean getConcurrentWrites() {
        return concurrentWrites;
    }

    /**
     * Enables or disables concurrent writes.
     *
     * @param concurrentWrites concurrent writes flag
     */
    public void setConcurrentWrites(Boolean concurrentWrites) {
        this.concurrentWrites = concurrentWrites;
    }

    /**
     * Returns whether a named in-memory database stays alive after the last connection closes.
     *
     * @return keep-alive flag, or {@code null}
     */
    public Boolean getKeepAlive() {
        return keepAlive;
    }

    /**
     * Sets whether a named in-memory database stays alive after the last connection closes.
     *
     * @param keepAlive keep-alive flag
     */
    public void setKeepAlive(Boolean keepAlive) {
        this.keepAlive = keepAlive;
    }

    /**
     * Returns the TCP server administrator password.
     *
     * @return server password, or {@code null}
     */
    public String getServerPassword() {
        return serverPassword;
    }

    /**
     * Sets the TCP server administrator password.
     *
     * @param serverPassword server administrator password
     */
    public void setServerPassword(String serverPassword) {
        this.serverPassword = serverPassword;
    }

    /**
     * Returns whether TLS is enabled for TCP connections.
     *
     * @return TLS flag, or {@code null}
     */
    public Boolean getTls() {
        return tls;
    }

    /**
     * Enables or disables TLS for TCP connections.
     *
     * @param tls TLS flag
     */
    public void setTls(Boolean tls) {
        this.tls = tls;
    }

    /**
     * Returns the truststore path for TLS TCP connections.
     *
     * @return truststore path, or {@code null}
     */
    public String getSslTrustStore() {
        return sslTrustStore;
    }

    /**
     * Sets the truststore path for TLS TCP connections.
     *
     * @param sslTrustStore truststore path
     */
    public void setSslTrustStore(String sslTrustStore) {
        this.sslTrustStore = sslTrustStore;
    }

    /**
     * Returns the truststore password for TLS TCP connections.
     *
     * @return truststore password, or {@code null}
     */
    public String getSslTrustStorePassword() {
        return sslTrustStorePassword;
    }

    /**
     * Sets the truststore password for TLS TCP connections.
     *
     * @param sslTrustStorePassword truststore password
     */
    public void setSslTrustStorePassword(String sslTrustStorePassword) {
        this.sslTrustStorePassword = sslTrustStorePassword;
    }

    /**
     * Returns the TCP socket read timeout in milliseconds.
     *
     * @return socket timeout in ms, or {@code null}
     */
    public Integer getSocketTimeout() {
        return socketTimeout;
    }

    /**
     * Sets the TCP socket read timeout in milliseconds ({@code 0} = infinite).
     *
     * @param socketTimeout socket timeout in milliseconds
     */
    public void setSocketTimeout(Integer socketTimeout) {
        this.socketTimeout = socketTimeout;
    }

    @Override
    public Connection getConnection() throws SQLException {
        return open(null, null);
    }

    @Override
    public Connection getConnection(String username, String password) throws SQLException {
        return open(username, password);
    }

    private Connection open(String usernameOverride, String passwordOverride) throws SQLException {
        String target = resolveUrl();
        Properties props = new Properties();
        put(props, "user", usernameOverride != null ? usernameOverride : user);
        put(props, "password", passwordOverride != null ? passwordOverride : password);
        put(props, "databasePassword", databasePassword);
        put(props, "sync", sync);
        put(props, "busyTimeout", busyTimeout);
        put(props, "cachePages", cachePages);
        put(props, "compression", compression);
        put(props, "walArchive", walArchive);
        put(props, "concurrentWrites", concurrentWrites);
        put(props, "keepAlive", keepAlive);
        put(props, "serverPassword", serverPassword);
        put(props, "tls", tls);
        put(props, "sslTrustStore", sslTrustStore);
        put(props, "sslTrustStorePassword", sslTrustStorePassword);
        put(props, "socketTimeout", socketTimeout);
        Connection conn = DRIVER.connect(target, props);
        if (conn == null) {
            throw new SQLNonTransientConnectionException("invalid Jadeite JDBC URL: " + target, "08001");
        }
        return conn;
    }

    private String resolveUrl() throws SQLException {
        if (url != null && !url.isBlank()) {
            return url;
        }
        if (path != null && !path.isBlank()) {
            return JadeiteDriver.PREFIX + path;
        }
        throw new SQLNonTransientConnectionException("neither url nor path is configured on JadeiteDataSource", "08001");
    }

    private static void put(Properties props, String key, Object value) {
        if (value != null) {
            props.setProperty(key, value.toString());
        }
    }

    @Override
    public PrintWriter getLogWriter() {
        return logWriter;
    }

    @Override
    public void setLogWriter(PrintWriter out) {
        this.logWriter = out;
    }

    @Override
    public void setLoginTimeout(int seconds) {
        this.loginTimeout = seconds;
    }

    @Override
    public int getLoginTimeout() {
        return loginTimeout;
    }

    @Override
    public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        throw new SQLFeatureNotSupportedException("Jadeite does not use java.util.logging");
    }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface != null && iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("not a wrapper for " + (iface == null ? "null" : iface.getName()), "HY000");
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface != null && iface.isInstance(this);
    }
}
