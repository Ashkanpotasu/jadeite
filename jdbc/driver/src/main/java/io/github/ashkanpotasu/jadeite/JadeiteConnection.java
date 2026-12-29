package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.Reader;
import java.io.StringWriter;
import java.io.Writer;
import java.lang.ref.Cleaner;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Array;
import java.sql.Blob;
import java.sql.CallableStatement;
import java.sql.Clob;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.NClob;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLClientInfoException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLWarning;
import java.sql.SQLXML;
import java.sql.Savepoint;
import java.sql.Statement;
import java.sql.Struct;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Properties;
import java.util.Set;
import java.util.concurrent.Executor;

/**
 * JDBC connection to a Jadeite database, exposing database-level operations such as online backup
 * ({@link #backupTo}), password rotation, checkpointing, {@code LISTEN}/{@code NOTIFY}, {@code COPY},
 * and SQL dump import via {@code connection.unwrap(JadeiteConnection.class)}.
 *
 * <p>Transaction semantics match PostgreSQL: under {@code READ COMMITTED} with {@code setAutoCommit(false)},
 * each statement sees commits published before it started, and a writer is acquired lazily on the first write.
 * {@code SERIALIZABLE} and {@code REPEATABLE READ} provide full serializability. After any SQL error,
 * subsequent statements fail with SQLSTATE {@code 25P02} until {@code rollback()} or rollback to a savepoint.
 */
public final class JadeiteConnection implements Connection {
    private static final Cleaner CLEANER = Cleaner.create();

    private final Engine engine;
    private final long handle;
    private final String url;
    private final String user;
    private final Cleaner.Cleanable cleanable;
    private final Set<JadeiteStatement> statements = Collections.synchronizedSet(new HashSet<>());
    private volatile boolean closed;
    private boolean autoCommit = true;
    private boolean readOnly;
    private int isolation = TRANSACTION_READ_COMMITTED;
    /** Co tyle milisekund czekanie na powiadomienie sprawdza, czy połączenie jeszcze istnieje i czy wątku nie przerwano. */
    private static final int WAIT_PART = 250;
    /** Kawałek skryptu przekazywany silnikowi. */
    private static final int IMPORT_CHUNK = 1 << 20;

    private java.sql.SQLWarning warnings;

    /** Zamknięcie uchwytu silnika, także gdy połączenie zgubiono bez {@code close()}. */
    private record Closer(Engine engine, long handle) implements Runnable {
        @Override
        public void run() {
            try {
                engine.close(handle);
            } catch (SQLException ignored) {
                // zamknięcie nie zgłasza błędów, a z wątku Cleanera i tak nie ma komu ich oddać
            }
        }
    }

    JadeiteConnection(Engine engine, Engine.Opened opened, String url) {
        this.engine = engine;
        this.handle = opened.handle();
        this.user = opened.user();
        this.url = url;
        this.cleanable = CLEANER.register(this, new Closer(engine, handle));
    }

    Engine engine() {
        return engine;
    }

    long handle() throws SQLException {
        checkOpen();
        return handle;
    }

    String url() {
        return url;
    }

    /** Rola, do której należy połączenie. */
    String user() {
        return user;
    }

    void checkOpen() throws SQLException {
        if (closed) {
            throw new SQLNonTransientConnectionException("the connection is closed", "08003");
        }
    }

    void forget(JadeiteStatement s) {
        statements.remove(s);
    }

    private <T extends JadeiteStatement> T track(T s) {
        statements.add(s);
        return s;
    }

    static SQLFeatureNotSupportedException unsupported(String what) {
        return new SQLFeatureNotSupportedException(what + " is not supported by Jadeite", "0A000");
    }

    // ---- operacje Jadeite ----

    /**
     * Writes a consistent online backup to a new file at {@code target}, preserving encryption settings.
     *
     * @param target destination file path (must not already exist)
     * @throws SQLException if the backup fails
     */
    public void backupTo(Path target) throws SQLException {
        engine.backup(handle(), target.toString(), 0, null);
    }

    /**
     * Writes an unencrypted online backup to a new file at {@code target}.
     *
     * @param target destination file path (must not already exist)
     * @throws SQLException if the backup fails
     */
    public void backupUnencrypted(Path target) throws SQLException {
        engine.backup(handle(), target.toString(), 1, null);
    }

    /**
     * Writes an online backup encrypted with a fresh random data key wrapped by {@code password}.
     *
     * @param target   destination file path (must not already exist)
     * @param password encryption password (non-null)
     * @throws SQLException if the backup fails
     */
    public void backupEncrypted(Path target, String password) throws SQLException {
        Objects.requireNonNull(password, "password");
        engine.backup(handle(), target.toString(), 2, password);
    }

    /**
     * Rotates the encryption password of an encrypted database.
     *
     * @param password new non-empty password (non-null)
     * @throws SQLException if rotation fails
     */
    public void changePassword(String password) throws SQLException {
        Objects.requireNonNull(password, "password");
        engine.changePassword(handle(), password);
    }

    /**
     * Flushes committed WAL entries into the main database file.
     *
     * @throws SQLException if the checkpoint fails
     */
    public void checkpoint() throws SQLException {
        engine.checkpoint(handle());
    }

    /**
     * Disables {@code keepAlive} for a named in-memory database so it is discarded once the last connection closes.
     *
     * @throws SQLException if the connection is closed or the operation fails
     */
    public void stopKeepAlive() throws SQLException {
        engine.stopKeepAlive(handle());
    }

    /**
     * Returns the commit number of the latest committed transaction, usable as a target for
     * {@link RestoreTarget#commit(long)}.
     *
     * @return latest commit number
     * @throws SQLException if the connection is closed or the call fails
     */
    public long lastCommit() throws SQLException {
        return engine.lastCommit(handle());
    }

    // ---- LISTEN / NOTIFY ----

    /**
     * Returns pending notifications for subscribed {@code LISTEN} channels without waiting.
     *
     * @return unmodifiable list of notifications, oldest first
     * @throws SQLException if the connection is closed or the call fails
     */
    public List<JadeiteNotification> getNotifications() throws SQLException {
        return engine.notifications(handle(), 0);
    }

    /**
     * Returns pending notifications for subscribed {@code LISTEN} channels, waiting up to
     * {@code timeoutMillis} milliseconds ({@code 0} = wait indefinitely, negative = do not wait).
     * Notifications are delivered only between transactions.
     *
     * @param timeoutMillis maximum wait time in milliseconds
     * @return unmodifiable list of notifications, oldest first
     * @throws SQLException if the connection is closed or the call fails
     */
    public List<JadeiteNotification> getNotifications(int timeoutMillis) throws SQLException {
        if (timeoutMillis < 0) {
            return getNotifications();
        }
        long start = System.nanoTime();
        while (true) {
            long left = timeoutMillis == 0 ? WAIT_PART : timeoutMillis - (System.nanoTime() - start) / 1_000_000;
            List<JadeiteNotification> list = engine.notifications(handle(), (int) Math.max(0, Math.min(left, WAIT_PART)));
            if (!list.isEmpty() || left <= 0 || Thread.currentThread().isInterrupted()) {
                return list;
            }
        }
    }

    // ---- COPY ----

    /**
     * Loads UTF-8 data into a table using {@code COPY ... FROM STDIN} and returns the inserted row count.
     * The caller remains responsible for closing {@code data}.
     *
     * @param sql  a {@code COPY ... FROM STDIN} statement
     * @param data input stream supplying the copy payload
     * @return number of rows inserted
     * @throws SQLException if the statement fails
     * @throws IOException  if reading from {@code data} fails
     */
    public long copyIn(String sql, InputStream data) throws SQLException, IOException {
        checkCopy(sql, "stdin");
        return copyIn(sql, data.readAllBytes());
    }

    /**
     * Loads character data into a table using {@code COPY ... FROM STDIN} and returns the inserted row count.
     * The caller remains responsible for closing {@code data}.
     *
     * @param sql  a {@code COPY ... FROM STDIN} statement
     * @param data reader supplying the copy payload
     * @return number of rows inserted
     * @throws SQLException if the statement fails
     * @throws IOException  if reading from {@code data} fails
     */
    public long copyIn(String sql, Reader data) throws SQLException, IOException {
        checkCopy(sql, "stdin");
        StringWriter text = new StringWriter();
        data.transferTo(text);
        return copyIn(sql, text.toString().getBytes(StandardCharsets.UTF_8));
    }

    private long copyIn(String sql, byte[] data) throws SQLException {
        try (JadeiteStatement st = track(new JadeiteStatement(this))) {
            long count = st.singleCount(st.run(sql, new Wire.Writer().u32(1).value(data).toArray(), null));
            keepWarnings(st);
            return count;
        }
    }

    /**
     * Streams the UTF-8 output of {@code COPY ... TO STDOUT} to {@code out} and returns the exported row count.
     * The caller remains responsible for closing {@code out}.
     *
     * @param sql a {@code COPY ... TO STDOUT} statement
     * @param out destination stream (non-null)
     * @return number of rows exported
     * @throws SQLException if the statement fails
     * @throws IOException  if writing to {@code out} fails
     */
    public long copyOut(String sql, OutputStream out) throws SQLException, IOException {
        Objects.requireNonNull(out, "out");
        checkCopy(sql, "stdout");
        try (JadeiteStatement st = track(new JadeiteStatement(this))) {
            long count = 0;
            st.setFetchSize(16); // kawałek ma ok. 64 KiB
            try (ResultSet rs = st.singleResult(st.run(sql, JadeiteStatement.NO_PARAMS, null))) {
                while (rs.next()) {
                    out.write(rs.getBytes(1));
                    count += rs.getLong(2);
                }
            }
            keepWarnings(st);
            return count;
        }
    }

    /**
     * Streams the output of {@code COPY ... TO STDOUT} as text to {@code out} and returns the exported row count.
     * The caller remains responsible for closing {@code out}.
     *
     * @param sql a {@code COPY ... TO STDOUT} statement
     * @param out destination writer (non-null)
     * @return number of rows exported
     * @throws SQLException if the statement fails
     * @throws IOException  if writing to {@code out} fails
     */
    public long copyOut(String sql, Writer out) throws SQLException, IOException {
        Objects.requireNonNull(out, "out");
        checkCopy(sql, "stdout");
        try (JadeiteStatement st = track(new JadeiteStatement(this))) {
            long count = 0;
            st.setFetchSize(16);
            try (ResultSet rs = st.singleResult(st.run(sql, JadeiteStatement.NO_PARAMS, null))) {
                while (rs.next()) {
                    // kawałek kończy się zawsze na granicy wiersza, więc żaden znak nie jest przecięty
                    out.write(new String(rs.getBytes(1), StandardCharsets.UTF_8));
                    count += rs.getLong(2);
                }
            }
            keepWarnings(st);
            return count;
        }
    }

    // ---- skrypty i pliki pg_dump ----

    /**
     * Imports a SQL script file, aborting on the first error.
     *
     * @param file path to the UTF-8 SQL script or plain-text {@code pg_dump} file
     * @return import summary
     * @throws SQLException if a SQL error occurs
     * @throws IOException  if reading {@code file} fails
     */
    public ImportResult importDump(Path file) throws SQLException, IOException {
        return importDump(file, false);
    }

    /**
     * Imports a UTF-8 SQL script or plain-text {@code pg_dump} file in a single transaction
     * (committed immediately in autocommit mode, or joining the active transaction otherwise).
     * Unsupported privilege/replication statements are skipped and recorded in {@link ImportResult#skipped()}.
     *
     * @param file            path to the SQL script file
     * @param continueOnError if {@code true}, skip failing statements and report them instead of aborting
     * @return import summary
     * @throws SQLException if a SQL error occurs (unless {@code continueOnError} is {@code true})
     * @throws IOException  if reading {@code file} fails
     */
    public ImportResult importDump(Path file, boolean continueOnError) throws SQLException, IOException {
        try (InputStream in = Files.newInputStream(file)) {
            return importDump(in, continueOnError);
        }
    }

    /**
     * Imports a UTF-8 SQL script from an input stream, aborting on the first error.
     * The caller remains responsible for closing {@code script}.
     *
     * @param script input stream containing the SQL script (non-null)
     * @return import summary
     * @throws SQLException if a SQL error occurs
     * @throws IOException  if reading from {@code script} fails
     */
    public ImportResult importDump(InputStream script) throws SQLException, IOException {
        return importDump(script, false);
    }

    /**
     * Imports a UTF-8 SQL script from an input stream (for example a {@code GZIPInputStream}).
     * The caller remains responsible for closing {@code script}.
     *
     * @param script          input stream containing the SQL script (non-null)
     * @param continueOnError if {@code true}, skip failing statements and report them instead of aborting
     * @return import summary
     * @throws SQLException if a SQL error occurs (unless {@code continueOnError} is {@code true})
     * @throws IOException  if reading from {@code script} fails
     */
    public ImportResult importDump(InputStream script, boolean continueOnError) throws SQLException, IOException {
        Objects.requireNonNull(script, "script");
        long h = handle();
        importStep(h, Engine.IMPORT_START, continueOnError, new byte[0]);
        boolean ended = false;
        try {
            byte[] chunk = script.readNBytes(IMPORT_CHUNK);
            while (chunk.length == IMPORT_CHUNK) {
                byte[] next = script.readNBytes(IMPORT_CHUNK);
                importStep(h, Engine.IMPORT_DATA, continueOnError, chunk);
                chunk = next;
            }
            Wire.Reader r = engine.importScript(h, Engine.IMPORT_END, continueOnError, chunk);
            ended = true;
            ImportResult result = ImportResult.read(r);
            warnings = Wire.appendWarnings(warnings, r.readWarnings());
            return result;
        } finally {
            if (!ended) {
                abortImport(h);
            }
        }
    }

    private void importStep(long h, int step, boolean continueOnError, byte[] data) throws SQLException {
        warnings = Wire.appendWarnings(warnings, engine.importScript(h, step, continueOnError, data).readWarnings());
    }

    /** Po błędzie silnika nie ma już czego porzucać; po błędzie odczytu strumienia wycofuje to, co zdążyło się wczytać. */
    private void abortImport(long h) {
        try {
            engine.importScript(h, Engine.IMPORT_ABORT, false, new byte[0]);
        } catch (SQLException ignored) {
            // połączenie jest zerwane, więc silnik wycofa skrypt sam; ważniejszy jest pierwotny wyjątek
        }
    }

    private void checkCopy(String sql, String side) throws SQLException {
        checkOpen();
        List<String> words = SqlText.words(sql);
        if (words.isEmpty() || !words.get(0).equals("copy") || !words.contains(side)) {
            throw new SQLException("the statement must be COPY ... " + (side.equals("stdin") ? "FROM STDIN" : "TO STDOUT"), "42809");
        }
    }

    /** Ostrzeżenia instrukcji, której wywołujący nie widzi, trafiają do połączenia. */
    private void keepWarnings(JadeiteStatement st) throws SQLException {
        SQLWarning w = st.getWarnings();
        if (w != null && warnings != null) {
            warnings.setNextWarning(w);
        } else if (w != null) {
            warnings = w;
        }
    }

    // ---- instrukcje ----

    @Override
    public Statement createStatement() throws SQLException {
        checkOpen();
        return track(new JadeiteStatement(this));
    }

    @Override
    public Statement createStatement(int type, int concurrency) throws SQLException {
        checkResultSet(type, concurrency, ResultSet.HOLD_CURSORS_OVER_COMMIT);
        return scrolling(createStatement(), type);
    }

    @Override
    public Statement createStatement(int type, int concurrency, int holdability) throws SQLException {
        checkResultSet(type, concurrency, holdability);
        return scrolling(createStatement(), type);
    }

    private static <T extends Statement> T scrolling(T statement, int type) throws SQLException {
        statement.unwrap(JadeiteStatement.class).scrollable = type != ResultSet.TYPE_FORWARD_ONLY;
        return statement;
    }

    @Override
    public PreparedStatement prepareStatement(String sql) throws SQLException {
        checkOpen();
        return track(new JadeitePreparedStatement(this, sql, null));
    }

    @Override
    public PreparedStatement prepareStatement(String sql, int type, int concurrency) throws SQLException {
        checkResultSet(type, concurrency, ResultSet.HOLD_CURSORS_OVER_COMMIT);
        return scrolling(prepareStatement(sql), type);
    }

    @Override
    public PreparedStatement prepareStatement(String sql, int type, int concurrency, int holdability) throws SQLException {
        checkResultSet(type, concurrency, holdability);
        return scrolling(prepareStatement(sql), type);
    }

    @Override
    public PreparedStatement prepareStatement(String sql, int autoGeneratedKeys) throws SQLException {
        checkOpen();
        return track(new JadeitePreparedStatement(this, sql, autoGeneratedKeys == Statement.RETURN_GENERATED_KEYS ? new String[0] : null));
    }

    @Override
    public PreparedStatement prepareStatement(String sql, int[] columnIndexes) throws SQLException {
        throw unsupported("Generated keys by column index");
    }

    @Override
    public PreparedStatement prepareStatement(String sql, String[] columnNames) throws SQLException {
        checkOpen();
        return track(new JadeitePreparedStatement(this, sql, columnNames == null ? new String[0] : columnNames.clone()));
    }

    /** Wyniki są tylko do odczytu, a przewijane trzymają wszystkie wiersze w pamięci; zostają ważne po commit (jak w sterowniku PostgreSQL). */
    private void checkResultSet(int type, int concurrency, int holdability) throws SQLException {
        checkOpen();
        if (type != ResultSet.TYPE_FORWARD_ONLY && type != ResultSet.TYPE_SCROLL_INSENSITIVE) {
            throw unsupported("TYPE_SCROLL_SENSITIVE");
        }
        if (concurrency != ResultSet.CONCUR_READ_ONLY) {
            throw unsupported("Updatable result sets");
        }
        if (holdability != ResultSet.HOLD_CURSORS_OVER_COMMIT && holdability != ResultSet.CLOSE_CURSORS_AT_COMMIT) {
            throw new SQLException("invalid holdability " + holdability, "HY092");
        }
    }

    /** Executes a procedure or function call ({@code {call ...}}, {@code {? = call ...}}) or plain SQL. */
    @Override
    public CallableStatement prepareCall(String sql) throws SQLException {
        checkOpen();
        return track(new JadeiteCallableStatement(this, sql));
    }

    @Override
    public CallableStatement prepareCall(String sql, int type, int concurrency) throws SQLException {
        checkResultSet(type, concurrency, ResultSet.HOLD_CURSORS_OVER_COMMIT);
        return scrolling(prepareCall(sql), type);
    }

    @Override
    public CallableStatement prepareCall(String sql, int type, int concurrency, int holdability) throws SQLException {
        checkResultSet(type, concurrency, holdability);
        return scrolling(prepareCall(sql), type);
    }

    @Override
    public String nativeSQL(String sql) throws SQLException {
        checkOpen();
        return sql;
    }

    // ---- transakcje ----

    @Override
    public void setAutoCommit(boolean on) throws SQLException {
        long h = handle();
        if (on && !autoCommit) {
            warnings = Wire.appendWarnings(warnings, engine.commit(h));
        }
        engine.set(h, 1, on ? 1 : 0);
        autoCommit = on;
    }

    /** Koniec wspólnej transakcji kilku instrukcji z jednego tekstu: powrót do autocommit, po błędzie z wycofaniem. */
    void endImplicit(boolean failed) throws SQLException {
        if (closed) {
            return;
        }
        if (failed) {
            engine.rollback(handle());
        }
        setAutoCommit(true);
    }

    @Override
    public boolean getAutoCommit() throws SQLException {
        checkOpen();
        return autoCommit;
    }

    @Override
    public void commit() throws SQLException {
        long h = handle();
        if (autoCommit) {
            throw new SQLException("cannot commit when autoCommit is enabled", "25000");
        }
        warnings = Wire.appendWarnings(warnings, engine.commit(h));
    }

    @Override
    public void rollback() throws SQLException {
        long h = handle();
        if (autoCommit) {
            throw new SQLException("cannot rollback when autoCommit is enabled", "25000");
        }
        engine.rollback(h);
    }

    @Override
    public void setReadOnly(boolean on) throws SQLException {
        engine.set(handle(), 2, on ? 1 : 0);
        readOnly = on;
    }

    @Override
    public boolean isReadOnly() throws SQLException {
        checkOpen();
        return readOnly;
    }

    @Override
    public void setTransactionIsolation(int level) throws SQLException {
        int mode = switch (level) {
            case TRANSACTION_READ_UNCOMMITTED, TRANSACTION_READ_COMMITTED -> 0;
            case TRANSACTION_REPEATABLE_READ, TRANSACTION_SERIALIZABLE -> 1;
            default -> throw new SQLException("invalid transaction isolation level " + level, "HY024");
        };
        engine.set(handle(), 3, mode);
        isolation = level;
    }

    @Override
    public int getTransactionIsolation() throws SQLException {
        checkOpen();
        return isolation;
    }

    // ---- savepointy: SQL jak w PostgreSQL (pgjdbc robi to samo) ----

    private int nextSavepoint;

    @Override
    public Savepoint setSavepoint() throws SQLException {
        JadeiteSavepoint s = new JadeiteSavepoint(nextSavepoint + 1, null);
        savepointCommand("SAVEPOINT ", s);
        nextSavepoint++; // numer tylko dla udanych
        return s;
    }

    @Override
    public Savepoint setSavepoint(String name) throws SQLException {
        if (name == null) {
            throw new SQLException("the savepoint name must not be null", "22004");
        }
        JadeiteSavepoint s = new JadeiteSavepoint(0, name);
        savepointCommand("SAVEPOINT ", s);
        return s;
    }

    @Override
    public void rollback(Savepoint savepoint) throws SQLException {
        savepointCommand("ROLLBACK TO SAVEPOINT ", own(savepoint));
    }

    @Override
    public void releaseSavepoint(Savepoint savepoint) throws SQLException {
        JadeiteSavepoint s = own(savepoint);
        savepointCommand("RELEASE SAVEPOINT ", s);
        s.released = true;
    }

    private static JadeiteSavepoint own(Savepoint savepoint) throws SQLException {
        if (!(savepoint instanceof JadeiteSavepoint s)) {
            throw new SQLException("the savepoint does not come from the Jadeite driver", "3B001");
        }
        if (s.released) {
            throw new SQLException("the savepoint has already been released", "3B001");
        }
        return s;
    }

    private void savepointCommand(String command, JadeiteSavepoint s) throws SQLException {
        checkOpen();
        try (Statement st = createStatement()) {
            st.executeUpdate(command + s.sqlName());
        }
    }

    // ---- zamykanie ----

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        List<JadeiteStatement> open;
        synchronized (statements) {
            open = new ArrayList<>(statements);
            statements.clear();
        }
        for (JadeiteStatement s : open) {
            s.closeQuietly();
        }
        cleanable.clean(); // zamyka uchwyt natywny – trwająca transakcja jest wycofana
    }

    @Override
    public boolean isClosed() {
        return closed;
    }

    @Override
    public void abort(Executor executor) throws SQLException {
        if (executor == null) {
            throw new SQLException("executor is null", "HY009");
        }
        if (closed) {
            return;
        }
        try {
            engine.cancel(handle, 0); // bez tego close() czekałoby na koniec trwającej instrukcji
        } catch (SQLException ignored) {
            // zerwane połączenie z serwerem: i tak je zamykamy
        }
        close();
    }

    @Override
    public boolean isValid(int timeout) throws SQLException {
        if (timeout < 0) {
            throw new SQLException("timeout is negative", "HY092");
        }
        return !closed && engine.ping(handle, (int) Math.min(timeout * 1000L, Integer.MAX_VALUE)); // wbudowana: zawsze true; zdalna: pyta serwer
    }

    // ---- reszta Connection ----

    @Override
    public DatabaseMetaData getMetaData() throws SQLException {
        checkOpen();
        return new JadeiteDatabaseMetaData(this);
    }

    @Override
    public void setCatalog(String catalog) throws SQLException {
        checkOpen(); // jak w PostgreSQL: bez efektu
    }

    @Override
    public String getCatalog() throws SQLException {
        checkOpen();
        return "jadeite";
    }

    @Override
    public void setSchema(String schema) throws SQLException {
        checkOpen();
        String sql = schema == null
                ? "SET search_path = DEFAULT"
                : "SET search_path = \"" + schema.replace("\"", "\"\"") + "\"";
        try (Statement st = createStatement()) {
            st.execute(sql);
        }
    }

    @Override
    public String getSchema() throws SQLException {
        checkOpen();
        try (Statement st = createStatement(); ResultSet rs = st.executeQuery("SELECT current_schema()")) {
            return rs.next() ? rs.getString(1) : null;
        }
    }

    @Override
    public SQLWarning getWarnings() throws SQLException {
        checkOpen();
        return warnings;
    }

    @Override
    public void clearWarnings() throws SQLException {
        checkOpen();
        warnings = null;
    }

    @Override
    public Map<String, Class<?>> getTypeMap() throws SQLException {
        checkOpen();
        return Map.of();
    }

    @Override
    public void setTypeMap(Map<String, Class<?>> map) throws SQLException {
        throw unsupported("Type maps");
    }

    @Override
    public void setHoldability(int holdability) throws SQLException {
        checkResultSet(ResultSet.TYPE_FORWARD_ONLY, ResultSet.CONCUR_READ_ONLY, holdability);
    }

    @Override
    public int getHoldability() throws SQLException {
        checkOpen();
        return ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }

    @Override
    public Clob createClob() throws SQLException {
        checkOpen();
        return new JadeiteClob("");
    }

    @Override
    public Blob createBlob() throws SQLException {
        checkOpen();
        return JadeiteBlob.forConnection(engine, handle);
    }

    @Override
    public NClob createNClob() throws SQLException {
        checkOpen();
        return new JadeiteClob("");
    }

    @Override
    public SQLXML createSQLXML() throws SQLException {
        checkOpen();
        return new JadeiteSQLXML();
    }

    @Override
    public Array createArrayOf(String typeName, Object[] elements) throws SQLException {
        checkOpen();
        if (typeName == null) {
            throw new java.sql.SQLDataException("array element type name must not be null", "22023");
        }
        if (JadeiteArray.parseBuiltinTypeName(typeName) >= 0) {
            return JadeiteArray.create(typeName, elements);
        }
        String textType = JadeiteArray.textTypeName(typeName);
        if (textType != null) {
            return JadeiteArray.createEnum(textType, elements);
        }
        String normalized = typeName.strip();
        while (normalized.endsWith("[]")) {
            normalized = normalized.substring(0, normalized.length() - 2).strip();
        }
        String schema = null;
        String name = normalized;
        int dot = normalized.indexOf('.');
        if (dot >= 0) {
            schema = unquoteIdent(normalized.substring(0, dot).strip());
            name = unquoteIdent(normalized.substring(dot + 1).strip());
        } else {
            name = unquoteIdent(name);
        }
        String sql = schema != null
                ? "SELECT user_defined_type_schema, user_defined_type_name FROM information_schema.user_defined_types"
                        + " WHERE user_defined_type_schema = ? AND user_defined_type_name = ?"
                : "SELECT user_defined_type_schema, user_defined_type_name FROM information_schema.user_defined_types"
                        + " WHERE user_defined_type_name = ?";
        try (PreparedStatement ps = prepareStatement(sql)) {
            ((JadeiteStatement) ps).catalog = true;
            if (schema != null) {
                ps.setString(1, schema);
                ps.setString(2, name);
            } else {
                ps.setString(1, name);
            }
            try (ResultSet rs = ps.executeQuery()) {
                if (rs.next()) {
                    String foundName = schema != null ? schema + "." + rs.getString(2) : rs.getString(2);
                    return JadeiteArray.createEnum(foundName, elements);
                }
            }
        }
        String domSql = schema != null
                ? "SELECT domain_schema, domain_name FROM information_schema.domains"
                        + " WHERE domain_schema = ? AND domain_name = ?"
                : "SELECT domain_schema, domain_name FROM information_schema.domains"
                        + " WHERE domain_name = ?";
        try (PreparedStatement ps = prepareStatement(domSql)) {
            if (schema != null) {
                ps.setString(1, schema);
                ps.setString(2, name);
            } else {
                ps.setString(1, name);
            }
            try (ResultSet rs = ps.executeQuery()) {
                if (rs.next()) {
                    String foundName = schema != null ? schema + "." + rs.getString(2) : rs.getString(2);
                    return JadeiteArray.createEnum(foundName, elements);
                }
            }
        }
        throw new java.sql.SQLDataException("Unable to find server array type for provided name " + typeName + ".", "42704");
    }

    private static String unquoteIdent(String s) {
        if (s.length() >= 2 && s.startsWith("\"") && s.endsWith("\"")) {
            return s.substring(1, s.length() - 1).replace("\"\"", "\"");
        }
        return s.toLowerCase(java.util.Locale.ROOT);
    }

    @Override
    public Struct createStruct(String typeName, Object[] attributes) throws SQLException {
        checkOpen();
        if (typeName == null) {
            throw new java.sql.SQLDataException("struct type name must not be null", "22023");
        }
        return JadeiteStruct.create(typeName, attributes);
    }

    @Override
    public void setClientInfo(String name, String value) throws SQLClientInfoException {
        // brak właściwości klienta – ignorowane, jak nieznane nazwy w sterowniku PostgreSQL
    }

    @Override
    public void setClientInfo(Properties properties) throws SQLClientInfoException {
        // jak wyżej
    }

    @Override
    public String getClientInfo(String name) throws SQLException {
        checkOpen();
        return null;
    }

    @Override
    public Properties getClientInfo() throws SQLException {
        checkOpen();
        return new Properties();
    }

    @Override
    public void setNetworkTimeout(Executor executor, int milliseconds) throws SQLException {
        checkOpen();
        if (milliseconds < 0) {
            throw new SQLException("network timeout is negative", "HY024");
        }
        engine.setNetworkTimeout(milliseconds); // baza wbudowana nie ma sieci, więc tam nic to nie zmienia
    }

    @Override
    public int getNetworkTimeout() throws SQLException {
        checkOpen();
        return engine.networkTimeout();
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
