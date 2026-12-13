package io.github.ashkanpotasu.jadeite;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.util.List;

/**
 * Silnik zdalny: połączenie TCP z {@link JadeiteServer} (tryb serwerowy). Wywołania {@link Engine} idą jako
 * ramki {@code [długość u32][rodzaj u8][treść]}, a odpowiedzi mają postać bufora biblioteki natywnej
 * ({@code [status][treść]}, kodowanie {@link Wire}) – to samo co w {@link LocalEngine}, tylko po sieci.
 *
 * <p>Jeden socket obsługuje jedno połączenie JDBC; wywołania są szeregowane ({@code synchronized}), bo protokół
 * to pytanie–odpowiedź. Zerwane połączenie daje 08006, dalsze wywołania 08003; serwer sprząta uchwyty po EOF.
 */
final class RemoteEngine implements Engine {
    private static final int MAX_FRAME = Integer.MAX_VALUE - 8;

    private final Socket socket;
    private final InputStream in;
    private final OutputStream out;
    private boolean broken;

    /** Łączy się i uzgadnia wersję protokołu (jak kontrola {@code jd_protocol} w trybie wbudowanym). */
    RemoteEngine(String host, int port) throws SQLException {
        socket = new Socket();
        try {
            socket.connect(new InetSocketAddress(host, port), 10_000);
            socket.setTcpNoDelay(true);
            in = new BufferedInputStream(socket.getInputStream());
            out = new BufferedOutputStream(socket.getOutputStream());
            request(new Wire.Writer().u8(HANDSHAKE).u32(PROTOCOL));
        } catch (IOException e) {
            dispose();
            throw new SQLNonTransientConnectionException(
                    "cannot connect to the Jadeite server at " + host + ":" + port + ": " + e, "08001", e);
        } catch (SQLException | RuntimeException e) {
            dispose();
            throw e;
        }
    }

    @Override
    public long open(String path, byte[] settings) throws SQLException {
        return request(new Wire.Writer().u8(OPEN).str(path).bytes(settings)).readLong();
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
    public Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags) throws SQLException {
        return request(new Wire.Writer().u8(EXECUTE).u64(conn).str(sql).bytes(params).u32(fetch).u32(flags));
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
    public void commit(long conn) throws SQLException {
        request(new Wire.Writer().u8(COMMIT).u64(conn));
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
    public long lastCommit(long conn) throws SQLException {
        return request(new Wire.Writer().u8(LAST_COMMIT).u64(conn)).readLong();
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
    public boolean ping(long conn) {
        try {
            request(new Wire.Writer().u8(PING).u64(conn));
            return true;
        } catch (SQLException e) {
            return false;
        }
    }

    /** Zamyka socket bez komunikatów protokołu (także po błędzie); serwer sprząta uchwyty po EOF. */
    void dispose() {
        try {
            socket.close();
        } catch (IOException ignored) {
            // zamknięcie socketu nie ma błędu, który dałoby się obsłużyć
        }
    }

    /** Wysyła ramkę i czyta odpowiedź; błąd SQL z serwera wraca jako wyjątek, błąd sieci zamyka połączenie. */
    private Wire.Reader request(Wire.Writer payload) throws SQLException {
        synchronized (this) {
            if (broken) {
                throw new SQLNonTransientConnectionException("the connection to the Jadeite server is closed", "08003");
            }
            try {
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
                byte[] reply = in.readNBytes(len);
                if (reply.length != len) {
                    throw new IOException("the server closed the connection mid-response");
                }
                Wire.Reader r = new Wire.Reader(reply);
                if (r.readByte() != 0) {
                    throw r.readError();
                }
                return r;
            } catch (IOException e) {
                broken = true;
                dispose();
                throw new SQLNonTransientConnectionException("the connection to the Jadeite server failed: " + e, "08006", e);
            }
        }
    }

    private static byte[] le(int v) {
        return new byte[] {(byte) v, (byte) (v >>> 8), (byte) (v >>> 16), (byte) (v >>> 24)};
    }

    private static int le(byte[] b) {
        return (b[0] & 0xff) | (b[1] & 0xff) << 8 | (b[2] & 0xff) << 16 | (b[3] & 0xff) << 24;
    }
}