package io.github.ashkanpotasu.jadeite;

import java.io.ByteArrayInputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.sql.Blob;
import java.sql.SQLException;
import java.util.Arrays;
import java.util.Objects;

/**
 * Wartość {@code bytea} jako {@link Blob}: kopia w pamięci, niezależna od wyniku i transakcji. Zmiany trafiają do bazy dopiero
 * przez {@code setBlob}. Pozycje liczone od 1, jak wymaga JDBC.
 */
final class JadeiteBlob implements Blob {
    /** {@code null} po {@link #free()}; używane jest pierwsze {@code size} bajtów. */
    private byte[] data;
    private int size;

    /** Przejmuje tablicę na własność. */
    JadeiteBlob(byte[] data) {
        this.data = data;
        this.size = data.length;
    }

    private void check() throws SQLException {
        if (data == null) {
            throw freed("Blob");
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

    static int length(long length) throws SQLException {
        if (length < 0 || length > Integer.MAX_VALUE) {
            throw new SQLException("Invalid length: " + length + ".", "22023");
        }
        return (int) length;
    }

    @Override
    public long length() throws SQLException {
        check();
        return size;
    }

    @Override
    public byte[] getBytes(long pos, int length) throws SQLException {
        check();
        int from = index(pos, size);
        return Arrays.copyOfRange(data, from, from + Math.min(length(length), size - from));
    }

    @Override
    public InputStream getBinaryStream() throws SQLException {
        check();
        return new ByteArrayInputStream(getBytes(1, size));
    }

    @Override
    public InputStream getBinaryStream(long pos, long length) throws SQLException {
        check();
        int n = length(length);
        if (index(pos, size) + (long) n > size) {
            throw new SQLException("The range is out of bounds: " + pos + " + " + length + ", length: " + size + ".", "22023");
        }
        return new ByteArrayInputStream(getBytes(pos, n));
    }

    @Override
    public long position(byte[] pattern, long start) throws SQLException {
        check();
        int last = size - pattern.length;
        for (int i = index(start, size); i <= last; i++) {
            if (Arrays.equals(data, i, i + pattern.length, pattern, 0, pattern.length)) {
                return i + 1L;
            }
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
        int at = index(pos, size);
        Objects.checkFromIndexSize(offset, len, bytes.length);
        int end = length((long) at + len);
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
        index(pos, size);
        return new OutputStream() {
            private long at = pos;

            @Override
            public void write(int b) throws java.io.IOException {
                write(new byte[] {(byte) b}, 0, 1);
            }

            @Override
            public void write(byte[] b, int off, int len) throws java.io.IOException {
                try {
                    at += setBytes(at, b, off, len);
                } catch (SQLException e) {
                    throw new java.io.IOException(e);
                }
            }
        };
    }

    @Override
    public void truncate(long len) throws SQLException {
        check();
        size = index(len + 1, size);
    }

    @Override
    public void free() {
        data = null;
    }
}
