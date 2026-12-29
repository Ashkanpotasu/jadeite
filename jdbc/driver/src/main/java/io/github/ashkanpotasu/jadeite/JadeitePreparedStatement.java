package io.github.ashkanpotasu.jadeite;

import java.io.IOException;
import java.io.InputStream;
import java.io.Reader;
import java.io.StringWriter;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.sql.BatchUpdateException;
import java.sql.Array;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Date;
import java.sql.NClob;
import java.sql.ParameterMetaData;
import java.sql.PreparedStatement;
import java.sql.Ref;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.RowId;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLXML;
import java.sql.Time;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneId;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Calendar;
import java.util.List;
import java.util.Set;
import java.util.UUID;

/** Instrukcja z parametrami {@code ?} (zamienianymi na {@code $n}); tekst jest parsowany raz i pamiętany w bazie. */
class JadeitePreparedStatement extends JadeiteStatement implements PreparedStatement {
    static final Object UNSET = new Object();

    final String sql;
    final String[] returning;
    final Object[] params;
    /** Kolejne instrukcje, gdy w tekście jest ich kilka; inaczej {@code null}. */
    final List<SqlText.Translated> parts;
    /** Najwięcej bajtów parametrów w jednym wywołaniu biblioteki natywnej (tablica w Javie nie może mieć ponad 2 GiB). */
    private static final int BATCH_PART = 16 << 20;
    /** Zakodowane parametry kolejnych wierszy wsadu (kodowanie raz, przy {@code addBatch}). */
    private final List<byte[]> batch = new ArrayList<>();
    /** To samo, gdy w tekście jest kilka instrukcji: na wiersz wsadu parametry każdej z nich. */
    private final List<List<byte[]>> partsBatch = new ArrayList<>();
    /** Zatrzymane uchwyty strumieniowych BLOB-ów używanych przez bieżący wsad. */
    private final List<StreamBlob> batchBlobs = new ArrayList<>();

    JadeitePreparedStatement(JadeiteConnection conn, String sql, String[] returning) {
        this(conn, SqlText.translate(sql), SqlText.translateParts(sql), returning);
    }

    /** Tekst już zamieniony na {@code $n}; {@code parts} jak {@link SqlText#translateParts}. */
    JadeitePreparedStatement(JadeiteConnection conn, SqlText.Translated text, List<SqlText.Translated> parts, String[] returning) {
        super(conn);
        this.sql = text.sql();
        this.returning = returning;
        this.params = new Object[text.params()];
        this.parts = parts;
        Arrays.fill(params, UNSET);
    }

    byte[] encode(Object[] values) throws SQLException {
        return encode(values, 0);
    }

    /** {@code before} = ile parametrów stoi przed tymi (do numeru w błędzie). */
    private byte[] encode(Object[] values, int before) throws SQLException {
        Wire.Writer w = new Wire.Writer().u32(values.length);
        for (int i = 0; i < values.length; i++) {
            if (values[i] == UNSET) {
                throw new SQLException("No value specified for parameter " + (before + i + 1) + ".", "22023");
            }
            w.value(values[i]);
        }
        return w.toArray();
    }

    void set(int i, Object v) throws SQLException {
        checkOpen();
        if (i < 1 || i > params.length) {
            if (v instanceof StreamBlob sb) {
                sb.release();
            }
            throw new SQLException("The column index is out of range: " + i + ", number of columns: " + params.length + ".", "22023");
        }
        if (params[i - 1] instanceof StreamBlob old && old != v) {
            old.release();
        }
        params[i - 1] = v;
    }

    private void releaseParams() {
        for (int i = 0; i < params.length; i++) {
            if (params[i] instanceof StreamBlob sb) {
                sb.release();
            }
            params[i] = UNSET;
        }
    }

    private void releaseBatchBlobs() {
        for (StreamBlob sb : batchBlobs) {
            sb.release();
        }
        batchBlobs.clear();
    }

    private void retainParamBlobs() {
        for (Object p : params) {
            if (p instanceof StreamBlob sb) {
                batchBlobs.add(sb.retain());
            }
        }
    }

    @Override
    public void close() throws SQLException {
        try {
            releaseBatchBlobs();
            releaseParams();
        } finally {
            super.close();
        }
    }

    private static SQLException withText() {
        return new SQLException("Can't use query methods that take a query string on a PreparedStatement.", "42809");
    }

    // ---- wykonanie ----

    /** Kilka instrukcji: każda bierze kolejne parametry (jej tekst liczy je od {@code $1}). */
    private boolean runParams() throws SQLException {
        return parts == null ? run(sql, encode(params), returning) : runParts(encodeParts());
    }

    private boolean runParts(List<byte[]> encoded) throws SQLException {
        return runAll(parts.size(), i -> run(parts.get(i).sql(), encoded.get(i), returning) ? 1 : 0);
    }

    private List<byte[]> encodeParts() throws SQLException {
        checkOpen();
        List<byte[]> encoded = new ArrayList<>();
        int from = 0;
        for (SqlText.Translated part : parts) {
            encoded.add(encode(Arrays.copyOfRange(params, from, from + part.params()), from));
            from += part.params();
        }
        return encoded;
    }

    @Override
    public ResultSet executeQuery() throws SQLException {
        return singleResult(runParams());
    }

    @Override
    public int executeUpdate() throws SQLException {
        return (int) Math.min(executeLargeUpdate(), Integer.MAX_VALUE);
    }

    @Override
    public long executeLargeUpdate() throws SQLException {
        return singleCount(runParams());
    }

    @Override
    public boolean execute() throws SQLException {
        return runParams();
    }

    @Override
    public void addBatch() throws SQLException {
        checkOpen();
        // brakujący parametr zgłaszamy od razu
        if (parts == null) {
            batch.add(encode(params));
        } else {
            partsBatch.add(encodeParts());
        }
        retainParamBlobs();
    }

    @Override
    public void clearBatch() throws SQLException {
        checkOpen();
        batch.clear();
        partsBatch.clear();
        releaseBatchBlobs();
    }

    @Override
    public long[] executeLargeBatch() throws SQLException {
        checkOpen();
        try {
            if (parts != null) {
                List<List<byte[]>> todo = new ArrayList<>(partsBatch);
                partsBatch.clear();
                return runBatch(todo.size(), i -> singleCount(runParts(todo.get(i))));
            }
            List<byte[]> todo = new ArrayList<>(batch);
            batch.clear();
            if (!todo.isEmpty() && returning == null && !catalog && conn.engine().hasBatches()) {
                return nativeBatch(todo);
            }
            return runBatch(todo.size(), i -> runRow(todo.get(i)));
        } finally {
            releaseBatchBlobs();
        }
    }

    private long runRow(byte[] row) throws SQLException {
        if (run(sql, row, returning)) {
            closeResults();
            throw unexpectedRows();
        }
        return getLargeUpdateCount();
    }

    /** Wsad w jak najmniejszej liczbie wywołań biblioteki natywnej: części po najwyżej {@link #BATCH_PART} bajtów parametrów. */
    private long[] nativeBatch(List<byte[]> rows) throws SQLException {
        long[] counts = new long[rows.size()];
        closeResults();
        beginBatch();
        int at = 0;
        try {
            while (at < counts.length) {
                int end = at;
                for (long bytes = 0; end < counts.length && (bytes += rows.get(end).length) <= BATCH_PART; end++) {
                    // następny wiersz jeszcze się mieści
                }
                if (end == at) { // sam wiersz jest większy niż część, więc kopiowanie go do wsadu nic by nie dało
                    counts[at] = runRow(rows.get(at));
                    end++;
                } else {
                    conn.engine().executeBatch(conn.handle(), sql, rows.subList(at, end), batchId, queryTimeout * 1000L, counts, at, this::addWarnings);
                }
                at = end;
            }
        } catch (BatchUpdateException e) {
            throw e;
        } catch (SQLException e) {
            throw batchFailure(e, Arrays.copyOf(counts, at));
        } finally {
            endBatch();
        }
        updateCount = counts[counts.length - 1]; // jak po wsadzie wykonywanym wiersz po wierszu
        return counts;
    }

    @Override
    public void clearParameters() throws SQLException {
        checkOpen();
        releaseParams();
    }

    @Override
    public ResultSetMetaData getMetaData() throws SQLException {
        checkOpen();
        Wire.Column[] columns = describe().columns();
        return columns == null ? null : new JadeiteResultSetMetaData(columns);
    }

    @Override
    public ParameterMetaData getParameterMetaData() throws SQLException {
        checkOpen();
        return new JadeiteParameterMetaData(describe().params());
    }

    /** Opis instrukcji bez wykonania; nieustawiony parametr idzie jako NULL i dostaje typ z kontekstu. */
    Engine.Description describe() throws SQLException {
        Wire.Writer w = new Wire.Writer().u32(params.length);
        for (Object p : params) {
            w.value(p == UNSET ? null : p);
        }
        return conn.engine().describe(conn.handle(), sql, w.toArray());
    }

    // instrukcje z tekstem SQL nie są dozwolone na PreparedStatement (wymóg JDBC)

    @Override
    public ResultSet executeQuery(String sql) throws SQLException {
        throw withText();
    }

    @Override
    public int executeUpdate(String sql) throws SQLException {
        throw withText();
    }

    @Override
    public long executeLargeUpdate(String sql) throws SQLException {
        throw withText();
    }

    @Override
    public boolean execute(String sql) throws SQLException {
        throw withText();
    }

    @Override
    public void addBatch(String sql) throws SQLException {
        throw withText();
    }

    // ---- parametry ----

    @Override
    public void setNull(int i, int sqlType) throws SQLException {
        set(i, null);
    }

    @Override
    public void setNull(int i, int sqlType, String typeName) throws SQLException {
        set(i, null);
    }

    @Override
    public void setBoolean(int i, boolean x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setByte(int i, byte x) throws SQLException {
        set(i, (short) x);
    }

    @Override
    public void setShort(int i, short x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setInt(int i, int x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setLong(int i, long x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setFloat(int i, float x) throws SQLException {
        set(i, x); // real (float4), jak w sterowniku PostgreSQL
    }

    @Override
    public void setDouble(int i, double x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setBigDecimal(int i, BigDecimal x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setString(int i, String x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setNString(int i, String x) throws SQLException {
        set(i, x);
    }

    @Override
    public void setBytes(int i, byte[] x) throws SQLException {
        set(i, x == null ? null : x.clone());
    }

    @Override
    public void setDate(int i, Date x) throws SQLException {
        set(i, x == null ? null : moment(x.toLocalDate(), x));
    }

    @Override
    public void setTime(int i, Time x) throws SQLException {
        // Time.toLocalTime gubi milisekundy, a Time.toInstant zawsze rzuca wyjątek – liczymy z getTime()
        set(i, x == null ? null : time(x, ZoneId.systemDefault()));
    }

    @Override
    public void setTimestamp(int i, Timestamp x) throws SQLException {
        set(i, x == null ? null : moment(x.toLocalDateTime(), x));
    }

    @Override
    public void setDate(int i, Date x, Calendar cal) throws SQLException {
        if (x == null || cal == null) {
            setDate(i, x);
            return;
        }
        set(i, moment(java.time.Instant.ofEpochMilli(x.getTime()).atZone(cal.getTimeZone().toZoneId()).toLocalDate(), x));
    }

    @Override
    public void setTime(int i, Time x, Calendar cal) throws SQLException {
        if (x == null || cal == null) {
            setTime(i, x);
            return;
        }
        set(i, time(x, cal.getTimeZone().toZoneId()));
    }

    /** W {@code timetz} razem z przesunięciem strefy, gdzie indziej sama godzina. */
    private static Wire.Moment time(Time x, ZoneId zone) {
        java.time.Instant at = java.time.Instant.ofEpochMilli(x.getTime());
        return new Wire.Moment(at.atZone(zone).toLocalTime(), at);
    }

    @Override
    public void setTimestamp(int i, Timestamp x, Calendar cal) throws SQLException {
        if (x == null || cal == null) {
            setTimestamp(i, x);
            return;
        }
        set(i, moment(x.toInstant().atZone(cal.getTimeZone().toZoneId()).toLocalDateTime(), x));
    }

    /** {@code Date.toInstant} rzuca wyjątek, a {@code Timestamp} ma dokładność większą niż {@code getTime()}. */
    private static Wire.Moment moment(Object local, java.util.Date x) {
        if (Infinity.of(x) instanceof Infinity f) {
            return new Wire.Moment(local instanceof LocalDate ? f.date : f.dateTime, f.instant);
        }
        return new Wire.Moment(local, x instanceof Timestamp t ? t.toInstant() : java.time.Instant.ofEpochMilli(x.getTime()));
    }

    @Override
    public void setObject(int i, Object x) throws SQLException {
        if (x == null) {
            set(i, null);
        } else if (x instanceof Date d) {
            setDate(i, d);
        } else if (x instanceof Time t) {
            setTime(i, t);
        } else if (x instanceof Timestamp t) {
            setTimestamp(i, t);
        } else if (x instanceof byte[] b) {
            setBytes(i, b);
        } else if (x instanceof java.sql.Struct s) {
            set(i, JadeiteStruct.of(s));
        } else if (x instanceof Array a) {
            setArray(i, a);
        } else if (x instanceof Blob b) {
            setBlob(i, b);
        } else if (x instanceof Clob c) {
            setClob(i, c);
        } else if (x instanceof SQLXML s) {
            setSQLXML(i, s);
        } else {
            Object v = x.getClass().isArray() && !(x instanceof float[]) ? JadeiteArray.fromJavaArray(x, false) : x;
            new Wire.Writer().value(v); // nieobsługiwany typ – błąd już teraz, nie przy wykonaniu
            set(i, v);
        }
    }

    @Override
    public void setObject(int i, Object x, int targetSqlType) throws SQLException {
        setObject(i, x == null ? null : convert(x, targetSqlType));
    }

    @Override
    public void setObject(int i, Object x, int targetSqlType, int scale) throws SQLException {
        Object v = x == null ? null : convert(x, targetSqlType);
        if (v instanceof BigDecimal d && (targetSqlType == Types.NUMERIC || targetSqlType == Types.DECIMAL)) {
            v = d.setScale(scale, java.math.RoundingMode.HALF_UP);
        }
        setObject(i, v);
    }

    /** Zamiana wartości na wskazany typ SQL (jak {@code setObject(i, x, type)} w sterowniku PostgreSQL). */
    private static Object convert(Object x, int type) throws SQLException {
        try {
            return switch (type) {
                case Types.BOOLEAN, Types.BIT -> {
                    if (x instanceof Boolean b) {
                        yield b;
                    }
                    if (x instanceof Number n) {
                        yield n.doubleValue() != 0;
                    }
                    String s = x.toString().strip().toLowerCase(java.util.Locale.ROOT);
                    yield switch (s) {
                        case "1", "true", "t", "yes", "y", "on" -> true;
                        case "0", "false", "f", "no", "n", "off" -> false;
                        default -> throw new SQLDataException("Cannot cast to boolean: \"" + x + "\"", "22P02");
                    };
                }
                case Types.TINYINT, Types.SMALLINT -> (short) number(x).intValueExact();
                case Types.INTEGER -> number(x).intValueExact();
                case Types.BIGINT -> number(x).longValueExact();
                case Types.REAL -> isSpecial(x) ? (Object) Float.valueOf(x.toString().strip()) : (Object) number(x).floatValue();
                case Types.FLOAT, Types.DOUBLE -> isSpecial(x) ? (Object) Double.valueOf(x.toString().strip()) : (Object) number(x).doubleValue();
                case Types.NUMERIC, Types.DECIMAL -> isSpecial(x) ? (Object) Double.valueOf(x.toString().strip()) : number(x);
                case Types.CHAR, Types.VARCHAR, Types.LONGVARCHAR, Types.NCHAR, Types.NVARCHAR, Types.LONGNVARCHAR, Types.CLOB, Types.NCLOB ->
                        x instanceof Boolean || x instanceof Number || x instanceof String || x instanceof UUID ? Floats.text(x) : x;
                case Types.DATE -> x instanceof String s ? Infinity.parse(s) instanceof Infinity f ? f.date : LocalDate.parse(s.strip()) : x;
                case Types.TIME -> x instanceof String s ? LocalTime.parse(s.strip()) : x;
                case Types.TIME_WITH_TIMEZONE -> x instanceof String s ? new Wire.Untyped(s) : x;
                case Types.TIMESTAMP -> x instanceof String s ? Infinity.parse(s) instanceof Infinity f ? f.dateTime : LocalDateTime.parse(s.strip().replace(' ', 'T')) : x;
                case Types.TIMESTAMP_WITH_TIMEZONE -> x instanceof String s ? Infinity.parse(s) instanceof Infinity f ? f.offsetDateTime : OffsetDateTime.parse(s.strip().replace(' ', 'T')) : x;
                // np. setObject(i, json, Types.OTHER) dla jsonb: o typie decyduje baza, jak w sterowniku PostgreSQL
                case Types.STRUCT -> x instanceof java.sql.Struct ? x : new Wire.Untyped(x.toString());
                case Types.SQLXML -> x instanceof SQLXML ? x : new Wire.Untyped(x.toString());
                case Types.OTHER -> x instanceof String || !hasSqlType(x) ? new Wire.Untyped(x.toString()) : x;
                case Types.ARRAY -> x instanceof Array ? x : (x.getClass().isArray() ? JadeiteArray.fromJavaArray(x, true) : x);
                default -> x;
            };
        } catch (ArithmeticException | NumberFormatException | java.time.format.DateTimeParseException e) {
            throw new SQLDataException("cannot convert \"" + x + "\" to SQL type " + type, "22003", e);
        }
    }

    /** Klasy Javy mają swoje typy SQL; obiekty bibliotek (np. {@code JsonNode}) i własne typy wyliczeniowe – tylko tekst. */
    private static boolean hasSqlType(Object x) {
        return x instanceof Array || x instanceof java.sql.Struct || x instanceof Blob || x instanceof Clob || x instanceof SQLXML || x.getClass().isArray()
                || x.getClass().getName().startsWith("java.");
    }

    /** {@code NaN} i nieskończoności, których {@link BigDecimal} nie zna. */
    static boolean isSpecial(Object x) {
        return x instanceof Double d && !Double.isFinite(d) || x instanceof Float f && !Float.isFinite(f)
                || x instanceof String s && Set.of("NaN", "Infinity", "-Infinity").contains(s.strip());
    }

    private static BigDecimal number(Object x) {
        if (x instanceof BigDecimal d) {
            return d;
        }
        if (x instanceof BigInteger n) {
            return new BigDecimal(n);
        }
        if (x instanceof Double d) {
            return new BigDecimal(Floats.text(d));
        }
        if (x instanceof Float f) {
            return new BigDecimal(Floats.text(f));
        }
        if (x instanceof Number n) {
            return BigDecimal.valueOf(n.longValue());
        }
        if (x instanceof Boolean b) {
            return b ? BigDecimal.ONE : BigDecimal.ZERO;
        }
        return new BigDecimal(x.toString().strip());
    }

    // ---- strumienie (czytane w całości) ----

    private static byte[] readAll(InputStream in, long length) throws SQLException {
        try {
            return length < 0 ? in.readAllBytes() : in.readNBytes((int) Math.min(length, Integer.MAX_VALUE));
        } catch (IOException e) {
            throw new SQLException("cannot read the stream", "58030", e);
        }
    }

    private static String readAll(Reader in, long length) throws SQLException {
        try {
            StringWriter w = new StringWriter();
            if (length < 0) {
                in.transferTo(w);
            } else {
                char[] buf = new char[8192];
                long left = length;
                int n;
                while (left > 0 && (n = in.read(buf, 0, (int) Math.min(buf.length, left))) > 0) {
                    w.write(buf, 0, n);
                    left -= n;
                }
            }
            return w.toString();
        } catch (IOException e) {
            throw new SQLException("cannot read the stream", "58030", e);
        }
    }

    /** Czyta do {@link StreamBlob#STREAM_MIN}; większe strumienie trafiają porcjami do {@link StreamBlob}. */
    private Object readOrStream(InputStream in, long length) throws SQLException {
        try {
            if (length == 0) {
                return new byte[0];
            }
            int limit = length < 0 ? StreamBlob.STREAM_MIN : (int) Math.min(length, StreamBlob.STREAM_MIN);
            byte[] buf = new byte[limit];
            int got = 0;
            while (got < limit) {
                int n = in.read(buf, got, limit - got);
                if (n < 0) {
                    return Arrays.copyOf(buf, got);
                }
                got += n;
            }
            if (length >= 0 && got >= length) {
                return buf;
            }
            // sprawdź czy to już koniec przed alokacją uchwytu strumieniowego
            int next = in.read();
            if (next < 0) {
                return buf;
            }
            byte[] initial = Arrays.copyOf(buf, got + 1);
            initial[got] = (byte) next;
            long remaining = length < 0 ? -1 : length - got - 1;
            return StreamBlob.upload(conn.engine(), conn.handle(), initial, got + 1, in, remaining);
        } catch (IOException e) {
            throw new SQLException("cannot read the stream", "58030", e);
        }
    }

    @Override
    public void setBinaryStream(int i, InputStream x, int length) throws SQLException {
        checkOpen();
        set(i, x == null ? null : readOrStream(x, length));
    }

    @Override
    public void setBinaryStream(int i, InputStream x, long length) throws SQLException {
        checkOpen();
        set(i, x == null ? null : readOrStream(x, length));
    }

    @Override
    public void setBinaryStream(int i, InputStream x) throws SQLException {
        checkOpen();
        set(i, x == null ? null : readOrStream(x, -1));
    }

    @Override
    public void setAsciiStream(int i, InputStream x, int length) throws SQLException {
        set(i, x == null ? null : new String(readAll(x, length), StandardCharsets.US_ASCII));
    }

    @Override
    public void setAsciiStream(int i, InputStream x, long length) throws SQLException {
        set(i, x == null ? null : new String(readAll(x, length), StandardCharsets.US_ASCII));
    }

    @Override
    public void setAsciiStream(int i, InputStream x) throws SQLException {
        set(i, x == null ? null : new String(readAll(x, -1), StandardCharsets.US_ASCII));
    }

    @Override
    @Deprecated
    public void setUnicodeStream(int i, InputStream x, int length) throws SQLException {
        set(i, x == null ? null : new String(readAll(x, length), StandardCharsets.UTF_8));
    }

    @Override
    public void setCharacterStream(int i, Reader x, int length) throws SQLException {
        set(i, x == null ? null : readAll(x, length));
    }

    @Override
    public void setCharacterStream(int i, Reader x, long length) throws SQLException {
        set(i, x == null ? null : readAll(x, length));
    }

    @Override
    public void setCharacterStream(int i, Reader x) throws SQLException {
        set(i, x == null ? null : readAll(x, -1));
    }

    @Override
    public void setNCharacterStream(int i, Reader x, long length) throws SQLException {
        setCharacterStream(i, x, length);
    }

    @Override
    public void setNCharacterStream(int i, Reader x) throws SQLException {
        setCharacterStream(i, x);
    }

    @Override
    public void setBlob(int i, InputStream x, long length) throws SQLException {
        setBinaryStream(i, x, length);
    }

    @Override
    public void setBlob(int i, InputStream x) throws SQLException {
        setBinaryStream(i, x);
    }

    @Override
    public void setBlob(int i, Blob x) throws SQLException {
        checkOpen();
        if (x == null) {
            set(i, null);
        } else if (x instanceof JadeiteBlob jb) {
            set(i, jb.toParam(conn.engine(), conn.handle()));
        } else if (x.length() >= StreamBlob.STREAM_MIN) {
            try (InputStream in = x.getBinaryStream()) {
                set(i, readOrStream(in, x.length()));
            } catch (IOException e) {
                throw new SQLException("cannot read the stream", "58030", e);
            }
        } else {
            set(i, x.getBytes(1, (int) x.length()));
        }
    }

    @Override
    public void setClob(int i, Reader x, long length) throws SQLException {
        setCharacterStream(i, x, length);
    }

    @Override
    public void setClob(int i, Reader x) throws SQLException {
        setCharacterStream(i, x);
    }

    @Override
    public void setClob(int i, Clob x) throws SQLException {
        set(i, x == null ? null : x.getSubString(1, (int) Math.min(x.length(), Integer.MAX_VALUE)));
    }

    @Override
    public void setNClob(int i, Reader x, long length) throws SQLException {
        setCharacterStream(i, x, length);
    }

    @Override
    public void setNClob(int i, Reader x) throws SQLException {
        setCharacterStream(i, x);
    }

    @Override
    public void setNClob(int i, NClob x) throws SQLException {
        setClob(i, x);
    }

    @Override
    public void setRef(int i, Ref x) throws SQLException {
        throw JadeiteConnection.unsupported("Ref");
    }

    @Override
    public void setArray(int i, Array x) throws SQLException {
        checkOpen();
        if (x == null) {
            set(i, null);
            return;
        }
        if (x instanceof JadeiteArray a) {
            a.checkNotFreed();
            set(i, a);
            return;
        }
        Object raw = x.getArray();
        Object[] elements = raw instanceof Object[] o ? o : toObjectArray(raw);
        set(i, JadeiteArray.create(x.getBaseTypeName(), elements));
    }

    private static Object[] toObjectArray(Object raw) {
        if (raw == null) {
            return null;
        }
        int len = java.lang.reflect.Array.getLength(raw);
        Object[] out = new Object[len];
        for (int k = 0; k < len; k++) {
            out[k] = java.lang.reflect.Array.get(raw, k);
        }
        return out;
    }

    @Override
    public void setURL(int i, URL x) throws SQLException {
        throw JadeiteConnection.unsupported("URL values");
    }

    @Override
    public void setRowId(int i, RowId x) throws SQLException {
        throw JadeiteConnection.unsupported("RowId");
    }

    @Override
    public void setSQLXML(int i, SQLXML x) throws SQLException {
        String text = x == null ? null : x.getString();
        set(i, text == null ? null : new Wire.Untyped(text));
    }
}
