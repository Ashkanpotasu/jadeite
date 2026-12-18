package io.github.ashkanpotasu.jadeite.hibernate;

import java.sql.Types;

import org.hibernate.dialect.PostgreSQL10Dialect;
import org.hibernate.hql.spi.id.MultiTableBulkIdStrategy;
import org.hibernate.hql.spi.id.cte.CteValuesListBulkIdStrategy;
import org.hibernate.type.descriptor.sql.BlobTypeDescriptor;
import org.hibernate.type.descriptor.sql.LongVarcharTypeDescriptor;
import org.hibernate.type.descriptor.sql.SqlTypeDescriptor;

/**
 * Dialekt dla Hibernate 5.6 (Spring Boot 2.7), odpowiednik {@link JadeiteDialect} dla nowszych wersji. Osobna klasa, bo Hibernate 6
 * ma inne klasy typów i dialektów. Hibernate wybiera go sam ({@link JadeiteDialectResolver}).
 *
 * <p>Ten katalog ({@code src/main/hibernate5}) kompiluje się osobno z Hibernate 5.6 (wtyczka antrun w {@code pom.xml}); reszta
 * sterownika widzi tylko najnowszy Hibernate, dlatego odwołuje się do tej klasy przez nazwę.
 */
public class JadeiteHibernate5Dialect extends PostgreSQL10Dialect {
    /** {@code @Lob} to {@code bytea}/{@code text}, jak w {@link JadeiteDialect} (PostgreSQL: {@code oid} i duże obiekty). */
    @SuppressWarnings("this-escape") // typy rejestruje się w Hibernate 5 tylko tak, w konstruktorze
    public JadeiteHibernate5Dialect() {
        registerColumnType(Types.BLOB, "bytea");
        registerColumnType(Types.CLOB, "text");
        registerColumnType(Types.NCLOB, "text");
    }

    /** Duże wartości idą jak zwykłe: {@code setBytes} i {@code setString}. */
    @Override
    public SqlTypeDescriptor getSqlTypeDescriptorOverride(int sqlCode) {
        return switch (sqlCode) {
            case Types.BLOB -> BlobTypeDescriptor.PRIMITIVE_ARRAY_BINDING;
            case Types.CLOB, Types.NCLOB -> LongVarcharTypeDescriptor.INSTANCE;
            default -> super.getSqlTypeDescriptorOverride(sqlCode);
        };
    }

    /**
     * {@code Instant} i {@code OffsetDateTime} to w Hibernate 5 {@code TIMESTAMP}, a kolumna bywa typu {@code timestamptz}
     * (osobny kod JDBC). Dla {@code ddl-auto=validate} oba pasują, tak jak w PostgreSQL.
     */
    @Override
    public boolean equivalentTypes(int typeCode1, int typeCode2) {
        return super.equivalentTypes(withoutZone(typeCode1), withoutZone(typeCode2));
    }

    private static int withoutZone(int typeCode) {
        return typeCode == Types.TIMESTAMP_WITH_TIMEZONE ? Types.TIMESTAMP : typeCode;
    }

    /**
     * Zmiana wielu wierszy encji z dziedziczeniem ({@code JOINED}): lista kluczy w {@code WITH}. PostgreSQL używa tu tabeli
     * tymczasowej, której Jadeite nie ma.
     */
    @Override
    public MultiTableBulkIdStrategy getDefaultMultiTableBulkIdStrategy() {
        return CteValuesListBulkIdStrategy.INSTANCE;
    }
}
