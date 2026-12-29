package io.github.ashkanpotasu.jadeite;

import static io.github.ashkanpotasu.jadeite.Engine.BACKUP;
import static io.github.ashkanpotasu.jadeite.Engine.BLOB_CLOSE;
import static io.github.ashkanpotasu.jadeite.Engine.BLOB_CREATE;
import static io.github.ashkanpotasu.jadeite.Engine.BLOB_READ;
import static io.github.ashkanpotasu.jadeite.Engine.BLOB_TRUNCATE;
import static io.github.ashkanpotasu.jadeite.Engine.BLOB_WRITE;
import static io.github.ashkanpotasu.jadeite.Engine.CANCEL;
import static io.github.ashkanpotasu.jadeite.Engine.CANCEL_KEY;
import static io.github.ashkanpotasu.jadeite.Engine.CHANGE_PASSWORD;
import static io.github.ashkanpotasu.jadeite.Engine.CHECKPOINT;
import static io.github.ashkanpotasu.jadeite.Engine.CLOSE;
import static io.github.ashkanpotasu.jadeite.Engine.COMMIT;
import static io.github.ashkanpotasu.jadeite.Engine.CURSOR_CLOSE;
import static io.github.ashkanpotasu.jadeite.Engine.EXECUTE;
import static io.github.ashkanpotasu.jadeite.Engine.FETCH;
import static io.github.ashkanpotasu.jadeite.Engine.HANDSHAKE;
import static io.github.ashkanpotasu.jadeite.Engine.DESCRIBE;
import static io.github.ashkanpotasu.jadeite.Engine.IMPORT;
import static io.github.ashkanpotasu.jadeite.Engine.INDEXES;
import static io.github.ashkanpotasu.jadeite.Engine.LAST_COMMIT;
import static io.github.ashkanpotasu.jadeite.Engine.NOTIFICATIONS;
import static io.github.ashkanpotasu.jadeite.Engine.OPEN;
import static io.github.ashkanpotasu.jadeite.Engine.PING;
import static io.github.ashkanpotasu.jadeite.Engine.ROLLBACK;
import static io.github.ashkanpotasu.jadeite.Engine.SET;
import static io.github.ashkanpotasu.jadeite.Engine.STOP_KEEP_ALIVE;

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
import java.nio.file.InvalidPathException;
import java.nio.file.LinkOption;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;

/**
 * Jadeite TCP server accepting JDBC connections ({@code jdbc:jadeite:tcp://host:port/path})
 * and forwarding engine calls to the native library using the shared binary wire protocol.
 *
 * <p>Command-line usage:
 * <pre>java -cp jadeite.jar io.github.ashkanpotasu.jadeite.JadeiteServer --dir ./data --port 9137 --tls-keystore server.p12</pre>
 * Prefer passing secrets via {@code JADEITE_SERVER_PASSWORD} and {@code JADEITE_TLS_PASSWORD}.
 *
 * <p>By default the server binds to {@code 127.0.0.1} where password and TLS are optional.
 * Binding to a non-loopback address requires both TLS ({@code --tls-keystore}) and a non-empty password.
 * Database paths are resolved relative to {@code --dir} and cannot escape it; {@code mem:<name>} creates
 * named in-memory databases inside the server process.
 */
public final class JadeiteServer implements AutoCloseable {
    /** Default TCP port ({@value}). */
    public static final int DEFAULT_PORT = 9137;
    /** Default maximum number of concurrent client connections ({@value}). */
    public static final int DEFAULT_MAX_CONNECTIONS = 100;
    private static final int MAX_FRAME = Integer.MAX_VALUE - 8;
    private static final int MAX_HANDSHAKE_FRAME = 16 * 1024;
    private static final long HANDSHAKE_TIMEOUT_MS = 10_000;
    private static final long REJECT_TIMEOUT_MS = 2_000;
    // rate-limiting prób hasła: opóźnienie rośnie wykładniczo per adres, reset po sukcesie albo 60 s ciszy
    /** Najdłuższe jedno czekanie na powiadomienia (w milisekundach); sterownik pyta w pętli. */
    private static final int MAX_WAIT = 1_000;
    private static final long AUTH_BASE_DELAY_MS = 250;
    private static final long AUTH_MAX_DELAY_MS = 5_000;
    private static final long AUTH_RESET_WINDOW_NANOS = 60_000_000_000L;
    private static final int MAX_AUTH_ENTRIES = 10_000;

    /** Ustawienie otwarcia z katalogiem serwera; zna je tylko rdzeń, sterownik nie przyjmie go w adresie. */
    private static final String SERVER_DIR = "serverDir";

    /** Ustawienia otwarcia z rolą do zalogowania; jak {@link #SERVER_DIR}, dodaje je tylko serwer. */
    private static final String LOGIN = "login";
    private static final String LOGIN_OPTIONAL = "loginOptional";

    private static final SecureRandom RANDOM = new SecureRandom();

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
    private ExecutorService rejectPool;
    private volatile ServerSocket serverSocket;
    private Thread acceptThread;
    private volatile boolean running;

    /**
     * Creates a local loopback server without authentication or TLS.
     *
     * @param port    TCP port ({@code 0} lets the OS pick an ephemeral port)
     * @param baseDir root directory for database files (non-null)
     * @throws IllegalArgumentException if {@code port} is outside {@code 0..65535}
     */
    public JadeiteServer(int port, Path baseDir) {
        this(port, baseDir, null, null, null, null, DEFAULT_MAX_CONNECTIONS);
    }

    /**
     * Creates a fluent builder for configuring and starting a {@link JadeiteServer}.
     *
     * @param port    TCP port ({@code 0} lets the OS pick an ephemeral port)
     * @param baseDir root directory for database files (non-null)
     * @return a new builder instance
     * @throws IllegalArgumentException if {@code port} is outside {@code 0..65535}
     */
    public static Builder builder(int port, Path baseDir) {
        return new Builder(port, baseDir);
    }

    private JadeiteServer(int port, Path baseDir, String password, String bind, Path tlsKeystore, String tlsPassword, int maxConnections) {
        if (port < 0 || port > 65_535) {
            throw new IllegalArgumentException("port must be between 0 and 65535: " + port);
        }
        if (baseDir == null) {
            throw new IllegalArgumentException("baseDir must not be null");
        }
        if (maxConnections < 1) {
            throw new IllegalArgumentException("maxConnections must be at least 1");
        }
        this.port = port;
        this.baseDir = baseDir.toAbsolutePath().normalize();
        this.password = password;
        this.bind = bind == null ? "127.0.0.1" : bind;
        this.tlsKeystore = tlsKeystore;
        this.tlsPassword = tlsPassword;
        this.maxConnections = maxConnections;
    }

    /**
     * Fluent builder for {@link JadeiteServer}.
     */
    public static final class Builder {
        private final int port;
        private final Path baseDir;
        private String password;
        private String bind;
        private Path tlsKeystore;
        private String tlsPassword;
        private int maxConnections = DEFAULT_MAX_CONNECTIONS;

        private Builder(int port, Path baseDir) {
            if (port < 0 || port > 65_535) {
                throw new IllegalArgumentException("port must be between 0 and 65535: " + port);
            }
            if (baseDir == null) {
                throw new IllegalArgumentException("baseDir must not be null");
            }
            this.port = port;
            this.baseDir = baseDir;
        }

        /**
         * Sets the bind address (defaults to {@code 127.0.0.1}).
         *
         * @param bind hostname or IP address
         * @return this builder
         */
        public Builder bind(String bind) {
            this.bind = bind;
            return this;
        }

        /**
         * Sets the server administrator password (required when binding to a non-loopback address).
         *
         * @param password server password, or {@code null} for no password on loopback
         * @return this builder
         */
        public Builder password(String password) {
            this.password = password;
            return this;
        }

        /**
         * Configures TLS with a PKCS12 or JKS keystore (required when binding to a non-loopback address).
         *
         * @param keystore path to the keystore file
         * @param password keystore password
         * @return this builder
         */
        public Builder tls(Path keystore, String password) {
            this.tlsKeystore = keystore;
            this.tlsPassword = password;
            return this;
        }

        /**
         * Sets the maximum number of concurrent client connections.
         *
         * @param maxConnections positive connection limit
         * @return this builder
         */
        public Builder maxConnections(int maxConnections) {
            if (maxConnections < 1) {
                throw new IllegalArgumentException("maxConnections must be at least 1");
            }
            this.maxConnections = maxConnections;
            return this;
        }

        /**
         * Builds the server without starting it.
         *
         * @return a configured {@link JadeiteServer}
         */
        public JadeiteServer build() {
            return new JadeiteServer(port, baseDir, password, bind, tlsKeystore, tlsPassword, maxConnections);
        }

        /**
         * Builds and starts the server.
         *
         * @return the running {@link JadeiteServer}
         * @throws SQLException if starting the server fails
         */
        public JadeiteServer start() throws SQLException {
            JadeiteServer server = build();
            server.start();
            return server;
        }
    }

    /**
     * Starts listening for incoming TCP connections. When {@code port} is {@code 0},
     * retrieve the assigned port with {@link #port()}.
     *
     * @throws SQLException if the server is already running, security requirements are not met, or binding fails
     */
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
            if (password == null || password.isEmpty()) {
                throw new SQLNonTransientConnectionException(
                        "a non-empty password (JADEITE_SERVER_PASSWORD or --password) is required when listening on a non-loopback address", "08001");
            }
        }
        if (tlsKeystore != null && tlsPassword == null) {
            throw new SQLNonTransientConnectionException("the TLS keystore needs a password (JADEITE_TLS_PASSWORD or --tls-password)", "08001");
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
        rejectPool = new ThreadPoolExecutor(0, 4, 30, TimeUnit.SECONDS, new ArrayBlockingQueue<>(32),
                r -> {
                    Thread t = new Thread(r, "jadeite-reject");
                    t.setDaemon(true);
                    return t;
                },
                (r, ex) -> {
                    if (r instanceof RejectTask task) {
                        task.closeQuietly();
                    }
                });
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

    /**
     * Stops the server, closing the listening socket and active client connections.
     *
     * @throws SQLException never thrown in current implementation; retained for JDBC/AutoCloseable convenience
     */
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
        try {
            acceptThread.join(5_000);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        if (rejectPool != null) {
            rejectPool.shutdownNow();
            rejectPool = null;
        }
        List<Handler> open = List.copyOf(handlers);
        for (Handler h : open) {
            h.cancel(0); // inaczej wątek zostałby w silniku do końca długiej instrukcji
            h.thread.interrupt();
            try {
                h.socket.close();
            } catch (IOException ignored) {
                // jak wyżej
            }
        }
        try {
            for (Handler h : open) {
                h.thread.join(5_000);
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    /**
     * Returns the listening TCP port (or the OS-assigned port after {@link #start()} when configured as {@code 0}).
     *
     * @return listening port number
     */
    public int port() {
        ServerSocket socket = serverSocket;
        return socket == null ? port : socket.getLocalPort();
    }

    /**
     * Returns whether the server is currently accepting connections.
     *
     * @return {@code true} while running
     */
    public boolean isRunning() {
        return running;
    }

    /**
     * Returns the maximum number of concurrent client connections.
     *
     * @return connection limit
     */
    public int maxConnections() {
        return maxConnections;
    }

    /**
     * Updates the maximum number of concurrent client connections (excess clients receive SQLSTATE {@code 53300}).
     *
     * @param maxConnections positive connection limit
     */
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

    /**
     * Starts the server from the command line. Prefer {@code JADEITE_SERVER_PASSWORD} and
     * {@code JADEITE_TLS_PASSWORD} environment variables over command-line password flags.
     *
     * @param args command-line arguments
     * @throws SQLException if starting the server fails
     */
    public static void main(String[] args) throws SQLException {
        for (String arg : args) {
            if ("--help".equals(arg) || "-h".equals(arg)) {
                System.out.println("usage: JadeiteServer [--port <n>] [--dir <directory>] [--password <secret>] [--bind <address>]"
                        + " [--tls-keystore <file> --tls-password <secret>] [--max-connections <n>]\n"
                        + "Passwords on the command line are visible to other users of this computer;"
                        + " the variables JADEITE_SERVER_PASSWORD and JADEITE_TLS_PASSWORD are not.");
                return;
            }
        }
        JadeiteServer server;
        try {
            server = configured(args, System.getenv());
        } catch (RuntimeException e) {
            System.err.println("usage: JadeiteServer [--port <n>] [--dir <directory>] [--password <secret>] [--bind <address>]"
                    + " [--tls-keystore <file> --tls-password <secret>] [--max-connections <n>]\n"
                    + "Passwords on the command line are visible to other users of this computer;"
                    + " the variables JADEITE_SERVER_PASSWORD and JADEITE_TLS_PASSWORD are not.");
            System.exit(1);
            return;
        }
        server.start();
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            try {
                server.stop();
            } catch (SQLException ignored) {
                // sprzątanie przy zamykaniu JVM nie ma komu zgłosić błędu
            }
        }));
        System.out.println("Jadeite server listening on " + server.bind + ":" + server.port() + ", databases in " + server.baseDir);
        // wątek nasłuchu nie jest demonem, więc JVM zostaje przy życiu po powrocie z main
    }

    /** Serwer z argumentów terminala, a hasła, których w nich nie ma, ze zmiennych środowiskowych. */
    static JadeiteServer configured(String[] args, Map<String, String> environment) {
        int port = DEFAULT_PORT;
        Path dir = Path.of(".");
        String password = secret(environment, "JADEITE_SERVER_PASSWORD");
        String bind = null;
        Path tlsKeystore = null;
        String tlsPassword = secret(environment, "JADEITE_TLS_PASSWORD");
        int maxConnections = DEFAULT_MAX_CONNECTIONS;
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
        return builder(port, dir)
                .password(password)
                .bind(bind)
                .tls(tlsKeystore, tlsPassword)
                .maxConnections(maxConnections)
                .build();
    }

    /** Pusta zmienna znaczy to samo co jej brak, a nie puste hasło. */
    private static String secret(Map<String, String> environment, String name) {
        String value = environment.get(name);
        return value == null || value.isEmpty() ? null : value;
    }

    private void acceptLoop() {
        while (running) {
            Socket socket;
            try {
                socket = serverSocket.accept();
            } catch (IOException e) {
                if (!running || serverSocket.isClosed()) {
                    return;
                }
                // przejściowe (np. wyczerpane deskryptory plików): następne połączenia mają się znowu udawać
                System.err.println("Jadeite server cannot accept a connection: " + e);
                pause();
                continue;
            }
            if (handlers.size() >= maxConnections) {
                ExecutorService pool = rejectPool;
                if (pool != null) {
                    pool.execute(new RejectTask(socket));
                } else {
                    closeQuietly(socket);
                }
                continue;
            }
            Handler h = new Handler(socket);
            handlers.add(h);
            try {
                h.thread.start();
            } catch (Throwable t) { // zwykle OutOfMemoryError: system nie dał kolejnego wątku; już połączeni pracują dalej
                handlers.remove(h);
                closeQuietly(socket);
                System.err.println("Jadeite server cannot serve a connection: " + t);
            }
        }
    }

    /** Krótka przerwa przed ponowieniem, żeby trwały błąd nie zajął całego procesora. */
    private static void pause() {
        try {
            Thread.sleep(100);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private static void closeQuietly(Socket socket) {
        try {
            socket.close();
        } catch (IOException ignored) {
            // zamykanie przy błędzie nie zgłasza wyjątku
        }
    }

    /**
     * Obsługuje {@code [CANCEL][klucz][numer instrukcji u64]} – pierwszą i jedyną ramkę osobnego połączenia. Klucz (128 losowych
     * bitów) zastępuje hasło. Odpowiedź jest taka sama przy złym kluczu, żeby nic nie zdradzać.
     */
    private byte[] cancelRequest(byte[] frame) {
        Wire.Reader r = new Wire.Reader(frame);
        r.readByte();
        byte[] key = r.readBytes();
        long statement = r.readLong();
        for (Handler h : handlers) {
            if (MessageDigest.isEqual(h.cancelKey, key)) {
                h.cancel(statement);
            }
        }
        return new Wire.Writer().u8(0).toArray();
    }

    /** Odmowa przy limicie połączeń: poza acceptThread, z krótkim limitem czasu i rozmiaru handshake. */
    private final class RejectTask implements Runnable {
        private final Socket socket;

        RejectTask(Socket socket) {
            this.socket = socket;
        }

        void closeQuietly() {
            JadeiteServer.closeQuietly(socket);
        }

        @Override
        public void run() {
            try (Socket s = socket) {
                long deadline = System.nanoTime() + REJECT_TIMEOUT_MS * 1_000_000L;
                InputStream in = s.getInputStream();
                byte[] head = readExact(s, in, 4, deadline);
                byte[] frame = null;
                if (head != null) {
                    int len = le(head);
                    if (len > 0 && len <= MAX_HANDSHAKE_FRAME) {
                        frame = readExact(s, in, len, deadline); // treść handshake – pomijana
                    }
                }
                // anulowanie przechodzi mimo limitu: to ono może zwolnić zajęte połączenia
                byte[] body = frame != null && frame[0] == CANCEL ? cancelRequest(frame) : new Wire.Writer().error(new SQLException(
                        "too many connections to the Jadeite server (limit " + maxConnections + ")", "53300")).toArray();
                OutputStream out = s.getOutputStream();
                out.write(le(body.length));
                out.write(body);
                out.flush();
            } catch (IOException | RuntimeException ignored) {
                // odmowa nie ma komu zgłosić błędu
            }
        }
    }

    /** Czyta dokładnie {@code n} bajtów mieszcząc się w łącznym limicie czasu {@code deadlineNanos} (ochrona przed Slowloris). */
    private static byte[] readExact(Socket socket, InputStream in, int n, long deadlineNanos) throws IOException {
        byte[] buf = new byte[n];
        int off = 0;
        while (off < n) {
            if (deadlineNanos != 0) {
                long remMs = (deadlineNanos - System.nanoTime()) / 1_000_000L;
                if (remMs <= 0) {
                    throw new IOException("handshake timed out");
                }
                socket.setSoTimeout((int) Math.min(remMs, Integer.MAX_VALUE));
            }
            int read = in.read(buf, off, n - off);
            if (read < 0) {
                return off == 0 ? null : throwTruncated();
            }
            off += read;
        }
        return buf;
    }

    private static byte[] throwTruncated() throws IOException {
        throw new IOException("truncated frame");
    }

    /** Ścieżka ograniczona do katalogu serwera (baza, kopia zapasowa, archiwum WAL – serwer nie pisze poza nim). */
    private String confine(String path) throws SQLException {
        Path p;
        try {
            p = baseDir.resolve(path).normalize();
        } catch (InvalidPathException e) {
            throw escape(path);
        }
        if (!p.startsWith(baseDir)) {
            throw escape(path);
        }
        // symlinki: realpath najgłębszego istniejącego przodka musi zostać w katalogu serwera
        // (nieistniejąca końcówka nie może zawierać symlinków)
        try {
            Path existing = p;
            while (existing != null && !Files.exists(existing, LinkOption.NOFOLLOW_LINKS)) {
                existing = existing.getParent();
            }
            if (existing == null || !existing.toRealPath().startsWith(baseDir.toRealPath())) {
                throw escape(path);
            }
        } catch (NoSuchFileException e) {
            // wiszący symlink (istnieje z NOFOLLOW_LINKS, ale cel nie istnieje) – odrzucamy jak ucieczkę
            throw escape(path);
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
        InetAddress addr = socket.getInetAddress();
        AuthFailures f = authFailures.get(addr);
        if (f == null) {
            return;
        }
        long now = System.nanoTime();
        if (now - f.lastNanos() > AUTH_RESET_WINDOW_NANOS) {
            authFailures.remove(addr, f);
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
        if (authFailures.size() >= MAX_AUTH_ENTRIES) {
            authFailures.entrySet().removeIf(e -> now - e.getValue().lastNanos() > AUTH_RESET_WINDOW_NANOS);
            if (authFailures.size() >= MAX_AUTH_ENTRIES) {
                authFailures.clear();
            }
        }
        authFailures.compute(socket.getInetAddress(), (addr, f) ->
                f == null || now - f.lastNanos() > AUTH_RESET_WINDOW_NANOS
                        ? new AuthFailures(1, now)
                        : new AuthFailures(f.count() + 1, now));
    }

    /** Ścieżka bazy: {@code mem:} przechodzi bez zmian (rejestr serwera), pliki (i plik {@code -wal}) ograniczone do katalogu. */
    private String resolve(String path) throws SQLException {
        if (path.startsWith("mem:")) {
            return path;
        }
        String confined = confine(path);
        if (Path.of(confined).equals(baseDir)) {
            throw escape(path);
        }
        confine(confined + "-wal");
        return confined;
    }

    /**
     * Ustawienia otwarcia: katalog serwera dla {@code BACKUP TO} (sprawdza go rdzeń, bo ścieżka jest w SQL); {@code walArchive} też ograniczamy do katalogu serwera i tworzymy go
     * (rdzeń wymaga istniejącego).
     */
    private byte[] confineSettings(byte[] settings, String dbPath, String role) throws SQLException {
        Wire.Reader in = new Wire.Reader(settings);
        int n = in.readInt();
        if (n < 0 || n > in.remaining()) {
            throw new IllegalArgumentException("invalid settings count " + n);
        }
        Wire.Writer out = new Wire.Writer().u32(n + 1 + (role == null ? 0 : password == null ? 2 : 1)).str(SERVER_DIR).str(baseDir.toString());
        if (role != null) {
            out.str(LOGIN).str(role);
            if (password == null) {
                out.str(LOGIN_OPTIONAL).str("true");
            }
        }
        for (int i = 0; i < n; i++) {
            String key = in.readString();
            String value = in.readString();
            if (key.equals(SERVER_DIR) || key.equals(LOGIN) || key.equals(LOGIN_OPTIONAL)) { // podrobiony klient
                throw new SQLException("unknown connection property " + key, "22023");
            }
            if (key.equals("walArchive") && !value.isEmpty()) {
                value = confine(value);
                if (Path.of(value).equals(baseDir)) {
                    throw escape(value);
                }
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
        private InputStream in;
        private OutputStream out;
        private String role; // rola do zalogowania przy otwieraniu bazy; null = administrator
        private volatile long conn; // 0 = jeszcze nie otwarto; czytane też przez cancel()
        private final byte[] cancelKey = new byte[CANCEL_KEY];
        private final Set<Long> cursors = ConcurrentHashMap.newKeySet(); // czytane też z trackedCursors()

        Handler(Socket socket) {
            this.socket = socket;
            RANDOM.nextBytes(cancelKey);
            thread = new Thread(this, "jadeite-connection");
            thread.setDaemon(true);
        }

        /** Przerywa instrukcję tego połączenia (0 = wszystkie); wołane z innych wątków. */
        void cancel(long statement) {
            long c = conn;
            if (c != 0) {
                try {
                    Native.cancel(c, statement);
                } catch (SQLException ignored) {
                    // jd_cancel nie zgłasza błędów
                }
            }
        }

        @Override
        public void run() {
            try {
                socket.setTcpNoDelay(true);
                socket.setKeepAlive(true); // martwy klient bez FIN: wykrycie na poziomie TCP
                socket.setSoTimeout((int) HANDSHAKE_TIMEOUT_MS);
                in = new BufferedInputStream(socket.getInputStream());
                out = new BufferedOutputStream(socket.getOutputStream());
                authDelay(socket);
                if (!handshake() || role != null && password != null && !login()) {
                    return;
                }
                socket.setSoTimeout(0);
                while (true) {
                    byte[] frame = readFrame(MAX_FRAME, 0);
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
            long deadline = System.nanoTime() + HANDSHAKE_TIMEOUT_MS * 1_000_000L;
            byte[] frame = readFrame(MAX_HANDSHAKE_FRAME, deadline);
            if (frame == null) {
                return false;
            }
            if (frame[0] == CANCEL) {
                try {
                    writeFrame(cancelRequest(frame));
                } catch (RuntimeException e) {
                    // ucięta ramka – zamykamy bez odpowiedzi
                }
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
                String user = r.readString();
                boolean administrator = password != null && MessageDigest.isEqual(
                        password.getBytes(StandardCharsets.UTF_8), given.getBytes(StandardCharsets.UTF_8));
                if (!administrator && given.isEmpty() && !user.isEmpty()) {
                    role = user; // hasło roli leży w bazie, więc sprawdzi je dopiero jej otwarcie
                } else if (!administrator && password != null) {
                    authFailed(socket);
                    throw new SQLException("invalid server password", "28000");
                } else {
                    authFailures.remove(socket.getInetAddress()); // sukces czyści licznik prób
                }
            } catch (SQLException e) {
                error = e;
            } catch (RuntimeException e) {
                error = new SQLException("invalid handshake message", "08P01");
            }
            writeFrame(error == null ? new Wire.Writer().u8(0).raw(cancelKey).toArray() : new Wire.Writer().error(error).toArray());
            return error == null;
        }

        /**
         * Logowanie rolą: jedyną dozwoloną ramką jest {@link Engine#OPEN}, z limitem rozmiaru i czasu jak w handshake, a po nieudanej próbie
         * połączenie się kończy (następna próba poczeka w {@link #authDelay}).
         */
        private boolean login() throws IOException {
            byte[] frame = readFrame(MAX_HANDSHAKE_FRAME, System.nanoTime() + HANDSHAKE_TIMEOUT_MS * 1_000_000L);
            if (frame == null) {
                return false;
            }
            byte[] reply;
            try {
                if (frame[0] != OPEN) {
                    throw new SQLException("log in first", "28000");
                }
                reply = dispatch(frame);
                authFailures.remove(socket.getInetAddress());
            } catch (SQLException e) {
                if ("28P01".equals(e.getSQLState())) {
                    authFailed(socket);
                }
                reply = new Wire.Writer().error(e).toArray();
            } catch (RuntimeException e) {
                reply = new Wire.Writer().error(new SQLException("invalid message from the JDBC driver: " + e, "08P01")).toArray();
            }
            writeFrame(reply);
            return conn != 0;
        }

        private long requireConn(long c) throws SQLException {
            if (conn == 0 || c != conn) {
                throw new SQLException("invalid connection handle", "08003");
            }
            return conn;
        }

        private long requireCursor(long cursor) throws SQLException {
            if (!cursors.contains(cursor)) {
                throw new SQLException("invalid cursor handle", "24000");
            }
            return cursor;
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
                    String resolved = resolve(path);
                    byte[] settings = confineSettings(r.readBytes(), path, role);
                    Engine.Opened opened = Native.open(resolved, settings);
                    conn = opened.handle();
                    w.u64(conn).str(opened.user());
                }
                case CLOSE -> {
                    long c = requireConn(r.readLong());
                    for (long cur : cursors) {
                        Native.closeCursor(cur);
                    }
                    cursors.clear();
                    Native.close(c);
                    conn = 0;
                }
                case EXECUTE -> {
                    long c = requireConn(r.readLong());
                    String sql = r.readString();
                    byte[] params = r.readBytes();
                    int fetch = r.readInt();
                    int flags = r.readInt();
                    long statement = r.readLong();
                    long timeout = r.readLong();
                    Wire.Reader res = Native.execute(c, sql, params, fetch, flags, statement, timeout);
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
                    long cursor = requireCursor(r.readLong());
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
                    long cursor = requireCursor(r.readLong());
                    Native.closeCursor(cursor);
                    cursors.remove(cursor);
                }
                case BLOB_CREATE -> w.u64(Native.blobCreate(requireConn(r.readLong())));
                case BLOB_READ -> {
                    long c = requireConn(r.readLong());
                    long blob = r.readLong();
                    long offset = r.readLong();
                    int len = r.readInt();
                    if (len < 0) {
                        throw new SQLException("Blob read length must not be negative.", "22023");
                    }
                    w.bytes(Native.blobRead(c, blob, offset, len));
                }
                case BLOB_WRITE -> {
                    long c = requireConn(r.readLong());
                    long blob = r.readLong();
                    long offset = r.readLong();
                    byte[] data = r.readBytes();
                    if (data.length > 4 * 1024 * 1024) {
                        throw new SQLException("Blob write chunk exceeds maximum size.", "22023");
                    }
                    w.u64(Native.blobWrite(c, blob, offset, data));
                }
                case BLOB_TRUNCATE -> {
                    long c = requireConn(r.readLong());
                    long blob = r.readLong();
                    long newLen = r.readLong();
                    Native.blobTruncate(c, blob, newLen);
                }
                case BLOB_CLOSE -> {
                    long c = requireConn(r.readLong());
                    long blob = r.readLong();
                    Native.blobClose(c, blob);
                }
                case COMMIT -> w.raw(Native.commit(requireConn(r.readLong())).rest());
                case ROLLBACK -> Native.rollback(requireConn(r.readLong()));
                case SET -> {
                    long c = requireConn(r.readLong());
                    int what = r.readInt();
                    int value = r.readInt();
                    Native.set(c, what, value);
                }
                case BACKUP -> {
                    long c = requireConn(r.readLong());
                    String path = r.readString();
                    int mode = r.readInt();
                    String password = r.readOptString();
                    String confined = confine(path);
                    if (Path.of(confined).equals(baseDir)) {
                        throw escape(path);
                    }
                    confine(confined + "-partial");
                    Native.backup(c, confined, mode, password);
                }
                case CHANGE_PASSWORD -> {
                    long c = requireConn(r.readLong());
                    String password = r.readString();
                    Native.changePassword(c, password);
                }
                case CHECKPOINT -> Native.checkpoint(requireConn(r.readLong()));
                case STOP_KEEP_ALIVE -> Native.stopKeepAlive(requireConn(r.readLong()));
                case LAST_COMMIT -> w.u64(Native.lastCommit(requireConn(r.readLong())));
                case NOTIFICATIONS -> {
                    long c = requireConn(r.readLong());
                    // porcjami: po zamknięciu serwera wątek nie może tu zostać na długo
                    w.raw(Native.notifications(c, Math.min(Math.max(r.readInt(), 0), MAX_WAIT)).rest());
                }
                case INDEXES -> w.raw(Native.indexesRaw(requireConn(r.readLong())).rest());
                case DESCRIBE -> {
                    long c = requireConn(r.readLong());
                    String sql = r.readString();
                    w.raw(Native.describe(c, sql, r.readBytes()).rest());
                }
                case IMPORT -> {
                    long c = requireConn(r.readLong());
                    int step = r.readInt();
                    boolean continueOnError = r.readByte() != 0;
                    w.raw(Native.importScript(c, step, continueOnError, r.readBytes()).rest());
                }
                case PING -> { }
                default -> throw new IllegalStateException("unknown message type " + type);
            }
            return w.toArray();
        }

        /** Ramka albo {@code null} przy EOF; ucięta ramka, zła długość albo przekroczenie czasu to błąd sieci. */
        private byte[] readFrame(int maxLen, long deadlineNanos) throws IOException {
            byte[] head = readExact(socket, in, 4, deadlineNanos);
            if (head == null) {
                return null;
            }
            int len = le(head);
            if (len < 1 || len > maxLen) {
                throw new IOException("invalid frame length " + len);
            }
            // przyrostowo: zadeklarowana długość nie alokuje pamięci, dopóki bajty nie napłyną
            ByteArrayOutputStream buf = new ByteArrayOutputStream(Math.min(len, 64 * 1024));
            byte[] chunk = new byte[64 * 1024];
            while (buf.size() < len) {
                if (deadlineNanos != 0) {
                    long remMs = (deadlineNanos - System.nanoTime()) / 1_000_000L;
                    if (remMs <= 0) {
                        throw new IOException("handshake timed out");
                    }
                    socket.setSoTimeout((int) Math.min(remMs, Integer.MAX_VALUE));
                }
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