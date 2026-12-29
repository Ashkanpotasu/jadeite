package io.github.ashkanpotasu.jadeite;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.util.List;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;
import javax.net.ssl.TrustManagerFactory;

/**
 * Silnik zdalny: połączenie TCP z {@link JadeiteServer} (tryb serwerowy). Wywołania {@link Engine} idą jako
 * ramki {@code [długość u32][rodzaj u8][treść]}, a odpowiedzi mają postać bufora biblioteki natywnej
 * ({@code [status][treść]}, kodowanie {@link Wire}) – to samo co w {@link LocalEngine}, tylko po sieci.
 *
 * <p>Jeden socket obsługuje jedno połączenie JDBC; wywołania są szeregowane ({@code synchronized}), bo protokół
 * to pytanie–odpowiedź (wyjątek: {@link #cancel} idzie osobnym połączeniem). Zerwane połączenie daje 08006, dalsze wywołania 08003; serwer sprząta uchwyty po EOF.
 */
final class RemoteEngine implements Engine {
    private static final int MAX_FRAME = Integer.MAX_VALUE - 8;

    private final String host;
    private final int port;
    private final SSLSocketFactory tls; // null = bez TLS
    private final int connectTimeout;
    private final Socket socket;
    private final InputStream in;
    private final OutputStream out;
    /** Losowy klucz od serwera; tylko z nim {@link #cancel} przerwie instrukcję tego połączenia. */
    private final byte[] cancelKey;
    private boolean broken;

    /**
     * Łączy się i uzgadnia wersję protokołu (jak kontrola {@code jd_protocol} w trybie wbudowanym).
     * {@code user}: rola bazy; liczy się tylko bez {@code serverPassword}, a jej hasło idzie dopiero w {@link #open}.
     * {@code tls}: certyfikat serwera sprawdzany z {@code trustStore} (null = domyślny zaufane CA Javy)
     * i musi pasować do adresu (weryfikacja nazwy hosta, SAN w certyfikacie).
     * {@code socketTimeout}: limit odczytu w milisekundach (0 = bez limitu, jak socketTimeout w pgjdbc);
     * przekroczenie zrywa połączenie (08006).
     */
    RemoteEngine(String host, int port, String serverPassword, String user, boolean tls, String trustStore, String trustStorePassword,
            int socketTimeout) throws SQLException {
        this.host = host;
        this.port = port;
        this.tls = tls ? sslFactory(trustStore, trustStorePassword) : null;
        connectTimeout = socketTimeout > 0 ? socketTimeout : 10_000;
        socket = connect();
        try {
            in = new BufferedInputStream(socket.getInputStream());
            out = new BufferedOutputStream(socket.getOutputStream());
            cancelKey = request(new Wire.Writer().u8(HANDSHAKE).u32(PROTOCOL).str(serverPassword == null ? "" : serverPassword)
                    .str(user == null ? "" : user)).rest();
            socket.setSoTimeout(socketTimeout);
        } catch (IOException e) {
            dispose();
            throw cannotConnect(e);
        } catch (SQLException | RuntimeException e) {
            dispose();
            throw e;
        }
    }

    /** Nowe połączenie TCP (z TLS i sprawdzeniem certyfikatu), z limitem czasu na odpowiedź {@link #connectTimeout}. */
    private Socket connect() throws SQLException {
        Socket s = null;
        try {
            s = tls == null ? new Socket() : tls.createSocket();
            if (s instanceof SSLSocket ssl) {
                SSLParameters p = ssl.getSSLParameters();
                p.setEndpointIdentificationAlgorithm("HTTPS");
                ssl.setSSLParameters(p);
            }
            s.connect(new InetSocketAddress(host, port), connectTimeout);
            s.setSoTimeout(connectTimeout);
            if (s instanceof SSLSocket ssl) {
                ssl.startHandshake();
            }
            s.setTcpNoDelay(true);
            s.setKeepAlive(true); // martwy serwer bez FIN: wykrycie na poziomie TCP
            return s;
        } catch (IOException | RuntimeException e) {
            closeQuietly(s);
            throw cannotConnect(e);
        }
    }

    private SQLException cannotConnect(Exception e) {
        return new SQLNonTransientConnectionException("cannot connect to the Jadeite server at " + host + ":" + port + ": " + e, "08001", e);
    }

    private static SSLSocketFactory sslFactory(String trustStore, String trustStorePassword) throws SQLException {
        try {
            TrustManagerFactory tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            if (trustStore == null) {
                tmf.init((KeyStore) null); // domyślny magazyn zaufanych CA Javy
            } else {
                tmf.init(KeyStore.getInstance(new File(trustStore), trustStorePassword.toCharArray()));
            }
            SSLContext ctx = SSLContext.getInstance("TLS");
            ctx.init(null, tmf.getTrustManagers(), null);
            return ctx.getSocketFactory();
        } catch (GeneralSecurityException | IOException e) {
            throw new SQLNonTransientConnectionException("cannot set up TLS: " + e, "08001", e);
        }
    }

    @Override
    public Opened open(String path, byte[] settings) throws SQLException {
        return Opened.read(request(new Wire.Writer().u8(OPEN).str(path).bytes(settings)));
    }

    @Override
    public void close(long conn) {
        try {
            request(new Wire.Writer().u8(CLOSE).u64(conn));
        } catch (SQLException ignored) {
            // serwer i tak posprząta po zamknięciu socketu
        } finally {
            dispose();
        }
    }

    @Override
    public Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags, long statement, long timeout) throws SQLException {
        return request(new Wire.Writer().u8(EXECUTE).u64(conn).str(sql).bytes(params).u32(fetch).u32(flags).u64(statement).u64(timeout));
    }

    /**
     * Osobnym, krótkim połączeniem, jak w PostgreSQL: główne czeka właśnie na odpowiedź. Zamiast hasła idzie klucz.
     * Celowo bez {@code synchronized}.
     */
    @Override
    public void cancel(long conn, long statement) throws SQLException {
        try (Socket s = connect()) {
            exchange(s.getInputStream(), s.getOutputStream(), new Wire.Writer().u8(CANCEL).bytes(cancelKey).u64(statement));
        } catch (IOException | RuntimeException e) {
            throw new SQLNonTransientConnectionException("cannot send the cancel request to the Jadeite server: " + e, "08006", e);
        }
    }

    @Override
    public Wire.Reader importScript(long conn, int step, boolean continueOnError, byte[] data) throws SQLException {
        return request(new Wire.Writer().u8(IMPORT).u64(conn).u32(step).u8(continueOnError ? 1 : 0).bytes(data));
    }

    @Override
    public Description describe(long conn, String sql, byte[] params) throws SQLException {
        return Engine.readDescription(request(new Wire.Writer().u8(DESCRIBE).u64(conn).str(sql).bytes(params)));
    }

    @Override
    public Wire.Reader fetch(long cursor, int fetch) throws SQLException {
        return request(new Wire.Writer().u8(FETCH).u64(cursor).u32(fetch));
    }

    @Override
    public void closeCursor(long cursor) throws SQLException {
        request(new Wire.Writer().u8(CURSOR_CLOSE).u64(cursor));
    }

    @Override
    public long blobCreate(long conn) throws SQLException {
        return request(new Wire.Writer().u8(BLOB_CREATE).u64(conn)).readLong();
    }

    @Override
    public byte[] blobRead(long conn, long blob, long offset, int len) throws SQLException {
        return request(new Wire.Writer().u8(BLOB_READ).u64(conn).u64(blob).u64(offset).u32(len)).readBytes();
    }

    @Override
    public long blobWrite(long conn, long blob, long offset, byte[] data) throws SQLException {
        return request(new Wire.Writer().u8(BLOB_WRITE).u64(conn).u64(blob).u64(offset).bytes(data)).readLong();
    }

    @Override
    public void blobTruncate(long conn, long blob, long newLen) throws SQLException {
        request(new Wire.Writer().u8(BLOB_TRUNCATE).u64(conn).u64(blob).u64(newLen));
    }

    @Override
    public void blobClose(long conn, long blob) throws SQLException {
        request(new Wire.Writer().u8(BLOB_CLOSE).u64(conn).u64(blob));
    }

    @Override
    public List<Wire.Warning> commit(long conn) throws SQLException {
        return request(new Wire.Writer().u8(COMMIT).u64(conn)).readWarnings();
    }

    @Override
    public void rollback(long conn) throws SQLException {
        request(new Wire.Writer().u8(ROLLBACK).u64(conn));
    }

    @Override
    public void set(long conn, int what, int value) throws SQLException {
        request(new Wire.Writer().u8(SET).u64(conn).u32(what).u32(value));
    }

    @Override
    public void backup(long conn, String path, int mode, String password) throws SQLException {
        request(new Wire.Writer().u8(BACKUP).u64(conn).str(path).u32(mode).optStr(password));
    }

    @Override
    public void changePassword(long conn, String password) throws SQLException {
        request(new Wire.Writer().u8(CHANGE_PASSWORD).u64(conn).str(password));
    }

    @Override
    public void checkpoint(long conn) throws SQLException {
        request(new Wire.Writer().u8(CHECKPOINT).u64(conn));
    }

    @Override
    public void stopKeepAlive(long conn) throws SQLException {
        request(new Wire.Writer().u8(STOP_KEEP_ALIVE).u64(conn));
    }

    @Override
    public long lastCommit(long conn) throws SQLException {
        return request(new Wire.Writer().u8(LAST_COMMIT).u64(conn)).readLong();
    }

    /** Czeka porcjami krótszymi niż limit odpowiedzi serwera, żeby długie czekanie nie wyglądało na zerwane połączenie. */
    @Override
    public List<JadeiteNotification> notifications(long conn, int wait) throws SQLException {
        int limit = networkTimeout();
        int part = limit == 0 ? wait : Math.min(wait, limit / 2);
        return Engine.readNotifications(request(new Wire.Writer().u8(NOTIFICATIONS).u64(conn).u32(part)));
    }

    @Override
    public List<Index> indexes(long conn) throws SQLException {
        return Engine.readIndexes(request(new Wire.Writer().u8(INDEXES).u64(conn)));
    }

    @Override
    public Wire.Reader restore(byte[] request) throws SQLException {
        throw JadeiteConnection.unsupported("restore() on a server connection (run it on the server host)");
    }

    @Override
    public long pruneArchive(byte[] request) throws SQLException {
        throw JadeiteConnection.unsupported("pruneArchive() on a server connection (run it on the server host)");
    }

    @Override
    public synchronized boolean ping(long conn, int timeout) {
        try {
            int usual = networkTimeout();
            boolean shorter = timeout > 0 && (usual == 0 || timeout < usual);
            if (shorter) {
                setNetworkTimeout(timeout);
            }
            request(new Wire.Writer().u8(PING).u64(conn)); // po przekroczeniu czasu zrywa połączenie, więc nie ma czego przywracać
            if (shorter) {
                setNetworkTimeout(usual);
            }
            return true;
        } catch (SQLException e) {
            return false;
        }
    }

    @Override
    public void setNetworkTimeout(int milliseconds) throws SQLException {
        try {
            socket.setSoTimeout(milliseconds);
        } catch (IOException e) {
            throw new SQLNonTransientConnectionException("the connection to the Jadeite server failed: " + e, "08006", e);
        }
    }

    @Override
    public int networkTimeout() throws SQLException {
        try {
            return socket.getSoTimeout();
        } catch (IOException e) {
            throw new SQLNonTransientConnectionException("the connection to the Jadeite server failed: " + e, "08006", e);
        }
    }

    /** Zamyka socket bez komunikatów protokołu (także po błędzie); serwer sprząta uchwyty po EOF. */
    void dispose() {
        closeQuietly(socket);
    }

    private static void closeQuietly(Socket s) {
        if (s == null) {
            return;
        }
        try {
            s.close();
        } catch (IOException ignored) {
            // zamknięcie socketu nie ma błędu, który dałoby się obsłużyć
        }
    }

    /** Wysyła ramkę i czyta odpowiedź; błąd SQL z serwera wraca jako wyjątek, błąd sieci zamyka połączenie. */
    private synchronized Wire.Reader request(Wire.Writer payload) throws SQLException {
        if (broken) {
            throw new SQLNonTransientConnectionException("the connection to the Jadeite server is closed", "08003");
        }
        try {
            return exchange(in, out, payload);
        } catch (IOException e) {
            broken = true;
            dispose();
            throw new SQLNonTransientConnectionException("the connection to the Jadeite server failed: " + e, "08006", e);
        } catch (RuntimeException e) {
            // uszkodzona odpowiedź (np. ucięty błąd) – błąd protokołu, nie niekontrolowany wyjątek
            broken = true;
            dispose();
            throw new SQLNonTransientConnectionException("invalid response from the Jadeite server: " + e, "08P01", e);
        }
    }

    /** Jedno pytanie i odpowiedź; błąd zgłoszony przez serwer wraca jako {@link SQLException}. */
    private static Wire.Reader exchange(InputStream in, OutputStream out, Wire.Writer payload) throws IOException, SQLException {
        byte[] body = payload.toArray();
        out.write(le(body.length));
        out.write(body);
        out.flush();
        byte[] head = in.readNBytes(4);
        if (head.length != 4) {
            throw new IOException("the server closed the connection");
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
                throw new IOException("the server closed the connection mid-response");
            }
            buf.write(chunk, 0, n);
        }
        Wire.Reader r = new Wire.Reader(buf.toByteArray());
        if (r.readByte() != 0) {
            throw r.readError();
        }
        return r;
    }

    private static byte[] le(int v) {
        return new byte[] {(byte) v, (byte) (v >>> 8), (byte) (v >>> 16), (byte) (v >>> 24)};
    }

    private static int le(byte[] b) {
        return (b[0] & 0xff) | (b[1] & 0xff) << 8 | (b[2] & 0xff) << 16 | (b[3] & 0xff) << 24;
    }
}