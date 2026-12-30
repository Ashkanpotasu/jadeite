package io.github.ashkanpotasu.jadeite;

import java.io.ByteArrayInputStream;
import java.io.InputStream;
import java.io.Reader;
import java.io.StringReader;
import java.lang.ref.Cleaner;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.math.RoundingMode;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.sql.Array;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.Date;
import java.sql.NClob;
import java.sql.Ref;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.RowId;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLWarning;
import java.sql.SQLXML;
import java.sql.Statement;
import java.sql.Time;
import java.sql.Timestamp;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.Period;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.util.ArrayList;
import java.util.Calendar;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;

/**
 * Wynik zapytania, tylko do odczytu i zwykle tylko do przodu (przewijany: {@link #makeScrollable()}). Wiersze przychodzą porcjami z biblioteki natywnej
 * (strumieniowo – duży wynik nie musi zmieścić się w pamięci); niezamknięty wynik trzyma snapshot bazy,
 * więc zgubiony bez {@code close()} zamyka {@link Cleaner}.
 */
final class JadeiteResultSet implements ResultSet {
    private static final Cleaner CLEANER = Cleaner.create();

    private final JadeiteStatement stmt;
    private final Engine engine;
    private final Wire.Column[] columns;
    private final int fetch;
    private final int maxRows;
    private long cursor;
    private Cleaner.Cleanable cleanable;
    private final List<Object[]> rows = new ArrayList<>();
    private boolean hasBlobs; // w którymś wierszu był uchwyt BLOB-a; bez nich nie ma czego przeglądać przy zwalnianiu porcji
    private int index = -1; // w bieżącej porcji
    private Object[] row;
    private long rowNumber; // numer bieżącego wiersza od 1; 0 przed pierwszym
    private boolean afterLast;
    private boolean scrollable;
    private int direction = FETCH_FORWARD;
    private boolean closed;
    private boolean wasNull;
    private SQLWarning warnings;

    private record CursorCloser(Engine engine, long cursor) implements Runnable {
        @Override
        public void run() {
            try {
                engine.closeCursor(cursor);
            } catch (SQLException ignored) {
                // zamknięcie wyniku nie zgłasza błędów
            }
        }
    }

    /** Wynik z odpowiedzi {@code jd_execute}: {@code [uchwyt][kolumny][pierwsza porcja]}. */
    JadeiteResultSet(JadeiteStatement stmt, Wire.Reader r, int maxRows) throws SQLException {
        this.stmt = stmt;
        this.engine = stmt.conn.engine();
        this.maxRows = maxRows;
        this.fetch = stmt.getFetchSize() > 0 ? stmt.getFetchSize() : JadeiteStatement.DEFAULT_FETCH;
        this.cursor = r.readLong();
        if (cursor != 0) {
            cleanable = CLEANER.register(this, new CursorCloser(engine, cursor));
        }
        int colCount = r.readInt();
        if (colCount < 0 || colCount > r.remaining()) {
            throw new java.nio.BufferUnderflowException();
        }
        columns = new Wire.Column[colCount];
        for (int i = 0; i < columns.length; i++) {
            columns[i] = r.readColumn();
        }
        readBatch(r);
    }

    private JadeiteResultSet(JadeiteStatement stmt) {
        this.stmt = stmt;
        this.engine = null;
        this.columns = new Wire.Column[0];
        this.fetch = JadeiteStatement.DEFAULT_FETCH;
        this.maxRows = 0;
    }

    /** Pusty wynik bez kolumn (np. brak kluczy generowanych). */
    static JadeiteResultSet empty(JadeiteStatement stmt) {
        return new JadeiteResultSet(stmt);
    }

    /** Wynik w pamięci bez kursora natywnego (dla {@link JadeiteArray#getResultSet()}). */
    static JadeiteResultSet inMemory(Wire.Column[] columns, List<Object[]> data) {
        return inMemory(null, columns, data);
    }

    /** Wynik w pamięci powiązany z instrukcją (dla parametrów wyjściowych {@link JadeiteCallableStatement}). */
    static JadeiteResultSet inMemory(JadeiteStatement stmt, Wire.Column[] columns, List<Object[]> data) {
        JadeiteResultSet rs = new JadeiteResultSet(stmt, columns);
        rs.rows.addAll(data);
        rs.hasBlobs = true; // nie wiadomo, skąd są te wiersze
        return rs;
    }

    Wire.Column[] columns() {
        return columns;
    }

    Object[] currentRowValues() {
        return row;
    }

    private JadeiteResultSet(JadeiteStatement stmt, Wire.Column[] columns) {
        this.stmt = stmt;
        this.engine = null;
        this.columns = columns;
        this.fetch = JadeiteStatement.DEFAULT_FETCH;
        this.maxRows = 0;
    }

    private void releaseBatch() {
        if (hasBlobs) {
            releaseRows(rows);
        }
        rows.clear();
        index = -1;
    }

    private void readBatch(Wire.Reader r) throws SQLException {
        rows.clear();
        index = -1;
        int n = r.readInt();
        for (int i = 0; i < n; i++) {
            Object[] values = new Object[columns.length];
            for (int c = 0; c < values.length; c++) {
                values[c] = r.readValue();
            }
            if (r.sawBlob) {
                r.sawBlob = false;
                openBlobs(values);
            }
            rows.add(values);
        }
        List<Wire.Warning> list = r.readWarnings();
        if (!list.isEmpty()) {
            warnings = Wire.appendWarnings(warnings, list);
            if (stmt != null) {
                stmt.addWarnings(list);
            }
        }
        if (r.readByte() == 0) {
            cursorDone(); // biblioteka natywna sama zamknęła skończony wynik
        }
    }

    /** Zamienia uchwyty BLOB-ów z odpowiedzi na obiekty, które potrafią je czytać i zwolnić. */
    private void openBlobs(Object[] values) throws SQLException {
        hasBlobs = true;
        for (int c = 0; c < values.length; c++) {
            if (values[c] instanceof Wire.BlobRef ref) {
                values[c] = new StreamBlob(engine, stmt.conn.handle(), ref.handle(), false, ref.length());
            }
        }
    }

    private void cursorDone() {
        cursor = 0;
        if (cleanable != null) {
            Cleaner.Cleanable c = cleanable;
            cleanable = null;
            c.clean(); // bez skutków w bibliotece – uchwyt już nie istnieje
        }
    }

    /** Wczytuje resztę wierszy do pamięci (klucze generowane). */
    void loadAll() throws SQLException {
        List<Object[]> all = new ArrayList<>(rows);
        try {
            while (cursor != 0) {
                readBatch(engine.fetch(cursor, fetch));
                all.addAll(rows);
            }
        } catch (SQLException e) {
            releaseRows(all);
            rows.clear();
            closeQuietly();
            throw e;
        }
        rows.clear();
        rows.addAll(all);
        index = -1;
    }

    /** Czyta wynik do końca (najwyżej {@code maxRows}), żeby nie zależał od następnych instrukcji. */
    void keepInMemory() throws SQLException {
        if (!scrollable) {
            makeScrollable();
            scrollable = false;
        }
    }

    /** Dokłada wiersze innego wyniku o tych samych kolumnach (klucze z kolejnych instrukcji wsadu). */
    void append(JadeiteResultSet other) {
        rows.addAll(other.rows);
        hasBlobs |= other.hasBlobs;
        other.rows.clear();
        other.index = -1;
    }

    /** Zamienia świeży wynik w przewijany: wszystkie wiersze (najwyżej {@code maxRows}) trafiają do pamięci, jak w pgjdbc. */
    void makeScrollable() throws SQLException {
        List<Object[]> all = new ArrayList<>(rows);
        try {
            while (cursor != 0 && (maxRows == 0 || all.size() < maxRows)) {
                readBatch(engine.fetch(cursor, fetch));
                all.addAll(rows);
            }
        } catch (SQLException e) {
            releaseRows(all);
            rows.clear();
            closeQuietly();
            throw e;
        }
        closeCursor();
        rows.clear();
        if (maxRows > 0 && all.size() > maxRows) {
            rows.addAll(all.subList(0, maxRows));
            releaseRows(all.subList(maxRows, all.size()));
        } else {
            rows.addAll(all);
        }
        index = -1;
        scrollable = true;
    }

    private static void releaseRows(List<Object[]> list) {
        for (Object[] r : list) {
            for (Object v : r) {
                if (v instanceof StreamBlob sb) {
                    sb.release();
                }
            }
        }
    }

    private void closeCursor() {
        if (cursor != 0) {
            cleanable.clean();
            cursor = 0;
            cleanable = null;
        }
    }

    /** Liczba wierszy po {@link #loadAll()}. */
    int rowCount() {
        return rows.size();
    }

    void closeQuietly() {
        try {
            close();
        } catch (SQLException ignored) {
            // patrz CursorCloser
        }
    }

    private void checkOpen() throws SQLException {
        if (closed) {
            throw new SQLException("This ResultSet is closed.", "HY010");
        }
    }

    // ---- przesuwanie ----

    @Override
    public boolean next() throws SQLException {
        checkOpen();
        if (scrollable) {
            return moveTo(position() + 1);
        }
        if (afterLast) {
            return false;
        }
        if (maxRows > 0 && rowNumber >= maxRows) {
            return finish();
        }
        if (index + 1 >= rows.size()) {
            if (cursor == 0) {
                return finish();
            }
            releaseBatch();
            readBatch(engine.fetch(cursor, fetch));
            if (rows.isEmpty()) {
                return finish();
            }
        }
        row = rows.get(++index);
        rowNumber++;
        return true;
    }

    private boolean finish() {
        afterLast = true;
        row = null;
        releaseBatch();
        closeCursor();
        return false;
    }

    /** Miejsce w wyniku przewijanym: 0 = przed pierwszym wierszem, liczba wierszy + 1 = za ostatnim. */
    private long position() {
        return afterLast ? rows.size() + 1L : rowNumber;
    }

    private boolean moveTo(long position) {
        long at = Math.max(0, Math.min(position, rows.size() + 1L));
        afterLast = at > rows.size();
        row = at == 0 || afterLast ? null : rows.get((int) at - 1);
        rowNumber = Math.min(at, rows.size());
        return row != null;
    }

    private void checkScrollable() throws SQLException {
        checkOpen();
        if (!scrollable) {
            throw new SQLException("Operation requires a scrollable ResultSet, but this ResultSet is FORWARD_ONLY.", "24000");
        }
    }

    @Override
    public void close() throws SQLException {
        if (closed) {
            return;
        }
        closed = true;
        releaseBatch();
        row = null;
        if (cleanable != null) {
            cleanable.clean();
            cleanable = null;
            cursor = 0;
        }
        if (stmt != null) {
            stmt.resultClosed(this);
        }
    }

    @Override
    public boolean isClosed() {
        return closed;
    }

    @Override
    public boolean isBeforeFirst() throws SQLException {
        checkOpen();
        return rowNumber == 0 && !afterLast && !(rows.isEmpty() && cursor == 0);
    }

    @Override
    public boolean isAfterLast() throws SQLException {
        checkOpen();
        return afterLast && rowNumber > 0;
    }

    @Override
    public boolean isFirst() throws SQLException {
        checkOpen();
        return rowNumber == 1 && row != null;
    }

    @Override
    public boolean isLast() throws SQLException {
        checkOpen();
        if (!scrollable) {
            throw JadeiteConnection.unsupported("ResultSet.isLast of a FORWARD_ONLY result");
        }
        return row != null && rowNumber == rows.size();
    }

    @Override
    public int getRow() throws SQLException {
        checkOpen();
        return row == null ? 0 : (int) Math.min(rowNumber, Integer.MAX_VALUE);
    }

    @Override
    public void beforeFirst() throws SQLException {
        checkScrollable();
        moveTo(0);
    }

    @Override
    public void afterLast() throws SQLException {
        checkScrollable();
        moveTo(rows.size() + 1L);
    }

    @Override
    public boolean first() throws SQLException {
        checkScrollable();
        return moveTo(1);
    }

    @Override
    public boolean last() throws SQLException {
        checkScrollable();
        return moveTo(rows.size());
    }

    @Override
    public boolean absolute(int row) throws SQLException {
        checkScrollable();
        return moveTo(row < 0 ? rows.size() + 1L + row : row);
    }

    @Override
    public boolean relative(int rows) throws SQLException {
        checkScrollable();
        return moveTo(position() + rows);
    }

    @Override
    public boolean previous() throws SQLException {
        checkScrollable();
        return moveTo(position() - 1);
    }

    // ---- kolumny ----

    @Override
    public int findColumn(String label) throws SQLException {
        checkOpen();
        for (int i = 0; i < columns.length; i++) { // przy kolumnach "a" i "A" dokładna nazwa ma pierwszeństwo
            if (columns[i].name().equals(label)) {
                return i + 1;
            }
        }
        for (int i = 0; i < columns.length; i++) {
            if (columns[i].name().equalsIgnoreCase(label)) {
                return i + 1;
            }
        }
        throw new SQLException("The column name " + label + " was not found in this ResultSet.", "42703");
    }

    @Override
    public ResultSetMetaData getMetaData() throws SQLException {
        checkOpen();
        return new JadeiteResultSetMetaData(columns);
    }

    /** Wartość kolumny (od 1) w bieżącym wierszu; ustawia {@code wasNull}. */
    private Object value(int i) throws SQLException {
        checkOpen();
        if (i < 1 || i > columns.length) {
            throw new SQLException("The column index is out of range: " + i + ", number of columns: " + columns.length + ".", "22023");
        }
        if (row == null) {
            throw new SQLException("ResultSet not positioned properly, perhaps you need to call next.", "24000");
        }
        Object v = row[i - 1];
        wasNull = v == null;
        return v;
    }

    @Override
    public boolean wasNull() throws SQLException {
        checkOpen();
        return wasNull;
    }

    private static SQLException bad(String type, Object v) {
        String shown = v instanceof StreamBlob sb ? "<blob " + sb.length() + " bytes>" : Wire.text(v);
        return new SQLDataException("Bad value for type " + type + " : " + shown, "22003");
    }

    /** Wartość kolumny; kwota {@code money} jako liczba, niezależnie od waluty w jej tekście. */
    private Object number(int i) throws SQLException {
        Object v = value(i);
        return v instanceof Wire.Money m ? m.amount() : v;
    }

    /** Tekst liczby; z tekstu kwoty ({@code -$1,234.50}) znika znak dolara i przecinki. */
    private static String plain(String s) {
        String t = s.strip();
        return t.startsWith("$") || t.startsWith("-$") ? t.replace("$", "").replace(",", "") : t;
    }

    // ---- odczyt ----

    @Override
    public String getString(int i) throws SQLException {
        Object v = value(i);
        if (v instanceof String s) { // najczęstszy przypadek przed rzadkimi
            return s;
        }
        return v instanceof StreamBlob sb ? Wire.text(sb.readAll()) : Wire.text(v);
    }

    @Override
    public boolean getBoolean(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return false;
        }
        if (v instanceof Boolean b) {
            return b;
        }
        if (v instanceof Number n && (n.doubleValue() == 0 || n.doubleValue() == 1)) {
            return n.doubleValue() == 1;
        }
        if (v instanceof String s) {
            return switch (s.strip().toLowerCase(Locale.ROOT)) {
                case "1", "true", "t", "yes", "y", "on" -> true;
                case "0", "false", "f", "no", "n", "off" -> false;
                default -> throw new SQLDataException("Cannot cast to boolean: \"" + s + "\"", "22P02");
            };
        }
        throw new SQLDataException("Cannot cast to boolean: \"" + Wire.text(v) + "\"", "22P02");
    }

    /** Liczba całkowita z zakresu [min, max]; ułamek jest obcinany (jak w sterowniku PostgreSQL). */
    private long whole(int i, String type, long min, long max) throws SQLException {
        Object v = number(i);
        BigDecimal d;
        if (v == null) {
            return 0;
        } else if (v instanceof Integer || v instanceof Long || v instanceof Short) { // zwykły przypadek, bez BigDecimal
            long n = ((Number) v).longValue();
            if (n < min || n > max) {
                throw bad(type, v);
            }
            return n;
        } else if (v instanceof Boolean b) {
            d = b ? BigDecimal.ONE : BigDecimal.ZERO;
        } else if (v instanceof BigDecimal n) {
            d = n;
        } else if (v instanceof Double n && Double.isFinite(n)) {
            d = new BigDecimal(Floats.text(n));
        } else if (v instanceof Float n && Float.isFinite(n)) {
            d = new BigDecimal(Floats.text(n));
        } else if (v instanceof String s) {
            try {
                d = new BigDecimal(plain(s));
            } catch (NumberFormatException e) {
                throw bad(type, v);
            }
        } else {
            throw bad(type, v);
        }
        if (d.precision() - (long) d.scale() > 20) { // np. tekst '1e999999999': tylu cyfr nie da się nawet wypisać
            throw bad(type, v);
        }
        BigInteger n = d.toBigInteger();
        if (n.compareTo(BigInteger.valueOf(min)) < 0 || n.compareTo(BigInteger.valueOf(max)) > 0) {
            throw bad(type, v);
        }
        return n.longValue();
    }

    @Override
    public byte getByte(int i) throws SQLException {
        return (byte) whole(i, "byte", Byte.MIN_VALUE, Byte.MAX_VALUE);
    }

    @Override
    public short getShort(int i) throws SQLException {
        return (short) whole(i, "short", Short.MIN_VALUE, Short.MAX_VALUE);
    }

    @Override
    public int getInt(int i) throws SQLException {
        return (int) whole(i, "int", Integer.MIN_VALUE, Integer.MAX_VALUE);
    }

    @Override
    public long getLong(int i) throws SQLException {
        return whole(i, "long", Long.MIN_VALUE, Long.MAX_VALUE);
    }

    @Override
    public double getDouble(int i) throws SQLException {
        Object v = number(i);
        if (v == null) {
            return 0;
        }
        // real jak w sterowniku PostgreSQL (tekst z serwera): 0.1::real daje 0.1, a nie 0.10000000149011612
        if (v instanceof Float f) {
            return Double.parseDouble(Floats.text(f));
        }
        if (v instanceof Number n) {
            return n.doubleValue();
        }
        if (v instanceof Boolean b) {
            return b ? 1 : 0;
        }
        if (v instanceof String s) {
            try {
                return Double.parseDouble(plain(s));
            } catch (NumberFormatException e) {
                throw bad("double", v);
            }
        }
        throw bad("double", v);
    }

    @Override
    public float getFloat(int i) throws SQLException {
        return (float) getDouble(i);
    }

    @Override
    public BigDecimal getBigDecimal(int i) throws SQLException {
        Object v = number(i);
        if (v == null) {
            return null;
        }
        if (v instanceof BigDecimal d) {
            return d;
        }
        if (v instanceof Short n) {
            return BigDecimal.valueOf(n);
        }
        if (v instanceof Integer n) {
            return BigDecimal.valueOf(n);
        }
        if (v instanceof Long n) {
            return BigDecimal.valueOf(n);
        }
        if (v instanceof Double d && Double.isFinite(d)) {
            return new BigDecimal(Floats.text(d));
        }
        if (v instanceof Float f && Float.isFinite(f)) {
            return new BigDecimal(Floats.text(f));
        }
        if (v instanceof Boolean b) {
            return b ? BigDecimal.ONE : BigDecimal.ZERO;
        }
        if (v instanceof String s) {
            try {
                return new BigDecimal(plain(s));
            } catch (NumberFormatException e) {
                throw bad("BigDecimal", v);
            }
        }
        throw bad("BigDecimal", v);
    }

    @Override
    @Deprecated
    public BigDecimal getBigDecimal(int i, int scale) throws SQLException {
        BigDecimal d = getBigDecimal(i);
        return d == null ? null : d.setScale(scale, RoundingMode.HALF_UP);
    }

    @Override
    public byte[] getBytes(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (v instanceof StreamBlob sb) {
            return sb.readAll();
        }
        return v instanceof byte[] b ? b.clone() : Wire.text(v).getBytes(StandardCharsets.UTF_8);
    }

    // ---- daty i czas ----

    private static ZoneId zone(Calendar cal) {
        return cal == null ? ZoneId.systemDefault() : cal.getTimeZone().toZoneId();
    }

    @Override
    public Date getDate(int i) throws SQLException {
        return getDate(i, null);
    }

    @Override
    public Date getDate(int i, Calendar cal) throws SQLException {
        Object v = value(i);
        LocalDate d;
        if (v == null) {
            d = null;
        } else if (Infinity.of(v) instanceof Infinity x) {
            return x.sqlDate();
        } else if (v instanceof LocalDate x) {
            d = x;
        } else if (v instanceof LocalDateTime x) {
            d = x.toLocalDate();
        } else if (v instanceof OffsetDateTime x) {
            d = x.atZoneSameInstant(zone(cal)).toLocalDate();
        } else if (v instanceof String s) {
            d = parse(s, "date", LocalDate::parse);
        } else {
            throw bad("date", v);
        }
        if (d == null) {
            return null;
        }
        return cal == null ? Date.valueOf(d) : new Date(d.atStartOfDay(zone(cal)).toInstant().toEpochMilli());
    }

    @Override
    public Time getTime(int i) throws SQLException {
        return getTime(i, null);
    }

    @Override
    public Time getTime(int i, Calendar cal) throws SQLException {
        Object v = value(i);
        LocalTime t;
        if (v == null) {
            t = null;
        } else if (Infinity.of(v) != null) {
            throw bad("time", v);
        } else if (v instanceof LocalTime x) {
            t = x;
        } else if (v instanceof LocalDateTime x) {
            t = x.toLocalTime();
        } else if (v instanceof OffsetDateTime x) {
            t = x.atZoneSameInstant(zone(cal)).toLocalTime();
        } else if (v instanceof OffsetTime x) { // jak sterownik PostgreSQL: ta sama chwila 1 stycznia 1970
            t = x.atDate(LocalDate.EPOCH).atZoneSameInstant(zone(cal)).toLocalTime();
        } else if (v instanceof String s) {
            t = parse(s, "time", LocalTime::parse);
        } else {
            throw bad("time", v);
        }
        if (t == null) {
            return null;
        }
        // czas w dniu 1970-01-01 w strefie kalendarza, z milisekundami (Time.valueOf je gubi)
        return new Time(t.atDate(LocalDate.EPOCH).atZone(zone(cal)).toInstant().toEpochMilli());
    }

    @Override
    public Timestamp getTimestamp(int i) throws SQLException {
        return getTimestamp(i, null);
    }

    @Override
    public Timestamp getTimestamp(int i, Calendar cal) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (Infinity.of(v) instanceof Infinity x) {
            return x.timestamp();
        }
        if (v instanceof LocalDateTime x) {
            return cal == null ? Timestamp.valueOf(x) : Timestamp.from(x.atZone(zone(cal)).toInstant());
        }
        if (v instanceof OffsetDateTime x) {
            return Timestamp.from(x.toInstant());
        }
        if (v instanceof LocalDate x) {
            return cal == null ? Timestamp.valueOf(x.atStartOfDay()) : Timestamp.from(x.atStartOfDay(zone(cal)).toInstant());
        }
        if (v instanceof String s) {
            return Timestamp.valueOf(this.<LocalDateTime>parse(s, "timestamp", LocalDateTime::parse));
        }
        throw bad("timestamp", v);
    }

    /** Adres bez maski. */
    private static java.net.InetAddress address(Object v) throws SQLException {
        String s = Wire.text(v);
        String host = s.contains("/") ? s.substring(0, s.indexOf('/')) : s;
        // tylko zapis liczbowy: `getByName` z nazwą pytałoby serwer DNS
        if (v instanceof String && host.matches("[0-9.]+|[0-9a-fA-F:.]*:[0-9a-fA-F:.]*")) {
            try {
                return java.net.InetAddress.getByName(host);
            } catch (java.net.UnknownHostException e) {
                throw bad("inet", v);
            }
        }
        throw bad("inet", v);
    }

    private interface Parser<T> {
        T parse(String s);
    }

    private <T> T parse(String s, String type, Parser<T> p) throws SQLException {
        try {
            return p.parse(s.strip().replace(' ', 'T'));
        } catch (RuntimeException e) {
            throw new SQLDataException("Bad value for type " + type + " : " + s, "22007");
        }
    }

    // ---- getObject ----

    @Override
    public Object getObject(int i) throws SQLException {
        Object v = value(i);
        if (v instanceof Wire.Money m) {
            return m.amount().doubleValue();
        }
        if (v instanceof String s && Wire.isText(columns[i - 1], "xml")) {
            return new JadeiteSQLXML(s);
        }
        if (v instanceof String name && Wire.isText(columns[i - 1], "refcursor")) {
            return cursor(name);
        }
        if (v instanceof StreamBlob sb) {
            return sb.readAll();
        }
        return jdbcObject(v);
    }

    /** Wszystkie wiersze kursora z kolumny {@code refcursor}, jak w sterowniku PostgreSQL: tylko w tej samej transakcji. */
    private ResultSet cursor(String name) throws SQLException {
        if (stmt == null) {
            throw new SQLException("A cursor cannot be read from a result without a statement.", "24000");
        }
        java.sql.Statement s = stmt.getConnection().createStatement();
        try {
            s.closeOnCompletion();
            return s.executeQuery("FETCH ALL IN \"" + name.replace("\"", "\"\"") + "\"");
        } catch (SQLException e) {
            s.close();
            throw e;
        }
    }

    /** Wartość z biblioteki natywnej jako obiekt, który daje {@code getObject} (tak samo atrybut {@code Struct}). */
    static Object jdbcObject(Object v) {
        if (v == null) {
            return null;
        }
        if (v instanceof Short s) { // smallint jako Integer – jak w sterowniku PostgreSQL
            return s.intValue();
        }
        if (v instanceof byte[] b) {
            return b.clone();
        }
        if (Infinity.of(v) instanceof Infinity x) {
            return v instanceof LocalDate ? x.sqlDate() : x.timestamp();
        }
        if (v instanceof LocalDate d) {
            return Date.valueOf(d);
        }
        if (v instanceof LocalTime t) {
            return new Time(t.atDate(LocalDate.EPOCH).atZone(ZoneId.systemDefault()).toInstant().toEpochMilli());
        }
        if (v instanceof OffsetTime t) {
            return JadeiteArray.sqlTime(t);
        }
        if (v instanceof LocalDateTime t) {
            return Timestamp.valueOf(t);
        }
        if (v instanceof OffsetDateTime t) {
            return Timestamp.from(t.toInstant());
        }
        if (v instanceof JadeiteStruct s) { // sterownik PostgreSQL daje PGobject; Struct jest przez getObject(i, Struct.class)
            return s.toString();
        }
        if (v instanceof Wire.Interval iv) { // sterownik PostgreSQL daje PGInterval; my – tekst (bez własnej klasy)
            return iv.text();
        }
        if (v instanceof JadeiteArray a) {
            return a.copy();
        }
        return v;
    }

    @Override
    public Object getObject(int i, Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw JadeiteConnection.unsupported("Type maps");
        }
        return getObject(i);
    }

    @Override
    public <T> T getObject(int i, Class<T> type) throws SQLException {
        if (type == null) {
            throw new SQLException("type is null", "HY009");
        }
        Object v = value(i);
        if (v == null) {
            if (type.isPrimitive()) {
                throw new SQLDataException("cannot return NULL as " + type.getName(), "22002");
            }
            return null;
        }
        Object out;
        if (Infinity.of(v) instanceof Infinity x && x.as(type) != null) {
            out = x.as(type);
        } else if (type == String.class) {
            out = getString(i);
        } else if (type == Integer.class || type == int.class) {
            out = getInt(i);
        } else if (type == Long.class || type == long.class) {
            out = getLong(i);
        } else if (type == Short.class || type == short.class) {
            out = getShort(i);
        } else if (type == Byte.class || type == byte.class) {
            out = getByte(i);
        } else if (type == Boolean.class || type == boolean.class) {
            out = getBoolean(i);
        } else if (type == Double.class || type == double.class) {
            out = getDouble(i);
        } else if (type == Float.class || type == float.class) {
            out = getFloat(i);
        } else if (type == BigDecimal.class) {
            out = getBigDecimal(i);
        } else if (type == BigInteger.class) {
            out = getBigDecimal(i).toBigInteger();
        } else if (type == byte[].class) {
            out = getBytes(i);
        } else if (type == Blob.class) {
            out = getBlob(i);
        } else if (type == InputStream.class) {
            out = getBinaryStream(i);
        } else if (type == Clob.class || type == NClob.class) {
            out = getNClob(i);
        } else if (type == SQLXML.class) {
            out = getSQLXML(i);
        } else if (type == ResultSet.class && Wire.isText(columns[i - 1], "refcursor")) {
            out = getObject(i);
        } else if (type == UUID.class) {
            if (v instanceof UUID u) {
                out = u;
            } else if (v instanceof String s) {
                try {
                    out = UUID.fromString(s.strip());
                } catch (IllegalArgumentException e) {
                    throw bad("uuid", v);
                }
            } else {
                throw bad("uuid", v);
            }
        } else if (type == LocalDate.class) {
            if (v instanceof LocalDate d) {
                out = d;
            } else if (v instanceof LocalDateTime t) {
                out = t.toLocalDate();
            } else if (v instanceof OffsetDateTime t) {
                out = t.toLocalDate();
            } else {
                out = parse(Wire.text(v), "date", LocalDate::parse);
            }
        } else if (type == LocalTime.class) {
            if (Infinity.of(v) != null) {
                throw bad("time", v);
            } else if (v instanceof LocalTime t) {
                out = t;
            } else if (v instanceof LocalDateTime t) {
                out = t.toLocalTime();
            } else if (v instanceof OffsetDateTime t) {
                out = t.toLocalTime();
            } else if (v instanceof OffsetTime t) {
                out = t.toLocalTime();
            } else {
                out = parse(Wire.text(v), "time", LocalTime::parse);
            }
        } else if (type == LocalDateTime.class) {
            if (v instanceof LocalDateTime t) {
                out = t;
            } else if (v instanceof OffsetDateTime t) { // na zegarze sesji
                out = t.toLocalDateTime();
            } else if (v instanceof LocalDate d) {
                out = d.atStartOfDay();
            } else {
                out = parse(Wire.text(v), "timestamp", LocalDateTime::parse);
            }
        } else if (type == OffsetDateTime.class) {
            if (v instanceof OffsetDateTime t) { // jak sterownik PostgreSQL
                out = t.withOffsetSameInstant(ZoneOffset.UTC);
            } else if (v instanceof LocalDateTime t) {
                out = t.atOffset(ZoneOffset.UTC);
            } else if (v instanceof LocalDate d) {
                out = d.atStartOfDay().atOffset(ZoneOffset.UTC);
            } else {
                throw bad("timestamptz", v);
            }
        } else if (type == OffsetTime.class) {
            if (v instanceof OffsetTime t) {
                out = t;
            } else if (v instanceof OffsetDateTime t) {
                out = t.toOffsetTime();
            } else {
                throw bad("timetz", v);
            }
        } else if (type == java.net.InetAddress.class) {
            out = address(v);
        } else if (type == Instant.class) {
            out = getObject(i, OffsetDateTime.class).toInstant();
        } else if (type == ZonedDateTime.class) {
            out = getObject(i, OffsetDateTime.class).toZonedDateTime();
        } else if (type == Date.class) {
            out = getDate(i);
        } else if (type == Time.class) {
            out = getTime(i);
        } else if (type == Timestamp.class || type == java.util.Date.class) {
            out = getTimestamp(i);
        } else if (type == Duration.class) {
            if (v instanceof Wire.Interval iv) {
                out = iv.toDuration();
            } else {
                throw bad("interval", v);
            }
        } else if (type == Period.class) {
            if (v instanceof Wire.Interval iv) {
                out = iv.toPeriod();
            } else {
                throw bad("interval", v);
            }
        } else if (type == java.sql.Struct.class) {
            if (v instanceof JadeiteStruct s) {
                out = s;
            } else {
                throw bad("Struct", v);
            }
        } else if (type == Array.class) {
            out = getArray(i);
        } else if (type == float[].class) {
            out = v instanceof JadeiteArray a ? a.toTypedArray(float[].class) : Wire.parseVector(Wire.text(v));
        } else if (type.isArray()) {
            if (v instanceof JadeiteArray a) {
                out = a.toTypedArray(type);
            } else {
                throw bad(type.getSimpleName(), v);
            }
        } else if (type == Object.class) {
            out = getObject(i);
        } else {
            throw new SQLFeatureNotSupportedException("conversion to " + type.getName() + " is not supported", "0A000");
        }
        @SuppressWarnings("unchecked")
        T result = (T) out;
        return result;
    }

    // ---- strumienie ----

    @Override
    public InputStream getBinaryStream(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (v instanceof StreamBlob sb) {
            return sb.openInputStream(0, sb.length());
        }
        byte[] b = v instanceof byte[] bytes ? bytes.clone() : Wire.text(v).getBytes(StandardCharsets.UTF_8);
        return new ByteArrayInputStream(b);
    }

    @Override
    public InputStream getAsciiStream(int i) throws SQLException {
        String s = getString(i);
        return s == null ? null : new ByteArrayInputStream(s.getBytes(StandardCharsets.US_ASCII));
    }

    @Override
    @Deprecated
    public InputStream getUnicodeStream(int i) throws SQLException {
        String s = getString(i);
        return s == null ? null : new ByteArrayInputStream(s.getBytes(StandardCharsets.UTF_8));
    }

    @Override
    public Reader getCharacterStream(int i) throws SQLException {
        String s = getString(i);
        return s == null ? null : new StringReader(s);
    }

    @Override
    public Reader getNCharacterStream(int i) throws SQLException {
        return getCharacterStream(i);
    }

    @Override
    public String getNString(int i) throws SQLException {
        return getString(i);
    }

    @Override
    public Ref getRef(int i) throws SQLException {
        throw JadeiteConnection.unsupported("Ref");
    }

    @Override
    public Blob getBlob(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (v instanceof StreamBlob sb) {
            return JadeiteBlob.fromStream(sb.retain());
        }
        if (v instanceof byte[] b) {
            return new JadeiteBlob(b.clone());
        }
        throw new SQLDataException("cannot read a value of type " + getMetaData().getColumnTypeName(i) + " as a Blob", "22003");
    }

    @Override
    public Clob getClob(int i) throws SQLException {
        return getNClob(i);
    }

    @Override
    public NClob getNClob(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (v instanceof byte[] || v instanceof StreamBlob) {
            throw new SQLDataException("cannot read a value of type bytea as a Clob", "22003");
        }
        return new JadeiteClob(Wire.text(v));
    }

    @Override
    public Array getArray(int i) throws SQLException {
        Object v = value(i);
        if (v == null) {
            return null;
        }
        if (v instanceof JadeiteArray a) {
            return a.copy();
        }
        throw bad("array", v);
    }

    @Override
    public URL getURL(int i) throws SQLException {
        throw JadeiteConnection.unsupported("URL values");
    }

    @Override
    public RowId getRowId(int i) throws SQLException {
        throw JadeiteConnection.unsupported("RowId");
    }

    @Override
    public SQLXML getSQLXML(int i) throws SQLException {
        Object v = value(i);
        return v == null ? null : new JadeiteSQLXML(Wire.text(v));
    }

    // ---- właściwości wyniku ----

    @Override
    public Statement getStatement() throws SQLException {
        checkOpen();
        return stmt;
    }

    @Override
    public SQLWarning getWarnings() throws SQLException {
        checkOpen();
        return warnings;
    }

    @Override
    public void clearWarnings() throws SQLException {
        checkOpen();
        warnings = null;
    }

    @Override
    public String getCursorName() throws SQLException {
        throw JadeiteConnection.unsupported("Named cursors");
    }

    @Override
    public void setFetchDirection(int direction) throws SQLException {
        checkOpen();
        if (direction != FETCH_FORWARD && (direction == FETCH_REVERSE || direction == FETCH_UNKNOWN)) {
            checkScrollable();
        } else if (direction != FETCH_FORWARD) {
            throw new SQLException("invalid fetch direction " + direction, "HY106");
        }
        this.direction = direction; // tylko podpowiedź: wszystkie wiersze są już w pamięci
    }

    @Override
    public int getFetchDirection() throws SQLException {
        checkOpen();
        return direction;
    }

    @Override
    public void setFetchSize(int rows) throws SQLException {
        checkOpen();
        if (rows < 0) {
            throw new SQLException("fetch size is negative", "HY024");
        }
    }

    @Override
    public int getFetchSize() throws SQLException {
        checkOpen();
        return fetch;
    }

    @Override
    public int getType() throws SQLException {
        checkOpen();
        return scrollable ? TYPE_SCROLL_INSENSITIVE : TYPE_FORWARD_ONLY;
    }

    @Override
    public int getConcurrency() throws SQLException {
        checkOpen();
        return CONCUR_READ_ONLY;
    }

    @Override
    public int getHoldability() throws SQLException {
        checkOpen();
        return HOLD_CURSORS_OVER_COMMIT;
    }

    @Override
    public boolean rowUpdated() throws SQLException {
        checkOpen();
        return false;
    }

    @Override
    public boolean rowInserted() throws SQLException {
        checkOpen();
        return false;
    }

    @Override
    public boolean rowDeleted() throws SQLException {
        checkOpen();
        return false;
    }

    @Override
    public <T> T unwrap(Class<T> iface) throws SQLException {
        if (iface != null && iface.isInstance(this)) {
            return iface.cast(this);
        }
        throw new SQLException("not a wrapper for " + (iface == null ? "null" : iface.getName()), "HY000");
    }

    @Override
    public boolean isWrapperFor(Class<?> iface) {
        return iface != null && iface.isInstance(this);
    }

    private static SQLException readOnly() {
        return JadeiteConnection.unsupported("Updatable result sets");
    }

    // ---- po nazwie kolumny i zmiany wyniku (wygenerowane) ----

    @Override
    public String getString(String label) throws SQLException {
        return getString(findColumn(label));
    }

    @Override
    public boolean getBoolean(String label) throws SQLException {
        return getBoolean(findColumn(label));
    }

    @Override
    public byte getByte(String label) throws SQLException {
        return getByte(findColumn(label));
    }

    @Override
    public short getShort(String label) throws SQLException {
        return getShort(findColumn(label));
    }

    @Override
    public int getInt(String label) throws SQLException {
        return getInt(findColumn(label));
    }

    @Override
    public long getLong(String label) throws SQLException {
        return getLong(findColumn(label));
    }

    @Override
    public float getFloat(String label) throws SQLException {
        return getFloat(findColumn(label));
    }

    @Override
    public double getDouble(String label) throws SQLException {
        return getDouble(findColumn(label));
    }

    @Override
    public BigDecimal getBigDecimal(String label) throws SQLException {
        return getBigDecimal(findColumn(label));
    }

    @Override
    public byte[] getBytes(String label) throws SQLException {
        return getBytes(findColumn(label));
    }

    @Override
    public Date getDate(String label) throws SQLException {
        return getDate(findColumn(label));
    }

    @Override
    public Time getTime(String label) throws SQLException {
        return getTime(findColumn(label));
    }

    @Override
    public Timestamp getTimestamp(String label) throws SQLException {
        return getTimestamp(findColumn(label));
    }

    @Override
    public InputStream getAsciiStream(String label) throws SQLException {
        return getAsciiStream(findColumn(label));
    }

    @Override
    public InputStream getBinaryStream(String label) throws SQLException {
        return getBinaryStream(findColumn(label));
    }

    @Override
    public Object getObject(String label) throws SQLException {
        return getObject(findColumn(label));
    }

    @Override
    public Reader getCharacterStream(String label) throws SQLException {
        return getCharacterStream(findColumn(label));
    }

    @Override
    public Object getObject(String label, Map<String, Class<?>> map) throws SQLException {
        return getObject(findColumn(label), map);
    }

    @Override
    public Ref getRef(String label) throws SQLException {
        return getRef(findColumn(label));
    }

    @Override
    public Blob getBlob(String label) throws SQLException {
        return getBlob(findColumn(label));
    }

    @Override
    public Clob getClob(String label) throws SQLException {
        return getClob(findColumn(label));
    }

    @Override
    public Array getArray(String label) throws SQLException {
        return getArray(findColumn(label));
    }

    @Override
    public Date getDate(String label, Calendar cal) throws SQLException {
        return getDate(findColumn(label), cal);
    }

    @Override
    public Time getTime(String label, Calendar cal) throws SQLException {
        return getTime(findColumn(label), cal);
    }

    @Override
    public Timestamp getTimestamp(String label, Calendar cal) throws SQLException {
        return getTimestamp(findColumn(label), cal);
    }

    @Override
    public URL getURL(String label) throws SQLException {
        return getURL(findColumn(label));
    }

    @Override
    public RowId getRowId(String label) throws SQLException {
        return getRowId(findColumn(label));
    }

    @Override
    public NClob getNClob(String label) throws SQLException {
        return getNClob(findColumn(label));
    }

    @Override
    public SQLXML getSQLXML(String label) throws SQLException {
        return getSQLXML(findColumn(label));
    }

    @Override
    public String getNString(String label) throws SQLException {
        return getNString(findColumn(label));
    }

    @Override
    public Reader getNCharacterStream(String label) throws SQLException {
        return getNCharacterStream(findColumn(label));
    }

    @Override
    @Deprecated
    public BigDecimal getBigDecimal(String label, int scale) throws SQLException {
        return getBigDecimal(findColumn(label), scale);
    }

    @Override
    @Deprecated
    public InputStream getUnicodeStream(String label) throws SQLException {
        return getUnicodeStream(findColumn(label));
    }

    @Override
    public <T> T getObject(String label, Class<T> type) throws SQLException {
        return getObject(findColumn(label), type);
    }

    @Override
    public void updateNull(int column) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNull(String label) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBoolean(int column, boolean x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBoolean(String label, boolean x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateByte(int column, byte x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateByte(String label, byte x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateShort(int column, short x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateShort(String label, short x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateInt(int column, int x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateInt(String label, int x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateLong(int column, long x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateLong(String label, long x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateFloat(int column, float x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateFloat(String label, float x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateDouble(int column, double x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateDouble(String label, double x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBigDecimal(int column, BigDecimal x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBigDecimal(String label, BigDecimal x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateString(int column, String x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateString(String label, String x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBytes(int column, byte[] x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBytes(String label, byte[] x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateDate(int column, Date x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateDate(String label, Date x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateTime(int column, Time x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateTime(String label, Time x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateTimestamp(int column, Timestamp x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateTimestamp(String label, Timestamp x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(int column, InputStream x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(String label, InputStream x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(int column, InputStream x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(String label, InputStream x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(int column, Reader x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(String label, Reader x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateObject(int column, Object x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateObject(String label, Object x0, int x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateObject(int column, Object x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateObject(String label, Object x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateRef(int column, Ref x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateRef(String label, Ref x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(int column, Blob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(String label, Blob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(int column, Clob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(String label, Clob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateArray(int column, Array x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateArray(String label, Array x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateRowId(int column, RowId x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateRowId(String label, RowId x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNString(int column, String x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNString(String label, String x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(int column, NClob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(String label, NClob x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateSQLXML(int column, SQLXML x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateSQLXML(String label, SQLXML x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNCharacterStream(int column, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNCharacterStream(String label, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(int column, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(String label, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(int column, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(String label, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(int column, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(String label, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(int column, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(String label, InputStream x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(int column, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(String label, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(int column, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(String label, Reader x0, long x1) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNCharacterStream(int column, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNCharacterStream(String label, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(int column, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateAsciiStream(String label, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(int column, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBinaryStream(String label, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(int column, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateCharacterStream(String label, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(int column, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateBlob(String label, InputStream x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(int column, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateClob(String label, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(int column, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateNClob(String label, Reader x0) throws SQLException {
        throw readOnly();
    }

    @Override
    public void insertRow() throws SQLException {
        throw readOnly();
    }

    @Override
    public void updateRow() throws SQLException {
        throw readOnly();
    }

    @Override
    public void deleteRow() throws SQLException {
        throw readOnly();
    }

    @Override
    public void refreshRow() throws SQLException {
        throw readOnly();
    }

    @Override
    public void cancelRowUpdates() throws SQLException {
        throw readOnly();
    }

    @Override
    public void moveToInsertRow() throws SQLException {
        throw readOnly();
    }

    @Override
    public void moveToCurrentRow() throws SQLException {
        throw readOnly();
    }
}
