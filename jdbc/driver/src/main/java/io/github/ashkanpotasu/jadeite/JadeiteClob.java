package io.github.ashkanpotasu.jadeite;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.Reader;
import java.io.StringReader;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.sql.Clob;
import java.sql.NClob;
import java.sql.SQLException;
import java.util.Objects;

/** Tekst jako {@link Clob} (i {@link NClob}): kopia w pamięci, jak {@link JadeiteBlob}. Pozycje i długości w znakach {@code char}, od 1. */
final class JadeiteClob implements NClob {
    /** {@code null} po {@link #free()}. */
    private StringBuilder text;

    JadeiteClob(String text) {
        this.text = new StringBuilder(text);
    }

    private StringBuilder text() throws SQLException {
        if (text == null) {
            throw JadeiteBlob.freed("Clob");
        }
        return text;
    }

    @Override
    public long length() throws SQLException {
        return text().length();
    }

    @Override
    public String getSubString(long pos, int length) throws SQLException {
        StringBuilder t = text();
        int from = JadeiteBlob.index(pos, t.length());
        return t.substring(from, from + Math.min(JadeiteBlob.length(length), t.length() - from));
    }

    @Override
    public Reader getCharacterStream() throws SQLException {
        return new StringReader(text().toString());
    }

    @Override
    public Reader getCharacterStream(long pos, long length) throws SQLException {
        int size = text().length();
        int n = JadeiteBlob.length(length);
        if (JadeiteBlob.index(pos, size) + (long) n > size) {
            throw new SQLException("The range is out of bounds: " + pos + " + " + length + ", length: " + size + ".", "22023");
        }
        return new StringReader(getSubString(pos, n));
    }

    @Override
    public InputStream getAsciiStream() throws SQLException {
        return new ByteArrayInputStream(text().toString().getBytes(StandardCharsets.US_ASCII));
    }

    @Override
    public long position(String pattern, long start) throws SQLException {
        StringBuilder t = text();
        int at = t.indexOf(pattern, JadeiteBlob.index(start, t.length()));
        return at < 0 ? -1 : at + 1L;
    }

    @Override
    public long position(Clob pattern, long start) throws SQLException {
        return position(pattern.getSubString(1, JadeiteBlob.length(pattern.length())), start);
    }

    @Override
    public int setString(long pos, String s) throws SQLException {
        return setString(pos, s, 0, s.length());
    }

    @Override
    public int setString(long pos, String s, int offset, int len) throws SQLException {
        StringBuilder t = text();
        int at = JadeiteBlob.index(pos, t.length());
        Objects.checkFromIndexSize(offset, len, s.length());
        t.replace(at, Math.min(at + len, t.length()), s.substring(offset, offset + len));
        return len;
    }

    @Override
    public Writer setCharacterStream(long pos) throws SQLException {
        JadeiteBlob.index(pos, text().length());
        return new Writer() {
            private long at = pos;

            @Override
            public void write(char[] c, int off, int len) throws IOException {
                try {
                    at += setString(at, new String(c, off, len));
                } catch (SQLException e) {
                    throw new IOException(e);
                }
            }

            @Override
            public void flush() {}

            @Override
            public void close() {}
        };
    }

    @Override
    public OutputStream setAsciiStream(long pos) throws SQLException {
        Writer w = setCharacterStream(pos);
        return new OutputStream() {
            @Override
            public void write(int b) throws IOException {
                w.write(b & 0xff);
            }

            @Override
            public void write(byte[] b, int off, int len) throws IOException {
                w.write(new String(b, off, len, StandardCharsets.ISO_8859_1));
            }
        };
    }

    @Override
    public void truncate(long len) throws SQLException {
        StringBuilder t = text();
        t.setLength(JadeiteBlob.index(len + 1, t.length()));
    }

    @Override
    public void free() {
        text = null;
    }
}
