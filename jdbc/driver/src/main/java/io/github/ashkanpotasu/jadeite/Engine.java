package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Consumer;

/**
 * Silnik, z którym rozmawia sterownik: lokalny ({@link LocalEngine}, biblioteka natywna – tryb wbudowany)
 * albo zdalny (połączenie TCP z serwerem – tryb serwerowy). Odpowiedzi mają format {@link Wire},
 * ten sam co bufory biblioteki natywnej, więc kodowanie wartości i błędów jest wspólne dla obu trybów.
 */
interface Engine {
    /** Wersja protokołu – musi być równa {@code PROTOCOL} w {@code ffi/src/lib.rs} (biblioteka natywna i TCP). */
    int PROTOCOL = 29;

    /** Flaga {@link #execute}: zapytanie {@code DatabaseMetaData} (widoki zmaterializowane w {@code information_schema}). */
    int CATALOG = 1;

    /** Flaga {@link #execute}: instrukcję anulowano, zanim ruszyła ({@code cancel()} między instrukcjami wsadu). */
    int CANCELLED = 2;

    // Rodzaje komunikatów TCP (klient → serwer); odpowiedź ma postać bufora biblioteki natywnej: [status][treść].
    int HANDSHAKE = 0, OPEN = 1, CLOSE = 2, EXECUTE = 3, FETCH = 4, CURSOR_CLOSE = 5, COMMIT = 6, ROLLBACK = 7,
            SET = 8, BACKUP = 9, CHANGE_PASSWORD = 10, CHECKPOINT = 11, LAST_COMMIT = 12, INDEXES = 13, PING = 14, CANCEL = 15, DESCRIBE = 16,
            STOP_KEEP_ALIVE = 17, IMPORT = 18, NOTIFICATIONS = 19,
            BLOB_CREATE = 20, BLOB_READ = 21, BLOB_WRITE = 22, BLOB_TRUNCATE = 23, BLOB_CLOSE = 24;

    // Kroki wczytywania skryptu (`importScript`)
    int IMPORT_START = 0, IMPORT_DATA = 1, IMPORT_END = 2, IMPORT_ABORT = 3;

    /** Długość klucza anulowania, który serwer nadaje połączeniu w odpowiedzi na {@link #HANDSHAKE}. */
    int CANCEL_KEY = 16;

    Opened open(String path, byte[] settings) throws SQLException;

    /** Otwarte połączenie: uchwyt i rola, do której należy. */
    record Opened(long handle, String user) {
        static Opened read(Wire.Reader r) {
            return new Opened(r.readLong(), r.readString());
        }
    }


    void close(long conn) throws SQLException;

    /**
     * Wykonuje instrukcję; {@code flags}: {@link #CATALOG}, {@link #CANCELLED}. {@code statement}: numer dla {@link #cancel}
     * (niezerowy), {@code timeout}: limit czasu w milisekundach (0 = bez), wspólny dla wykonania i czytania wyniku.
     */
    Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags, long statement, long timeout) throws SQLException;

    /** Czy silnik ma {@link #executeBatch} (tylko lokalny); bez tego wiersze wsadu idą pojedynczo przez {@link #execute}. */
    default boolean hasBatches() {
        return false;
    }

    /**
     * Wykonuje część wsadu jednakowych instrukcji jednym wywołaniem. {@code rows}: zakodowane parametry kolejnych wierszy; liczby
     * zmienionych wierszy trafiają do {@code counts} od miejsca {@code at}. Błąd wiersza to {@link java.sql.BatchUpdateException}
     * z liczbami wszystkich wierszy wykonanych przed nim. {@code batch}: numer użyty tylko dla tego wsadu – dzięki temu
     * {@link #cancel} wysłany tuż przed wywołaniem też je przerwie.
     */
    default void executeBatch(long conn, String sql, List<byte[]> rows, long batch, long timeout, long[] counts, int at,
            Consumer<List<Wire.Warning>> onWarnings) throws SQLException {
        throw new UnsupportedOperationException();
    }

    /**
     * Skrypt SQL po kawałku, w jednej transakcji: {@link #IMPORT_START} (tu liczy się {@code continueOnError}), dowolnie wiele
     * {@link #IMPORT_DATA} i {@link #IMPORT_END} albo {@link #IMPORT_ABORT}. Odpowiedź to ostrzeżenia, a po {@link #IMPORT_END} najpierw raport.
     */
    Wire.Reader importScript(long conn, int step, boolean continueOnError, byte[] data) throws SQLException;

    /**
     * Przerywa instrukcję (0 = wszystkie instrukcje połączenia), która trwa albo ma niedoczytany wynik; inaczej nic nie robi.
     * Nie czeka na jej koniec. Jedyna metoda, którą wolno wołać z innego wątku w trakcie pozostałych.
     */
    void cancel(long conn, long statement) throws SQLException;

    /**
     * Typy parametrów i kolumny wyniku instrukcji bez jej wykonania. {@code params} jak w {@link #execute},
     * {@code null} = wartości jeszcze nie ustawiono.
     */
    Description describe(long conn, String sql, byte[] params) throws SQLException;

    Wire.Reader fetch(long cursor, int fetch) throws SQLException;

    void closeCursor(long cursor) throws SQLException;

    /** Strumieniowy BLOB (protokół 28): tworzy zapisywalny uchwyt przypisany do połączenia. */
    long blobCreate(long conn) throws SQLException;

    /** Odczytuje do {@code len} bajtów (najwyżej 4 MiB) od {@code offset}. */
    byte[] blobRead(long conn, long blob, long offset, int len) throws SQLException;

    /** Zapisuje {@code data} od {@code offset} i zwraca nową długość BLOB-a. */
    long blobWrite(long conn, long blob, long offset, byte[] data) throws SQLException;

    /** Przycina zapisywalny BLOB do {@code newLen}. */
    void blobTruncate(long conn, long blob, long newLen) throws SQLException;

    /** Zamyka uchwyt strumieniowego BLOB-a. */
    void blobClose(long conn, long blob) throws SQLException;

    List<Wire.Warning> commit(long conn) throws SQLException;

    void rollback(long conn) throws SQLException;

    /** Ustawienie połączenia: 1 autocommit, 2 tylko do odczytu, 3 izolacja (0 READ COMMITTED, 1 SERIALIZABLE). */
    void set(long conn, int what, int value) throws SQLException;

    /** Kopia zapasowa; {@code mode}: 0 to samo szyfrowanie, 1 bez szyfrowania, 2 nowe hasło. */
    void backup(long conn, String path, int mode, String password) throws SQLException;

    void changePassword(long conn, String password) throws SQLException;

    void checkpoint(long conn) throws SQLException;

    /** Wyłącza {@code keepAlive} nazwanej bazy w pamięci. */
    void stopKeepAlive(long conn) throws SQLException;

    /** Numer ostatniej zatwierdzonej transakcji. */
    long lastCommit(long conn) throws SQLException;

    /**
     * Powiadomienia z kanałów, których połączenie słucha; gdy żadnego nie ma, czeka najwyżej {@code wait} milisekund. Silnik zdalny
     * może wrócić wcześniej, z pustą listą.
     */
    List<JadeiteNotification> notifications(long conn, int wait) throws SQLException;

    /** Czyta odpowiedź {@code jd_notifications}. */
    static List<JadeiteNotification> readNotifications(Wire.Reader r) {
        int n = r.readInt();
        if (n < 0 || n > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        List<JadeiteNotification> list = new ArrayList<>(n);
        for (int i = 0; i < n; i++) {
            list.add(new JadeiteNotification(r.readString(), r.readString()));
        }
        return java.util.Collections.unmodifiableList(list);
    }

    /** Indeksy wszystkich tabel widziane przez połączenie (z jego niezatwierdzonymi zmianami). */
    List<Index> indexes(long conn) throws SQLException;

    /** Odtworzenie bazy; żądanie zakodowane przez wołającego. */
    Wire.Reader restore(byte[] request) throws SQLException;

    /** Czyszczenie archiwum WAL; zwraca liczbę usuniętych segmentów. */
    long pruneArchive(byte[] request) throws SQLException;

    /** Odzyskuje dane z uszkodzonego pliku bazy do nowego pliku; domyślnie niedostępne po TCP. */
    default Wire.Reader recover(byte[] request) throws SQLException {
        throw new java.sql.SQLFeatureNotSupportedException("recover is not supported over TCP", "0A000");
    }

    /**
     * Sprawdzenie, że połączenie żyje ({@code Connection.isValid}); silnik lokalny zawsze odpowiada {@code true}. {@code timeout} w
     * milisekundach (0 = limit połączenia); po nim odpowiedzią jest {@code false}, a połączenie jest stracone.
     */
    boolean ping(long conn, int timeout);

    /** Limit czekania na odpowiedź serwera w milisekundach (0 = bez); silnik lokalny nie ma na co czekać. */
    default void setNetworkTimeout(int milliseconds) throws SQLException {}

    default int networkTimeout() throws SQLException {
        return 0;
    }

    /** Część klucza indeksu: nazwa kolumny albo tekst wyrażenia; {@code desc} = kierunek DESC. */
    record Part(String text, boolean desc) {}

    /** Opis indeksu z {@code jd_indexes}. */
    record Index(String schema, String table, String name, boolean unique, boolean primary, String predicate, List<Part> parts) {}

    /** Opis instrukcji: typy parametrów ({@code name} puste) i kolumny wyniku ({@code null} = nie zwraca wierszy). */
    record Description(Wire.Column[] params, Wire.Column[] columns) {}

    /** Czyta odpowiedź {@code jd_describe}. */
    static Description readDescription(Wire.Reader r) {
        Wire.Column[] params = readTypes(r, false);
        return new Description(params, r.readByte() != 0 ? readTypes(r, true) : null);
    }

    private static Wire.Column[] readTypes(Wire.Reader r, boolean named) {
        int n = r.readInt();
        if (n < 0 || n > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        Wire.Column[] out = new Wire.Column[n];
        for (int i = 0; i < n; i++) {
            out[i] = named ? r.readColumn() : r.readType("");
        }
        return out;
    }

    /** Czyta indeksy z odpowiedzi {@code jd_indexes} – wspólne dla silnika lokalnego i zdalnego. */
    static List<Index> readIndexes(Wire.Reader r) {
        int n = r.readInt();
        if (n < 0 || n > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        List<Index> out = new ArrayList<>(n);
        for (int i = 0; i < n; i++) {
            String schema = r.readString();
            String table = r.readString();
            String name = r.readString();
            boolean unique = r.readByte() != 0;
            boolean primary = r.readByte() != 0;
            String predicate = r.readOptString();
            int k = r.readInt();
            if (k < 0 || k > r.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            List<Part> parts = new ArrayList<>(k);
            for (int j = 0; j < k; j++) {
                r.readByte(); // 0 = kolumna, 1 = wyrażenie – JDBC podaje jedno i drugie w COLUMN_NAME
                String text = r.readString();
                parts.add(new Part(text, (r.readByte() & 1) != 0));
            }
            out.add(new Index(schema, table, name, unique, primary, predicate, parts));
        }
        return out;
    }
}