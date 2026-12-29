package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.util.List;
import java.util.function.Consumer;

/** Silnik lokalny: wywołania biblioteki natywnej ({@link Native}) – tryb wbudowany. */
final class LocalEngine implements Engine {
    static final LocalEngine INSTANCE = new LocalEngine();

    private LocalEngine() {}

    @Override
    public Opened open(String path, byte[] settings) throws SQLException {
        return Native.open(path, settings);
    }

    @Override
    public void close(long conn) throws SQLException {
        Native.close(conn);
    }

    @Override
    public Wire.Reader execute(long conn, String sql, byte[] params, int fetch, int flags, long statement, long timeout) throws SQLException {
        return Native.execute(conn, sql, params, fetch, flags, statement, timeout);
    }

    @Override
    public boolean hasBatches() {
        return true;
    }

    @Override
    public void executeBatch(long conn, String sql, List<byte[]> rows, long batch, long timeout, long[] counts, int at,
            Consumer<List<Wire.Warning>> onWarnings) throws SQLException {
        Wire.Reader r = Native.executeBatch(conn, sql, rows, batch, timeout);
        int done = r.readInt();
        if (done < 0 || done > rows.size() || done * 8L > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        for (int i = 0; i < done; i++) {
            counts[at + i] = r.readLong();
        }
        List<Wire.Warning> warnings = r.readWarnings();
        if (!warnings.isEmpty()) {
            onWarnings.accept(warnings);
        }
        if (r.readByte() != 0) {
            throw JadeiteStatement.batchFailure(r.readError(), java.util.Arrays.copyOf(counts, at + done));
        }
    }

    @Override
    public Wire.Reader importScript(long conn, int step, boolean continueOnError, byte[] data) throws SQLException {
        return Native.importScript(conn, step, continueOnError, data);
    }

    @Override
    public void cancel(long conn, long statement) throws SQLException {
        Native.cancel(conn, statement);
    }

    @Override
    public Description describe(long conn, String sql, byte[] params) throws SQLException {
        return Engine.readDescription(Native.describe(conn, sql, params));
    }

    @Override
    public Wire.Reader fetch(long cursor, int fetch) throws SQLException {
        return Native.fetch(cursor, fetch);
    }

    @Override
    public void closeCursor(long cursor) throws SQLException {
        Native.closeCursor(cursor);
    }

    @Override
    public long blobCreate(long conn) throws SQLException {
        return Native.blobCreate(conn);
    }

    @Override
    public byte[] blobRead(long conn, long blob, long offset, int len) throws SQLException {
        return Native.blobRead(conn, blob, offset, len);
    }

    @Override
    public long blobWrite(long conn, long blob, long offset, byte[] data) throws SQLException {
        return Native.blobWrite(conn, blob, offset, data);
    }

    @Override
    public void blobTruncate(long conn, long blob, long newLen) throws SQLException {
        Native.blobTruncate(conn, blob, newLen);
    }

    @Override
    public void blobClose(long conn, long blob) throws SQLException {
        Native.blobClose(conn, blob);
    }

    @Override
    public List<Wire.Warning> commit(long conn) throws SQLException {
        return Native.commit(conn).readWarnings();
    }

    @Override
    public void rollback(long conn) throws SQLException {
        Native.rollback(conn);
    }

    @Override
    public void set(long conn, int what, int value) throws SQLException {
        Native.set(conn, what, value);
    }

    @Override
    public void backup(long conn, String path, int mode, String password) throws SQLException {
        Native.backup(conn, path, mode, password);
    }

    @Override
    public void changePassword(long conn, String password) throws SQLException {
        Native.changePassword(conn, password);
    }

    @Override
    public void checkpoint(long conn) throws SQLException {
        Native.checkpoint(conn);
    }

    @Override
    public void stopKeepAlive(long conn) throws SQLException {
        Native.stopKeepAlive(conn);
    }

    @Override
    public long lastCommit(long conn) throws SQLException {
        return Native.lastCommit(conn);
    }

    @Override
    public List<JadeiteNotification> notifications(long conn, int wait) throws SQLException {
        return Engine.readNotifications(Native.notifications(conn, wait));
    }

    @Override
    public List<Index> indexes(long conn) throws SQLException {
        return Native.indexes(conn);
    }

    @Override
    public Wire.Reader restore(byte[] request) throws SQLException {
        return Native.restore(request);
    }

    @Override
    public long pruneArchive(byte[] request) throws SQLException {
        return Native.pruneArchive(request);
    }

    @Override
    public Wire.Reader recover(byte[] request) throws SQLException {
        return Native.recover(request);
    }

    @Override
    public boolean ping(long conn, int timeout) {
        return true; // baza wbudowana: otwarte połączenie zawsze działa
    }
}