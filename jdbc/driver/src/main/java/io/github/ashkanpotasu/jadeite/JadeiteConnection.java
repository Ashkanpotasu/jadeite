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
 * Połączenie z bazą Jadeite. Poza metodami JDBC ma operacje na całej bazie: kopię zapasową online
 * ({@link #backupTo}), zmianę hasła i checkpoint. Dostęp przez {@code connection.unwrap(JadeiteConnection.class)}.
 *
 * <p>Transakcje jak w PostgreSQL (READ COMMITTED): po {@code setAutoCommit(false)} odczyty widzą dane
 * zatwierdzone przed każdą instrukcją, a transakcja pisząca zaczyna się przy pierwszej zmianie danych.
 * Pisarz jest jeden na bazę – drugi czeka do {@code busyTimeout}. SERIALIZABLE i REPEATABLE READ dają pełną
 * serializowalność. Po błędzie każda instrukcja daje 25P02 aż do {@code rollback()}.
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
     * Spójna kopia zapasowa online do nowego pliku (istniejący plik = błąd), z tym samym szyfrowaniem i hasłem.
     * Nie blokuje innych połączeń.
     */
    public void backupTo(Path target) throws SQLException {
        engine.backup(handle(), target.toString(), 0, null);
    }

    /** Kopia zapasowa bez szyfrowania (np. odszyfrowanie bazy przez kopię). */
    public void backupUnencrypted(Path target) throws SQLException {
        engine.backup(handle(), target.toString(), 1, null);
    }

    /** Kopia zapasowa zaszyfrowana nowym kluczem chronionym tym hasłem (zaszyfrowanie bazy albo wymiana klucza). */
    public void backupEncrypted(Path target, String password) throws SQLException {
        Objects.requireNonNull(password, "password");
        engine.backup(handle(), target.toString(), 2, password);
    }

    /** Zmienia hasło zaszyfrowanej bazy (kolejne połączenia podają już nowe). */
    public void changePassword(String password) throws SQLException {
        Objects.requireNonNull(password, "password");
        engine.changePassword(handle(), password);
    }

    /** Przepisuje dziennik WAL do pliku bazy. */
    public void checkpoint() throws SQLException {
        engine.checkpoint(handle());
    }

    /**
     * Wyłącza {@code keepAlive} nazwanej bazy w pamięci ({@code jdbc:jadeite:mem:nazwa}): otwarte połączenia działają dalej,
     * a baza i jej dane znikają po zamknięciu ostatniego. Bez {@code keepAlive} nic nie zmienia. Nowe połączenie z
     * {@code keepAlive=true} włącza je z powrotem – przy puli z tym kluczem w adresie trzeba ją potem zamknąć.
     */
    public void stopKeepAlive() throws SQLException {
        engine.stopKeepAlive(handle());
    }

    /**
     * Numer ostatniej zatwierdzonej transakcji (rośnie o 1 z każdym commitem, który coś zmienił). Służy jako cel
     * odtwarzania: {@link RestoreTarget#commit(long)}. Punkt przywracania tworzy SQL
     * {@code SELECT pg_create_restore_point('nazwa')}.
     */
    public long lastCommit() throws SQLException {
        return engine.lastCommit(handle());
    }

    // ---- LISTEN / NOTIFY ----

    /**
     * Powiadomienia, które przyszły od ostatniego wywołania na kanały wybrane przez {@code LISTEN kanał}, od najstarszego. Nie czeka:
     * gdy nic nie przyszło, zwraca pustą listę.
     */
    public List<JadeiteNotification> getNotifications() throws SQLException {
        return engine.notifications(handle(), 0);
    }

    /**
     * Jak {@link #getNotifications()}, ale gdy nic nie przyszło, czeka na pierwsze powiadomienie najwyżej {@code timeoutMillis}
     * milisekund; po tym czasie zwraca pustą listę. {@code 0} = bez limitu, wartość ujemna = bez czekania (jak w sterowniku PostgreSQL).
     *
     * <p>Powiadomienia przychodzą tylko między transakcjami: przy {@code setAutoCommit(false)} samo {@code LISTEN} też wymaga
     * {@code commit()}. Do słuchania najlepiej mieć osobne połączenie i wątek, który woła tę metodę w pętli; połączenie z puli wróci do niej
     * nadal słuchając (kończy to {@code UNLISTEN *}). Zamknięcie połączenia z innego wątku przerywa czekanie błędem 08003, a przerwanie
     * wątku ({@link Thread#interrupt()}) kończy je pustą listą i zostawia znacznik przerwania.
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
     * Wczytuje dane instrukcją {@code COPY tabela FROM STDIN}, np. {@code COPY osoby FROM STDIN (FORMAT csv, HEADER)}, i zwraca liczbę
     * wstawionych wierszy. Dane w UTF-8; są czytane do końca strumienia i trzymane w pamięci, a strumienia ta metoda nie zamyka.
     * Duży plik lepiej wczytać przez {@code COPY tabela FROM 'plik'}, bo wtedy silnik czyta go po kawałku.
     */
    public long copyIn(String sql, InputStream data) throws SQLException, IOException {
        checkCopy(sql, "stdin");
        return copyIn(sql, data.readAllBytes());
    }

    /** Jak {@link #copyIn(String, InputStream)}, z danymi jako tekst. */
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
     * Zapisuje wynik {@code COPY ... TO STDOUT} do strumienia (UTF-8) i zwraca liczbę wierszy. Dane idą kawałkami, więc rozmiar wyniku
     * nie ma znaczenia; strumienia ta metoda nie zamyka.
     */
    public long copyOut(String sql, OutputStream out) throws SQLException, IOException {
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

    /** Jak {@link #copyOut(String, OutputStream)}, z wynikiem jako tekst. */
    public long copyOut(String sql, Writer out) throws SQLException, IOException {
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

    /** Wczytuje plik jak {@link #importDump(Path, boolean)}, przerywając przy pierwszym błędzie. */
    public ImportResult importDump(Path file) throws SQLException, IOException {
        return importDump(file, false);
    }

    /**
     * Wczytuje plik z {@code pg_dump} (zwykły format, czyli tekst SQL w UTF-8) albo inny skrypt SQL. Plik czyta sterownik, więc działa to
     * także przez serwer. Całość jest jedną transakcją: w autocommit zatwierdzaną na końcu, inaczej częścią bieżącej.
     *
     * <p>Błąd wycofuje wszystko, a wyjątek podaje linię skryptu. Z {@code continueOnError} instrukcja, która się nie udała, jest
     * pomijana i trafia do {@link ImportResult#skipped()}. Uprawnienia ({@code GRANT}, polityki) są pomijane zawsze, bo Jadeite nie ma ról.
     */
    public ImportResult importDump(Path file, boolean continueOnError) throws SQLException, IOException {
        try (InputStream in = Files.newInputStream(file)) {
            return importDump(in, continueOnError);
        }
    }

    /** Jak {@link #importDump(Path, boolean)}, ze strumienia (np. {@code GZIPInputStream}); ta metoda go nie zamyka. */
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

    /** Wywołanie procedury lub funkcji ({@code {call ...}}, {@code {? = call ...}}) oraz zwykły SQL (jak w Liquibase). */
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
        if (iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("not a wrapper for " + iface.getName(), "HY000");
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface.isInstance(this);
    }
}
