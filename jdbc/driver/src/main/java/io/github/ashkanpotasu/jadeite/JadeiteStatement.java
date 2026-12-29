package io.github.ashkanpotasu.jadeite;

import java.sql.BatchUpdateException;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.Statement;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Deque;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.atomic.AtomicLong;

/** Instrukcja bez parametrów; podstawa dla {@link JadeitePreparedStatement}. */
class JadeiteStatement implements Statement {
    /** Domyślna porcja wierszy pobieranych naraz z biblioteki natywnej. */
    static final int DEFAULT_FETCH = 256;
    static final byte[] NO_PARAMS = new byte[4];

    final JadeiteConnection conn;
    private static final AtomicLong IDS = new AtomicLong();
    /** Numer, pod którym silnik zna instrukcję przy {@link #cancel()}. */
    private final long id = IDS.incrementAndGet();
    /** Numer trwającego wsadu ({@link Engine#executeBatch}), nowy dla każdego; 0 = nie trwa. */
    volatile long batchId;
    private volatile boolean closed; // cancel() przychodzi z innego wątku
    /** Trwa wsad; {@code cancel()} między jego instrukcjami nie ma czego przerwać w silniku, więc zostawia znak. */
    volatile boolean inBatch; // czyta też CancelTest
    private volatile boolean cancelled;
    private JadeiteResultSet current;
    long updateCount = -1; // ustawia też JadeitePreparedStatement (wsad jednym wywołaniem)
    private JadeiteResultSet generatedKeys;
    /** Wyniki dalszych instrukcji z tekstu, w którym było ich kilka (po kolei dla {@link #getMoreResults()}). */
    private final Deque<Result> pending = new ArrayDeque<>();
    private SQLWarning warnings;
    private boolean keepWarnings;
    private int maxRows;
    private int fetchSize;
    /** Zapytanie {@link JadeiteDatabaseMetaData} (flaga {@link Engine#CATALOG}). */
    boolean catalog;
    int queryTimeout;
    /** Wyniki {@code TYPE_SCROLL_INSENSITIVE}. */
    boolean scrollable;
    private boolean closeOnCompletion;
    private final List<String> batch = new ArrayList<>();

    JadeiteStatement(JadeiteConnection conn) {
        this.conn = conn;
    }

    /** Wynik jednej instrukcji: wiersze albo ({@code rows == null}) liczba zmienionych wierszy. */
    private record Result(JadeiteResultSet rows, long count) {}

    void checkOpen() throws SQLException {
        if (closed) {
            throw new SQLException("the statement is closed", "HY010");
        }
        conn.checkOpen();
    }

    /**
     * Wykonuje tekst SQL (już z {@code $n}). {@code returning}: {@code null} = bez kluczy generowanych,
     * pusta tablica = wszystkie kolumny, inaczej te kolumny. Zwraca {@code true}, gdy wynikiem są wiersze.
     */
    boolean run(String sql, byte[] params, String[] returning) throws SQLException {
        checkOpen();
        closeResults();
        if (!keepWarnings) {
            warnings = null;
        }
        String text = returning == null ? sql : withReturning(sql, returning);
        boolean keysOnly = returning != null && !text.equals(sql);
        int flags = (catalog ? Engine.CATALOG : 0) | (inBatch && cancelled ? Engine.CANCELLED : 0);
        Wire.Reader r = conn.engine().execute(conn.handle(), text, params, fetchSize > 0 ? fetchSize : DEFAULT_FETCH, flags, id, queryTimeout * 1000L);
        if (r.readByte() == 0) {
            updateCount = r.readLong();
            addWarnings(r.readWarnings());
            return false;
        }
        JadeiteResultSet rs = new JadeiteResultSet(this, r, keysOnly ? 0 : maxRows);
        if (keysOnly) {
            // dopisane RETURNING: wiersze to klucze, a wynik instrukcji to liczba zmienionych wierszy
            rs.loadAll();
            generatedKeys = rs;
            updateCount = rs.rowCount();
            return false;
        }
        if (scrollable) {
            rs.makeScrollable();
        }
        current = rs;
        return true;
    }

    /**
     * Wykonuje instrukcje z jednego tekstu po kolei, jak pgjdbc: w autocommit w jednej wspólnej transakcji (błąd cofa wszystkie), a poza nim
     * w bieżącej. Wyniki są zbierane w pamięci; pierwszy staje się bieżącym. Zwraca {@code true}, gdy są nim wiersze.
     */
    boolean runAll(int size, BatchStep step) throws SQLException {
        checkOpen();
        closeResults();
        boolean own = conn.getAutoCommit();
        boolean nested = inBatch; // tekst z kilkoma instrukcjami może być jedną pozycją wsadu
        List<Result> results = new ArrayList<>();
        JadeiteResultSet keys = null;
        if (!nested) {
            warnings = null;
            cancelled = false;
        }
        boolean kept = keepWarnings;
        keepWarnings = true;
        inBatch = true;
        if (own) {
            conn.setAutoCommit(false);
        }
        Throwable failure = null;
        try {
            for (int i = 0; i < size; i++) {
                step.run(i);
                if (current != null) {
                    current.keepInMemory();
                }
                results.add(new Result(current, updateCount));
                current = null; // żeby następna instrukcja go nie zamknęła
                if (keys == null) {
                    keys = generatedKeys;
                    generatedKeys = null;
                }
            }
            if (own) {
                conn.commit();
            }
        } catch (SQLException | RuntimeException | Error e) {
            failure = e;
            throw e;
        } finally {
            inBatch = nested;
            keepWarnings = kept;
            if (failure == null) {
                if (own) {
                    conn.endImplicit(false);
                }
            } else {
                cleanUp(own, failure);
            }
        }
        generatedKeys = keys;
        pending.addAll(results);
        return nextResult();
    }

    /** Sprzątanie po błędzie w {@link #runAll}: gdy samo się nie uda (np. zerwane połączenie), nie zasłania pierwotnego błędu. */
    private void cleanUp(boolean own, Throwable failure) {
        try {
            closeResults();
            if (own) {
                conn.endImplicit(true);
            }
        } catch (SQLException | RuntimeException e) {
            if (e != failure) {
                failure.addSuppressed(e);
            }
        }
    }

    private boolean nextResult() {
        Result r = pending.poll();
        current = r == null ? null : r.rows();
        updateCount = r == null || r.rows() != null ? -1 : r.count();
        return current != null;
    }

    /** Wykonuje tekst, w którym może być kilka instrukcji. */
    private boolean runText(String sql, String[] returning) throws SQLException {
        List<String> parts = SqlText.split(sql);
        if (parts.size() < 2) {
            return run(sql, NO_PARAMS, returning);
        }
        return runAll(parts.size(), i -> run(parts.get(i), NO_PARAMS, returning) ? 1 : 0);
    }

    /** Po {@code executeQuery}: wynik ma być jeden i mają nim być wiersze. */
    ResultSet singleResult(boolean rows) throws SQLException {
        if (!rows) {
            closeResults();
            throw noRows();
        }
        if (!pending.isEmpty()) {
            closeResults();
            throw new SQLException("Multiple ResultSets were returned by the query.", "0100E");
        }
        return current;
    }

    /** Po {@code executeUpdate}: żadna instrukcja nie może dać wierszy; wynik to liczba z pierwszej. */
    long singleCount(boolean rows) throws SQLException {
        if (rows || pending.stream().anyMatch(r -> r.rows() != null)) {
            closeResults();
            throw unexpectedRows();
        }
        return updateCount;
    }

    private static final Set<String> RETURNABLE = Set.of("insert", "update", "delete");

    /** Dopisuje {@code RETURNING} do INSERT/UPDATE/DELETE, które go jeszcze nie mają (jak sterownik PostgreSQL). */
    static String withReturning(String sql, String[] columns) {
        List<String> words = SqlText.words(sql);
        if (!changesData(words) || words.contains("returning")) {
            return sql;
        }
        // przed końcowymi komentarzami i średnikami (za `-- ...` RETURNING trafiłby do komentarza)
        return sql.substring(0, SqlText.codeEnd(sql)) + " RETURNING " + (columns.length == 0 ? "*"
                : String.join(", ", Arrays.stream(columns).map(JadeiteStatement::returned).toList()));
    }

    /**
     * Nazwa kolumny z {@code prepareStatement(sql, new String[] {...})}. W cudzysłowie, bo może być słowem kluczowym ({@code user}) albo mieć
     * wielkie litery ({@code "userId"}); sterownik PostgreSQL robi tak samo. Same wielkie litery ({@code ID}) to zwykła nazwa zapisana inaczej.
     */
    private static String returned(String column) {
        String name = column.strip();
        if (name.startsWith("\"") || name.equals("*")) {
            return name;
        }
        String plain = name.equals(name.toUpperCase(Locale.ROOT)) ? name.toLowerCase(Locale.ROOT) : name;
        return '"' + plain.replace("\"", "\"\"") + '"';
    }

    /** INSERT, UPDATE albo DELETE, także za listą {@code WITH} (jej zapytania stoją w nawiasach). */
    private static boolean changesData(List<String> words) {
        if (words.isEmpty() || !words.get(0).equals("with")) {
            return !words.isEmpty() && RETURNABLE.contains(words.get(0));
        }
        for (int i = 1; i < words.size(); i++) {
            String word = words.get(i);
            boolean name = i + 1 < words.size() && words.get(i + 1).equals("as"); // zapytanie nazwane np. "update"
            if (!name && (RETURNABLE.contains(word) || word.equals("select") || word.equals("values") || word.equals("merge"))) {
                return RETURNABLE.contains(word);
            }
        }
        return false;
    }

    void closeResults() throws SQLException {
        for (Result r : pending) {
            if (r.rows() != null) {
                r.rows().closeQuietly();
            }
        }
        pending.clear();
        if (current != null) {
            current.closeQuietly();
            current = null;
        }
        if (generatedKeys != null) {
            generatedKeys.closeQuietly();
            generatedKeys = null;
        }
        updateCount = -1;
    }

    /** Zamyka bieżący wynik bez uruchamiania {@code closeOnCompletion} (wewnętrzne przechwycenie parametrów {@code OUT}). */
    void detachAndCloseResults() {
        for (Result r : pending) {
            if (r.rows() != null) {
                r.rows().closeQuietly();
            }
        }
        pending.clear();
        if (current != null) {
            JadeiteResultSet rs = current;
            current = null;
            rs.closeQuietly();
        }
        if (generatedKeys != null) {
            generatedKeys.closeQuietly();
            generatedKeys = null;
        }
        updateCount = -1;
    }

    /** Wywoływane przez wynik przy zamknięciu (dla {@code closeOnCompletion}). */
    void resultClosed(JadeiteResultSet rs) {
        if (rs == current && closeOnCompletion && pending.isEmpty()) {
            closeQuietly();
        }
    }

    void closeQuietly() {
        try {
            close();
        } catch (SQLException ignored) {
            // zamknięcie wyników nie zgłasza błędów, które dałoby się obsłużyć
        }
    }

    static SQLException noRows() {
        return new SQLException("No results were returned by the query.", "02000");
    }

    static SQLException unexpectedRows() {
        return new SQLException("A result was returned when none was expected.", "0100E");
    }

    // ---- Statement ----

    @Override
    public ResultSet executeQuery(String sql) throws SQLException {
        return singleResult(runText(sql, null));
    }

    @Override
    public int executeUpdate(String sql) throws SQLException {
        return (int) Math.min(executeLargeUpdate(sql), Integer.MAX_VALUE);
    }

    @Override
    public long executeLargeUpdate(String sql) throws SQLException {
        return singleCount(runText(sql, null));
    }

    @Override
    public boolean execute(String sql) throws SQLException {
        return runText(sql, null);
    }

    @Override
    public int executeUpdate(String sql, int autoGeneratedKeys) throws SQLException {
        return (int) Math.min(executeLargeUpdate(sql, autoGeneratedKeys), Integer.MAX_VALUE);
    }

    @Override
    public long executeLargeUpdate(String sql, int autoGeneratedKeys) throws SQLException {
        if (autoGeneratedKeys != RETURN_GENERATED_KEYS) {
            return executeLargeUpdate(sql);
        }
        return executeLargeUpdate(sql, new String[0]);
    }

    @Override
    public int executeUpdate(String sql, int[] columnIndexes) throws SQLException {
        throw JadeiteConnection.unsupported("Generated keys by column index");
    }

    @Override
    public long executeLargeUpdate(String sql, int[] columnIndexes) throws SQLException {
        throw JadeiteConnection.unsupported("Generated keys by column index");
    }

    @Override
    public int executeUpdate(String sql, String[] columnNames) throws SQLException {
        return (int) Math.min(executeLargeUpdate(sql, columnNames), Integer.MAX_VALUE);
    }

    @Override
    public long executeLargeUpdate(String sql, String[] columnNames) throws SQLException {
        return singleCount(runText(sql, columnNames == null ? new String[0] : columnNames));
    }

    @Override
    public boolean execute(String sql, int autoGeneratedKeys) throws SQLException {
        return runText(sql, autoGeneratedKeys == RETURN_GENERATED_KEYS ? new String[0] : null);
    }

    @Override
    public boolean execute(String sql, int[] columnIndexes) throws SQLException {
        throw JadeiteConnection.unsupported("Generated keys by column index");
    }

    @Override
    public boolean execute(String sql, String[] columnNames) throws SQLException {
        return runText(sql, columnNames == null ? new String[0] : columnNames);
    }

    @Override
    public ResultSet getResultSet() throws SQLException {
        checkOpen();
        return current;
    }

    @Override
    public int getUpdateCount() throws SQLException {
        checkOpen();
        return (int) Math.min(updateCount, Integer.MAX_VALUE);
    }

    @Override
    public long getLargeUpdateCount() throws SQLException {
        checkOpen();
        return updateCount;
    }

    @Override
    public boolean getMoreResults() throws SQLException {
        return getMoreResults(CLOSE_CURRENT_RESULT);
    }

    /** Następny wynik jest tylko wtedy, gdy w tekście było kilka instrukcji. */
    @Override
    public boolean getMoreResults(int what) throws SQLException {
        checkOpen();
        JadeiteResultSet old = current;
        boolean rows = nextResult(); // najpierw następny: zamknięcie ostatniego może zamknąć instrukcję
        if (old != null && what != KEEP_CURRENT_RESULT) {
            old.closeQuietly();
        }
        return rows;
    }

    @Override
    public ResultSet getGeneratedKeys() throws SQLException {
        checkOpen();
        if (generatedKeys == null) {
            generatedKeys = JadeiteResultSet.empty(this);
        }
        return generatedKeys;
    }

    // ---- wsady ----

    @Override
    public void addBatch(String sql) throws SQLException {
        checkOpen();
        batch.add(sql);
    }

    @Override
    public void clearBatch() throws SQLException {
        checkOpen();
        batch.clear();
    }

    @Override
    public int[] executeBatch() throws SQLException {
        long[] counts = executeLargeBatch();
        int[] out = new int[counts.length];
        for (int i = 0; i < counts.length; i++) {
            out[i] = (int) Math.min(counts[i], Integer.MAX_VALUE);
        }
        return out;
    }

    @Override
    public long[] executeLargeBatch() throws SQLException {
        checkOpen();
        List<String> todo = new ArrayList<>(batch);
        batch.clear();
        return runBatch(todo.size(), i -> executeLargeUpdate(todo.get(i)));
    }

    /** Jedna instrukcja wsadu; zwraca liczbę zmienionych wierszy. */
    interface BatchStep {
        long run(int i) throws SQLException;
    }

    void addWarnings(List<Wire.Warning> list) {
        if (!list.isEmpty()) {
            warnings = Wire.appendWarnings(warnings, list);
        }
    }

    /** Wykonuje wsad do pierwszego błędu. {@code cancel()} przerywa cały wsad, limit czasu liczy się dla każdej instrukcji osobno. */
    long[] runBatch(int size, BatchStep step) throws SQLException {
        long[] counts = new long[size];
        JadeiteResultSet keys = null; // klucze ze wszystkich instrukcji wsadu, jak w pgjdbc
        warnings = null;
        keepWarnings = true;
        cancelled = false;
        inBatch = true;
        try {
            for (int i = 0; i < size; i++) {
                try {
                    counts[i] = step.run(i);
                    if (keys == null) {
                        keys = generatedKeys;
                    } else if (generatedKeys != null) {
                        keys.append(generatedKeys);
                    }
                    generatedKeys = null; // następna instrukcja zamknęłaby je
                } catch (SQLException e) {
                    if (keys != null) {
                        keys.closeQuietly();
                    }
                    throw batchFailure(e, Arrays.copyOf(counts, i));
                }
            }
        } finally {
            inBatch = false;
            keepWarnings = false;
        }
        generatedKeys = keys;
        return counts;
    }

    /** Początek wsadu wykonywanego przez {@link Engine#executeBatch}. */
    void beginBatch() {
        warnings = null;
        keepWarnings = true;
        cancelled = false;
        batchId = IDS.incrementAndGet(); // przed inBatch: kto widzi trwający wsad, ma już jego numer
        inBatch = true;
    }

    void endBatch() {
        inBatch = false;
        keepWarnings = false;
        batchId = 0;
    }

    static BatchUpdateException batchFailure(SQLException e, long[] done) {
        int[] small = new int[done.length];
        for (int i = 0; i < done.length; i++) {
            small[i] = (int) Math.min(done[i], Integer.MAX_VALUE);
        }
        BatchUpdateException b = new BatchUpdateException(e.getMessage(), e.getSQLState(), 0, small, e);
        b.setNextException(e);
        return b;
    }

    // ---- ustawienia ----

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        closeResults();
        conn.forget(this);
    }

    @Override
    public boolean isClosed() {
        return closed;
    }

    @Override
    public int getMaxFieldSize() throws SQLException {
        checkOpen();
        return 0;
    }

    @Override
    public void setMaxFieldSize(int max) throws SQLException {
        checkOpen();
        if (max < 0) {
            throw new SQLException("max field size is negative", "HY024");
        }
    }

    @Override
    public int getMaxRows() throws SQLException {
        checkOpen();
        return maxRows;
    }

    @Override
    public void setMaxRows(int max) throws SQLException {
        checkOpen();
        if (max < 0) {
            throw new SQLException("max rows is negative", "HY024");
        }
        maxRows = max;
    }

    @Override
    public long getLargeMaxRows() throws SQLException {
        return getMaxRows();
    }

    @Override
    public void setLargeMaxRows(long max) throws SQLException {
        setMaxRows((int) Math.min(max, Integer.MAX_VALUE));
    }

    @Override
    public void setEscapeProcessing(boolean enable) throws SQLException {
        checkOpen(); // sekwencje {fn ...} nie są przetwarzane
    }

    @Override
    public int getQueryTimeout() throws SQLException {
        checkOpen();
        return queryTimeout;
    }

    /** Limit czasu pracy silnika nad instrukcją razem z czytaniem jej wyniku (0 = bez); po nim {@link java.sql.SQLTimeoutException}. */
    @Override
    public void setQueryTimeout(int seconds) throws SQLException {
        checkOpen();
        if (seconds < 0) {
            throw new SQLException("query timeout is negative", "HY024");
        }
        queryTimeout = seconds;
    }

    /**
     * Przerywa z innego wątku instrukcję, która trwa (albo ma niedoczytany wynik) – dostanie ona błąd 57014. Wraca od razu,
     * a gdy nic nie trwa, nic nie robi. W transakcji potrzebny jest potem {@code rollback()}, jak po każdym błędzie.
     */
    @Override
    public void cancel() throws SQLException {
        checkOpen();
        cancelled = true;
        conn.engine().cancel(conn.handle(), id);
        long batch = batchId;
        if (batch != 0) {
            conn.engine().cancel(conn.handle(), batch);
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
    public void setCursorName(String name) throws SQLException {
        throw JadeiteConnection.unsupported("Named cursors");
    }

    @Override
    public void setFetchDirection(int direction) throws SQLException {
        checkOpen();
        if (direction != ResultSet.FETCH_FORWARD) {
            throw JadeiteConnection.unsupported("Fetch directions other than FETCH_FORWARD");
        }
    }

    @Override
    public int getFetchDirection() throws SQLException {
        checkOpen();
        return ResultSet.FETCH_FORWARD;
    }

    @Override
    public void setFetchSize(int rows) throws SQLException {
        checkOpen();
        if (rows < 0) {
            throw new SQLException("fetch size is negative", "HY024");
        }
        fetchSize = rows;
    }

    @Override
    public int getFetchSize() throws SQLException {
        checkOpen();
        return fetchSize;
    }

    @Override
    public int getResultSetConcurrency() throws SQLException {
        checkOpen();
        return ResultSet.CONCUR_READ_ONLY;
    }

    @Override
    public int getResultSetType() throws SQLException {
        checkOpen();
        return scrollable ? ResultSet.TYPE_SCROLL_INSENSITIVE : ResultSet.TYPE_FORWARD_ONLY;
    }

    @Override
    public int getResultSetHoldability() throws SQLException {
        checkOpen();
        return ResultSet.HOLD_CURSORS_OVER_COMMIT;
    }

    @Override
    public Connection getConnection() throws SQLException {
        checkOpen();
        return conn;
    }

    @Override
    public void setPoolable(boolean poolable) throws SQLException {
        checkOpen();
    }

    @Override
    public boolean isPoolable() throws SQLException {
        checkOpen();
        return false;
    }

    @Override
    public void closeOnCompletion() throws SQLException {
        checkOpen();
        closeOnCompletion = true;
    }

    @Override
    public boolean isCloseOnCompletion() throws SQLException {
        checkOpen();
        return closeOnCompletion;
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
