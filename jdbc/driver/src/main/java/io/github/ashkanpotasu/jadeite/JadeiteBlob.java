package io.github.ashkanpotasu.jadeite;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.sql.Blob;
import java.sql.SQLException;
import java.util.Arrays;
import java.util.Objects;

/**
 * Wartość {@code bytea} jako {@link Blob}. Małe wartości (poniżej {@link StreamBlob#STREAM_MIN}) leżą w pamięci;
 * większe powiązane z połączeniem są automatycznie przenoszone do strumieniowego uchwytu {@link StreamBlob}
 * (bez ładowania całości w RAM po stronie Javy). Modyfikacja read-only {@link StreamBlob} z wyniku wykonuje
 * kopię (copy-on-write), więc bieżący wiersz {@code ResultSet} pozostaje nietknięty.
 */
final class JadeiteBlob implements Blob {
    private static final int OUT_BUF = 64 * 1024;

    private final Engine engine;
    private final long conn;
    private byte[] data;
    private int size;
    private StreamBlob stream;
    private BufferedBlobOutput activeOut;
    private boolean freed;

    /** Samodzielny Blob w pamięci (testy jednostkowe). */
    JadeiteBlob(byte[] data) {
        this.engine = null;
        this.conn = 0;
        this.data = data;
        this.size = data.length;
    }

    private JadeiteBlob(Engine engine, long conn, byte[] data, StreamBlob stream) {
        this.engine = engine;
        this.conn = conn;
        this.data = data;
        this.size = data == null ? 0 : data.length;
        this.stream = stream;
    }

    /** Nowy pusty Blob powiązany z połączeniem (awansuje na {@link StreamBlob} po przekroczeniu progu). */
    static JadeiteBlob forConnection(Engine engine, long conn) {
        return new JadeiteBlob(engine, conn, new byte[0], null);
    }

    /** Blob czytający ze strumieniowego uchwytu (przejmuje przekazane odwołanie). */
    static JadeiteBlob fromStream(StreamBlob stream) {
        return new JadeiteBlob(stream.engine(), stream.conn(), null, stream);
    }

    private void check() throws SQLException {
        if (freed) {
            throw freed("Blob");
        }
    }

    private void flushPending() throws SQLException {
        if (activeOut != null) {
            activeOut.flushSql();
        }
    }

    static SQLException freed(String what) {
        return new SQLException("free() was already called on this " + what, "55000");
    }

    /** Pozycja od 1 jako indeks od 0; dozwolona też tuż za końcem. */
    static int index(long pos, int size) throws SQLException {
        if (pos < 1 || pos > size + 1L) {
            throw new SQLException("The position is out of range: " + pos + ", length: " + size + ".", "22023");
        }
        return (int) (pos - 1);
    }

    private static long indexLong(long pos, long size) throws SQLException {
        if (pos < 1 || pos > size + 1L) {
            throw new SQLException("The position is out of range: " + pos + ", length: " + size + ".", "22023");
        }
        return pos - 1;
    }

    static int length(long length) throws SQLException {
        if (length < 0 || length > Integer.MAX_VALUE) {
            throw new SQLException("Invalid length: " + length + ".", "22023");
        }
        return (int) length;
    }

    private long currentLength() {
        return stream != null ? stream.length() : size;
    }

    private void ensureWritable() throws SQLException {
        if (stream != null && (!stream.writable() || stream.isShared())) {
            StreamBlob copy = stream.copyTo(engine, conn);
            stream.release();
            stream = copy;
        }
    }

    private void promoteIfNeeded(long end) throws SQLException {
        if (stream == null && engine != null && end >= StreamBlob.STREAM_MIN) {
            StreamBlob sb = StreamBlob.create(engine, conn);
            try {
                if (size > 0) {
                    sb.write(0, data, 0, size);
                }
                stream = sb;
                data = null;
                size = 0;
            } catch (SQLException | RuntimeException e) {
                sb.release();
                throw e;
            }
        }
    }

    @Override
    public long length() throws SQLException {
        check();
        flushPending();
        return currentLength();
    }

    @Override
    public byte[] getBytes(long pos, int length) throws SQLException {
        check();
        flushPending();
        int n = length(length);
        if (stream != null) {
            long from = indexLong(pos, stream.length());
            int take = (int) Math.min(n, stream.length() - from);
            return take == 0 ? new byte[0] : stream.read(from, take);
        }
        int from = index(pos, size);
        return Arrays.copyOfRange(data, from, from + Math.min(n, size - from));
    }

    @Override
    public InputStream getBinaryStream() throws SQLException {
        check();
        flushPending();
        if (stream != null) {
            return stream.openInputStream(0, stream.length());
        }
        return new ByteArrayInputStream(getBytes(1, size));
    }

    @Override
    public InputStream getBinaryStream(long pos, long length) throws SQLException {
        check();
        flushPending();
        if (stream != null) {
            long total = stream.length();
            long from = indexLong(pos, total);
            if (length < 0 || from > total - length) {
                throw new SQLException("The range is out of bounds: " + pos + " + " + length + ", length: " + total + ".", "22023");
            }
            return stream.openInputStream(from, length);
        }
        int n = length(length);
        if (index(pos, size) + (long) n > size) {
            throw new SQLException("The range is out of bounds: " + pos + " + " + length + ", length: " + size + ".", "22023");
        }
        return new ByteArrayInputStream(getBytes(pos, n));
    }

    @Override
    public long position(byte[] pattern, long start) throws SQLException {
        check();
        flushPending();
        long total = currentLength();
        long from = indexLong(start, total);
        if (pattern.length == 0) {
            return from + 1;
        }
        if (stream == null) {
            int last = size - pattern.length;
            for (int i = (int) from; i <= last; i++) {
                if (Arrays.equals(data, i, i + pattern.length, pattern, 0, pattern.length)) {
                    return i + 1L;
                }
            }
            return -1;
        }
        long last = total - pattern.length;
        if (from > last) {
            return -1;
        }
        int chunkSize = Math.max(StreamBlob.CHUNK, pattern.length);
        byte[] prevTail = new byte[0];
        long pos = from;
        while (pos < total) {
            byte[] part = stream.read(pos, (int) Math.min(chunkSize, total - pos));
            if (part.length == 0) {
                break;
            }
            byte[] window;
            long base;
            if (prevTail.length == 0) {
                window = part;
                base = pos;
            } else {
                window = new byte[prevTail.length + part.length];
                System.arraycopy(prevTail, 0, window, 0, prevTail.length);
                System.arraycopy(part, 0, window, prevTail.length, part.length);
                base = pos - prevTail.length;
            }
            int limit = window.length - pattern.length;
            for (int i = 0; i <= limit; i++) {
                if (Arrays.equals(window, i, i + pattern.length, pattern, 0, pattern.length)) {
                    return base + i + 1L;
                }
            }
            int keep = Math.min(pattern.length - 1, window.length);
            prevTail = Arrays.copyOfRange(window, window.length - keep, window.length);
            pos += part.length;
        }
        return -1;
    }

    @Override
    public long position(Blob pattern, long start) throws SQLException {
        return position(pattern.getBytes(1, length(pattern.length())), start);
    }

    @Override
    public int setBytes(long pos, byte[] bytes) throws SQLException {
        return setBytes(pos, bytes, 0, bytes.length);
    }

    @Override
    public int setBytes(long pos, byte[] bytes, int offset, int len) throws SQLException {
        check();
        flushPending();
        return setBytesRaw(pos, bytes, offset, len);
    }

    private int setBytesRaw(long pos, byte[] bytes, int offset, int len) throws SQLException {
        Objects.checkFromIndexSize(offset, len, bytes.length);
        long atLong = indexLong(pos, currentLength());
        long endLong = atLong + len;
        if (stream != null) {
            if (len == 0) {
                return 0;
            }
            ensureWritable();
            return (int) stream.write(atLong, bytes, offset, len);
        }
        promoteIfNeeded(endLong);
        if (stream != null) {
            return (int) stream.write(atLong, bytes, offset, len);
        }
        int at = (int) atLong;
        int end = length(endLong);
        if (end > data.length) {
            // zapas, żeby zapis strumieniem po kawałku nie kopiował całości za każdym razem
            data = Arrays.copyOf(data, (int) Math.min(Math.max(end, 2L * data.length), Integer.MAX_VALUE - 8L));
        }
        System.arraycopy(bytes, offset, data, at, len);
        size = Math.max(size, end);
        return len;
    }

    @Override
    public OutputStream setBinaryStream(long pos) throws SQLException {
        check();
        flushPending();
        indexLong(pos, currentLength());
        BufferedBlobOutput out = new BufferedBlobOutput(pos);
        activeOut = out;
        return out;
    }

    private final class BufferedBlobOutput extends OutputStream {
        private long at;
        private final byte[] buf = new byte[OUT_BUF];
        private int used;
        private boolean closed;

        BufferedBlobOutput(long startPos) {
            this.at = startPos;
        }

        void flushSql() throws SQLException {
            if (used > 0) {
                int written = setBytesRaw(at, buf, 0, used);
                at += written;
                used = 0;
            }
        }

        @Override
        public void write(int b) throws IOException {
            write(new byte[] {(byte) b}, 0, 1);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            Objects.checkFromIndexSize(off, len, b.length);
            if (closed) {
                throw new IOException("Stream is closed");
            }
            try {
                check();
                int pos = off;
                int left = len;
                while (left > 0) {
                    if (used == 0 && left >= buf.length) {
                        int written = setBytesRaw(at, b, pos, left);
                        at += written;
                        return;
                    }
                    int take = Math.min(buf.length - used, left);
                    System.arraycopy(b, pos, buf, used, take);
                    used += take;
                    pos += take;
                    left -= take;
                    if (used == buf.length) {
                        flushSql();
                    }
                }
            } catch (SQLException e) {
                throw new IOException(e);
            }
        }

        @Override
        public void flush() throws IOException {
            if (closed) {
                return;
            }
            try {
                check();
                flushSql();
            } catch (SQLException e) {
                throw new IOException(e);
            }
        }

        @Override
        public void close() throws IOException {
            if (!closed) {
                try {
                    if (!freed) {
                        flushSql();
                    }
                } catch (SQLException e) {
                    throw new IOException(e);
                } finally {
                    closed = true;
                    if (activeOut == this) {
                        activeOut = null;
                    }
                }
            }
        }
    }

    /** Zamienia Blob na parametr dla {@code targetEngine}/{@code targetConn}: {@code byte[]} albo zatrzymany {@link StreamBlob}. */
    Object toParam(Engine targetEngine, long targetConn) throws SQLException {
        check();
        flushPending();
        if (stream != null) {
            if (stream.engine() == targetEngine && stream.conn() == targetConn) {
                return stream.retain();
            }
            return stream.copyTo(targetEngine, targetConn);
        }
        return Arrays.copyOf(data, size);
    }

    @Override
    public void truncate(long len) throws SQLException {
        check();
        flushPending();
        if (stream != null) {
            if (len < 0 || len > stream.length()) {
                throw new SQLException("The position is out of range: " + (len + 1) + ", length: " + stream.length() + ".", "22023");
            }
            ensureWritable();
            stream.truncate(len);
            return;
        }
        size = index(len + 1, size);
    }

    @Override
    public void free() {
        if (!freed) {
            freed = true;
            activeOut = null;
            if (stream != null) {
                stream.release();
                stream = null;
            }
            data = null;
            size = 0;
        }
    }
}
