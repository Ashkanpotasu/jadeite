package io.github.ashkanpotasu.jadeite;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.sql.Array;
import java.sql.Date;
import java.sql.ResultSet;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.Time;
import java.sql.Timestamp;
import java.sql.Types;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.time.format.DateTimeFormatter;
import java.time.temporal.TemporalAccessor;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.UUID;

/**
 * Tablica SQL ({@link Array}) w sterowniku JDBC – zachowanie jak {@code PgArray} w pgjdbc:
 * wiele wymiarów, elementy {@code null}, własne dolne indeksy z rdzenia, konwersja do tablic Javy
 * ({@link #getArray()}) i {@link #getResultSet()}.
 */
final class JadeiteArray implements Array {
    private final int elemKind;
    private final String elemTypeName;
    private final int[] dims;
    private final int[] lowers;
    /** Elementy w kolejności wierszowej w wewnętrznych typach {@link Wire}. */
    private final Object[] items;
    /** Tekst z rdzenia (dla wyników) albo policzony leniwie (dla tablic utworzonych przez {@code createArrayOf}). */
    private String text;
    private boolean freed;

    private JadeiteArray(int elemKind, String elemTypeName, int[] dims, int[] lowers, Object[] items, String text) {
        this.elemKind = elemKind;
        this.elemTypeName = elemTypeName;
        this.dims = dims;
        this.lowers = lowers;
        this.items = items;
        this.text = text;
    }

    static JadeiteArray fromWire(int elemKind, String elemTypeName, int[] dims, int[] lowers, Object[] items, String text) {
        return new JadeiteArray(elemKind, elemTypeName, dims, lowers, items, text);
    }

    /** Lekka kopia z własną flagą {@code freed}, żeby {@link #free()} nie psuło bieżącego wiersza {@link JadeiteResultSet}. */
    JadeiteArray copy() {
        return new JadeiteArray(elemKind, elemTypeName, dims, lowers, items, text);
    }

    /** {@code Connection.createArrayOf(typeName, elements)} dla typu użytkownika ({@code ENUM}). */
    static JadeiteArray createEnum(String typeName, Object[] elements) throws SQLException {
        if (elements == null || elements.length == 0) {
            return new JadeiteArray(Wire.ENUM, typeName, new int[0], new int[0], new Object[0], "{}");
        }
        List<Integer> shape = new ArrayList<>();
        List<Object> flat = new ArrayList<>();
        int[] leafDepth = {-1};
        collect(elements, Wire.ENUM, 0, shape, flat, leafDepth);
        if (flat.isEmpty()) {
            return new JadeiteArray(Wire.ENUM, typeName, new int[0], new int[0], new Object[0], "{}");
        }
        int[] dims = new int[shape.size()];
        int[] lowers = new int[shape.size()];
        for (int i = 0; i < dims.length; i++) {
            dims[i] = shape.get(i);
            lowers[i] = 1;
        }
        return new JadeiteArray(Wire.ENUM, typeName, dims, lowers, flat.toArray(), null);
    }

    /** {@code Connection.createArrayOf(typeName, elements)}. */
    static JadeiteArray create(String typeName, Object[] elements) throws SQLException {
        if (typeName == null) {
            throw new SQLDataException("array element type name must not be null", "22023");
        }
        int kind = parseTypeName(typeName);
        if (elements == null || elements.length == 0) {
            return new JadeiteArray(kind, null, new int[0], new int[0], new Object[0], "{}");
        }
        List<Integer> shape = new ArrayList<>();
        List<Object> flat = new ArrayList<>();
        int[] leafDepth = {-1};
        collect(elements, kind, 0, shape, flat, leafDepth);
        int[] dims = new int[shape.size()];
        int[] lowers = new int[shape.size()];
        for (int i = 0; i < dims.length; i++) {
            dims[i] = shape.get(i);
            lowers[i] = 1;
        }
        if (flat.isEmpty()) {
            return new JadeiteArray(kind, null, new int[0], new int[0], new Object[0], "{}");
        }
        return new JadeiteArray(kind, null, dims, lowers, flat.toArray(), null);
    }

    /**
     * Zamienia tablicę Javy (jednowymiarową albo wielowymiarową, obiektową lub prymitywną) na {@link JadeiteArray}.
     * Dla {@code float[]}: przy {@code allowFloatAsReal = false} (zwykłe {@code setObject}) to nadal wektor pgvector,
     * a przy {@code true} ({@code setObject(i, f, Types.ARRAY)}) – {@code real[]}.
     */
    static JadeiteArray fromJavaArray(Object array, boolean allowFloatAsReal) throws SQLException {
        Class<?> cls = array.getClass();
        Class<?> leaf = cls;
        while (leaf.isArray()) {
            // byte[][] → bytea[], ale jednowymiarowe byte[] z Types.ARRAY to int2[]
            if (leaf == byte[].class && leaf != cls) {
                break;
            }
            leaf = leaf.getComponentType();
        }
        if (array instanceof float[] && !allowFloatAsReal) {
            throw new SQLDataException("float[] is encoded as vector; use createArrayOf(\"float4\", ...) or Types.ARRAY", "22023");
        }
        int kind = kindForClass(leaf);
        if (kind < 0) {
            throw new SQLDataException("cannot convert " + cls.getName() + " to a SQL array", "22023");
        }
        List<Integer> shape = new ArrayList<>();
        List<Object> flat = new ArrayList<>();
        int[] leafDepth = {-1};
        collect(array, kind, 0, shape, flat, leafDepth);
        if (flat.isEmpty()) {
            return new JadeiteArray(kind, null, new int[0], new int[0], new Object[0], "{}");
        }
        int[] dims = new int[shape.size()];
        int[] lowers = new int[shape.size()];
        for (int i = 0; i < dims.length; i++) {
            dims[i] = shape.get(i);
            lowers[i] = 1;
        }
        return new JadeiteArray(kind, null, dims, lowers, flat.toArray(), null);
    }

    private static int kindForClass(Class<?> leaf) {
        if (leaf == String.class || leaf == Character.class || leaf == char.class) return Wire.TEXT;
        if (leaf == Integer.class || leaf == int.class) return Wire.INTEGER;
        if (leaf == Long.class || leaf == long.class) return Wire.BIGINT;
        if (leaf == Short.class || leaf == short.class || leaf == Byte.class || leaf == byte.class) return Wire.SMALLINT;
        if (leaf == Boolean.class || leaf == boolean.class) return Wire.BOOLEAN;
        if (leaf == Double.class || leaf == double.class) return Wire.DOUBLE;
        if (leaf == Float.class || leaf == float.class) return Wire.REAL;
        if (leaf == BigDecimal.class || leaf == BigInteger.class) return Wire.NUMERIC;
        if (leaf == UUID.class) return Wire.UUID_TYPE;
        if (leaf == byte[].class) return Wire.BYTEA;
        if (leaf == LocalDate.class || leaf == Date.class) return Wire.DATE;
        if (leaf == LocalTime.class || leaf == Time.class) return Wire.TIME;
        if (leaf == OffsetTime.class) return Wire.TIMETZ;
        if (leaf == LocalDateTime.class || leaf == Timestamp.class) return Wire.TIMESTAMP;
        if (leaf == OffsetDateTime.class || leaf == Instant.class || leaf == ZonedDateTime.class || leaf == java.util.Date.class) {
            return Wire.TIMESTAMPTZ;
        }
        if (leaf == java.time.Duration.class || leaf == java.time.Period.class) return Wire.INTERVAL;
        return -1;
    }

    /** Czy klasa tablicy Javy jest pojedynczym elementem (nie kolejnym wymiarem) dla danego {@code elemKind}. */
    private static boolean isLeafArrayClass(Class<?> cls, int elemKind) {
        return (elemKind == Wire.BYTEA && cls == byte[].class)
                || ((elemKind == Wire.VECTOR || elemKind == Wire.HALFVEC) && cls == float[].class);
    }

    /** Spłaszcza zagnieżdżoną tablicę Javy, pilnując równych wymiarów i tej samej głębokości w całej tablicy. */
    private static void collect(Object arr, int elemKind, int depth, List<Integer> shape, List<Object> flat, int[] leafDepth) throws SQLException {
        if (depth >= 6) {
            throw new SQLDataException("number of array dimensions exceeds the maximum allowed (6)", "54000");
        }
        int len = java.lang.reflect.Array.getLength(arr);
        if (shape.size() == depth) {
            shape.add(len);
        } else if (shape.get(depth) != len) {
            throw new SQLDataException("multidimensional arrays must have sub-arrays with matching dimensions", "2202E");
        }
        boolean subArrays = isSubArrayLevel(arr, elemKind, depth, leafDepth[0]);
        if (subArrays) {
            if (leafDepth[0] != -1 && depth >= leafDepth[0]) {
                throw new SQLDataException("multidimensional arrays must have sub-arrays with matching dimensions", "2202E");
            }
        } else {
            if (leafDepth[0] == -1) {
                leafDepth[0] = depth;
            } else if (leafDepth[0] != depth) {
                throw new SQLDataException("multidimensional arrays must have sub-arrays with matching dimensions", "2202E");
            }
        }
        for (int i = 0; i < len; i++) {
            Object el = java.lang.reflect.Array.get(arr, i);
            if (subArrays) {
                if (el == null || !el.getClass().isArray() || isLeafArrayClass(el.getClass(), elemKind)) {
                    throw new SQLDataException("multidimensional arrays must have sub-arrays with matching dimensions", "2202E");
                }
                collect(el, elemKind, depth + 1, shape, flat, leafDepth);
            } else {
                if (el != null && el.getClass().isArray() && !isLeafArrayClass(el.getClass(), elemKind)) {
                    throw new SQLDataException("multidimensional arrays must have sub-arrays with matching dimensions", "2202E");
                }
                flat.add(coerceElement(el, elemKind));
            }
        }
    }

    private static boolean isSubArrayLevel(Object arr, int elemKind, int depth, int knownLeafDepth) {
        Class<?> comp = arr.getClass().getComponentType();
        if (comp.isArray()) {
            return !isLeafArrayClass(comp, elemKind);
        }
        if (comp == Object.class) {
            int len = java.lang.reflect.Array.getLength(arr);
            for (int i = 0; i < len; i++) {
                Object el = java.lang.reflect.Array.get(arr, i);
                if (el != null) {
                    return el.getClass().isArray() && !isLeafArrayClass(el.getClass(), elemKind);
                }
            }
            if (knownLeafDepth != -1 && depth < knownLeafDepth) {
                return true;
            }
        }
        return false;
    }

    /** Zamienia element tablicy Javy na wewnętrzną wartość zgodną z {@code elemKind}. */
    private static Object coerceElement(Object el, int kind) throws SQLException {
        if (el == null) {
            return null;
        }
        try {
            return switch (kind) {
                case Wire.BOOLEAN -> {
                    if (el instanceof Boolean b) {
                        yield b;
                    }
                    if (el instanceof Number n) {
                        yield n.doubleValue() != 0;
                    }
                    yield parseBool(el.toString());
                }
                case Wire.SMALLINT -> {
                    if (el instanceof Short s) {
                        yield s;
                    }
                    if (el instanceof Byte b) {
                        yield (short) b;
                    }
                    if (el instanceof Number n) {
                        yield Short.valueOf(numberOf(n).shortValueExact());
                    }
                    yield Short.valueOf(el.toString().strip());
                }
                case Wire.INTEGER -> {
                    if (el instanceof Integer i) {
                        yield i;
                    }
                    if (el instanceof Short s) {
                        yield s.intValue();
                    }
                    if (el instanceof Byte b) {
                        yield b.intValue();
                    }
                    if (el instanceof Number n) {
                        yield Integer.valueOf(numberOf(n).intValueExact());
                    }
                    yield Integer.valueOf(el.toString().strip());
                }
                case Wire.BIGINT, Wire.OID -> {
                    if (el instanceof Long l) {
                        yield l;
                    }
                    if (el instanceof Integer i) {
                        yield i.longValue();
                    }
                    if (el instanceof Short s) {
                        yield s.longValue();
                    }
                    if (el instanceof Byte b) {
                        yield b.longValue();
                    }
                    if (el instanceof Number n) {
                        yield Long.valueOf(numberOf(n).longValueExact());
                    }
                    yield Long.valueOf(el.toString().strip());
                }
                case Wire.REAL -> {
                    if (el instanceof Float f) {
                        yield f;
                    }
                    if (el instanceof Number n) {
                        yield n.floatValue();
                    }
                    yield Float.valueOf(el.toString().strip());
                }
                case Wire.DOUBLE -> {
                    if (el instanceof Double d) {
                        yield d;
                    }
                    if (el instanceof Number n) {
                        yield n.doubleValue();
                    }
                    yield Double.valueOf(el.toString().strip());
                }
                case Wire.NUMERIC -> {
                    if (JadeitePreparedStatement.isSpecial(el)) {
                        yield Double.valueOf(el.toString().strip());
                    }
                    if (el instanceof BigDecimal d) {
                        yield d;
                    }
                    if (el instanceof BigInteger i) {
                        yield new BigDecimal(i);
                    }
                    if (el instanceof Number n) {
                        yield numberOf(n);
                    }
                    yield new BigDecimal(el.toString().strip());
                }
                case Wire.ENUM -> el instanceof Enum<?> e ? e.name() : el.toString();
                case Wire.TEXT, Wire.VARCHAR, Wire.CHAR, Wire.JSON, Wire.JSONB, Wire.JSONPATH, Wire.RECORD, Wire.TSVECTOR, Wire.TSQUERY,
                        Wire.VECTOR, Wire.HALFVEC, Wire.SPARSEVEC, Wire.BIT, Wire.VARBIT ->
                        el instanceof float[] f && (kind == Wire.VECTOR || kind == Wire.HALFVEC)
                                ? Wire.vectorText(f) : Floats.text(el);
                case Wire.BYTEA -> {
                    if (el instanceof byte[] b) yield b.clone();
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to bytea", "22023");
                }
                case Wire.UUID_TYPE -> {
                    if (el instanceof UUID u) {
                        yield u;
                    }
                    if (el instanceof String s) {
                        yield UUID.fromString(s.strip());
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to uuid", "22023");
                }
                case Wire.DATE -> {
                    if (infinity(el) instanceof Infinity x) {
                        yield x.date;
                    }
                    if (el instanceof LocalDate d) {
                        yield d;
                    }
                    if (el instanceof Date d) {
                        yield d.toLocalDate();
                    }
                    if (el instanceof LocalDateTime t) {
                        yield t.toLocalDate();
                    }
                    if (el instanceof String s) {
                        yield LocalDate.parse(s.strip());
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to date", "22023");
                }
                case Wire.TIME -> {
                    if (el instanceof LocalTime t) {
                        yield t;
                    }
                    if (el instanceof Time t) {
                        yield Instant.ofEpochMilli(t.getTime()).atZone(ZoneId.systemDefault()).toLocalTime();
                    }
                    if (el instanceof String s) {
                        yield LocalTime.parse(s.strip());
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to time", "22023");
                }
                case Wire.TIMETZ -> {
                    if (el instanceof OffsetTime t) {
                        yield t;
                    }
                    if (el instanceof String s) { // PostgreSQL pisze samo `+02`, a `OffsetTime` chce `+02:00`
                        yield OffsetTime.parse(s.strip().replaceFirst("([+-]\\d{2})$", "$1:00"));
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to timetz", "22023");
                }
                case Wire.TIMESTAMP -> {
                    if (infinity(el) instanceof Infinity x) {
                        yield x.dateTime;
                    }
                    if (el instanceof LocalDateTime t) {
                        yield t;
                    }
                    if (el instanceof Timestamp t) {
                        yield t.toLocalDateTime();
                    }
                    if (el instanceof LocalDate d) {
                        yield d.atStartOfDay();
                    }
                    if (el instanceof String s) {
                        yield LocalDateTime.parse(s.strip().replace(' ', 'T'));
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to timestamp", "22023");
                }
                case Wire.TIMESTAMPTZ -> {
                    if (infinity(el) instanceof Infinity x) {
                        yield x.offsetDateTime;
                    }
                    if (el instanceof OffsetDateTime t) {
                        yield t.withOffsetSameInstant(ZoneOffset.UTC);
                    }
                    if (el instanceof Instant t) {
                        yield t.atOffset(ZoneOffset.UTC);
                    }
                    if (el instanceof ZonedDateTime t) {
                        yield t.withZoneSameInstant(ZoneOffset.UTC).toOffsetDateTime();
                    }
                    if (el instanceof Timestamp t) {
                        yield t.toInstant().atOffset(ZoneOffset.UTC);
                    }
                    if (el instanceof Date || el instanceof Time) {
                        throw new SQLDataException("cannot convert " + el.getClass().getName() + " to timestamptz", "22023");
                    }
                    if (el instanceof java.util.Date d) {
                        yield d.toInstant().atOffset(ZoneOffset.UTC);
                    }
                    // bez strefy: liczy je silnik w strefie sesji (patrz `writeTo`)
                    if (el instanceof LocalDateTime t) {
                        yield t;
                    }
                    if (el instanceof LocalDate d) {
                        yield d.atStartOfDay();
                    }
                    if (el instanceof String s) {
                        yield parseMoment(s);
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to timestamptz", "22023");
                }
                case Wire.INTERVAL -> {
                    if (el instanceof Wire.Interval iv) {
                        yield iv;
                    }
                    if (el instanceof java.time.Duration d) {
                        yield Wire.Interval.ofDuration(d);
                    }
                    if (el instanceof java.time.Period p) {
                        yield Wire.Interval.ofPeriod(p);
                    }
                    throw new SQLDataException("cannot convert " + el.getClass().getName() + " to interval", "22023");
                }
                default -> throw new SQLDataException("unsupported array element kind " + kind, "22023");
            };
        } catch (ArithmeticException | IllegalArgumentException | java.time.format.DateTimeParseException e) {
            throw new SQLDataException("cannot convert \"" + el + "\" to " + typeName(kind), "22P02", e);
        }
    }

    private static Object infinity(Object v) {
        return v instanceof String s ? Infinity.parse(s) : Infinity.of(v);
    }

    /** Chwila ({@code OffsetDateTime}), a z tekstu bez strefy czas lokalny ({@code LocalDateTime}). */
    private static Object parseMoment(String raw) {
        String s = raw.strip().replace(' ', 'T');
        // PostgreSQL zapisuje przesunięcie w postaci `+00` / `-05`, a ISO_OFFSET_DATE_TIME wymaga `+00:00`
        int n = s.length();
        if (n >= 3 && (s.charAt(n - 3) == '+' || s.charAt(n - 3) == '-')
                && Character.isDigit(s.charAt(n - 2)) && Character.isDigit(s.charAt(n - 1))) {
            s = s + ":00";
        }
        TemporalAccessor t = DateTimeFormatter.ISO_DATE_TIME.parseBest(s, OffsetDateTime::from, LocalDateTime::from);
        return t instanceof OffsetDateTime o ? o.withOffsetSameInstant(ZoneOffset.UTC) : t;
    }

    private static boolean parseBool(String s) throws SQLException {
        return switch (s.strip().toLowerCase(Locale.ROOT)) {
            case "1", "true", "t", "yes", "y", "on" -> true;
            case "0", "false", "f", "no", "n", "off" -> false;
            default -> throw new SQLDataException("invalid input syntax for type boolean: \"" + s + "\"", "22P02");
        };
    }

    private static BigDecimal numberOf(Number n) {
        if (n instanceof BigDecimal d) {
            return d;
        }
        if (n instanceof BigInteger i) {
            return new BigDecimal(i);
        }
        if (n instanceof Double d) {
            return new BigDecimal(Floats.text(d));
        }
        if (n instanceof Float f) {
            return new BigDecimal(Floats.text(f));
        }
        return BigDecimal.valueOf(n.longValue());
    }

    /** Zapisuje wartość tablicową w protokole 24 (Java → Rust). */
    void writeTo(Wire.Writer w) throws SQLException {
        checkNotFreed();
        if (elemKind == Wire.ENUM) {
            w.u8(30).str(elemTypeName == null ? "" : elemTypeName).u8(dims.length);
            for (int i = 0; i < dims.length; i++) {
                w.u32(dims[i]).u32(lowers[i]);
            }
            for (Object item : items) {
                if (item == null) {
                    w.u8(0);
                } else {
                    w.u8(6).str(item.toString());
                }
            }
            return;
        }
        if (elemKind == Wire.TIMESTAMPTZ && Arrays.stream(items).anyMatch(LocalDateTime.class::isInstance)) {
            // strefę sesji zna tylko silnik, więc dostaje teksty, jak przy enumach
            w.u8(30).str("timestamptz").u8(dims.length);
            for (int i = 0; i < dims.length; i++) {
                w.u32(dims[i]).u32(lowers[i]);
            }
            for (Object item : items) {
                if (item == null) {
                    w.u8(0);
                } else {
                    w.u8(6).str(Wire.text(item));
                }
            }
            return;
        }
        w.u8(25).u8(elemKind).u8(dims.length);
        for (int i = 0; i < dims.length; i++) {
            w.u32(dims[i]).u32(lowers[i]);
        }
        for (Object item : items) {
            writeElement(w, item);
        }
    }

    private void writeElement(Wire.Writer w, Object item) throws SQLException {
        if (item == null) {
            w.u8(0);
            return;
        }
        switch (elemKind) {
            case Wire.NUMERIC -> {
                if (item instanceof Double d) {
                    w.u8(8).str(Wire.text(d)); // `NaN` albo nieskończoność
                } else {
                    w.value(item);
                }
            }
            case Wire.JSON -> w.u8(14).str(item.toString());
            case Wire.JSONB -> w.u8(15).str(item.toString());
            case Wire.JSONPATH -> w.u8(26).str(item.toString());
            case Wire.CHAR -> w.u8(17).str(item.toString());
            case Wire.TSVECTOR -> w.u8(19).str(item.toString());
            case Wire.TSQUERY -> w.u8(20).str(item.toString());
            case Wire.VECTOR -> w.u8(21).str(item.toString());
            case Wire.HALFVEC -> w.u8(22).str(item.toString());
            case Wire.SPARSEVEC -> w.u8(23).str(item.toString());
            case Wire.BIT, Wire.VARBIT -> w.u8(24).str(item.toString());
            case Wire.INTERVAL -> {
                if (item instanceof Wire.Interval iv) {
                    w.u8(18).u32(iv.months()).u32(iv.days()).i64(iv.micros());
                } else {
                    w.value(item);
                }
            }
            default -> w.value(item);
        }
    }

    // ---- nazwy i kody typów (zgodne z JadeiteResultSetMetaData i pgjdbc) ----

    /** Typy wbudowane, których wartości idą do silnika jako tekst z nazwą typu, jak {@code ENUM}. */
    private static final Set<String> TEXT_TYPES = Set.of(
            "int4range", "int8range", "numrange", "tsrange", "tstzrange", "daterange",
            "int4multirange", "int8multirange", "nummultirange", "tsmultirange", "tstzmultirange", "datemultirange",
            "inet", "cidr", "macaddr", "macaddr8", "money", "xml", "refcursor", "regconfig", "regdictionary",
            "point", "line", "lseg", "box", "path", "polygon", "circle");

    /** Nazwa takiego typu ({@code int4range[]} i {@code pg_catalog.int4range} też) albo {@code null}. */
    static String textTypeName(String raw) {
        String s = raw.strip().toLowerCase(Locale.ROOT);
        s = s.startsWith("pg_catalog.") ? s.substring("pg_catalog.".length()) : s;
        while (s.endsWith("[]")) {
            s = s.substring(0, s.length() - 2).strip();
        }
        s = s.startsWith("_") ? s.substring(1) : s;
        return TEXT_TYPES.contains(s) ? s : null;
    }

    static int parseBuiltinTypeName(String raw) {
        String s = raw.strip().toLowerCase(Locale.ROOT).replaceAll("\\s+", " ");
        if (s.startsWith("pg_catalog.")) {
            s = s.substring("pg_catalog.".length()).strip();
        } else if (s.startsWith("public.")) {
            s = s.substring("public.".length()).strip();
        }
        if (s.length() >= 2 && s.startsWith("\"") && s.endsWith("\"")) {
            s = s.substring(1, s.length() - 1).strip();
        }
        while (s.endsWith("[]")) {
            s = s.substring(0, s.length() - 2).strip();
        }
        if (s.endsWith(" array")) {
            s = s.substring(0, s.length() - 6).strip();
        }
        if (s.startsWith("_")) {
            s = s.substring(1);
        }
        // usuń parametry np. varchar(255), numeric(10, 2), timestamp(6) with time zone
        s = s.replaceAll("\\([^)]*\\)", "").replaceAll("\\s+", " ").strip();
        if (s.equals("interval") || s.startsWith("interval ")) {
            return Wire.INTERVAL;
        }
        return switch (s) {
            case "bool", "boolean" -> Wire.BOOLEAN;
            case "int2", "smallint" -> Wire.SMALLINT;
            case "int4", "int", "integer" -> Wire.INTEGER;
            case "int8", "bigint" -> Wire.BIGINT;
            case "oid" -> Wire.OID;
            case "float4", "real" -> Wire.REAL;
            case "float8", "double", "double precision", "float" -> Wire.DOUBLE;
            case "numeric", "decimal", "dec" -> Wire.NUMERIC;
            case "text" -> Wire.TEXT;
            case "varchar", "character varying", "nvarchar" -> Wire.VARCHAR;
            case "bpchar", "char", "character", "nchar" -> Wire.CHAR;
            case "bytea", "binary", "varbinary" -> Wire.BYTEA;
            case "date" -> Wire.DATE;
            case "time", "time without time zone" -> Wire.TIME;
            case "timetz", "time with time zone" -> Wire.TIMETZ;
            case "timestamp", "timestamp without time zone" -> Wire.TIMESTAMP;
            case "timestamptz", "timestamp with time zone" -> Wire.TIMESTAMPTZ;
            case "uuid" -> Wire.UUID_TYPE;
            case "json" -> Wire.JSON;
            case "jsonb" -> Wire.JSONB;
            case "jsonpath" -> Wire.JSONPATH;
            case "tsvector" -> Wire.TSVECTOR;
            case "tsquery" -> Wire.TSQUERY;
            case "vector" -> Wire.VECTOR;
            case "halfvec" -> Wire.HALFVEC;
            case "sparsevec" -> Wire.SPARSEVEC;
            case "bit" -> Wire.BIT;
            case "varbit", "bit varying" -> Wire.VARBIT;
            default -> -1;
        };
    }

    static int parseTypeName(String raw) throws SQLException {
        int kind = parseBuiltinTypeName(raw);
        if (kind < 0) {
            throw new SQLDataException("Unable to find server array type for provided name " + raw + ".", "42704");
        }
        return kind;
    }

    static String typeName(int kind) {
        return switch (kind) {
            case Wire.BOOLEAN -> "bool";
            case Wire.SMALLINT -> "int2";
            case Wire.INTEGER -> "int4";
            case Wire.BIGINT -> "int8";
            case Wire.OID -> "oid";
            case Wire.DOUBLE -> "float8";
            case Wire.REAL -> "float4";
            case Wire.TEXT -> "text";
            case Wire.CHAR -> "bpchar";
            case Wire.VARCHAR -> "varchar";
            case Wire.BYTEA -> "bytea";
            case Wire.NUMERIC -> "numeric";
            case Wire.DATE -> "date";
            case Wire.TIME -> "time";
            case Wire.TIMETZ -> "timetz";
            case Wire.TIMESTAMP -> "timestamp";
            case Wire.TIMESTAMPTZ -> "timestamptz";
            case Wire.UUID_TYPE -> "uuid";
            case Wire.JSON -> "json";
            case Wire.JSONB -> "jsonb";
            case Wire.JSONPATH -> "jsonpath";
            case Wire.RECORD -> "record";
            case Wire.INTERVAL -> "interval";
            case Wire.TSVECTOR -> "tsvector";
            case Wire.TSQUERY -> "tsquery";
            case Wire.VECTOR -> "vector";
            case Wire.HALFVEC -> "halfvec";
            case Wire.SPARSEVEC -> "sparsevec";
            case Wire.BIT -> "bit";
            case Wire.VARBIT -> "varbit";
            default -> "unknown";
        };
    }

    static int jdbcType(int kind) {
        return switch (kind) {
            case Wire.BOOLEAN -> Types.BOOLEAN;
            case Wire.SMALLINT -> Types.SMALLINT;
            case Wire.INTEGER -> Types.INTEGER;
            case Wire.BIGINT, Wire.OID -> Types.BIGINT;
            case Wire.DOUBLE -> Types.DOUBLE;
            case Wire.REAL -> Types.REAL;
            case Wire.TEXT, Wire.VARCHAR -> Types.VARCHAR;
            case Wire.CHAR -> Types.CHAR;
            case Wire.BYTEA -> Types.BINARY;
            case Wire.NUMERIC -> Types.NUMERIC;
            case Wire.DATE -> Types.DATE;
            case Wire.TIME -> Types.TIME;
            case Wire.TIMETZ -> Types.TIME_WITH_TIMEZONE;
            case Wire.TIMESTAMP -> Types.TIMESTAMP;
            case Wire.TIMESTAMPTZ -> Types.TIMESTAMP_WITH_TIMEZONE;
            case Wire.BIT -> Types.BIT;
            case Wire.ARRAY -> Types.ARRAY;
            default -> Types.OTHER;
        };
    }

    private static Class<?> elementClass(int kind) {
        return switch (kind) {
            case Wire.BOOLEAN -> Boolean.class;
            case Wire.SMALLINT -> Short.class;
            case Wire.INTEGER -> Integer.class;
            case Wire.BIGINT, Wire.OID -> Long.class;
            case Wire.DOUBLE -> Double.class;
            case Wire.REAL -> Float.class;
            case Wire.BYTEA -> byte[].class;
            case Wire.NUMERIC -> BigDecimal.class;
            case Wire.DATE -> Date.class;
            case Wire.TIME, Wire.TIMETZ -> Time.class;
            case Wire.TIMESTAMP, Wire.TIMESTAMPTZ -> Timestamp.class;
            case Wire.UUID_TYPE -> UUID.class;
            default -> String.class;
        };
    }

    /** {@code timetz} jako {@code java.sql.Time}: ta sama chwila 1 stycznia 1970, na zegarze JVM (jak pgjdbc). */
    static Time sqlTime(OffsetTime t) {
        LocalTime local = t.atDate(LocalDate.EPOCH).atZoneSameInstant(ZoneId.systemDefault()).toLocalTime();
        return new Time(local.atDate(LocalDate.EPOCH).atZone(ZoneId.systemDefault()).toInstant().toEpochMilli());
    }

    /** Wartość elementu jak {@code getObject} w pgjdbc (z tym że {@code smallint[]} oddaje {@code Short}). */
    private static Object jdbcValue(Object v) {
        if (v == null) {
            return null;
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
            return sqlTime(t);
        }
        if (v instanceof LocalDateTime t) {
            return Timestamp.valueOf(t);
        }
        if (v instanceof OffsetDateTime t) {
            return Timestamp.from(t.toInstant());
        }
        if (v instanceof Wire.Interval iv) {
            return iv.text();
        }
        return v;
    }

    // ---- konwersja na tablicę Javy (getArray / getObject(i, T[].class)) ----

    private Object buildJavaArray(int startSlice, int count) {
        Class<?> base = elementClass(elemKind);
        if (dims.length == 0) {
            return java.lang.reflect.Array.newInstance(base, 0);
        }
        int[] sliceDims = dims.clone();
        sliceDims[0] = count;
        int stride = items.length / dims[0];
        int[] cursor = {startSlice * stride};
        return buildLevel(base, sliceDims, 0, cursor);
    }

    private Object buildLevel(Class<?> base, int[] shape, int depth, int[] cursor) {
        if (depth + 1 == shape.length) {
            Object arr = java.lang.reflect.Array.newInstance(base, shape[depth]);
            for (int i = 0; i < shape[depth]; i++) {
                java.lang.reflect.Array.set(arr, i, jdbcValue(items[cursor[0]++]));
            }
            return arr;
        }
        int[] rest = new int[shape.length - depth];
        System.arraycopy(shape, depth, rest, 0, rest.length);
        Object arr = java.lang.reflect.Array.newInstance(base, rest);
        for (int i = 0; i < shape[depth]; i++) {
            java.lang.reflect.Array.set(arr, i, buildLevel(base, shape, depth + 1, cursor));
        }
        return arr;
    }

    /** Konwersja dla {@code ResultSet.getObject(i, T[].class)} (także tablice prymitywne i wielowymiarowe). */
    Object toTypedArray(Class<?> targetType) throws SQLException {
        checkNotFreed();
        int targetDepth = 0;
        Class<?> leaf = targetType;
        while (leaf.isArray()) {
            if (leaf == byte[].class && elemKind == Wire.BYTEA) {
                break;
            }
            if (leaf == float[].class && (elemKind == Wire.VECTOR || elemKind == Wire.HALFVEC || elemKind == Wire.SPARSEVEC)) {
                break;
            }
            targetDepth++;
            leaf = leaf.getComponentType();
        }
        if (dims.length == 0) {
            int[] empty = new int[targetDepth];
            return java.lang.reflect.Array.newInstance(leaf, empty);
        }
        if (dims.length != targetDepth) {
            throw new SQLDataException("cannot convert " + dims.length + "-D array to " + targetType.getName(), "2202E");
        }
        int[] cursor = {0};
        return buildTypedLevel(leaf, dims, 0, cursor);
    }

    private Object buildTypedLevel(Class<?> leaf, int[] shape, int depth, int[] cursor) throws SQLException {
        if (depth + 1 == shape.length) {
            Object arr = java.lang.reflect.Array.newInstance(leaf, shape[depth]);
            for (int i = 0; i < shape[depth]; i++) {
                Object v = items[cursor[0]++];
                if (v == null) {
                    if (leaf.isPrimitive()) {
                        throw new SQLDataException("cannot convert NULL array element to " + leaf.getName(), "22002");
                    }
                    java.lang.reflect.Array.set(arr, i, null);
                } else {
                    java.lang.reflect.Array.set(arr, i, convertElement(v, leaf));
                }
            }
            return arr;
        }
        int[] rest = new int[shape.length - depth];
        System.arraycopy(shape, depth, rest, 0, rest.length);
        Object arr = java.lang.reflect.Array.newInstance(leaf, rest);
        for (int i = 0; i < shape[depth]; i++) {
            java.lang.reflect.Array.set(arr, i, buildTypedLevel(leaf, shape, depth + 1, cursor));
        }
        return arr;
    }

    private static Object convertElement(Object v, Class<?> leaf) throws SQLException {
        if (leaf == Object.class) return jdbcValue(v);
        if (leaf == String.class) return Wire.text(v);
        if (leaf == char.class || leaf == Character.class) {
            String s = Wire.text(v);
            if (s.length() == 1) return s.charAt(0);
            throw new SQLDataException("cannot convert \"" + s + "\" to " + leaf.getName(), "22003");
        }
        try {
            if (leaf == int.class || leaf == Integer.class) return toNumber(v, leaf).intValueExact();
            if (leaf == long.class || leaf == Long.class) return toNumber(v, leaf).longValueExact();
            if (leaf == short.class || leaf == Short.class) return toNumber(v, leaf).shortValueExact();
            if (leaf == byte.class || leaf == Byte.class) return toNumber(v, leaf).byteValueExact();
        } catch (ArithmeticException e) {
            throw new SQLDataException("cannot convert \"" + v + "\" to " + leaf.getName(), "22003", e);
        }
        if (leaf == float.class || leaf == Float.class) {
            if (v instanceof Float f) return f;
            if (v instanceof Double d) return d.floatValue();
            if (v instanceof Number n) return n.floatValue();
            if (v instanceof String s) {
                try {
                    return Float.parseFloat(s.strip());
                } catch (NumberFormatException e) {
                    throw new SQLDataException("cannot convert \"" + v + "\" to " + leaf.getName(), "22003", e);
                }
            }
            throw new SQLDataException("cannot convert " + v.getClass().getName() + " to " + leaf.getName(), "22003");
        }
        if (leaf == double.class || leaf == Double.class) {
            if (v instanceof Double d) return d;
            if (v instanceof Float f) return Float.isFinite(f) ? Double.parseDouble(Floats.text(f)) : f.doubleValue();
            if (v instanceof Number n) return n.doubleValue();
            if (v instanceof String s) {
                try {
                    return Double.parseDouble(s.strip());
                } catch (NumberFormatException e) {
                    throw new SQLDataException("cannot convert \"" + v + "\" to " + leaf.getName(), "22003", e);
                }
            }
            throw new SQLDataException("cannot convert " + v.getClass().getName() + " to " + leaf.getName(), "22003");
        }
        if (Infinity.of(v) instanceof Infinity x && x.as(leaf) != null) return x.as(leaf);
        if (leaf == BigDecimal.class) return toNumber(v, leaf);
        if (leaf == BigInteger.class) return toNumber(v, leaf).toBigInteger();
        if (leaf == boolean.class || leaf == Boolean.class) {
            if (v instanceof Boolean b) return b;
            return parseBool(Wire.text(v));
        }
        if (leaf == UUID.class && v instanceof UUID u) return u;
        if (leaf == byte[].class && v instanceof byte[] b) return b.clone();
        if (leaf == float[].class) return Wire.parseVector(Wire.text(v));
        if (leaf == LocalDate.class && v instanceof LocalDate d) return d;
        if (leaf == Date.class && v instanceof LocalDate d) return Date.valueOf(d);
        if (leaf == LocalTime.class && v instanceof LocalTime t) return t;
        if (leaf == Time.class && v instanceof LocalTime t) return jdbcValue(t);
        if (leaf == LocalTime.class && v instanceof OffsetTime t) return t.toLocalTime();
        if (leaf == OffsetTime.class && v instanceof OffsetTime t) return t;
        if (leaf == LocalDateTime.class) {
            if (v instanceof LocalDateTime t) return t;
            if (v instanceof OffsetDateTime t) return t.toLocalDateTime(); // na zegarze sesji
        }
        if (leaf == Timestamp.class && (v instanceof LocalDateTime || v instanceof OffsetDateTime)) return jdbcValue(v);
        if (leaf == OffsetDateTime.class) {
            if (v instanceof OffsetDateTime t) return t.withOffsetSameInstant(ZoneOffset.UTC);
            if (v instanceof LocalDateTime t) return t.atOffset(ZoneOffset.UTC);
        }
        if (leaf == ZonedDateTime.class) {
            if (v instanceof OffsetDateTime t) return t.withOffsetSameInstant(ZoneOffset.UTC).toZonedDateTime();
            if (v instanceof LocalDateTime t) return t.atOffset(ZoneOffset.UTC).toZonedDateTime();
        }
        if (leaf == Instant.class) {
            if (v instanceof OffsetDateTime t) return t.toInstant();
            if (v instanceof LocalDateTime t) return t.toInstant(ZoneOffset.UTC);
        }
        if (leaf == java.time.Duration.class && v instanceof Wire.Interval iv) return iv.toDuration();
        if (leaf == java.time.Period.class && v instanceof Wire.Interval iv) return iv.toPeriod();
        Object jv = jdbcValue(v);
        if (leaf.isInstance(jv)) {
            return jv;
        }
        throw new SQLDataException("cannot convert array element " + v.getClass().getName() + " to " + leaf.getName(), "22003");
    }

    private static BigDecimal toNumber(Object v, Class<?> target) throws SQLException {
        try {
            if (v instanceof Number n) return numberOf(n);
            if (v instanceof String s) return new BigDecimal(s.strip());
        } catch (NumberFormatException e) {
            throw new SQLDataException("cannot convert \"" + v + "\" to " + target.getName(), "22003", e);
        }
        throw new SQLDataException("cannot convert " + v.getClass().getName() + " to " + target.getName(), "22003");
    }

    // ---- metody java.sql.Array ----

    void checkNotFreed() throws SQLException {
        if (freed) {
            throw new SQLException("This Array has been freed.", "HY010");
        }
    }

    private int sliceRange(long index, int count) throws SQLException {
        checkNotFreed();
        int len = dims.length == 0 ? 0 : dims[0];
        if (count < 0) {
            throw new SQLDataException("array slice count must not be negative: " + count, "2202E");
        }
        if (index < 1 || index - 1 > (long) len - count) {
            throw new SQLDataException("array slice out of bounds: index=" + index + ", count=" + count + ", length=" + len, "2202E");
        }
        return (int) (index - 1);
    }

    @Override
    public String getBaseTypeName() throws SQLException {
        checkNotFreed();
        return elemKind == Wire.ENUM && elemTypeName != null ? elemTypeName : typeName(elemKind);
    }

    @Override
    public int getBaseType() throws SQLException {
        checkNotFreed();
        return jdbcType(elemKind);
    }

    @Override
    public Object getArray() throws SQLException {
        checkNotFreed();
        return buildJavaArray(0, dims.length == 0 ? 0 : dims[0]);
    }

    @Override
    public Object getArray(Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw JadeiteConnection.unsupported("Type maps");
        }
        return getArray();
    }

    @Override
    public Object getArray(long index, int count) throws SQLException {
        int start = sliceRange(index, count);
        return buildJavaArray(start, count);
    }

    @Override
    public Object getArray(long index, int count, Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw JadeiteConnection.unsupported("Type maps");
        }
        return getArray(index, count);
    }

    @Override
    public ResultSet getResultSet() throws SQLException {
        checkNotFreed();
        return buildResultSet(0, dims.length == 0 ? 0 : dims[0]);
    }

    @Override
    public ResultSet getResultSet(Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw JadeiteConnection.unsupported("Type maps");
        }
        return getResultSet();
    }

    @Override
    public ResultSet getResultSet(long index, int count) throws SQLException {
        int start = sliceRange(index, count);
        return buildResultSet(start, count);
    }

    @Override
    public ResultSet getResultSet(long index, int count, Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw JadeiteConnection.unsupported("Type maps");
        }
        return getResultSet(index, count);
    }

    private ResultSet buildResultSet(int startSlice, int count) {
        Wire.Column elemCol = new Wire.Column("", elemKind, 0, -1, -1, null, elemTypeName);
        Wire.Column valCol = dims.length > 1
                ? new Wire.Column("VALUE", Wire.ARRAY, 0, -1, -1, elemCol)
                : new Wire.Column("VALUE", elemKind, 0, -1, -1, null, elemTypeName);
        Wire.Column[] cols = {new Wire.Column("INDEX", Wire.INTEGER, 0, -1, -1), valCol};
        List<Object[]> rows = new ArrayList<>(count);
        if (dims.length == 1) {
            for (int i = 0; i < count; i++) {
                rows.add(new Object[] {startSlice + i + 1, items[startSlice + i]});
            }
        } else if (dims.length > 1) {
            int stride = items.length / dims[0];
            int[] subDims = new int[dims.length - 1];
            int[] subLowers = new int[lowers.length - 1];
            System.arraycopy(dims, 1, subDims, 0, subDims.length);
            System.arraycopy(lowers, 1, subLowers, 0, subLowers.length);
            for (int i = 0; i < count; i++) {
                Object[] subItems = new Object[stride];
                System.arraycopy(items, (startSlice + i) * stride, subItems, 0, stride);
                rows.add(new Object[] {startSlice + i + 1, new JadeiteArray(elemKind, elemTypeName, subDims, subLowers, subItems, null)});
            }
        }
        return JadeiteResultSet.inMemory(cols, rows);
    }

    @Override
    public void free() {
        freed = true;
    }

    @Override
    public String toString() {
        if (text != null) {
            return text;
        }
        if (dims.length == 0) {
            return "{}";
        }
        StringBuilder sb = new StringBuilder();
        boolean customLower = false;
        for (int l : lowers) {
            if (l != 1) {
                customLower = true;
                break;
            }
        }
        if (customLower) {
            for (int i = 0; i < dims.length; i++) {
                sb.append('[').append(lowers[i]).append(':').append((long) lowers[i] + dims[i] - 1).append(']');
            }
            sb.append('=');
        }
        int[] cursor = {0};
        formatLevel(sb, 0, cursor);
        text = sb.toString();
        return text;
    }

    private void formatLevel(StringBuilder sb, int depth, int[] cursor) {
        sb.append('{');
        for (int i = 0; i < dims[depth]; i++) {
            if (i > 0) {
                sb.append(delimiter());
            }
            if (depth + 1 < dims.length) {
                formatLevel(sb, depth + 1, cursor);
                continue;
            }
            Object v = items[cursor[0]++];
            if (v == null) {
                sb.append("NULL");
                continue;
            }
            String s = Wire.text(v);
            boolean quote = s.isEmpty() || s.equalsIgnoreCase("null") || needsQuoting(s);
            if (!quote) {
                sb.append(s);
            } else {
                sb.append('"');
                for (int k = 0; k < s.length(); k++) {
                    char c = s.charAt(k);
                    if (c == '"' || c == '\\') {
                        sb.append('\\');
                    }
                    sb.append(c);
                }
                sb.append('"');
            }
        }
        sb.append('}');
    }

    /** Znak między elementami: przecinek, a dla {@code box} średnik, jak w PostgreSQL. */
    private char delimiter() {
        return elemKind == Wire.ENUM && "box".equals(elemTypeName) ? ';' : ',';
    }

    private boolean needsQuoting(String s) {
        char delimiter = delimiter();
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '"' || c == '\\' || c == '{' || c == '}' || c == delimiter || Character.isWhitespace(c)) {
                return true;
            }
        }
        return false;
    }
}
