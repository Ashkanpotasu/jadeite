package io.github.ashkanpotasu.jadeite.hibernate;

import java.sql.CallableStatement;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.time.Duration;

import org.hibernate.type.SqlTypes;
import org.hibernate.type.descriptor.ValueBinder;
import org.hibernate.type.descriptor.ValueExtractor;
import org.hibernate.type.descriptor.WrapperOptions;
import org.hibernate.type.descriptor.java.JavaType;
import org.hibernate.type.descriptor.jdbc.BasicBinder;
import org.hibernate.type.descriptor.jdbc.BasicExtractor;
import org.hibernate.type.descriptor.jdbc.JdbcLiteralFormatter;
import org.hibernate.type.descriptor.jdbc.JdbcType;

/**
 * {@code Duration} w kolumnie {@code interval second(6)}: {@code setObject(Duration)} i {@code getObject(.., Duration.class)}.
 *
 * <p>Własna klasa, choć Hibernate ma taką samą dla H2: tamta w Hibernate 6 i 7 leży w innym pakiecie, więc dialekt
 * skompilowany z jedną wersją nie ładował się w drugiej. Typ PostgreSQL z Hibernate wymaga {@code PGInterval} z pgjdbc.
 */
final class DurationJdbcType implements JdbcType {
    static final DurationJdbcType INSTANCE = new DurationJdbcType();

    private static final long serialVersionUID = 1L;

    private DurationJdbcType() {
    }

    @Override
    public int getJdbcTypeCode() {
        return Types.OTHER;
    }

    @Override
    public int getDefaultSqlTypeCode() {
        return SqlTypes.INTERVAL_SECOND;
    }

    @Override
    public Class<?> getPreferredJavaTypeClass(WrapperOptions options) {
        return Duration.class;
    }

    @Override
    public boolean isComparable() {
        return true;
    }

    @Override
    public <T> JdbcLiteralFormatter<T> getJdbcLiteralFormatter(JavaType<T> javaType) {
        return (appender, value, dialect, options) ->
                dialect.appendIntervalLiteral(appender, javaType.unwrap(value, Duration.class, options));
    }

    @Override
    public <X> ValueBinder<X> getBinder(JavaType<X> javaType) {
        return new BasicBinder<>(javaType, this) {
            private static final long serialVersionUID = 1L;

            @Override
            protected void doBind(PreparedStatement st, X value, int index, WrapperOptions options) throws SQLException {
                st.setObject(index, javaType.unwrap(value, Duration.class, options));
            }

            @Override
            protected void doBind(CallableStatement st, X value, String name, WrapperOptions options) throws SQLException {
                st.setObject(name, javaType.unwrap(value, Duration.class, options));
            }
        };
    }

    @Override
    public <X> ValueExtractor<X> getExtractor(JavaType<X> javaType) {
        return new BasicExtractor<>(javaType, this) {
            private static final long serialVersionUID = 1L;

            @Override
            protected X doExtract(ResultSet rs, int index, WrapperOptions options) throws SQLException {
                // wynik działania na czasie trwania Hibernate potrafi policzyć jako liczbę nanosekund
                return rs.getObject(index) instanceof Number nanos ? javaType.wrap(nanos, options)
                        : javaType.wrap(rs.getObject(index, Duration.class), options);
            }

            @Override
            protected X doExtract(CallableStatement st, int index, WrapperOptions options) throws SQLException {
                return javaType.wrap(st.getObject(index, Duration.class), options);
            }

            @Override
            protected X doExtract(CallableStatement st, String name, WrapperOptions options) throws SQLException {
                return javaType.wrap(st.getObject(name, Duration.class), options);
            }
        };
    }
}
