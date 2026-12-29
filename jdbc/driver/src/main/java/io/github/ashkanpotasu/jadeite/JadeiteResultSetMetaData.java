package io.github.ashkanpotasu.jadeite;

import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;

/** Opis kolumn wyniku; nazwy typów jak w PostgreSQL ({@code int4}, {@code varchar}, {@code timestamptz}...). */
final class JadeiteResultSetMetaData implements ResultSetMetaData {
    private final Wire.Column[] columns;

    JadeiteResultSetMetaData(Wire.Column[] columns) {
        this.columns = columns;
    }

    private Wire.Column column(int i) throws SQLException {
        if (i < 1 || i > columns.length) {
            throw new SQLException("The column index is out of range: " + i + ", number of columns: " + columns.length + ".", "22023");
        }
        return columns[i - 1];
    }

    @Override
    public int getColumnCount() {
        return columns.length;
    }

    @Override
    public String getColumnLabel(int i) throws SQLException {
        return column(i).name();
    }

    @Override
    public String getColumnName(int i) throws SQLException {
        return column(i).name();
    }

    @Override
    public int getColumnType(int i) throws SQLException {
        if (Wire.isText(column(i), "money")) { // jak sterownik PostgreSQL
            return Types.DOUBLE;
        }
        if (Wire.isText(column(i), "xml")) {
            return Types.SQLXML;
        }
        if (Wire.isText(column(i), "refcursor")) {
            return Types.REF_CURSOR;
        }
        return switch (column(i).kind()) {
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
            case Wire.BIT -> Types.BIT; // jak sterownik PostgreSQL
            case Wire.ARRAY -> Types.ARRAY;
            case Wire.COMPOSITE -> Types.STRUCT;
            default -> Types.OTHER; // uuid, json, jsonb, interval, tsvector, tsquery, wektory, bit varying
        };
    }

    @Override
    public String getColumnTypeName(int i) throws SQLException {
        Wire.Column c = column(i);
        if (c.kind() == Wire.ARRAY) {
            Wire.Column elem = c.element();
            if (elem == null) {
                return "_unknown";
            }
            return "_" + ((elem.kind() == Wire.ENUM || elem.kind() == Wire.COMPOSITE) && elem.typeName() != null ? elem.typeName() : JadeiteArray.typeName(elem.kind()));
        }
        if ((c.kind() == Wire.ENUM || c.kind() == Wire.COMPOSITE) && c.typeName() != null) {
            return c.typeName();
        }
        return JadeiteArray.typeName(c.kind());
    }

    @Override
    public String getColumnClassName(int i) throws SQLException {
        if (Wire.isText(column(i), "money")) {
            return "java.lang.Double";
        }
        if (Wire.isText(column(i), "xml")) {
            return "java.sql.SQLXML";
        }
        if (Wire.isText(column(i), "refcursor")) {
            return "java.sql.ResultSet";
        }
        return switch (column(i).kind()) {
            case Wire.BOOLEAN -> "java.lang.Boolean";
            case Wire.SMALLINT, Wire.INTEGER -> "java.lang.Integer";
            case Wire.BIGINT, Wire.OID -> "java.lang.Long";
            case Wire.DOUBLE -> "java.lang.Double";
            case Wire.REAL -> "java.lang.Float";
            case Wire.BYTEA -> "[B";
            case Wire.NUMERIC -> "java.math.BigDecimal";
            case Wire.DATE -> "java.sql.Date";
            case Wire.TIME, Wire.TIMETZ -> "java.sql.Time";
            case Wire.TIMESTAMP, Wire.TIMESTAMPTZ -> "java.sql.Timestamp";
            case Wire.UUID_TYPE -> "java.util.UUID";
            case Wire.ARRAY -> "java.sql.Array";
            default -> "java.lang.String";
        };
    }

    @Override
    public int getPrecision(int i) throws SQLException {
        Wire.Column c = column(i);
        return switch (c.kind()) {
            case Wire.BOOLEAN -> 1;
            case Wire.SMALLINT -> 5;
            case Wire.INTEGER -> 10;
            case Wire.BIGINT -> 19;
            case Wire.OID -> 10;
            case Wire.DOUBLE -> 17;
            case Wire.REAL -> 8;
            case Wire.VARCHAR, Wire.CHAR, Wire.BIT, Wire.VARBIT -> c.length() > 0 ? c.length() : Integer.MAX_VALUE;
            case Wire.NUMERIC -> Math.max(c.precision(), 0);
            case Wire.DATE -> 13;
            case Wire.TIME -> 8 + fraction(c);
            case Wire.TIMETZ -> 14 + fraction(c);
            case Wire.TIMESTAMP -> 19 + fraction(c);
            case Wire.TIMESTAMPTZ -> 22 + fraction(c);
            case Wire.UUID_TYPE -> 36;
            case Wire.INTERVAL -> 49; // jak sterownik PostgreSQL
            default -> Integer.MAX_VALUE;
        };
    }

    /** Miejsca na ułamek sekundy w zapisie tekstowym (z kropką). */
    private static int fraction(Wire.Column c) {
        return c.scale() > 0 ? c.scale() + 1 : 0;
    }

    @Override
    public int getScale(int i) throws SQLException {
        Wire.Column c = column(i);
        return switch (c.kind()) {
            case Wire.NUMERIC, Wire.TIME, Wire.TIMETZ, Wire.TIMESTAMP, Wire.TIMESTAMPTZ -> Math.max(c.scale(), 0);
            case Wire.DOUBLE -> 17;
            case Wire.REAL -> 8;
            case Wire.INTERVAL -> c.scale() >= 0 ? c.scale() : 6;
            default -> 0;
        };
    }

    @Override
    public int getColumnDisplaySize(int i) throws SQLException {
        int p = getPrecision(i);
        return getColumnType(i) == Types.NUMERIC && p > 0 ? p + 2 : p;
    }

    @Override
    public boolean isSigned(int i) throws SQLException {
        return switch (column(i).kind()) {
            case Wire.SMALLINT, Wire.INTEGER, Wire.BIGINT, Wire.DOUBLE, Wire.REAL, Wire.NUMERIC -> true;
            default -> false;
        };
    }

    @Override
    public boolean isCaseSensitive(int i) throws SQLException {
        return switch (column(i).kind()) {
            case Wire.TEXT, Wire.VARCHAR, Wire.CHAR, Wire.JSON, Wire.JSONB, Wire.JSONPATH, Wire.RECORD, Wire.TSVECTOR, Wire.TSQUERY -> true;
            default -> false;
        };
    }

    @Override
    public int isNullable(int i) throws SQLException {
        column(i);
        return columnNullableUnknown;
    }

    @Override
    public boolean isAutoIncrement(int i) throws SQLException {
        column(i);
        return false;
    }

    @Override
    public boolean isSearchable(int i) throws SQLException {
        column(i);
        return true;
    }

    @Override
    public boolean isCurrency(int i) throws SQLException {
        column(i);
        return false;
    }

    @Override
    public String getSchemaName(int i) throws SQLException {
        column(i);
        return "";
    }

    @Override
    public String getTableName(int i) throws SQLException {
        column(i);
        return "";
    }

    @Override
    public String getCatalogName(int i) throws SQLException {
        column(i);
        return "";
    }

    @Override
    public boolean isReadOnly(int i) throws SQLException {
        column(i);
        return false;
    }

    @Override
    public boolean isWritable(int i) throws SQLException {
        column(i);
        return true;
    }

    @Override
    public boolean isDefinitelyWritable(int i) throws SQLException {
        column(i);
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
}
