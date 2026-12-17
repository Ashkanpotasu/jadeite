package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.util.List;

/** Silnik lokalny: wywołania FFM biblioteki natywnej ({@link Native}) – tryb wbudowany. */
final class LocalEngine implements Engine {
    static final LocalEngine INSTANCE = new LocalEngine();

    private LocalEngine() {}

    @Override
    public long open(String path, byte[] settings) throws SQLException {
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
    public void commit(long conn) throws SQLException {
        Native.commit(conn);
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
    public boolean ping(long conn) {
        return true; // baza wbudowana: otwarte połączenie zawsze działa
    }
}