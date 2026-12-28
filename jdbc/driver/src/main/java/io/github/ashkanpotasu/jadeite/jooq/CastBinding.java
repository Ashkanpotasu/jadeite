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
 * Wiązania jOOQ dopisujące rzutowanie SQL dla typów, które sterownik dostaje jako tekst
 * ({@code bit}, {@code vector}, {@code tsvector}, geometryczne, sieciowe, {@code money}, {@code jsonpath},
 * zakresy oraz typy rozszerzeń). Generator {@link JadeiteDatabase} wstawia je automatycznie do wygenerowanych klas.
 *
 * @param <T> typ kolumny po stronie jOOQ ({@code String} albo {@code Object})
 */
@SuppressWarnings("serial")
public abstract class CastBinding<T> implements Binding<T, String> {
    private static final long serialVersionUID = 1L;

    private final Class<T> fromType;
    private final String sqlType;

    /**
     * @param fromType klasa typu jOOQ odpowiadającego kolumnie
     * @param sqlType  nazwa typu SQL używana w {@code cast(... as <typ>)}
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

    /** Wiązanie dla {@code bit} i {@code bit varying}; rzutowanie na {@code varbit} zachowuje wszystkie bity. */
    public static final class Bit extends CastBinding<String> {
        /** Tworzy wiązanie dla typów bitowych. */
        public Bit() {
            super(String.class, "varbit");
        }
    }

    /** Wiązanie dla {@code vector}. */
    public static final class Vector extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code vector}. */
        public Vector() {
            super(Object.class, "vector");
        }
    }

    /** Wiązanie dla {@code halfvec}. */
    public static final class HalfVec extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code halfvec}. */
        public HalfVec() {
            super(Object.class, "halfvec");
        }
    }

    /** Wiązanie dla {@code sparsevec}. */
    public static final class SparseVec extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code sparsevec}. */
        public SparseVec() {
            super(Object.class, "sparsevec");
        }
    }

    /** Wiązanie dla {@code tsvector}. */
    public static final class TsVector extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tsvector}. */
        public TsVector() {
            super(Object.class, "tsvector");
        }
    }

    /** Wiązanie dla {@code tsquery}. */
    public static final class TsQuery extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tsquery}. */
        public TsQuery() {
            super(Object.class, "tsquery");
        }
    }

    /** Wiązanie dla {@code point}. */
    public static final class Point extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code point}. */
        public Point() {
            super(Object.class, "point");
        }
    }

    /** Wiązanie dla {@code line}. */
    public static final class Line extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code line}. */
        public Line() {
            super(Object.class, "line");
        }
    }

    /** Wiązanie dla {@code lseg}. */
    public static final class Lseg extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code lseg}. */
        public Lseg() {
            super(Object.class, "lseg");
        }
    }

    /** Wiązanie dla {@code box}. */
    public static final class Box extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code box}. */
        public Box() {
            super(Object.class, "box");
        }
    }

    /** Wiązanie dla {@code path}. */
    public static final class Path extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code path}. */
        public Path() {
            super(Object.class, "path");
        }
    }

    /** Wiązanie dla {@code polygon}. */
    public static final class Polygon extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code polygon}. */
        public Polygon() {
            super(Object.class, "polygon");
        }
    }

    /** Wiązanie dla {@code circle}. */
    public static final class Circle extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code circle}. */
        public Circle() {
            super(Object.class, "circle");
        }
    }

    /** Wiązanie dla {@code inet}. */
    public static final class Inet extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code inet}. */
        public Inet() {
            super(Object.class, "inet");
        }
    }

    /** Wiązanie dla {@code cidr}. */
    public static final class Cidr extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code cidr}. */
        public Cidr() {
            super(Object.class, "cidr");
        }
    }

    /** Wiązanie dla {@code macaddr}. */
    public static final class MacAddr extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code macaddr}. */
        public MacAddr() {
            super(Object.class, "macaddr");
        }
    }

    /** Wiązanie dla {@code macaddr8}. */
    public static final class MacAddr8 extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code macaddr8}. */
        public MacAddr8() {
            super(Object.class, "macaddr8");
        }
    }

    /** Wiązanie dla {@code money}. */
    public static final class Money extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code money}. */
        public Money() {
            super(Object.class, "money");
        }
    }

    /** Wiązanie dla {@code jsonpath}. */
    public static final class Jsonpath extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code jsonpath}. */
        public Jsonpath() {
            super(Object.class, "jsonpath");
        }
    }

    /** Wiązanie dla {@code int4range}. */
    public static final class Int4Range extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code int4range}. */
        public Int4Range() {
            super(Object.class, "int4range");
        }
    }

    /** Wiązanie dla {@code int8range}. */
    public static final class Int8Range extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code int8range}. */
        public Int8Range() {
            super(Object.class, "int8range");
        }
    }

    /** Wiązanie dla {@code numrange}. */
    public static final class NumRange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code numrange}. */
        public NumRange() {
            super(Object.class, "numrange");
        }
    }

    /** Wiązanie dla {@code daterange}. */
    public static final class DateRange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code daterange}. */
        public DateRange() {
            super(Object.class, "daterange");
        }
    }

    /** Wiązanie dla {@code tsrange}. */
    public static final class TsRange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tsrange}. */
        public TsRange() {
            super(Object.class, "tsrange");
        }
    }

    /** Wiązanie dla {@code tstzrange}. */
    public static final class TstzRange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tstzrange}. */
        public TstzRange() {
            super(Object.class, "tstzrange");
        }
    }

    /** Wiązanie dla {@code int4multirange}. */
    public static final class Int4Multirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code int4multirange}. */
        public Int4Multirange() {
            super(Object.class, "int4multirange");
        }
    }

    /** Wiązanie dla {@code int8multirange}. */
    public static final class Int8Multirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code int8multirange}. */
        public Int8Multirange() {
            super(Object.class, "int8multirange");
        }
    }

    /** Wiązanie dla {@code nummultirange}. */
    public static final class NumMultirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code nummultirange}. */
        public NumMultirange() {
            super(Object.class, "nummultirange");
        }
    }

    /** Wiązanie dla {@code datemultirange}. */
    public static final class DateMultirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code datemultirange}. */
        public DateMultirange() {
            super(Object.class, "datemultirange");
        }
    }

    /** Wiązanie dla {@code tsmultirange}. */
    public static final class TsMultirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tsmultirange}. */
        public TsMultirange() {
            super(Object.class, "tsmultirange");
        }
    }

    /** Wiązanie dla {@code tstzmultirange}. */
    public static final class TstzMultirange extends CastBinding<Object> {
        /** Tworzy wiązanie dla typu {@code tstzmultirange}. */
        public TstzMultirange() {
            super(Object.class, "tstzmultirange");
        }
    }

    /**
     * Wiązanie bez jawnej nazwy typu SQL dla typów rozszerzeń ({@code citext}, {@code hstore}, {@code ltree},
     * {@code lquery}, {@code ltxtquery}) i zakresów użytkownika, które mogą leżeć w dowolnym schemacie.
     * Wysyła wartość jako {@link Types#OTHER}, żeby baza sama rozpoznała docelowy typ.
     */
    public static final class Untyped implements Binding<Object, String> {
        private static final long serialVersionUID = 1L;

        /** Tworzy wiązanie dla wartości wysyłanych jako {@link Types#OTHER}. */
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

    /** Nazwa klasy wiązania dla wbudowanego typu albo typu pgvector; {@code null} dla pozostałych. */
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
