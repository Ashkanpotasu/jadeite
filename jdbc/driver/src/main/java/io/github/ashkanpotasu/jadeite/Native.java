package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.lang.foreign.Arena;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.SymbolLookup;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.sql.SQLException;
import java.util.List;
import java.util.Locale;

/**
 * Wywołania biblioteki natywnej ({@code ffi/src/lib.rs}) przez Foreign Function &amp; Memory API.
 *
 * <p>Każda funkcja {@code jd_*} zwraca bufor odpowiedzi zaalokowany w Ruście: bajt 0 + treść albo
 * bajt 1 + błąd. Bufor jest od razu kopiowany na stertę Javy i zwalniany ({@code jd_free}), więc
 * reszta sterownika pracuje na zwykłej tablicy bajtów ({@link Wire.Reader}).
 *
 * <p>Biblioteka jest szukana w: właściwości systemowej {@code jadeite.native.path} (ścieżka do pliku),
 * a potem w JAR-ze pod {@code native/<system>-<architektura>/} – stamtąd jest kopiowana do katalogu
 * tymczasowego (systemy ładują biblioteki tylko z plików).
 */
@SuppressWarnings("restricted") // FFM: ładowanie biblioteki i wywołania natywne – cel tej klasy
final class Native {
    private static final ValueLayout.OfLong U64 = ValueLayout.JAVA_LONG;
    private static final ValueLayout.OfLong SIZE = ValueLayout.JAVA_LONG; // size_t na 64-bitowych systemach
    private static final ValueLayout.OfInt U32 = ValueLayout.JAVA_INT;
    private static final ValueLayout PTR = ValueLayout.ADDRESS;

    private static final MethodHandle FREE;
    private static final MethodHandle OPEN;
    private static final MethodHandle CLOSE;
    private static final MethodHandle EXECUTE;
    private static final MethodHandle CANCEL;
    private static final MethodHandle FETCH;
    private static final MethodHandle CURSOR_CLOSE;
    private static final MethodHandle DESCRIBE;
    private static final MethodHandle COMMIT;
    private static final MethodHandle ROLLBACK;
    private static final MethodHandle SET;
    private static final MethodHandle BACKUP;
    private static final MethodHandle CHANGE_PASSWORD;
    private static final MethodHandle CHECKPOINT;
    private static final MethodHandle STOP_KEEP_ALIVE;
    private static final MethodHandle INDEXES;
    private static final MethodHandle LAST_COMMIT;
    private static final MethodHandle RESTORE;
    private static final MethodHandle PRUNE_ARCHIVE;

    static {
        SymbolLookup lib = SymbolLookup.libraryLookup(library(), Arena.global());
        Linker linker = Linker.nativeLinker();
        MethodHandle protocol = linker.downcallHandle(find(lib, "jd_protocol"), FunctionDescriptor.of(U32));
        int version;
        try {
            version = (int) protocol.invokeExact();
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
        if (version != Engine.PROTOCOL) {
            throw new IllegalStateException("Jadeite native library speaks protocol " + version + ", the driver expects "
                    + Engine.PROTOCOL + " (the JAR and the native library come from different versions)");
        }
        FREE = linker.downcallHandle(find(lib, "jd_free"), FunctionDescriptor.ofVoid(PTR, SIZE));
        OPEN = handle(linker, lib, "jd_open", PTR, SIZE, PTR, SIZE);
        CLOSE = handle(linker, lib, "jd_close", U64);
        EXECUTE = handle(linker, lib, "jd_execute", U64, PTR, SIZE, PTR, SIZE, U32, U32, U64, U64);
        CANCEL = handle(linker, lib, "jd_cancel", U64, U64);
        FETCH = handle(linker, lib, "jd_fetch", U64, U32);
        CURSOR_CLOSE = handle(linker, lib, "jd_cursor_close", U64);
        DESCRIBE = handle(linker, lib, "jd_describe", U64, PTR, SIZE, PTR, SIZE);
        COMMIT = handle(linker, lib, "jd_commit", U64);
        ROLLBACK = handle(linker, lib, "jd_rollback", U64);
        SET = handle(linker, lib, "jd_set", U64, U32, U32);
        BACKUP = handle(linker, lib, "jd_backup", U64, PTR, SIZE, U32, PTR, SIZE);
        CHANGE_PASSWORD = handle(linker, lib, "jd_change_password", U64, PTR, SIZE);
        CHECKPOINT = handle(linker, lib, "jd_checkpoint", U64);
        STOP_KEEP_ALIVE = handle(linker, lib, "jd_stop_keep_alive", U64);
        INDEXES = handle(linker, lib, "jd_indexes", U64);
        LAST_COMMIT = handle(linker, lib, "jd_last_commit", U64);
        RESTORE = handle(linker, lib, "jd_restore", PTR, SIZE);
        PRUNE_ARCHIVE = handle(linker, lib, "jd_prune_archive", PTR, SIZE);
    }

    private Native() {}

    private static MemorySegment find(SymbolLookup lib, String name) {
        return lib.find(name).orElseThrow(() -> new IllegalStateException("missing native function " + name));
    }

    /** Funkcja zwracająca bufor odpowiedzi; ostatni argument to zawsze wskaźnik na jego długość. */
    private static MethodHandle handle(Linker linker, SymbolLookup lib, String name, ValueLayout... args) {
        ValueLayout[] all = java.util.Arrays.copyOf(args, args.length + 1);
        all[args.length] = PTR;
        return linker.downcallHandle(find(lib, name), FunctionDescriptor.of(PTR, all));
    }

    /**
     * Nazwa platformy, np. {@code macos-aarch64}, {@code linux-x86_64}, {@code linux-musl-x86_64} (Alpine),
     * {@code windows-x86_64}.
     */
    static String platform() {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String arch = System.getProperty("os.arch", "").toLowerCase(Locale.ROOT);
        String system = os.startsWith("mac") ? "macos" : os.startsWith("windows") ? "windows" : os.startsWith("linux") ? "linux" : os;
        String cpu = switch (arch) {
            case "amd64", "x86_64" -> "x86_64";
            case "aarch64", "arm64" -> "aarch64";
            default -> arch;
        };
        if (system.equals("linux") && isMusl()) {
            system = "linux-musl"; // biblioteka zbudowana dla glibc nie załaduje się na Alpine
        }
        return system + "-" + cpu;
    }

    /** Linux z biblioteką C musl (Alpine) ma loader {@code /lib/ld-musl-<arch>.so.1} zamiast glibc. */
    private static boolean isMusl() {
        try (var loaders = Files.newDirectoryStream(Path.of("/lib"), "ld-musl-*")) {
            return loaders.iterator().hasNext();
        } catch (IOException | RuntimeException e) {
            return false;
        }
    }

    private static Path library() {
        String explicit = System.getProperty("jadeite.native.path");
        if (explicit != null) {
            return Path.of(explicit);
        }
        String name = System.mapLibraryName("jadeite_native");
        String resource = "native/" + platform() + "/" + name;
        try (InputStream in = Native.class.getResourceAsStream(resource)) {
            if (in == null) {
                throw new IllegalStateException("Jadeite has no native library for " + platform()
                        + " (missing resource " + resource + "); set -Djadeite.native.path=<file> to use your own build");
            }
            removeStaleCopies();
            Path dir = Files.createTempDirectory(TEMP_PREFIX);
            Path file = dir.resolve(name);
            Files.copy(in, file, StandardCopyOption.REPLACE_EXISTING);
            file.toFile().deleteOnExit();
            dir.toFile().deleteOnExit();
            return file;
        } catch (IOException e) {
            throw new IllegalStateException("cannot extract the Jadeite native library", e);
        }
    }

    private static final String TEMP_PREFIX = "jadeite-";

    /**
     * Windows nie pozwala usunąć załadowanej biblioteki, więc {@code deleteOnExit} zostawia kopię w katalogu
     * tymczasowym przy każdym uruchomieniu. Sprzątamy stare kopie: te, których nikt nie używa, dają się usunąć.
     * Kopia młodsza niż godzina może właśnie powstawać w innym procesie (przed załadowaniem), więc jej nie ruszamy.
     */
    private static void removeStaleCopies() {
        if (!System.getProperty("os.name", "").toLowerCase(Locale.ROOT).startsWith("windows")) {
            return; // gdzie indziej usunięcie załadowanej biblioteki działa, a deleteOnExit wystarcza
        }
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        long hourAgo = System.currentTimeMillis() - 3_600_000;
        try (var dirs = Files.newDirectoryStream(tmp, TEMP_PREFIX + "*")) {
            for (Path dir : dirs) {
                try {
                    if (!Files.isDirectory(dir) || Files.getLastModifiedTime(dir).toMillis() > hourAgo) {
                        continue;
                    }
                    try (var files = Files.newDirectoryStream(dir)) {
                        for (Path f : files) {
                            Files.delete(f); // biblioteka w użyciu: wyjątek i katalog zostaje
                        }
                    }
                    Files.delete(dir);
                } catch (IOException | RuntimeException e) {
                    // w użyciu albo cudza – zostawiamy
                }
            }
        } catch (IOException | RuntimeException e) {
            // sprzątanie to tylko uprzejmość
        }
    }

    // ---- wywołania ----

    static long open(String path, byte[] settings) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            byte[] p = utf8(path);
            MemorySegment len = a.allocate(SIZE);
            MemorySegment r = (MemorySegment) OPEN.invokeExact(bytes(a, p), (long) p.length, bytes(a, settings), (long) settings.length, len);
            return reply(r, len).readLong();
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    static void close(long conn) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) CLOSE.invokeExact(conn, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Wykonuje instrukcję; argumenty jak w {@link Engine#execute}. */
    static Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags, long statement, long timeout)
            throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            byte[] s = utf8(sql);
            MemorySegment len = a.allocate(SIZE);
            MemorySegment r = (MemorySegment) EXECUTE.invokeExact(conn, bytes(a, s), (long) s.length, bytes(a, params), (long) params.length,
                    fetch, flags, statement, timeout, len);
            return reply(r, len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Przerywa instrukcję połączenia (0 = wszystkie); wolno wołać, gdy inny wątek jest w {@link #execute}. */
    static void cancel(long conn, long statement) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) CANCEL.invokeExact(conn, statement, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    static Wire.Reader fetch(long cursor, int fetch) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            return reply((MemorySegment) FETCH.invokeExact(cursor, fetch, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    static void closeCursor(long cursor) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) CURSOR_CLOSE.invokeExact(cursor, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Liczba parametrów {@code $n} instrukcji. */
    static Wire.Reader describe(long conn, String sql, byte[] params) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            byte[] s = utf8(sql);
            MemorySegment len = a.allocate(SIZE);
            MemorySegment r = (MemorySegment) DESCRIBE.invokeExact(conn, bytes(a, s), (long) s.length, bytes(a, params), (long) params.length, len);
            return reply(r, len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    static void commit(long conn) throws SQLException {
        simple(COMMIT, conn);
    }

    static void rollback(long conn) throws SQLException {
        simple(ROLLBACK, conn);
    }

    static void checkpoint(long conn) throws SQLException {
        simple(CHECKPOINT, conn);
    }

    static void stopKeepAlive(long conn) throws SQLException {
        simple(STOP_KEEP_ALIVE, conn);
    }

    /** Indeksy wszystkich tabel widziane przez połączenie (z jego niezatwierdzonymi zmianami). */
    static List<Engine.Index> indexes(long conn) throws SQLException {
        return Engine.readIndexes(indexesRaw(conn));
    }

    /** Surowa odpowiedź {@code jd_indexes} – dla serwera, który przekazuje ją dalej bez parsowania. */
    static Wire.Reader indexesRaw(long conn) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            return reply((MemorySegment) INDEXES.invokeExact(conn, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    private static void simple(MethodHandle h, long conn) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) h.invokeExact(conn, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Ustawienie połączenia: 1 autocommit, 2 tylko do odczytu, 3 izolacja (0 READ COMMITTED, 1 SERIALIZABLE). */
    static void set(long conn, int what, int value) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) SET.invokeExact(conn, what, value, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Kopia zapasowa; {@code mode}: 0 to samo szyfrowanie, 1 bez szyfrowania, 2 nowe hasło. */
    static void backup(long conn, String path, int mode, String password) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            byte[] p = utf8(path);
            byte[] pw = password == null ? new byte[0] : utf8(password);
            MemorySegment len = a.allocate(SIZE);
            MemorySegment r = (MemorySegment) BACKUP.invokeExact(conn, bytes(a, p), (long) p.length, mode, bytes(a, pw), (long) pw.length, len);
            reply(r, len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Numer ostatniej zatwierdzonej transakcji. */
    static long lastCommit(long conn) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            return reply((MemorySegment) LAST_COMMIT.invokeExact(conn, len), len).readLong();
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    /** Odtworzenie bazy ({@code jd_restore}); żądanie zakodowane przez wołającego. */
    static Wire.Reader restore(byte[] request) throws SQLException {
        return requestReply(RESTORE, request);
    }

    /** Czyszczenie archiwum WAL ({@code jd_prune_archive}); zwraca liczbę usuniętych segmentów. */
    static long pruneArchive(byte[] request) throws SQLException {
        return requestReply(PRUNE_ARCHIVE, request).readLong();
    }

    private static Wire.Reader requestReply(MethodHandle h, byte[] request) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            MemorySegment len = a.allocate(SIZE);
            return reply((MemorySegment) h.invokeExact(bytes(a, request), (long) request.length, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    static void changePassword(long conn, String password) throws SQLException {
        try (Arena a = Arena.ofConfined()) {
            byte[] pw = utf8(password);
            MemorySegment len = a.allocate(SIZE);
            reply((MemorySegment) CHANGE_PASSWORD.invokeExact(conn, bytes(a, pw), (long) pw.length, len), len);
        } catch (SQLException | RuntimeException | Error e) {
            throw e;
        } catch (Throwable e) {
            throw new IllegalStateException(e);
        }
    }

    // ---- pomocnicze ----

    private static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    private static MemorySegment bytes(Arena a, byte[] b) {
        return b.length == 0 ? MemorySegment.NULL : a.allocateFrom(ValueLayout.JAVA_BYTE, b);
    }

    /** Kopiuje odpowiedź na stertę, zwalnia bufor natywny, a błąd zamienia w wyjątek. */
    private static Wire.Reader reply(MemorySegment ptr, MemorySegment lenSegment) throws SQLException {
        long len = lenSegment.get(SIZE, 0);
        byte[] copy;
        try {
            copy = ptr.reinterpret(len).toArray(ValueLayout.JAVA_BYTE);
        } finally {
            try {
                FREE.invokeExact(ptr, len);
            } catch (Throwable e) {
                throw new IllegalStateException(e);
            }
        }
        Wire.Reader r = new Wire.Reader(copy);
        if (r.readByte() != 0) {
            throw r.readError();
        }
        return r;
    }
}
