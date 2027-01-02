package io.github.ashkanpotasu.jadeite;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLIntegrityConstraintViolationException;
import java.sql.SQLInvalidAuthorizationSpecException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLSyntaxErrorException;
import java.sql.SQLTimeoutException;
import java.sql.SQLTransactionRollbackException;
import java.sql.SQLTransientException;
import java.sql.SQLWarning;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.Period;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.time.temporal.ChronoUnit;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HexFormat;
import java.util.List;
import java.util.StringJoiner;
import java.util.UUID;

/**
 * Binarny format wymiany z biblioteką natywną (opis w {@code ffi/src/wire.rs}) i zamiana wartości
 * na obiekty Javy i tekst jak w PostgreSQL.
 */
final class Wire {
    private Wire() {}

    static final long MICROS_PER_DAY = 86_400_000_000L;

    // rodzaje kolumn (typy SQL) – kolejność jak w ffi/src/wire.rs
    static final int BOOLEAN = 0, SMALLINT = 1, INTEGER = 2, BIGINT = 3, DOUBLE = 4, TEXT = 5, VARCHAR = 6, BYTEA = 7,
            NUMERIC = 8, DATE = 9, TIME = 10, TIMESTAMP = 11, TIMESTAMPTZ = 12, UUID_TYPE = 13, JSON = 14, JSONB = 15, REAL = 16,
            CHAR = 17, INTERVAL = 18, TSVECTOR = 19, TSQUERY = 20, VECTOR = 21, HALFVEC = 22, SPARSEVEC = 23, BIT = 24, VARBIT = 25,
            ARRAY = 26, JSONPATH = 27, ENUM = 28, RECORD = 29, COMPOSITE = 30, TIMETZ = 31, OID = 32;

    /** Typ wbudowany, który przychodzi jako tekst z nazwą ({@code money}, {@code xml}). */
    static boolean isText(Column c, String type) {
        return c.kind() == ENUM && type.equals(c.typeName());
    }

    /** Kolumna wyniku. {@code length} – limit VARCHAR i CHAR, wymiar wektora, długość ciągu bitów (0 = brak), {@code precision}/{@code scale} – NUMERIC (-1 = brak), czasy: cyfry ułamka; dla {@code ARRAY} {@code element} opisuje typ elementów; dla {@code ENUM} i {@code COMPOSITE} {@code typeName} przechowuje nazwę typu. */
    record Column(String name, int kind, int length, int precision, int scale, Column element, String typeName) {
        Column(String name, int kind, int length, int precision, int scale, Column element) {
            this(name, kind, length, precision, scale, element, null);
        }

        Column(String name, int kind, int length, int precision, int scale) {
            this(name, kind, length, precision, scale, null, null);
        }
    }

    /** Kwota {@code money}: dokładna wartość i tekst w walucie sesji ({@code lc_monetary}). W tablicy i typie złożonym jest samym tekstem. */
    record Money(BigDecimal amount, String text) {
        @Override
        public String toString() {
            return text;
        }
    }

    /**
     * Wartość {@code interval}: części jak w PostgreSQL (miesiące, dni i mikrosekundy osobno) i tekst policzony przez rdzeń.
     * Na zewnątrz sterownik oddaje tekst albo {@link Duration}/{@link Period}.
     */
    record Interval(int months, int days, long micros, String text) {
        @Override
        public String toString() {
            return text;
        }

        /** Dzień = 24 godziny; miesięcy {@code Duration} nie wyraża (ich długość zależy od daty). */
        Duration toDuration() throws SQLException {
            requireFinite("java.time.Duration");
            if (months != 0) {
                throw new SQLDataException("cannot convert interval with months to java.time.Duration: " + text, "22003");
            }
            return Duration.ofDays(days).plus(micros, ChronoUnit.MICROS);
        }

        /** Lata, miesiące i dni; części czasu {@code Period} nie wyraża. */
        Period toPeriod() throws SQLException {
            requireFinite("java.time.Period");
            if (micros != 0) {
                throw new SQLDataException("cannot convert interval with a time part to java.time.Period: " + text, "22003");
            }
            return Period.of(months / 12, months % 12, days);
        }

        /** {@code infinity} to największa albo najmniejsza wartość każdej części. */
        private void requireFinite(String type) throws SQLException {
            if (Infinity.ofDays(days) != null && Infinity.ofDays(months) == Infinity.ofDays(days) && Infinity.ofMicros(micros) == Infinity.ofDays(days)) {
                throw new SQLDataException("cannot convert infinite interval to " + type, "22003");
            }
        }

        static Interval ofDuration(Duration d) throws SQLException {
            long us = Writer.durationMicros(d);
            return new Interval(0, 0, us, formatInterval(0, 0, us));
        }

        static Interval ofPeriod(Period p) throws SQLException {
            int months = Writer.periodMonths(p);
            int days = p.getDays();
            return new Interval(months, days, 0, formatInterval(months, days, 0));
        }

        /** Jedna część jak w PostgreSQL: {@code -1 days}, a dodatnia po ujemnej ma plus. Zwraca, czy ostatnia zapisana jest ujemna. */
        private static boolean part(StringBuilder sb, int value, String unit, boolean afterNegative) {
            if (value == 0) {
                return afterNegative;
            }
            sb.append(sb.isEmpty() ? "" : " ").append(afterNegative && value > 0 ? "+" : "").append(value).append(' ').append(unit).append(value == 1 ? "" : "s");
            return value < 0;
        }

        private static String formatInterval(int months, int days, long micros) {
            StringBuilder sb = new StringBuilder();
            boolean negative = part(sb, months / 12, "year", false);
            negative = part(sb, months % 12, "mon", negative);
            negative = part(sb, days, "day", negative);
            if (micros != 0 || sb.isEmpty()) {
                if (!sb.isEmpty()) {
                    sb.append(' ');
                }
                sb.append(micros < 0 ? "-" : negative ? "+" : "");
                long seconds = Math.abs(micros / 1_000_000L);
                long rest = Math.abs(micros % 1_000_000L);
                sb.append(String.format("%02d:%02d:%02d", seconds / 3600, seconds % 3600 / 60, seconds % 60));
                if (rest != 0) {
                    sb.append('.').append(String.format("%06d", rest).replaceAll("0+$", ""));
                }
            }
            return sb.toString();
        }
    }

    // ---- zapis (parametry, ustawienia) ----

    /** Referencja do strumieniowego BLOB-a po stronie silnika (protokół 28). */
    record BlobRef(long handle, long length) {}

    /** Parametr bez typu, jak literał {@code '...'}: typ wyznacza miejsce w instrukcji (np. kolumna {@code jsonb}). */
    record Untyped(String text) {}

    /**
     * {@code java.sql.Timestamp} albo {@code Date}: w miejscu typu {@code timestamptz} znaczy chwilę, w innych – czas lokalny JVM
     * ({@code LocalDateTime}, {@code LocalDate}). Tak samo działa sterownik PostgreSQL, który wysyła te wartości bez typu.
     */
    record Moment(Object local, Instant instant) {}

    /** Rosnący bufor little-endian. */
    static final class Writer {
        private byte[] buf = new byte[64];
        private int len;

        private void ensure(int n) {
            if (len + n > buf.length) {
                buf = Arrays.copyOf(buf, Math.max(buf.length * 2, len + n));
            }
        }

        Writer u8(int v) {
            ensure(1);
            buf[len++] = (byte) v;
            return this;
        }

        Writer u16(int v) {
            ensure(2);
            buf[len++] = (byte) v;
            buf[len++] = (byte) (v >>> 8);
            return this;
        }

        Writer u32(int v) {
            ensure(4);
            for (int i = 0; i < 4; i++) {
                buf[len++] = (byte) (v >>> (8 * i));
            }
            return this;
        }

        Writer u64(long v) {
            ensure(8);
            for (int i = 0; i < 8; i++) {
                buf[len++] = (byte) (v >>> (8 * i));
            }
            return this;
        }

        Writer bytes(byte[] b) {
            u32(b.length);
            ensure(b.length);
            System.arraycopy(b, 0, buf, len, b.length);
            len += b.length;
            return this;
        }

        Writer str(String s) {
            return bytes(s.getBytes(StandardCharsets.UTF_8));
        }

        /** Napis albo jego brak (długość {@code u32::MAX}). */
        Writer optStr(String s) {
            return s == null ? u32(-1) : str(s);
        }

        /** I64 little-endian. */
        Writer i64(long v) {
            return u64(v);
        }

        /** Nadpisuje 4 bajty (np. licznik zapisany przed elementami). */
        void putU32(int at, int v) {
            for (int i = 0; i < 4; i++) {
                buf[at + i] = (byte) (v >>> (8 * i));
            }
        }

        /** Bajty bez przedrostka długości (np. SQLState w błędzie). */
        Writer raw(byte[] b) {
            ensure(b.length);
            System.arraycopy(b, 0, buf, len, b.length);
            len += b.length;
            return this;
        }

        /**
         * Błąd jak w buforze biblioteki natywnej: {@code [1][SQLState 5 B][treść][szczegóły][podpowiedź][pozycja]}.
         * Wyjątek ma treść ze szczegółami i podpowiedzią już w tekście ({@link Wire#exception}), więc piszemy je
         * jako treść z pustymi szczegółami i podpowiedzią – po odczycie po drugiej stronie tekst, SQLState
         * i podklasa wyjątku są identyczne.
         */
        Writer error(SQLException e) {
            String state = e.getSQLState() == null ? "XX000" : e.getSQLState();
            return u8(1).raw(state.getBytes(StandardCharsets.US_ASCII))
                    .str(String.valueOf(e.getMessage())).optStr(null).optStr(null).optStr(null).u32(0);
        }

        int size() {
            return len;
        }

        byte[] toArray() {
            return Arrays.copyOf(buf, len);
        }

        /** Wartość parametru z obiektu Javy (typ SQL wynika z klasy, jak w sterowniku PostgreSQL). */
        Writer value(Object o) throws SQLException {
            if (o == null) {
                u8(0);
            } else if (o instanceof Boolean b) {
                u8(1).u8(b ? 1 : 0);
            } else if (o instanceof Byte b) {
                u8(2).u16(b);
            } else if (o instanceof Short s) {
                u8(2).u16(s);
            } else if (o instanceof Integer i) {
                u8(3).u32(i);
            } else if (o instanceof Long l) {
                u8(4).u64(l);
            } else if (o instanceof Float f) { // real, jak setFloat w sterowniku PostgreSQL
                u8(16).u32(Float.floatToRawIntBits(f));
            } else if (o instanceof Double d) {
                u8(5).u64(Double.doubleToRawLongBits(d));
            } else if (o instanceof BigDecimal d) {
                u8(8).str(d.toPlainString());
            } else if (o instanceof BigInteger i) {
                u8(8).str(i.toString());
            } else if (o instanceof String s) {
                u8(6).str(s);
            } else if (o instanceof Character c) {
                u8(6).str(c.toString());
            } else if (o instanceof byte[] b) {
                u8(7).bytes(b);
            } else if (o instanceof StreamBlob sb) {
                u8(33).u64(sb.handle());
            } else if (o instanceof float[] f) { // vector, jak PGvector z pgvector-java
                u8(21).str(vectorText(f));
            } else if (o instanceof UUID u) {
                u8(13).u64(Long.reverseBytes(u.getMostSignificantBits())).u64(Long.reverseBytes(u.getLeastSignificantBits()));
            } else if (o instanceof LocalDate d) {
                u8(9).u32(epochDay(d));
            } else if (o instanceof Untyped t) {
                u8(28).str(t.text());
            } else if (o instanceof JadeiteStruct s) {
                u8(28).str(s.toString());
            } else if (o instanceof Moment m) {
                u8(29).value(m.local()).u64(micros(m.instant()));
            } else if (Infinity.of(o) instanceof Infinity x) {
                boolean local = o instanceof java.sql.Timestamp || o instanceof LocalDateTime;
                if (o instanceof java.sql.Date || o instanceof LocalDate) {
                    u8(9).u32(x.days());
                } else if (local) {
                    u8(11).u64(x.micros());
                } else {
                    u8(12).u64(x.micros()).u32(0);
                }
            } else if (o instanceof java.sql.Date d) {
                u8(9).u32(epochDay(d.toLocalDate()));
            } else if (o instanceof LocalTime t) {
                u8(10).u64(roundedMicros(t.toNanoOfDay()));
            } else if (o instanceof OffsetTime t) {
                u8(31).u64(roundedMicros(t.toLocalTime().toNanoOfDay())).u32(t.getOffset().getTotalSeconds());
            } else if (o instanceof java.net.InetAddress a) {
                String s = a.getHostAddress(); // adres IPv6 bywa z nazwą karty sieciowej po `%`
                u8(28).str(s.contains("%") ? s.substring(0, s.indexOf('%')) : s);
            } else if (o instanceof java.sql.Time t) {
                u8(10).u64(roundedMicros(t.toLocalTime().toNanoOfDay()));
            } else if (o instanceof LocalDateTime t) {
                u8(11).u64(micros(t.toInstant(ZoneOffset.UTC)));
            } else if (o instanceof java.sql.Timestamp t) {
                u8(11).u64(micros(t.toLocalDateTime().toInstant(ZoneOffset.UTC)));
            } else if (o instanceof Instant t) { // przesunięcie strefy liczy się tylko w wynikach
                u8(12).u64(micros(t)).u32(0);
            } else if (o instanceof OffsetDateTime t) {
                u8(12).u64(micros(t.toInstant())).u32(0);
            } else if (o instanceof ZonedDateTime t) {
                u8(12).u64(micros(t.toInstant())).u32(0);
            } else if (o instanceof java.util.Date d) {
                u8(12).u64(micros(d.toInstant())).u32(0);
            } else if (o instanceof Duration d) {
                // jak w Hibernate dla PostgreSQL: same sekundy, bez zamiany na dni ('36:00:00', nie '1 day 12:00:00')
                u8(18).u32(0).u32(0).u64(durationMicros(d));
            } else if (o instanceof Period p) {
                u8(18).u32(periodMonths(p)).u32(p.getDays()).u64(0);
            } else if (o instanceof JadeiteArray a) {
                a.writeTo(this);
            } else {
                if (o.getClass().isArray()) {
                    JadeiteArray.fromJavaArray(o, false).writeTo(this);
                } else {
                    throw new SQLDataException("cannot convert " + o.getClass().getName() + " to a SQL value", "22023");
                }
            }
            return this;
        }

        /** PostgreSQL ma tylko mikrosekundy; reszta jest zaokrąglana połówkami w górę, jak w pgjdbc ({@code LocalTime.MAX} to 24:00:00). */
        private static long roundedMicros(long nanos) {
            return (nanos + 500) / 1000;
        }

        private static long durationMicros(Duration d) throws SQLException {
            try {
                return Math.addExact(Math.multiplyExact(d.getSeconds(), 1_000_000L), roundedMicros(d.getNano()));
            } catch (ArithmeticException e) {
                throw new SQLDataException("interval out of range: " + d, "22008");
            }
        }

        private static int periodMonths(Period p) throws SQLException {
            long months = p.toTotalMonths();
            if (months != (int) months) {
                throw new SQLDataException("interval out of range: " + p, "22008");
            }
            return (int) months;
        }

        private static int epochDay(LocalDate d) throws SQLException {
            if (Infinity.of(d) instanceof Infinity x) {
                return x.days();
            }
            long day = d.toEpochDay();
            if (day != (int) day) {
                throw new SQLDataException("date out of range: " + d, "22008");
            }
            return (int) day;
        }

        private static long micros(Instant t) throws SQLException {
            if (Infinity.of(t) instanceof Infinity x) {
                return x.micros();
            }
            try {
                return Math.addExact(Math.multiplyExact(t.getEpochSecond(), 1_000_000L), roundedMicros(t.getNano()));
            } catch (ArithmeticException e) {
                throw new SQLDataException("timestamp out of range: " + t, "22008");
            }
        }
    }

    // ---- odczyt ----

    static final class Reader {
        private final ByteBuffer b;
        /** Czy ostatnio czytane wartości zawierały {@link BlobRef}; dzięki temu zwykły wynik nie sprawdza każdej wartości. */
        boolean sawBlob;

        Reader(byte[] bytes) {
            b = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN);
        }

        int readByte() {
            return b.get() & 0xff;
        }

        int readInt() {
            return b.getInt();
        }

        long readLong() {
            return b.getLong();
        }

        int remaining() {
            return b.remaining();
        }

        byte[] readBytes() {
            int n = b.getInt();
            if (n < 0 || n > b.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            byte[] out = new byte[n];
            b.get(out);
            return out;
        }

        String readString() {
            int n = b.getInt();
            if (n < 0 || n > b.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            String s = new String(b.array(), b.position(), n, StandardCharsets.UTF_8);
            b.position(b.position() + n);
            return s;
        }

        /** Napis albo {@code null} (długość {@code u32::MAX}). */
        String readOptString() {
            int n = b.getInt(b.position());
            if (n == -1) {
                b.getInt();
                return null;
            }
            return readString();
        }

        Column readColumn() {
            return readType(readString());
        }

        Column readType(String name) {
            int kind = readByte();
            return switch (kind) {
                case VARCHAR, CHAR, VECTOR, HALFVEC, SPARSEVEC, BIT, VARBIT -> new Column(name, kind, b.getInt(), -1, -1);
                case NUMERIC -> {
                    int p = b.getShort() & 0xffff, s = b.getShort() & 0xffff;
                    yield p == 0xffff ? new Column(name, kind, 0, -1, -1) : new Column(name, kind, 0, p, s);
                }
                case TIME, TIMETZ, TIMESTAMP, TIMESTAMPTZ -> new Column(name, kind, 0, -1, readByte());
                case INTERVAL -> {
                    int p = readByte();
                    readString(); // pola („day to second”) – na razie niepotrzebne po stronie Javy
                    yield new Column(name, kind, 0, -1, p == 0xff ? -1 : p);
                }
                case ARRAY -> new Column(name, ARRAY, 0, -1, -1, readType(""));
                case ENUM, COMPOSITE -> new Column(name, kind, 0, -1, -1, null, readString());
                default -> new Column(name, kind, 0, -1, -1);
            };
        }

        /** Wartość jako obiekt Javy (jak {@code getObject} w sterowniku PostgreSQL, ale z typami java.time). */
        Object readValue() {
            return switch (readByte()) {
                case 0 -> null;
                case 1 -> readByte() != 0;
                case 2 -> b.getShort();
                case 3 -> b.getInt();
                case 4 -> b.getLong();
                case 5 -> b.getDouble();
                // json, jsonb, jsonpath, tsvector, tsquery, wektory, bity, enum: tekst jak getValue() w PGobject
                case 6, 14, 15, 19, 20, 21, 22, 23, 24, 26, 27 -> readString();
                case 7 -> readBytes();
                case 8 -> {
                    String s = readString();
                    // `NaN` i `Infinity`: BigDecimal ich nie zna, więc jak w sterowniku PostgreSQL idą jako Double
                    yield Character.isLetter(s.charAt(s.length() - 1)) ? (Object) Double.valueOf(s) : new BigDecimal(s);
                }
                case 9 -> {
                    int days = b.getInt();
                    yield Infinity.ofDays(days) instanceof Infinity x ? x.date : LocalDate.ofEpochDay(days);
                }
                case 10 -> {
                    long us = b.getLong();
                    // PostgreSQL dopuszcza 24:00:00, LocalTime nie; MAX nie powstanie inaczej (mikrosekundy)
                    yield us >= MICROS_PER_DAY ? LocalTime.MAX : LocalTime.ofNanoOfDay(us * 1000);
                }
                case 11 -> {
                    long us = b.getLong();
                    if (Infinity.ofMicros(us) instanceof Infinity x) {
                        yield x.dateTime;
                    }
                    yield LocalDateTime.ofEpochSecond(Math.floorDiv(us, 1_000_000L), (int) Math.floorMod(us, 1_000_000L) * 1000, ZoneOffset.UTC);
                }
                case 12 -> {
                    long us = b.getLong();
                    if (Infinity.ofMicros(us) instanceof Infinity x) {
                        b.getInt();
                        yield x.offsetDateTime;
                    }
                    Instant at = Instant.ofEpochSecond(Math.floorDiv(us, 1_000_000L), Math.floorMod(us, 1_000_000L) * 1000);
                    // czas na zegarze sesji (SET TIME ZONE), jak w tekście z PostgreSQL
                    yield OffsetDateTime.ofInstant(at, ZoneOffset.ofTotalSeconds(b.getInt()));
                }
                case 13 -> new UUID(Long.reverseBytes(b.getLong()), Long.reverseBytes(b.getLong()));
                case 16 -> b.getFloat();
                case 17 -> readString(); // char(n): ze spacjami dopełnienia, jak w sterowniku PostgreSQL
                case 18 -> new Interval(b.getInt(), b.getInt(), b.getLong(), readString());
                case 25 -> readArray();
                case 28 -> readStruct();
                case 32 -> new Money(BigDecimal.valueOf(b.getLong(), 2), readString());
                case 33 -> {
                    sawBlob = true;
                    yield new BlobRef(b.getLong(), b.getLong());
                }
                case 31 -> {
                    long us = b.getLong();
                    LocalTime t = us >= MICROS_PER_DAY ? LocalTime.MAX : LocalTime.ofNanoOfDay(us * 1000);
                    yield OffsetTime.of(t, ZoneOffset.ofTotalSeconds(b.getInt()));
                }
                default -> throw new IllegalStateException("unknown value type from the native library");
            };
        }

        private JadeiteStruct readStruct() {
            String typeName = readString();
            String text = readString();
            int n = b.getInt();
            if (n < 0 || n > b.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            Object[] attributes = new Object[n];
            for (int i = 0; i < n; i++) {
                attributes[i] = readPart();
            }
            return new JadeiteStruct(typeName, attributes, text);
        }

        /** Element tablicy albo atrybut typu złożonego. */
        private Object readPart() {
            Object v = readValue();
            return v instanceof Money m ? m.text() : v;
        }

        private JadeiteArray readArray() {
            int elemKind = readByte();
            String elemTypeName = elemKind == ENUM ? readString() : null;
            int ndims = readByte();
            if (ndims > 6) {
                throw new IllegalArgumentException("too many array dimensions: " + ndims);
            }
            int[] dims = new int[ndims];
            int[] lowers = new int[ndims];
            int total = ndims == 0 ? 0 : 1;
            for (int d = 0; d < ndims; d++) {
                dims[d] = b.getInt();
                lowers[d] = b.getInt();
                if (dims[d] <= 0) {
                    throw new IllegalArgumentException("invalid array dimension: " + dims[d]);
                }
                total = Math.multiplyExact(total, dims[d]);
            }
            if (total > b.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            Object[] items = new Object[total];
            for (int i = 0; i < total; i++) {
                items[i] = readPart();
            }
            String text = readString();
            return JadeiteArray.fromWire(elemKind, elemTypeName, dims, lowers, items, text);
        }

        /** Błąd: {@code [SQLState 5 B][treść][szczegóły][podpowiedź][kontekst][pozycja i32]} jako wyjątek z podklasą wg klasy SQLState. */
        SQLException readError() {
            byte[] code = new byte[5];
            b.get(code);
            String state = new String(code, StandardCharsets.US_ASCII);
            String message = readString();
            String detail = readOptionalString();
            String hint = readOptionalString();
            String context = readOptionalString();
            int position = b.getInt();
            return exception(state, message, detail, hint, context, position);
        }

        /** Ostrzeżenia/komunikaty z {@code RAISE NOTICE/INFO/WARNING}. */
        List<Warning> readWarnings() {
            int n = b.getInt();
            if (n == 0) {
                return List.of();
            }
            if (n < 0 || n > b.remaining()) {
                throw new java.nio.BufferUnderflowException();
            }
            List<Warning> out = new ArrayList<>(n);
            byte[] code = new byte[5];
            for (int i = 0; i < n; i++) {
                b.get(code);
                String state = new String(code, StandardCharsets.US_ASCII);
                String message = readString();
                String detail = readOptionalString();
                String hint = readOptionalString();
                out.add(new Warning(state, formatMessage(message, detail, hint, null, 0)));
            }
            return out;
        }

        /** Tekst albo {@code null} (długość -1). */
        private String readOptionalString() {
            if (b.getInt(b.position()) == -1) {
                b.getInt();
                return null;
            }
            return readString();
        }

        /** Pozostałe bajty bufora (od bieżącej pozycji) – np. do przekazania odpowiedzi dalej przez socket. */
        byte[] rest() {
            byte[] out = new byte[b.remaining()];
            b.get(out);
            return out;
        }
    }

    /** Komunikat {@code RAISE NOTICE/INFO/WARNING} przed zbudowaniem łańcucha {@link SQLWarning}. */
    record Warning(String state, String message) {}

    /** Buduje niezależny łańcuch {@link SQLWarning} (każdy odbiorca dostaje własne węzły). */
    static SQLWarning appendWarnings(SQLWarning existing, List<Warning> list) {
        if (list.isEmpty()) {
            return existing;
        }
        SQLWarning head = existing;
        SQLWarning tail = existing;
        while (tail != null && tail.getNextWarning() != null) {
            tail = tail.getNextWarning();
        }
        for (Warning w : list) {
            SQLWarning node = new SQLWarning(w.message(), w.state());
            if (head == null) {
                head = node;
            } else {
                tail.setNextWarning(node);
            }
            tail = node;
        }
        return head;
    }

    private static String formatMessage(String message, String detail, String hint, String context, int position) {
        StringBuilder text = new StringBuilder(message);
        if (detail != null) {
            text.append("\n  Detail: ").append(detail);
        }
        if (hint != null) {
            text.append("\n  Hint: ").append(hint);
        }
        if (context != null) {
            text.append("\n  Where: ").append(context);
        }
        if (position > 0) {
            text.append("\n  Position: ").append(position);
        }
        return text.toString();
    }

    /** Treść jak w sterowniku PostgreSQL: {@code ERROR}-podobna linia, potem szczegóły, podpowiedź, kontekst i pozycja. */
    static SQLException exception(String state, String message, String detail, String hint, String context, int position) {
        String m = formatMessage(message, detail, hint, context, position);
        return switch (state.substring(0, 2)) {
            case "0A" -> new SQLFeatureNotSupportedException(m, state);
            case "08" -> new SQLNonTransientConnectionException(m, state);
            case "22" -> new SQLDataException(m, state);
            case "23" -> new SQLIntegrityConstraintViolationException(m, state);
            case "28" -> new SQLInvalidAuthorizationSpecException(m, state);
            case "40" -> new SQLTransactionRollbackException(m, state);
            case "42" -> new SQLSyntaxErrorException(m, state);
            // limit czasu to w JDBC osobny wyjątek; cancel() daje ten sam kod, ale zwykły SQLException
            case "57" -> state.equals("57014") && message.endsWith("statement timeout") ? new SQLTimeoutException(m, state) : new SQLException(m, state);
            case "55" -> state.equals("55P03") ? new SQLTransientException(m, state) : new SQLException(m, state);
            default -> new SQLException(m, state);
        };
    }

    // ---- tekst jak w PostgreSQL (getString) ----

    /** {@code float[]} w zapisie pgvector: {@code [1,2.5]}. */
    static String vectorText(float[] f) {
        StringJoiner j = new StringJoiner(",", "[", "]");
        for (float x : f) {
            j.add(floatText(x));
        }
        return j.toString();
    }

    /** Tekst {@code vector}, {@code halfvec} ({@code [1,2]}) albo {@code sparsevec} ({@code {1:1,3:2}/5}) jako {@code float[]}. */
    static float[] parseVector(String s) throws SQLException {
        try {
            s = s.strip();
            if (s.startsWith("[") && s.endsWith("]")) {
                String body = s.substring(1, s.length() - 1).strip();
                String[] parts = body.isEmpty() ? new String[0] : body.split(",");
                float[] out = new float[parts.length];
                for (int i = 0; i < parts.length; i++) {
                    out[i] = Float.parseFloat(parts[i].strip());
                }
                return out;
            }
            int slash = s.lastIndexOf('/');
            if (s.startsWith("{") && slash > 0 && s.charAt(slash - 1) == '}') {
                float[] out = new float[Integer.parseInt(s.substring(slash + 1).strip())];
                String body = s.substring(1, slash - 1).strip();
                if (!body.isEmpty()) {
                    for (String e : body.split(",")) {
                        int colon = e.indexOf(':');
                        out[Integer.parseInt(e.substring(0, colon).strip()) - 1] = Float.parseFloat(e.substring(colon + 1).strip());
                    }
                }
                return out;
            }
        } catch (RuntimeException e) {
            throw new SQLDataException("cannot convert \"" + s + "\" to float[]", "22P02", e);
        }
        throw new SQLDataException("cannot convert \"" + s + "\" to float[]", "22P02");
    }

    static String text(Object v) {
        if (v == null) {
            return null;
        }
        if (v instanceof String s) {
            return s;
        }
        if (v instanceof Boolean b) { // jak sterownik PostgreSQL (tekst z serwera)
            return b ? "t" : "f";
        }
        if (v instanceof Double d) {
            return doubleText(d);
        }
        if (v instanceof Float f) {
            return floatText(f);
        }
        if (v instanceof BigDecimal d) {
            return d.toPlainString();
        }
        if (v instanceof byte[] b) {
            return "\\x" + HexFormat.of().formatHex(b);
        }
        if (Infinity.of(v) instanceof Infinity x) {
            return x.text();
        }
        if (v instanceof LocalDate d) {
            return dateText(d);
        }
        if (v instanceof LocalTime t) {
            return timeText(t);
        }
        if (v instanceof OffsetTime t) {
            return timeText(t.toLocalTime()) + offsetText(t.getOffset());
        }
        if (v instanceof LocalDateTime t) {
            return dateText(t.toLocalDate()) + " " + timeText(t.toLocalTime());
        }
        if (v instanceof OffsetDateTime t) {
            // na zachód od UTC początek 1 roku wypada jeszcze przed naszą erą
            boolean bc = t.getYear() <= 0;
            LocalDate d = bc ? t.toLocalDate().withYear(1 - t.getYear()) : t.toLocalDate();
            return dateText(d) + " " + timeText(t.toLocalTime()) + offsetText(t.getOffset()) + (bc ? " BC" : "");
        }
        return v.toString();
    }

    /** {@code +02}, a z minutami lub sekundami {@code +05:30} – jak {@code timestamptz} w PostgreSQL. */
    private static String offsetText(ZoneOffset offset) {
        int total = offset.getTotalSeconds();
        int s = Math.abs(total);
        String text = String.format("%s%02d", total < 0 ? "-" : "+", s / 3600);
        if (s % 3600 != 0) {
            text += String.format(":%02d", s / 60 % 60);
        }
        return s % 60 == 0 ? text : text + String.format(":%02d", s % 60);
    }

    private static String dateText(LocalDate d) {
        return String.format("%04d-%02d-%02d", d.getYear(), d.getMonthValue(), d.getDayOfMonth());
    }

    private static String timeText(LocalTime t) {
        if (t.equals(LocalTime.MAX)) {
            return "24:00:00";
        }
        String s = String.format("%02d:%02d:%02d", t.getHour(), t.getMinute(), t.getSecond());
        int us = t.getNano() / 1000;
        if (us != 0) {
            String frac = String.format("%06d", us).replaceAll("0+$", "");
            s += "." + frac;
        }
        return s;
    }

    /** Najkrótszy zapis, który wraca do tej samej liczby; wykładnik poza -4..14 (jak {@code float8out}). */
    static String doubleText(double d) {
        return floatingText(d, Floats.text(Math.abs(d)), 15, s -> Double.parseDouble(s) == Math.abs(d));
    }

    /** To samo dla {@code real}: cyfry najkrótsze dla {@code float}, wykładnik poza -4..5 (jak {@code float4out}). */
    static String floatText(float f) {
        return floatingText(f, Floats.text(Math.abs(f)), 6, s -> Float.parseFloat(s) == Math.abs(f));
    }

    /** {@code shortest} – najkrótsze cyfry z {@link Floats}, {@code backToSame} – czy tekst wraca do liczby. */
    private static String floatingText(double d, String shortest, int maxExp, java.util.function.Predicate<String> backToSame) {
        if (Double.isNaN(d)) {
            return "NaN";
        }
        if (Double.isInfinite(d)) {
            return d > 0 ? "Infinity" : "-Infinity";
        }
        if (d == 0) {
            return 1 / d < 0 ? "-0" : "0";
        }
        // Floats daje najkrótsze cyfry; przerabiamy je na układ PostgreSQL
        BigDecimal exact = new BigDecimal(shortest).stripTrailingZeros();
        if (exact.precision() == 2) {
            // daje co najmniej 2 cyfry (4.9E-324), a czasem wystarcza jedna (5e-324)
            BigDecimal one = exact.round(new java.math.MathContext(1, java.math.RoundingMode.HALF_EVEN));
            if (backToSame.test(one.toString())) {
                exact = one.stripTrailingZeros();
            }
        }
        String digits = exact.unscaledValue().toString();
        int exp = digits.length() - exact.scale() - 1; // wykładnik pierwszej cyfry
        StringBuilder out = new StringBuilder(d < 0 ? "-" : "");
        if (exp < -4 || exp >= maxExp) {
            out.append(digits.charAt(0));
            if (digits.length() > 1) {
                out.append('.').append(digits, 1, digits.length());
            }
            out.append(exp < 0 ? "e-" : "e+");
            int e = Math.abs(exp);
            out.append(e < 10 ? "0" : "").append(e);
        } else {
            out.append(exact.toPlainString());
        }
        return out.toString();
    }
}
