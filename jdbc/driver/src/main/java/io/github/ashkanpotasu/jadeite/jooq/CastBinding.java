package io.github.ashkanpotasu.jadeite.jooq;

import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Types;
import java.util.function.Function;

import org.jooq.Binding;
import org.jooq.BindingGetResultSetContext;
import org.jooq.BindingGetSQLInputContext;
import org.jooq.BindingGetStatementContext;
import org.jooq.BindingRegisterContext;
import org.jooq.BindingSQLContext;
import org.jooq.BindingSetSQLOutputContext;
import org.jooq.BindingSetStatementContext;
import org.jooq.Converter;
import org.jooq.conf.ParamType;
import org.jooq.impl.DSL;

/**
 * jOOQ bindings that add explicit SQL casts for types transferred as text ({@code bit}, {@code vector},
 * {@code tsvector}, geometric, network, {@code money}, {@code jsonpath}, ranges, and extension types).
 * Attached automatically by {@link JadeiteDatabase} during code generation.
 *
 * @param <T> jOOQ column type ({@code String} or {@code Object})
 */
@SuppressWarnings("serial")
public abstract class CastBinding<T> implements Binding<T, String> {
    private static final long serialVersionUID = 1L;

    private final Class<T> fromType;
    private final String sqlType;

    /**
     * Creates a binding casting values to {@code sqlType}.
     *
     * @param fromType jOOQ column Java type
     * @param sqlType  SQL type name used in {@code cast(... as <type>)}
     */
    protected CastBinding(Class<T> fromType, String sqlType) {
        this.fromType = fromType;
        this.sqlType = sqlType;
    }

    @Override
    public Converter<T, String> converter() {
        return Converter.ofNullable(fromType, String.class, Object::toString, fromType::cast);
    }

    @Override
    public void sql(BindingSQLContext<String> ctx) throws SQLException {
        if (ctx.render().paramType() == ParamType.INLINED) {
            if (ctx.value() == null) {
                ctx.render().sql("cast(null as ").sql(sqlType).sql(")");
            } else {
                ctx.render().sql("cast(").visit(DSL.inline(ctx.value())).sql(" as ").sql(sqlType).sql(")");
            }
        } else {
            ctx.render().sql("cast(").sql(ctx.variable()).sql(" as ").sql(sqlType).sql(")");
        }
    }

    @Override
    public void register(BindingRegisterContext<String> ctx) throws SQLException {
        ctx.statement().registerOutParameter(ctx.index(), Types.VARCHAR);
    }

    @Override
    public void set(BindingSetStatementContext<String> ctx) throws SQLException {
        ctx.statement().setString(ctx.index(), ctx.value());
    }

    @Override
    public void set(BindingSetSQLOutputContext<String> ctx) throws SQLException {
        throw new SQLFeatureNotSupportedException();
    }

    @Override
    public void get(BindingGetResultSetContext<String> ctx) throws SQLException {
        ctx.value(ctx.resultSet().getString(ctx.index()));
    }

    @Override
    public void get(BindingGetStatementContext<String> ctx) throws SQLException {
        ctx.value(ctx.statement().getString(ctx.index()));
    }

    @Override
    public void get(BindingGetSQLInputContext<String> ctx) throws SQLException {
        throw new SQLFeatureNotSupportedException();
    }

    /** Binding for {@code bit} and {@code bit varying}; casts to {@code varbit} to preserve all bits. */
    public static final class Bit extends CastBinding<String> {
        /** Creates a binding for bit string types. */
        public Bit() {
            super(String.class, "varbit");
        }
    }

    /** Binding for {@code vector}. */
    public static final class Vector extends CastBinding<Object> {
        /** Creates a binding for {@code vector}. */
        public Vector() {
            super(Object.class, "vector");
        }
    }

    /** Binding for {@code halfvec}. */
    public static final class HalfVec extends CastBinding<Object> {
        /** Creates a binding for {@code halfvec}. */
        public HalfVec() {
            super(Object.class, "halfvec");
        }
    }

    /** Binding for {@code sparsevec}. */
    public static final class SparseVec extends CastBinding<Object> {
        /** Creates a binding for {@code sparsevec}. */
        public SparseVec() {
            super(Object.class, "sparsevec");
        }
    }

    /** Binding for {@code tsvector}. */
    public static final class TsVector extends CastBinding<Object> {
        /** Creates a binding for {@code tsvector}. */
        public TsVector() {
            super(Object.class, "tsvector");
        }
    }

    /** Binding for {@code tsquery}. */
    public static final class TsQuery extends CastBinding<Object> {
        /** Creates a binding for {@code tsquery}. */
        public TsQuery() {
            super(Object.class, "tsquery");
        }
    }

    /** Binding for {@code point}. */
    public static final class Point extends CastBinding<Object> {
        /** Creates a binding for {@code point}. */
        public Point() {
            super(Object.class, "point");
        }
    }

    /** Binding for {@code line}. */
    public static final class Line extends CastBinding<Object> {
        /** Creates a binding for {@code line}. */
        public Line() {
            super(Object.class, "line");
        }
    }

    /** Binding for {@code lseg}. */
    public static final class Lseg extends CastBinding<Object> {
        /** Creates a binding for {@code lseg}. */
        public Lseg() {
            super(Object.class, "lseg");
        }
    }

    /** Binding for {@code box}. */
    public static final class Box extends CastBinding<Object> {
        /** Creates a binding for {@code box}. */
        public Box() {
            super(Object.class, "box");
        }
    }

    /** Binding for {@code path}. */
    public static final class Path extends CastBinding<Object> {
        /** Creates a binding for {@code path}. */
        public Path() {
            super(Object.class, "path");
        }
    }

    /** Binding for {@code polygon}. */
    public static final class Polygon extends CastBinding<Object> {
        /** Creates a binding for {@code polygon}. */
        public Polygon() {
            super(Object.class, "polygon");
        }
    }

    /** Binding for {@code circle}. */
    public static final class Circle extends CastBinding<Object> {
        /** Creates a binding for {@code circle}. */
        public Circle() {
            super(Object.class, "circle");
        }
    }

    /** Binding for {@code inet}. */
    public static final class Inet extends CastBinding<Object> {
        /** Creates a binding for {@code inet}. */
        public Inet() {
            super(Object.class, "inet");
        }
    }

    /** Binding for {@code cidr}. */
    public static final class Cidr extends CastBinding<Object> {
        /** Creates a binding for {@code cidr}. */
        public Cidr() {
            super(Object.class, "cidr");
        }
    }

    /** Binding for {@code macaddr}. */
    public static final class MacAddr extends CastBinding<Object> {
        /** Creates a binding for {@code macaddr}. */
        public MacAddr() {
            super(Object.class, "macaddr");
        }
    }

    /** Binding for {@code macaddr8}. */
    public static final class MacAddr8 extends CastBinding<Object> {
        /** Creates a binding for {@code macaddr8}. */
        public MacAddr8() {
            super(Object.class, "macaddr8");
        }
    }

    /** Binding for {@code money}. */
    public static final class Money extends CastBinding<Object> {
        /** Creates a binding for {@code money}. */
        public Money() {
            super(Object.class, "money");
        }
    }

    /** Binding for {@code jsonpath}. */
    public static final class Jsonpath extends CastBinding<Object> {
        /** Creates a binding for {@code jsonpath}. */
        public Jsonpath() {
            super(Object.class, "jsonpath");
        }
    }

    /** Binding for {@code int4range}. */
    public static final class Int4Range extends CastBinding<Object> {
        /** Creates a binding for {@code int4range}. */
        public Int4Range() {
            super(Object.class, "int4range");
        }
    }

    /** Binding for {@code int8range}. */
    public static final class Int8Range extends CastBinding<Object> {
        /** Creates a binding for {@code int8range}. */
        public Int8Range() {
            super(Object.class, "int8range");
        }
    }

    /** Binding for {@code numrange}. */
    public static final class NumRange extends CastBinding<Object> {
        /** Creates a binding for {@code numrange}. */
        public NumRange() {
            super(Object.class, "numrange");
        }
    }

    /** Binding for {@code daterange}. */
    public static final class DateRange extends CastBinding<Object> {
        /** Creates a binding for {@code daterange}. */
        public DateRange() {
            super(Object.class, "daterange");
        }
    }

    /** Binding for {@code tsrange}. */
    public static final class TsRange extends CastBinding<Object> {
        /** Creates a binding for {@code tsrange}. */
        public TsRange() {
            super(Object.class, "tsrange");
        }
    }

    /** Binding for {@code tstzrange}. */
    public static final class TstzRange extends CastBinding<Object> {
        /** Creates a binding for {@code tstzrange}. */
        public TstzRange() {
            super(Object.class, "tstzrange");
        }
    }

    /** Binding for {@code int4multirange}. */
    public static final class Int4Multirange extends CastBinding<Object> {
        /** Creates a binding for {@code int4multirange}. */
        public Int4Multirange() {
            super(Object.class, "int4multirange");
        }
    }

    /** Binding for {@code int8multirange}. */
    public static final class Int8Multirange extends CastBinding<Object> {
        /** Creates a binding for {@code int8multirange}. */
        public Int8Multirange() {
            super(Object.class, "int8multirange");
        }
    }

    /** Binding for {@code nummultirange}. */
    public static final class NumMultirange extends CastBinding<Object> {
        /** Creates a binding for {@code nummultirange}. */
        public NumMultirange() {
            super(Object.class, "nummultirange");
        }
    }

    /** Binding for {@code datemultirange}. */
    public static final class DateMultirange extends CastBinding<Object> {
        /** Creates a binding for {@code datemultirange}. */
        public DateMultirange() {
            super(Object.class, "datemultirange");
        }
    }

    /** Binding for {@code tsmultirange}. */
    public static final class TsMultirange extends CastBinding<Object> {
        /** Creates a binding for {@code tsmultirange}. */
        public TsMultirange() {
            super(Object.class, "tsmultirange");
        }
    }

    /** Binding for {@code tstzmultirange}. */
    public static final class TstzMultirange extends CastBinding<Object> {
        /** Creates a binding for {@code tstzmultirange}. */
        public TstzMultirange() {
            super(Object.class, "tstzmultirange");
        }
    }

    /**
     * Binding without an explicit SQL type cast for extension types ({@code citext}, {@code hstore}, {@code ltree},
     * {@code lquery}, {@code ltxtquery}) and user-defined ranges in arbitrary schemas.
     * Sends values as {@link Types#OTHER} so the engine infers the target column type.
     */
    public static final class Untyped implements Binding<Object, String> {
        private static final long serialVersionUID = 1L;

        /** Creates a binding sending values as {@link Types#OTHER}. */
        public Untyped() {
        }

        @Override
        public Converter<Object, String> converter() {
            return Converter.ofNullable(Object.class, String.class, Object::toString, Function.identity());
        }

        @Override
        public void sql(BindingSQLContext<String> ctx) throws SQLException {
            if (ctx.render().paramType() == ParamType.INLINED) {
                ctx.render().visit(DSL.inline(ctx.value()));
            } else {
                ctx.render().sql(ctx.variable());
            }
        }

        @Override
        public void register(BindingRegisterContext<String> ctx) throws SQLException {
            ctx.statement().registerOutParameter(ctx.index(), Types.OTHER);
        }

        @Override
        public void set(BindingSetStatementContext<String> ctx) throws SQLException {
            if (ctx.value() == null) {
                ctx.statement().setNull(ctx.index(), Types.OTHER);
            } else {
                ctx.statement().setObject(ctx.index(), ctx.value(), Types.OTHER);
            }
        }

        @Override
        public void set(BindingSetSQLOutputContext<String> ctx) throws SQLException {
            throw new SQLFeatureNotSupportedException();
        }

        @Override
        public void get(BindingGetResultSetContext<String> ctx) throws SQLException {
            ctx.value(ctx.resultSet().getString(ctx.index()));
        }

        @Override
        public void get(BindingGetStatementContext<String> ctx) throws SQLException {
            ctx.value(ctx.statement().getString(ctx.index()));
        }

        @Override
        public void get(BindingGetSQLInputContext<String> ctx) throws SQLException {
            throw new SQLFeatureNotSupportedException();
        }
    }

    /** Binding class name for a built-in or pgvector type, or {@code null} otherwise. */
    static String forBuiltIn(String schema, String udt) {
        Class<?> binding = null;
        if ("pg_catalog".equals(schema)) {
            binding = switch (udt) {
                case "bit", "varbit" -> Bit.class;
                case "tsvector" -> TsVector.class;
                case "tsquery" -> TsQuery.class;
                case "point" -> Point.class;
                case "line" -> Line.class;
                case "lseg" -> Lseg.class;
                case "box" -> Box.class;
                case "path" -> Path.class;
                case "polygon" -> Polygon.class;
                case "circle" -> Circle.class;
                case "inet" -> Inet.class;
                case "cidr" -> Cidr.class;
                case "macaddr" -> MacAddr.class;
                case "macaddr8" -> MacAddr8.class;
                case "money" -> Money.class;
                case "jsonpath" -> Jsonpath.class;
                case "int4range" -> Int4Range.class;
                case "int8range" -> Int8Range.class;
                case "numrange" -> NumRange.class;
                case "daterange" -> DateRange.class;
                case "tsrange" -> TsRange.class;
                case "tstzrange" -> TstzRange.class;
                case "int4multirange" -> Int4Multirange.class;
                case "int8multirange" -> Int8Multirange.class;
                case "nummultirange" -> NumMultirange.class;
                case "datemultirange" -> DateMultirange.class;
                case "tsmultirange" -> TsMultirange.class;
                case "tstzmultirange" -> TstzMultirange.class;
                default -> null;
            };
        } else if ("public".equals(schema)) {
            binding = switch (udt) {
                case "vector" -> Vector.class;
                case "halfvec" -> HalfVec.class;
                case "sparsevec" -> SparseVec.class;
                default -> null;
            };
        }
        return binding == null ? null : binding.getCanonicalName();
    }
}
