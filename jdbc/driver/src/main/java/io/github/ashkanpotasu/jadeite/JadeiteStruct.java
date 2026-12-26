package io.github.ashkanpotasu.jadeite;

import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Struct;
import java.util.Map;

/** Wartość typu złożonego ({@code CREATE TYPE ... AS (...)}): z wyniku zapytania albo z {@code Connection.createStruct}. */
final class JadeiteStruct implements Struct {
    private final String typeName;
    /** Wartości, jakie czyta {@link Wire}; z {@code createStruct} – obiekty podane przez aplikację. */
    private final Object[] attributes;
    private final String text;

    JadeiteStruct(String typeName, Object[] attributes, String text) {
        this.typeName = typeName;
        this.attributes = attributes;
        this.text = text;
    }

    static JadeiteStruct create(String typeName, Object[] attributes) throws SQLException {
        Object[] copy = attributes == null ? new Object[0] : attributes.clone();
        StringBuilder sb = new StringBuilder("(");
        for (int i = 0; i < copy.length; i++) {
            if (i > 0) {
                sb.append(',');
            }
            if (copy[i] != null) {
                quote(sb, attributeText(copy[i]));
            }
        }
        return new JadeiteStruct(typeName, copy, sb.append(')').toString());
    }

    /** Wartość podana jako parametr; {@code Struct} z innego źródła jest składana z atrybutów. */
    static JadeiteStruct of(Struct s) throws SQLException {
        return s instanceof JadeiteStruct own ? own : create(s.getSQLTypeName(), s.getAttributes());
    }

    private static String attributeText(Object v) throws SQLException {
        if (v instanceof Struct s) {
            return of(s).text;
        }
        if (v instanceof java.sql.Array || v.getClass().isArray() && !(v instanceof byte[]) && !(v instanceof float[])) {
            Object a = v instanceof java.sql.Array ? v : JadeiteArray.fromJavaArray(v, false);
            return a.toString();
        }
        if (v instanceof float[] f) {
            return Wire.vectorText(f);
        }
        if (Infinity.of(v) instanceof Infinity x) {
            return x.text();
        }
        if (v instanceof java.sql.Timestamp t) {
            return Wire.text(t.toLocalDateTime());
        }
        if (v instanceof java.sql.Date d) {
            return Wire.text(d.toLocalDate());
        }
        if (v instanceof java.sql.Time t) {
            return Wire.text(t.toLocalTime());
        }
        if (v instanceof java.time.Instant t) {
            return Wire.text(t.atOffset(java.time.ZoneOffset.UTC));
        }
        if (v instanceof java.time.ZonedDateTime t) {
            return Wire.text(t.toOffsetDateTime());
        }
        if (v instanceof java.util.Date d) {
            return Wire.text(d.toInstant().atOffset(java.time.ZoneOffset.UTC));
        }
        return v instanceof Enum<?> e ? e.name() : Wire.text(v);
    }

    /** Jak {@code record_out} w PostgreSQL. */
    private static void quote(StringBuilder sb, String s) {
        boolean plain = !s.isEmpty() && s.chars().noneMatch(c -> c == '"' || c == '\\' || c == '(' || c == ')' || c == ',' || c == ' ' || c >= '\t' && c <= '\r');
        if (plain) {
            sb.append(s);
            return;
        }
        sb.append('"').append(s.replace("\\", "\\\\").replace("\"", "\"\"")).append('"');
    }

    @Override
    public String getSQLTypeName() {
        return typeName;
    }

    @Override
    public Object[] getAttributes() {
        Object[] out = new Object[attributes.length];
        for (int i = 0; i < out.length; i++) {
            // atrybut typu złożonego zostaje Struct, bo nie ma innej drogi do jego pól
            out[i] = attributes[i] instanceof JadeiteStruct s ? s : JadeiteResultSet.jdbcObject(attributes[i]);
        }
        return out;
    }

    @Override
    public Object[] getAttributes(Map<String, Class<?>> map) throws SQLException {
        if (map != null && !map.isEmpty()) {
            throw new SQLFeatureNotSupportedException("Type maps are not supported", "0A000");
        }
        return getAttributes();
    }

    /** Tekst jak w PostgreSQL: {@code (1,"a b",)}. */
    @Override
    public String toString() {
        return text;
    }

    @Override
    public boolean equals(Object o) {
        return o instanceof JadeiteStruct s && s.text.equals(text) && s.typeName.equals(typeName);
    }

    @Override
    public int hashCode() {
        return text.hashCode();
    }
}
