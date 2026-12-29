package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.lang.ref.Cleaner;
import java.sql.SQLException;
import java.util.Arrays;
import java.util.Objects;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Uchwyt strumieniowego BLOB-a po stronie silnika (protokół 28), współdzielony przez licznik odwołań
 * i zabezpieczony przez {@link Cleaner}.
 */
final class StreamBlob {
    private static final Cleaner CLEANER = Cleaner.create();

    /** Próg przejścia z {@code byte[]} w pamięci na uchwyt strumieniowy (256 KiB). */
    static final int STREAM_MIN = 256 * 1024;
    /** Rozmiar porcji wysyłanej i odbieranej w jednym wywołaniu silnika (256 KiB). */
    static final int CHUNK = 256 * 1024;

    private final Engine engine;
    private final long conn;
    private final long handle;
    private final boolean writable;
    private volatile long length;
    private final AtomicInteger refs = new AtomicInteger(1);
    private final Cleaner.Cleanable cleanable;

    private record BlobCloser(Engine engine, long conn, long handle) implements Runnable {
        @Override
        public void run() {
            try {
                engine.blobClose(conn, handle);
            } catch (SQLException ignored) {
                // zamknięcie w Cleanerze nie zgłasza błędów
            }
        }
    }

    StreamBlob(Engine engine, long conn, long handle, boolean writable, long length) {
        this.engine = engine;
        this.conn = conn;
        this.handle = handle;
        this.writable = writable;
        this.length = length;
        this.cleanable = CLEANER.register(this, new BlobCloser(engine, conn, handle));
    }

    static StreamBlob create(Engine engine, long conn) throws SQLException {
        return new StreamBlob(engine, conn, engine.blobCreate(conn), true, 0);
    }

    /** Tworzy uchwyt i strumieniuje początkowy bufor oraz resztę strumienia porcjami po {@link #CHUNK}. */
    static StreamBlob upload(Engine engine, long conn, byte[] initial, int initialLen, InputStream in, long remaining)
            throws SQLException {
        StreamBlob sb = create(engine, conn);
        try {
            long off = 0;
            if (initialLen > 0) {
                sb.write(off, initial, 0, initialLen);
                off += initialLen;
            }
            if (in != null && remaining != 0) {
                byte[] buf = new byte[CHUNK];
                long left = remaining;
                while (left < 0 || left > 0) {
                    int want = left < 0 ? buf.length : (int) Math.min(buf.length, left);
                    int n = in.read(buf, 0, want);
                    if (n < 0) {
                        break;
                    }
                    if (n > 0) {
                        sb.write(off, buf, 0, n);
                        off += n;
                        if (left > 0) {
                            left -= n;
                        }
                    }
                }
            }
            return sb;
        } catch (IOException e) {
            sb.release();
            throw new SQLException("cannot read the stream", "58030", e);
        } catch (SQLException | RuntimeException e) {
            sb.release();
            throw e;
        }
    }

    Engine engine() {
        return engine;
    }

    long conn() {
        return conn;
    }

    long handle() {
        return handle;
    }

    boolean writable() {
        return writable;
    }

    boolean isShared() {
        return refs.get() > 1;
    }

    long length() {
        return length;
    }

    StreamBlob retain() {
        while (true) {
            int cur = refs.get();
            if (cur <= 0) {
                throw new IllegalStateException("blob handle already released");
            }
            if (refs.compareAndSet(cur, cur + 1)) {
                return this;
            }
        }
    }

    void release() {
        if (refs.decrementAndGet() == 0) {
            cleanable.clean();
        }
    }

    byte[] read(long offset, int len) throws SQLException {
        if (len <= 0 || offset >= length) {
            return new byte[0];
        }
        int want = (int) Math.min(len, length - offset);
        if (want <= CHUNK) {
            return engine.blobRead(conn, handle, offset, want);
        }
        byte[] out = new byte[want];
        int done = 0;
        while (done < want) {
            byte[] part = engine.blobRead(conn, handle, offset + done, Math.min(CHUNK, want - done));
            if (part.length == 0) {
                return Arrays.copyOf(out, done);
            }
            System.arraycopy(part, 0, out, done, part.length);
            done += part.length;
        }
        return out;
    }

    byte[] readAll() throws SQLException {
        int total = JadeiteBlob.length(length);
        byte[] out = new byte[total];
        int off = 0;
        while (off < total) {
            byte[] part = engine.blobRead(conn, handle, off, Math.min(CHUNK, total - off));
            if (part.length == 0) {
                return Arrays.copyOf(out, off);
            }
            System.arraycopy(part, 0, out, off, part.length);
            off += part.length;
        }
        return out;
    }

    long write(long offset, byte[] data, int off, int len) throws SQLException {
        Objects.checkFromIndexSize(off, len, data.length);
        long pos = offset;
        int at = off;
        int left = len;
        while (left > 0) {
            int take = Math.min(CHUNK, left);
            byte[] slice = (at == 0 && take == data.length) ? data : Arrays.copyOfRange(data, at, at + take);
            length = engine.blobWrite(conn, handle, pos, slice);
            pos += take;
            at += take;
            left -= take;
        }
        return len;
    }

    void truncate(long newLen) throws SQLException {
        engine.blobTruncate(conn, handle, newLen);
        length = newLen;
    }

    /** Kopiuje zawartość tego BLOB-a do nowego, zapisywalnego uchwytu na docelowym połączeniu. */
    StreamBlob copyTo(Engine targetEngine, long targetConn) throws SQLException {
        StreamBlob copy = create(targetEngine, targetConn);
        try {
            long off = 0;
            long total = length;
            while (off < total) {
                int want = (int) Math.min(CHUNK, total - off);
                byte[] part = read(off, want);
                if (part.length == 0) {
                    break;
                }
                copy.write(off, part, 0, part.length);
                off += part.length;
            }
            return copy;
        } catch (SQLException | RuntimeException e) {
            copy.release();
            throw e;
        }
    }

    /** Strumień czytający porcjami po {@link #CHUNK}; trzyma własne odwołanie do uchwytu aż do {@code close()}. */
    InputStream openInputStream(long startOffset, long maxLen) {
        retain();
        return new ChunkInputStream(this, startOffset, maxLen);
    }

    private static final class ChunkInputStream extends InputStream {
        private final StreamBlob blob;
        private long pos;
        private long left;
        private byte[] buf = new byte[0];
        private int bufPos;
        private boolean closed;

        ChunkInputStream(StreamBlob blob, long startOffset, long maxLen) {
            this.blob = blob;
            this.pos = startOffset;
            this.left = maxLen;
        }

        private void checkOpen() throws IOException {
            if (closed) {
                throw new IOException("Stream is closed");
            }
        }

        private boolean ensureBuffer() throws IOException {
            if (bufPos < buf.length) {
                return true;
            }
            if (left <= 0) {
                return false;
            }
            try {
                int want = (int) Math.min(CHUNK, left);
                byte[] next = blob.read(pos, want);
                if (next.length == 0) {
                    left = 0;
                    return false;
                }
                buf = next;
                bufPos = 0;
                return true;
            } catch (SQLException e) {
                throw new IOException(e);
            }
        }

        @Override
        public int read() throws IOException {
            checkOpen();
            if (!ensureBuffer()) {
                return -1;
            }
            int b = buf[bufPos++] & 0xff;
            pos++;
            left--;
            return b;
        }

        @Override
        public int read(byte[] b, int off, int len) throws IOException {
            Objects.checkFromIndexSize(off, len, b.length);
            checkOpen();
            if (len == 0) {
                return 0;
            }
            if (!ensureBuffer()) {
                return -1;
            }
            int take = Math.min(len, buf.length - bufPos);
            System.arraycopy(buf, bufPos, b, off, take);
            bufPos += take;
            pos += take;
            left -= take;
            return take;
        }

        @Override
        public long skip(long n) throws IOException {
            checkOpen();
            if (n <= 0 || left <= 0) {
                return 0;
            }
            long take = Math.min(n, left);
            int buffered = buf.length - bufPos;
            if (take <= buffered) {
                bufPos += (int) take;
            } else {
                buf = new byte[0];
                bufPos = 0;
            }
            pos += take;
            left -= take;
            return take;
        }

        @Override
        public int available() throws IOException {
            checkOpen();
            return (int) Math.min(Math.max(buf.length - bufPos, 0), left);
        }

        @Override
        public void close() {
            if (!closed) {
                closed = true;
                buf = new byte[0];
                blob.release();
            }
        }
    }
}
