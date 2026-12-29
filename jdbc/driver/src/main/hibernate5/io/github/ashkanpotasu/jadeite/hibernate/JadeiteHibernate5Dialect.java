package io.github.ashkanpotasu.jadeite.hibernate;

import java.sql.Types;

import org.hibernate.dialect.PostgreSQL10Dialect;
import org.hibernate.hql.spi.id.MultiTableBulkIdStrategy;
import org.hibernate.hql.spi.id.cte.CteValuesListBulkIdStrategy;
import org.hibernate.type.descriptor.sql.BlobTypeDescriptor;
import org.hibernate.type.descriptor.sql.LongVarcharTypeDescriptor;
import org.hibernate.type.descriptor.sql.SqlTypeDescriptor;

/**
 * Hibernate 5.6 dialect (Spring Boot 2.7) corresponding to {@link JadeiteDialect} for newer Hibernate versions.
 * Discovered automatically via {@link JadeiteDialectResolver}.
 */
public class JadeiteHibernate5Dialect extends PostgreSQL10Dialect {
    /** Maps {@code @Lob} columns to {@code bytea}/{@code text}, matching {@link JadeiteDialect}. */
    @SuppressWarnings("this-escape") // typy rejestruje się w Hibernate 5 tylko tak, w konstruktorze
    public JadeiteHibernate5Dialect() {
        registerColumnType(Types.BLOB, "bytea");
        registerColumnType(Types.CLOB, "text");
        registerColumnType(Types.NCLOB, "text");
    }

    /** Binds LOBs as materialized byte arrays and strings. */
    @Override
    public SqlTypeDescriptor getSqlTypeDescriptorOverride(int sqlCode) {
        return switch (sqlCode) {
            case Types.BLOB -> BlobTypeDescriptor.PRIMITIVE_ARRAY_BINDING;
            case Types.CLOB, Types.NCLOB -> LongVarcharTypeDescriptor.INSTANCE;
            default -> super.getSqlTypeDescriptorOverride(sqlCode);
        };
    }

    /**
     * Treats {@code TIMESTAMP} and {@code TIMESTAMP_WITH_TIMEZONE} as equivalent for schema validation.
     */
    @Override
    public boolean equivalentTypes(int typeCode1, int typeCode2) {
        return super.equivalentTypes(withoutZone(typeCode1), withoutZone(typeCode2));
    }

    private static int withoutZone(int typeCode) {
        return typeCode == Types.TIMESTAMP_WITH_TIMEZONE ? Types.TIMESTAMP : typeCode;
    }

    /**
     * Uses a CTE values list strategy for multi-table bulk ID updates on {@code JOINED} inheritance entities.
     */
    @Override
    public MultiTableBulkIdStrategy getDefaultMultiTableBulkIdStrategy() {
        return CteValuesListBulkIdStrategy.INSTANCE;
    }
}
