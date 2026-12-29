package io.github.ashkanpotasu.jadeite;

import java.nio.charset.StandardCharsets;
import java.sql.SQLException;
import java.util.List;

/**
 * Wywołania biblioteki natywnej ({@code jd_call} w {@code ffi/src/lib.rs}).
 *
 * <p>Biblioteka odpowiada tablicą bajtów: bajt 0 + treść albo bajt 1 + błąd. Reszta sterownika pracuje na niej
 * przez {@link Wire.Reader}. Są dwie drogi wołania ({@link NativeCalls}):
 * <ul>
 *   <li>Java 22+: Foreign Function &amp; Memory API, klasa {@code FfmCalls} z {@code src/main/java22}
 *       (w JAR-ze pod {@code META-INF/versions/22});
 *   <li>Java 17–21: JNI, klasa {@link JniCalls}. Także wtedy, gdy ktoś przepakował JAR i zgubił {@code FfmCalls}.
 * </ul>
 */
final class Native {
    // numery funkcji jak w `jd_call` (ffi/src/lib.rs)
    private static final int OPEN = 1;
    private static final int CLOSE = 2;
    private static final int EXECUTE = 3;
    private static final int CANCEL = 4;
    private static final int FETCH = 5;
    private static final int CURSOR_CLOSE = 6;
    private static final int DESCRIBE = 7;
    private static final int COMMIT = 8;
    private static final int ROLLBACK = 9;
    private static final int SET = 10;
    private static final int BACKUP = 11;
    private static final int CHANGE_PASSWORD = 12;
    private static final int CHECKPOINT = 13;
    private static final int STOP_KEEP_ALIVE = 14;
    private static final int INDEXES = 15;
    private static final int LAST_COMMIT = 16;
    private static final int RESTORE = 17;
    private static final int PRUNE_ARCHIVE = 18;
    private static final int EXECUTE_BATCH = 19;
    private static final int IMPORT = 20;
    private static final int NOTIFICATIONS = 21;
    private static final int BLOB_CREATE = 22;
    private static final int BLOB_READ = 23;
    private static final int BLOB_WRITE = 24;
    private static final int BLOB_TRUNCATE = 25;
    private static final int BLOB_CLOSE = 26;
    private static final int RECOVER = 27;

    private static final byte[] NONE = {};

    private static final NativeCalls CALLS = calls();

    private Native() {}

    private static NativeCalls calls() {
        NativeCalls calls = null;
        // `jadeite.native.jni` służy testom i pomiarom: JNI na nowej Javie
        if (Runtime.version().feature() >= 22 && !Boolean.getBoolean("jadeite.native.jni")) {
            try {
                calls = (NativeCalls) Class.forName("io.github.ashkanpotasu.jadeite.FfmCalls").getDeclaredConstructor().newInstance();
            } catch (ClassNotFoundException e) {
                // JAR przepakowany bez `META-INF/versions` albo bez `Multi-Release` w manifeście: zostaje JNI
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException(e);
            }
        }
        if (calls == null) {
            calls = new JniCalls();
        }
        int version = calls.version();
        if (version != Engine.PROTOCOL) {
            throw new IllegalStateException("Jadeite native library speaks protocol " + version + ", the driver expects "
                    + Engine.PROTOCOL + " (the JAR and the native library come from different versions)");
        }
        return calls;
    }

    /** Którą drogą działa sterownik ({@code FfmCalls} albo {@code JniCalls}) – dla testów. */
    static String path() {
        return CALLS.getClass().getSimpleName();
    }

    private static Wire.Reader call(int function, long handle, byte[] first, byte[] second, int a, int b, long c, long d) throws SQLException {
        Wire.Reader r = new Wire.Reader(CALLS.invoke(function, handle, first, second, a, b, c, d));
        if (r.readByte() != 0) {
            throw r.readError();
        }
        return r;
    }

    private static Wire.Reader call(int function, long handle) throws SQLException {
        return call(function, handle, NONE, NONE, 0, 0, 0, 0);
    }

    static Engine.Opened open(String path, byte[] settings) throws SQLException {
        return Engine.Opened.read(call(OPEN, 0, utf8(path), settings, 0, 0, 0, 0));
    }

    static void close(long conn) throws SQLException {
        call(CLOSE, conn);
    }

    /** Wykonuje instrukcję; argumenty jak w {@link Engine#execute}. */
    static Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags, long statement, long timeout)
            throws SQLException {
        return call(EXECUTE, conn, utf8(sql), params, fetch, flags, statement, timeout);
    }

    /** Wykonuje wsad jednym wywołaniem; {@code rows} = zakodowane parametry kolejnych wierszy, razem daleko poniżej 2 GiB. */
    static Wire.Reader executeBatch(long conn, String sql, List<byte[]> rows, long batch, long timeout) throws SQLException {
        int total = 4 + rows.size() * 4;
        for (byte[] r : rows) {
            total += r.length;
        }
        byte[] all = new byte[total];
        putInt(all, 0, rows.size());
        int at = 4;
        for (byte[] r : rows) {
            putInt(all, at, r.length);
            System.arraycopy(r, 0, all, at + 4, r.length);
            at += 4 + r.length;
        }
        return call(EXECUTE_BATCH, conn, utf8(sql), all, 0, 0, batch, timeout);
    }

    private static void putInt(byte[] buf, int at, int v) {
        buf[at] = (byte) v;
        buf[at + 1] = (byte) (v >>> 8);
        buf[at + 2] = (byte) (v >>> 16);
        buf[at + 3] = (byte) (v >>> 24);
    }

    /** Kawałek skryptu ({@code jd_import}); argumenty jak w {@link Engine#importScript}. */
    static Wire.Reader importScript(long conn, int step, boolean continueOnError, byte[] data) throws SQLException {
        return call(IMPORT, conn, data, NONE, step, continueOnError ? 1 : 0, 0, 0);
    }

    /** Przerywa instrukcję połączenia (0 = wszystkie); wolno wołać, gdy inny wątek jest w {@link #execute}. */
    static void cancel(long conn, long statement) throws SQLException {
        call(CANCEL, conn, NONE, NONE, 0, 0, statement, 0);
    }

    static Wire.Reader fetch(long cursor, int fetch) throws SQLException {
        return call(FETCH, cursor, NONE, NONE, fetch, 0, 0, 0);
    }

    static void closeCursor(long cursor) throws SQLException {
        call(CURSOR_CLOSE, cursor);
    }

    static long blobCreate(long conn) throws SQLException {
        return call(BLOB_CREATE, conn).readLong();
    }

    static byte[] blobRead(long conn, long blob, long offset, int len) throws SQLException {
        return call(BLOB_READ, conn, NONE, NONE, len, 0, blob, offset).readBytes();
    }

    static long blobWrite(long conn, long blob, long offset, byte[] data) throws SQLException {
        return call(BLOB_WRITE, conn, data, NONE, 0, 0, blob, offset).readLong();
    }

    static void blobTruncate(long conn, long blob, long newLen) throws SQLException {
        call(BLOB_TRUNCATE, conn, NONE, NONE, 0, 0, blob, newLen);
    }

    static void blobClose(long conn, long blob) throws SQLException {
        call(BLOB_CLOSE, conn, NONE, NONE, 0, 0, blob, 0);
    }

    /** Typy parametrów i kolumny wyniku instrukcji ({@code jd_describe}). */
    static Wire.Reader describe(long conn, String sql, byte[] params) throws SQLException {
        return call(DESCRIBE, conn, utf8(sql), params, 0, 0, 0, 0);
    }

    static Wire.Reader commit(long conn) throws SQLException {
        return call(COMMIT, conn);
    }

    static void rollback(long conn) throws SQLException {
        call(ROLLBACK, conn);
    }

    static void checkpoint(long conn) throws SQLException {
        call(CHECKPOINT, conn);
    }

    static void stopKeepAlive(long conn) throws SQLException {
        call(STOP_KEEP_ALIVE, conn);
    }

    /** Indeksy wszystkich tabel widziane przez połączenie (z jego niezatwierdzonymi zmianami). */
    static List<Engine.Index> indexes(long conn) throws SQLException {
        return Engine.readIndexes(indexesRaw(conn));
    }

    /** Surowa odpowiedź {@code jd_indexes} – dla serwera, który przekazuje ją dalej bez parsowania. */
    static Wire.Reader indexesRaw(long conn) throws SQLException {
        return call(INDEXES, conn);
    }

    /** Ustawienie połączenia: 1 autocommit, 2 tylko do odczytu, 3 izolacja (0 READ COMMITTED, 1 SERIALIZABLE). */
    static void set(long conn, int what, int value) throws SQLException {
        call(SET, conn, NONE, NONE, what, value, 0, 0);
    }

    /** Kopia zapasowa; {@code mode}: 0 to samo szyfrowanie, 1 bez szyfrowania, 2 nowe hasło. */
    static void backup(long conn, String path, int mode, String password) throws SQLException {
        call(BACKUP, conn, utf8(path), password == null ? NONE : utf8(password), mode, 0, 0, 0);
    }

    /** Numer ostatniej zatwierdzonej transakcji. */
    static long lastCommit(long conn) throws SQLException {
        return call(LAST_COMMIT, conn).readLong();
    }

    /** Powiadomienia ({@code jd_notifications}); odpowiedź czyta {@link Engine#readNotifications}. */
    static Wire.Reader notifications(long conn, int wait) throws SQLException {
        return call(NOTIFICATIONS, conn, NONE, NONE, wait, 0, 0, 0);
    }

    /** Odtworzenie bazy ({@code jd_restore}); żądanie zakodowane przez wołającego. */
    static Wire.Reader restore(byte[] request) throws SQLException {
        return call(RESTORE, 0, request, NONE, 0, 0, 0, 0);
    }

    /** Czyszczenie archiwum WAL ({@code jd_prune_archive}); zwraca liczbę usuniętych segmentów. */
    static long pruneArchive(byte[] request) throws SQLException {
        return call(PRUNE_ARCHIVE, 0, request, NONE, 0, 0, 0, 0).readLong();
    }

    /** Odzyskuje dane z uszkodzonego pliku bazy ({@code jd_recover}); żądanie zakodowane przez wołającego. */
    static Wire.Reader recover(byte[] request) throws SQLException {
        return call(RECOVER, 0, request, NONE, 0, 0, 0, 0);
    }

    static void changePassword(long conn, String password) throws SQLException {
        call(CHANGE_PASSWORD, conn, utf8(password), NONE, 0, 0, 0, 0);
    }

    private static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }
}
