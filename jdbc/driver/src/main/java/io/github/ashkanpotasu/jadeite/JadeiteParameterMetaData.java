package io.github.ashkanpotasu.jadeite;

import java.sql.ParameterMetaData;
import java.sql.SQLException;

/** Typy parametrów {@code ?}; te same kody, nazwy i klasy co w {@link JadeiteResultSetMetaData}. */
final class JadeiteParameterMetaData implements ParameterMetaData {
    private final int count;
    private final JadeiteResultSetMetaData types;

    JadeiteParameterMetaData(Wire.Column[] types) {
        this.count = types.length;
        this.types = new JadeiteResultSetMetaData(types);
    }

    private JadeiteResultSetMetaData checked(int i) throws SQLException {
        if (i < 1 || i > count) {
            throw new SQLException("The parameter index is out of range: " + i + ", number of parameters: " + count + ".", "22023");
        }
        return types;
    }

    @Override
    public int getParameterCount() {
        return count;
    }

    @Override
    public int getParameterType(int i) throws SQLException {
        return checked(i).getColumnType(i);
    }

    @Override
    public String getParameterTypeName(int i) throws SQLException {
        return checked(i).getColumnTypeName(i);
    }

    @Override
    public String getParameterClassName(int i) throws SQLException {
        return checked(i).getColumnClassName(i);
    }

    @Override
    public int getPrecision(int i) throws SQLException {
        return checked(i).getPrecision(i);
    }

    @Override
    public int getScale(int i) throws SQLException {
        return checked(i).getScale(i);
    }

    @Override
    public boolean isSigned(int i) throws SQLException {
        return checked(i).isSigned(i);
    }

    @Override
    public int isNullable(int i) throws SQLException {
        checked(i);
        return parameterNullableUnknown;
    }

    @Override
    public int getParameterMode(int i) throws SQLException {
        checked(i);
        return parameterModeIn;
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
