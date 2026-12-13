package io.github.ashkanpotasu.jadeite;

import static io.github.ashkanpotasu.jadeite.Engine.BACKUP;
import static io.github.ashkanpotasu.jadeite.Engine.CHANGE_PASSWORD;
import static io.github.ashkanpotasu.jadeite.Engine.CHECKPOINT;
import static io.github.ashkanpotasu.jadeite.Engine.CLOSE;
import static io.github.ashkanpotasu.jadeite.Engine.COMMIT;
import static io.github.ashkanpotasu.jadeite.Engine.CURSOR_CLOSE;
import static io.github.ashkanpotasu.jadeite.Engine.EXECUTE;
import static io.github.ashkanpotasu.jadeite.Engine.FETCH;
import static io.github.ashkanpotasu.jadeite.Engine.HANDSHAKE;
import static io.github.ashkanpotasu.jadeite.Engine.INDEXES;
import static io.github.ashkanpotasu.jadeite.Engine.LAST_COMMIT;
import static io.github.ashkanpotasu.jadeite.Engine.OPEN;
import static io.github.ashkanpotasu.jadeite.Engine.PING;
import static io.github.ashkanpotasu.jadeite.Engine.ROLLBACK;
import static io.github.ashkanpotasu.jadeite.Engine.SET;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.LinkOption;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;

/**
 * Serwer Jadeite (tryb serwerowy): przyjmuje połączenia TCP od sterownika JDBC
 * ({@code jdbc:jadeite:tcp://host:port/ścieżka}) i wykonuje wywołania {@link Engine} na bibliotece natywnej.
 * Protokół to ramki {@code [długość u32][rodzaj u8][treść]} z odpowiedziami w postaci buforów biblioteki
 * natywnej ({@code [status][treść]}, kodowanie {@link Wire}) – ten sam format co FFM w trybie wbudowanym.
 *
 * <p>Uruchomienie z JAR-a sterownika (Java 22+):
 * <pre>java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --port 9137 \
 *      --password *** --tls-keystore serwer.p12 --tls-password ...</pre>
 *
 * <p>Bezpieczeństwo: serwer domyślnie słucha tylko na pętli zwrotnej (127.0.0.1), gdzie hasło i TLS są opcjonalne
 * (wygoda lokalnych testów). Nasłuch na innym interfejsie ({@code --bind}) wymaga TLS (keystore PKCS12/JKS
 * z certyfikatem serwera) i hasła; klient podaje je w adresie ({@code serverPassword}, {@code tls=true},
 * {@code sslTrustStore}). Hasło porównujemy w czasie stałym ({@link MessageDigest#isEqual}).
 *
 * <p>Ścieżki baz są względem katalogu {@code --dir} i nie mogą z niego wychodzić; {@code mem:nazwa} działa jak
 * w trybie wbudowanym, tylko w procesie serwera (połączenia z tą samą nazwą widzą jedną bazę). Jeden socket =
 * jedno połączenie JDBC = jeden uchwyt silnika; po rozłączeniu klienta serwer zamyka jego uchwyty (trwająca
 * transakcja jest wycofywana). Wątki połączeń są wątkami platformy, bo wywołania FFM i tak przypinają wątek nośny.
 */
public final class JadeiteServer implements AutoCloseable {
    /** Domyślny port (H2 ma 9092, PostgreSQL 5432). */
    public static final int DEFAULT_PORT = 9137;
    /** Domyślny limit jednoczesnych połączeń. */
    public static final int DEFAULT_MAX_CONNECTIONS = 100;
    private static final int MAX_FRAME = Integer.MAX_VALUE - 8;
    // rate-limiting prób hasła: opóźnienie rośnie wykładniczo per adres, reset po sukcesie albo 60 s ciszy
    private static final long AUTH_BASE_DELAY_MS = 250;
    private static final long AUTH_MAX_DELAY_MS = 5_000;
    private static final long AUTH_RESET_WINDOW_NANOS = 60_000_000_000L;

    private record AuthFailures(long count, long lastNanos) {}

    private final int port;
    private final Path baseDir;
    private final String password; // null = bez uwierzytelniania (wolno tylko na loopback)
    private final String bind;
    private final Path tlsKeystore; // null = plaintext (wolno tylko na loopback)
    private final String tlsPassword;
    private volatile int maxConnections = DEFAULT_MAX_CONNECTIONS;
    private final Set<Handler> handlers = ConcurrentHashMap.newKeySet();
    private final Map<InetAddress, AuthFailures> authFailures = new ConcurrentHashMap<>();
    private ServerSocket serverSocket;
    private Thread acceptThread;
    private volatile boolean running;

    /** Serwer na pętli zwrotnej, bez hasła i TLS (lokalny). */
    public JadeiteServer(int port, Path baseDir) {
        this(port, baseDir, null, null, null, null);
    }

    /**
     * @param password hasło serwera ({@code null} = brak); wymagane przy nasłuchu poza pętlą zwrotną
     * @param bind adres nasłuchu ({@code null} = 127.0.0.1)
     * @param tlsKeystore keystore PKCS12/JKS z certyfikatem serwera ({@code null} = plaintext); wymagany poza pętlą zwrotną
     * @param tlsPassword hasło keystore
     */
    public JadeiteServer(int port, Path baseDir, String password, String bind, Path tlsKeystore, String tlsPassword) {
        this.port = port;
        this.baseDir = baseDir.toAbsolutePath().normalize();
        this.password = password;
        this.bind = bind == null ? "127.0.0.1" : bind;
        this.tlsKeystore = tlsKeystore;
        this.tlsPassword = tlsPassword;
    }

    /** Zaczyna nasłuch; {@code port} 0 = port przydzielony przez system (odczytać przez {@link #port()}). */
    public synchronized void start() throws SQLException {
        if (running) {
            throw new SQLException("the server is already running", "55000");
        }
        InetAddress address;
        try {
            address = InetAddress.getByName(bind);
        } catch (IOException e) {
            throw new SQLNonTransientConnectionException("cannot resolve the bind address " + bind + ": " + e, "08001", e);
        }
        if (!address.isLoopbackAddress()) {
            if (tlsKeystore == null) {
                throw new SQLNonTransientConnectionException(
                        "TLS (--tls-keystore) is required when listening on a non-loopback address", "08001");
            }
            if (password == null) {
                throw new SQLNonTransientConnectionException(
                        "a password (--password) is required when listening on a non-loopback address", "08001");
            }
        }
        if (tlsKeystore != null && tlsPassword == null) {
            throw new SQLNonTransientConnectionException("the TLS keystore needs a password (--tls-password)", "08001");
        }
        try {
            Files.createDirectories(baseDir);
            serverSocket = tlsKeystore == null ? new ServerSocket() : tlsServerSocket();
            serverSocket.setReuseAddress(true);
            serverSocket.bind(new InetSocketAddress(address, port));
        } catch (IOException e) {
            throw new SQLNonTransientConnectionException("cannot start the Jadeite server: " + e, "08001", e);
        } catch (GeneralSecurityException e) {
            throw new SQLNonTransientConnectionException("cannot set up TLS: " + e, "08001", e);
        }
        running = true;
        acceptThread = new Thread(this::acceptLoop, "jadeite-server-" + port());
        acceptThread.start();
    }

    private ServerSocket tlsServerSocket() throws IOException, GeneralSecurityException {
        KeyStore ks = KeyStore.getInstance(tlsKeystore.toFile(), tlsPassword.toCharArray());
        KeyManagerFactory kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        kmf.init(ks, tlsPassword.toCharArray());
        SSLContext ctx = SSLContext.getInstance("TLS");
        ctx.init(kmf.getKeyManagers(), null, null);
        return ctx.getServerSocketFactory().createServerSocket();
    }

    /** Zatrzymuje serwer: zamyka nasłuch i połączenia klientów, czeka na sprzątanie uchwytów. */
    public synchronized void stop() throws SQLException {
        if (!running) {
            return;
        }
        running = false;
        try {
            serverSocket.close();
        } catch (IOException ignored) {
            // zamykanie nasłuchu nie ma błędu, który dałoby się obsłużyć
        }
        List<Handler> open = List.copyOf(handlers);
        for (Handler h : open) {
            try {
                h.socket.close();
            } catch (IOException ignored) {
                // jak wyżej
            }
        }
        try {
            acceptThread.join(5_000);
            for (Handler h : open) {
                h.thread.join(5_000);
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    /** Port nasłuchu (przy {@code port} 0 – przydzielony przez system). */
    public int port() {
        return serverSocket == null ? port : serverSocket.getLocalPort();
    }

    /** Limit jednoczesnych połączeń (domyślnie {@value #DEFAULT_MAX_CONNECTIONS}); nadmiar dostaje 53300. */
    public void setMaxConnections(int maxConnections) {
        if (maxConnections < 1) {
            throw new IllegalArgumentException("maxConnections must be at least 1");
        }
        this.maxConnections = maxConnections;
    }

    @Override
    public void close() throws SQLException {
        stop();
    }

    public static void main(String[] args) throws SQLException {
        int port = DEFAULT_PORT;
        Path dir = Path.of(".");
        String password = null;
        String bind = null;
        Path tlsKeystore = null;
        String tlsPassword = null;
        int maxConnections = DEFAULT_MAX_CONNECTIONS;
        try {
            for (int i = 0; i < args.length; i++) {
                switch (args[i]) {
                    case "--port" -> port = Integer.parseInt(args[++i]);
                    case "--dir" -> dir = Path.of(args[++i]);
                    case "--password" -> password = args[++i];
                    case "--bind" -> bind = args[++i];
                    case "--tls-keystore" -> tlsKeystore = Path.of(args[++i]);
                    case "--tls-password" -> tlsPassword = args[++i];
                    case "--max-connections" -> maxConnections = Integer.parseInt(args[++i]);
                    default -> throw new IllegalArgumentException("unknown option " + args[i]);
                }
            }
        } catch (RuntimeException e) {
            System.err.println("usage: JadeiteServer [--port <n>] [--dir <directory>] [--password <secret>] [--bind <address>]"
                    + " [--tls-keystore <file> --tls-password <secret>] [--max-connections <n>]");
            System.exit(1);
        }
        JadeiteServer server = new JadeiteServer(port, dir, password, bind, tlsKeystore, tlsPassword);
        server.setMaxConnections(maxConnections);
        server.start();
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            try {
                server.stop();
            } catch (SQLException ignored) {
                // sprzątanie przy zamykaniu JVM nie ma komu zgłosić błędu
            }
        }));
        System.out.println("Jadeite server listening on 127.0.0.1:" + server.port() + ", databases in " + server.baseDir);
        // wątek nasłuchu nie jest demonem, więc JVM zostaje przy życiu po powrocie z main
    }

    private void acceptLoop() {
        while (running) {
            try {
                Socket socket = serverSocket.accept();
                if (handlers.size() >= maxConnections) {
                    reject(socket);
                    continue;
                }
                Handler h = new Handler(socket);
                handlers.add(h);
                h.thread.start();
            } catch (IOException e) {
                if (running) {
                    // nie stop(): np. wyczerpane deskryptory – bez śladu serwer wyglądałby na żywy, a nie przyjmował połączeń
                    System.err.println("Jadeite server stopped accepting connections: " + e);
                }
                return;
            }
        }
    }

    /** Odmowa przy limicie połączeń: czyta handshake (żeby klient zdążył go wysłać), odsyła 53300 i zamyka. */
    private void reject(Socket socket) {
        try (Socket s = socket) {
            s.setSoTimeout(10_000);
            InputStream in = s.getInputStream();
            byte[] head = in.readNBytes(4);
            if (head.length == 4) {
                in.readNBytes(le(head)); // treść handshake – pomijana
            }
            byte[] body = new Wire.Writer().error(new SQLException(
                    "too many connections to the Jadeite server (limit " + maxConnections + ")", "53300")).toArray();
            OutputStream out = s.getOutputStream();
            out.write(le(body.length));
            out.write(body);
            out.flush();
        } catch (IOException | RuntimeException ignored) {
            // odmowa nie ma komu zgłosić błędu
        }
    }

    /** Ścieżka ograniczona do katalogu serwera (baza, kopia zapasowa, archiwum WAL – serwer nie pisze poza nim). */
    private String confine(String path) throws SQLException {
        Path p = baseDir.resolve(path).normalize();
        if (!p.startsWith(baseDir)) {
            throw escape(path);
        }
        // symlinki: realpath najgłębszego istniejącego przodka musi zostać w katalogu serwera
        // (nieistniejąca końcówka nie może zawierać symlinków)
        try {
            Path existing = p;
            while (!Files.exists(existing, LinkOption.NOFOLLOW_LINKS)) {
                existing = existing.getParent();
            }
            if (!existing.toRealPath().startsWith(baseDir.toRealPath())) {
                throw escape(path);
            }
        } catch (IOException e) {
            throw new SQLException("I/O error: " + e, "58030", e);
        }
        return p.toString();
    }

    private static SQLNonTransientConnectionException escape(String path) {
        return new SQLNonTransientConnectionException("the path escapes the server directory: " + path, "08001");
    }

    /** Opóźnienie przed handshake dla adresu z nieudanymi próbami hasła (ochrona przed zgadywaniem). */
    private void authDelay(Socket socket) {
        AuthFailures f = authFailures.get(socket.getInetAddress());
        if (f == null) {
            return;
        }
        long now = System.nanoTime();
        if (now - f.lastNanos() > AUTH_RESET_WINDOW_NANOS) {
            authFailures.remove(socket.getInetAddress());
            return;
        }
        long delay = Math.min(AUTH_BASE_DELAY_MS << Math.min(f.count() - 1, 20), AUTH_MAX_DELAY_MS);
        try {
            Thread.sleep(delay);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private void authFailed(Socket socket) {
        long now = System.nanoTime();
        authFailures.compute(socket.getInetAddress(), (addr, f) ->
                f == null || now - f.lastNanos() > AUTH_RESET_WINDOW_NANOS
                        ? new AuthFailures(1, now)
                        : new AuthFailures(f.count() + 1, now));
    }

    /** Ścieżka bazy: {@code mem:} przechodzi bez zmian (rejestr serwera), pliki ograniczone do katalogu. */
    private String resolve(String path) throws SQLException {
        return path.startsWith("mem:") ? path : confine(path);
    }

    /** Ustawienia otwarcia: {@code walArchive} też ograniczamy do katalogu serwera i tworzymy go (rdzeń wymaga istniejącego). */
    private byte[] confineSettings(byte[] settings, String dbPath) throws SQLException {
        Wire.Reader in = new Wire.Reader(settings);
        int n = in.readInt();
        Wire.Writer out = new Wire.Writer().u32(n);
        for (int i = 0; i < n; i++) {
            String key = in.readString();
            String value = in.readString();
            if (key.equals("walArchive")) {
                value = confine(value);
                if (!dbPath.startsWith("mem:")) { // baza w pamięci i tak odrzuci walArchive (22023) – nie tworzymy katalogu
                    try {
                        Files.createDirectories(Path.of(value));
                    } catch (IOException e) {
                        throw new SQLException("I/O error: " + e, "58030", e);
                    }
                }
            }
            out.str(key).str(value);
        }
        return out.toArray();
    }

    /** Liczba kursorów śledzonych do sprzątania po rozłączeniu (testy). */
    int trackedCursors() {
        int n = 0;
        for (Handler h : handlers) {
            n += h.cursors.size();
        }
        return n;
    }

    /** Jedno połączenie klienta: wątek czytający ramki i wołający silnik; sprzątanie po EOF/błędzie. */
    private final class Handler implements Runnable {
        final Socket socket;
        final Thread thread;
        private final InputStream in;
        private final OutputStream out;
        private long conn; // 0 = jeszcze nie otwarto
        private final Set<Long> cursors = ConcurrentHashMap.newKeySet(); // czytane też z trackedCursors()

        Handler(Socket socket) throws IOException {
            this.socket = socket;
            socket.setTcpNoDelay(true);
            socket.setKeepAlive(true); // martwy klient bez FIN: wykrycie na poziomie TCP
            socket.setSoTimeout(10_000); // tylko na czas handshake; potem długie zapytania i idle w puli bez limitu
            in = new BufferedInputStream(socket.getInputStream());
            out = new BufferedOutputStream(socket.getOutputStream());
            thread = new Thread(this, "jadeite-connection");
            thread.setDaemon(true);
        }

        @Override
        public void run() {
            try {
                authDelay(socket);
                if (!handshake()) {
                    return;
                }
                socket.setSoTimeout(0);
                while (true) {
                    byte[] frame = readFrame();
                    if (frame == null) {
                        return; // EOF – klient się rozłączył
                    }
                    byte[] reply;
                    try {
                        reply = dispatch(frame);
                    } catch (SQLException e) {
                        reply = new Wire.Writer().error(e).toArray(); // błąd SQL nie zrywa połączenia
                    } catch (RuntimeException e) {
                        // uszkodzony komunikat (np. ucięta treść) – błąd protokołu i koniec
                        writeFrame(new Wire.Writer().error(
                                new SQLException("invalid message from the JDBC driver: " + e, "08P01")).toArray());
                        return;
                    }
                    writeFrame(reply);
                }
            } catch (IOException e) {
                // rozłączenie albo błąd socketu – sprzątanie w finally
            } finally {
                cleanup();
            }
        }

        private boolean handshake() throws IOException {
            byte[] frame = readFrame();
            if (frame == null) {
                return false;
            }
            SQLException error = null;
            try {
                Wire.Reader r = new Wire.Reader(frame);
                if (r.readByte() != HANDSHAKE) {
                    throw new SQLException("expected a handshake message", "08P01");
                }
                int version = r.readInt();
                if (version != Engine.PROTOCOL) {
                    throw new SQLException("Jadeite server speaks protocol " + Engine.PROTOCOL + ", the driver expects "
                            + version + " (the driver and the server come from different versions)", "08001");
                }
                String given = r.readString();
                if (password != null && !MessageDigest.isEqual(
                        password.getBytes(StandardCharsets.UTF_8), given.getBytes(StandardCharsets.UTF_8))) {
                    authFailed(socket);
                    throw new SQLException("invalid server password", "28000");
                }
                authFailures.remove(socket.getInetAddress()); // sukces czyści licznik prób
            } catch (SQLException e) {
                error = e;
            } catch (RuntimeException e) {
                error = new SQLException("invalid handshake message", "08P01");
            }
            writeFrame(error == null ? new Wire.Writer().u8(0).toArray() : new Wire.Writer().error(error).toArray());
            return error == null;
        }

        private byte[] dispatch(byte[] frame) throws SQLException {
            Wire.Reader r = new Wire.Reader(frame);
            int type = r.readByte();
            Wire.Writer w = new Wire.Writer().u8(0);
            switch (type) {
                case OPEN -> {
                    if (conn != 0) {
                        throw new SQLException("the connection is already opened", "08P01");
                    }
                    String path = r.readString();
                    byte[] settings = confineSettings(r.readBytes(), path);
                    conn = Native.open(resolve(path), settings);
                    w.u64(conn);
                }
                case CLOSE -> {
                    Native.close(conn);
                    conn = 0;
                }
                case EXECUTE -> {
                    long c = r.readLong();
                    String sql = r.readString();
                    byte[] params = r.readBytes();
                    int fetch = r.readInt();
                    int flags = r.readInt();
                    Wire.Reader res = Native.execute(c, sql, params, fetch, flags);
                    int kind = res.readByte();
                    w.u8(kind);
                    if (kind == 1) {
                        long cursor = res.readLong();
                        if (cursor != 0) {
                            cursors.add(cursor); // sprzątanie po rozłączeniu; zamknięte wcześniej uchwyty to no-op
                        }
                        w.u64(cursor);
                    }
                    w.raw(res.rest());
                }
                case FETCH -> {
                    long cursor = r.readLong();
                    int fetch = r.readInt();
                    try {
                        byte[] content = Native.fetch(cursor, fetch).rest();
                        // ostatni bajt porcji: 0 = wynik skończony; natywa zamknęła uchwyt sama
                        if (content[content.length - 1] == 0) {
                            cursors.remove(cursor);
                        }
                        w.raw(content);
                    } catch (SQLException e) {
                        cursors.remove(cursor); // błędny wynik natywa też zamyka
                        throw e;
                    }
                }
                case CURSOR_CLOSE -> {
                    long cursor = r.readLong();
                    Native.closeCursor(cursor);
                    cursors.remove(cursor);
                }
                case COMMIT -> Native.commit(r.readLong());
                case ROLLBACK -> Native.rollback(r.readLong());
                case SET -> {
                    long c = r.readLong();
                    int what = r.readInt();
                    int value = r.readInt();
                    Native.set(c, what, value);
                }
                case BACKUP -> {
                    long c = r.readLong();
                    String path = r.readString();
                    int mode = r.readInt();
                    String password = r.readOptString();
                    Native.backup(c, confine(path), mode, password);
                }
                case CHANGE_PASSWORD -> {
                    long c = r.readLong();
                    String password = r.readString();
                    Native.changePassword(c, password);
                }
                case CHECKPOINT -> Native.checkpoint(r.readLong());
                case LAST_COMMIT -> w.u64(Native.lastCommit(r.readLong()));
                case INDEXES -> w.raw(Native.indexesRaw(r.readLong()).rest());
                case PING -> { }
                default -> throw new IllegalStateException("unknown message type " + type);
            }
            return w.toArray();
        }

        /** Ramka albo {@code null} przy EOF; ucięta ramka albo zła długość to błąd sieci. */
        private byte[] readFrame() throws IOException {
            byte[] head = in.readNBytes(4);
            if (head.length == 0) {
                return null;
            }
            if (head.length != 4) {
                throw new IOException("truncated frame length");
            }
            int len = le(head);
            if (len < 1 || len > MAX_FRAME) {
                throw new IOException("invalid frame length " + len);
            }
            // przyrostowo: zadeklarowana długość nie alokuje pamięci, dopóki bajty nie napłyną
            ByteArrayOutputStream buf = new ByteArrayOutputStream(Math.min(len, 64 * 1024));
            byte[] chunk = new byte[64 * 1024];
            while (buf.size() < len) {
                int n = in.read(chunk, 0, Math.min(chunk.length, len - buf.size()));
                if (n < 0) {
                    throw new IOException("truncated frame");
                }
                buf.write(chunk, 0, n);
            }
            return buf.toByteArray();
        }

        private void writeFrame(byte[] body) throws IOException {
            out.write(le(body.length));
            out.write(body);
            out.flush();
        }

        private void cleanup() {
            for (long cursor : cursors) {
                try {
                    Native.closeCursor(cursor);
                } catch (SQLException ignored) {
                    // sprzątanie nie zgłasza błędów
                }
            }
            if (conn != 0) {
                try {
                    Native.close(conn); // trwająca transakcja jest wycofywana
                } catch (SQLException ignored) {
                    // jak wyżej
                }
            }
            try {
                socket.close();
            } catch (IOException ignored) {
                // jak wyżej
            }
            handlers.remove(this);
        }
    }

    private static byte[] le(int v) {
        return new byte[] {(byte) v, (byte) (v >>> 8), (byte) (v >>> 16), (byte) (v >>> 24)};
    }

    private static int le(byte[] b) {
        return (b[0] & 0xff) | (b[1] & 0xff) << 8 | (b[2] & 0xff) << 16 | (b[3] & 0xff) << 24;
    }
}